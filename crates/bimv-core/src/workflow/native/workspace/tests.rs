// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use crate::{
    ElementId, RebaseAuditLimits,
    adapter::{
        RecordAddressRef,
        merge::Choice,
        native::{
            NativeRecordSnapshot, RecordEditSession, RecordMergeContext, RecordMergeLimits,
            RecordMergePlan, RecordMergeRowRef,
        },
        session::SessionPendingLimits,
    },
    repository::TRANSACTIONS,
    workflow::{RecordChoice, Selection, Step, WorkspaceAt, decode},
};

const fn address(key: &u8) -> RecordAddressRef<'_> {
    RecordAddressRef {
        namespace: b"elements",
        key: std::slice::from_ref(key),
    }
}

fn conflict_fixture(reference_events: bool) -> Fixture {
    let mut fixture = Fixture::structured();
    fixture.activate(reference_events);
    // Both edits add the same two previously absent addresses with different bytes.
    fixture.target = commit(
        &fixture.repo,
        "main",
        4,
        vec![model_change(8, 2), model_change(9, 2)],
    );
    fixture.incoming = commit(
        &fixture.repo,
        "topic",
        5,
        vec![model_change(8, 3), model_change(9, 3)],
    );
    fixture
}

fn genesis(fixture: &Fixture, bytes: &Bytes, mark: u8) -> ContentId {
    let prepared = bytes
        .prepare(
            &fixture.repo,
            GraphLimits::default(),
            OperationLimits::default(),
        )
        .unwrap();
    fixture
        .repo
        .start_workflow(&prepared, id(mark), MaintenanceLimits::default(), &mut cx())
        .unwrap()
        .revision
}

fn cx() -> OperationContext<'static> {
    context(OperationLimits::default())
}

#[test]
fn genesis_routing_refuses_missing_and_ambiguous_reserved_keys() {
    let fixture = Fixture::structured();
    let repo = &fixture.repo;
    assert!(matches!(
        repo.workflow_genesis_format(repo.head("main").unwrap().unwrap()),
        Err(Error::Invalid(message)) if message.contains("unknown")
    ));
    repo.create_branch("ambiguous", None).unwrap();
    let mut changes = [
        genesis::workspace_key(b"context"),
        crate::rebase_data::plan_key(),
    ]
    .into_iter()
    .map(|element| Change {
        element,
        expected: None,
        value: Some(Vec::new()),
    })
    .collect::<Vec<_>>();
    changes.sort_unstable_by_key(|change| change.element);
    let revision = repo
        .commit(&CommitRequest {
            branch: "ambiguous".into(),
            expected_head: None,
            transaction: id(99),
            changes,
            message: "Conflicting history format keys".into(),
        })
        .unwrap()
        .revision;
    assert!(matches!(
        repo.workflow_genesis_format(revision),
        Err(Error::Invalid(message)) if message.contains("ambiguous")
    ));
}

#[test]
fn point_operations_keep_the_complete_model_opening_separate() {
    let fixture = Fixture::structured();
    fixture.activate(false);
    let repo = &fixture.repo;
    let bad = ElementId::from_bytes([99; 16]);
    repo.create_branch("preview-base", Some(fixture.base))
        .unwrap();
    let base = commit(
        repo,
        "preview-base",
        60,
        vec![Change {
            element: bad,
            expected: None,
            value: Some(b"invalid generic record".to_vec()),
        }],
    );
    repo.create_branch("preview-target", Some(base)).unwrap();
    repo.create_branch("preview-source", Some(base)).unwrap();
    let ours = commit(repo, "preview-target", 61, vec![model_change(6, 1)]);
    let theirs = commit(
        repo,
        "preview-source",
        62,
        vec![model_change(6, 2), model_change(7, 1)],
    );
    let start = |theirs, workspace, transaction| {
        let bytes = plan_bytes(
            Inputs::Integration(Endpoints { base, ours, theirs }),
            Roles::Integration {
                target: "preview-target",
                source: "preview-source",
                workspace,
            },
            project(),
            ContentId::hash(&fixture.manifest),
        );
        let selected = genesis(&fixture, &bytes, transaction);
        WorkspaceAt {
            genesis: selected,
            checkpoint: selected,
        }
    };
    let first = start(theirs, "preview-workspace", 63);
    let witness = fixture.witness();
    let mut rows = Vec::new();
    repo.visit_workflow_preview_sparse(
        first,
        RecordMergeLimits::default(),
        MaintenanceLimits::default(),
        &mut cx(),
        |row, _, _| {
            rows.push(row.address.key.to_vec());
            Ok(())
        },
    )
    .unwrap();
    rows.sort_unstable();
    assert_eq!(rows, [vec![6], vec![7]]);
    let inspected = inspect(repo, first);
    let choice = |key| {
        selected(
            inspected.context,
            inspected.step,
            first.checkpoint,
            key,
            Selection::Choose(Choice::Theirs),
        )
    };
    assert!(matches!(
        repo.save_workflow_point_choice(first, id(66), &choice(&7), MaintenanceLimits::default(), &mut cx()),
        Err(Error::Invalid(message)) if message.contains("exact conflict address")
    ));
    assert_eq!(fixture.witness(), witness);
    let saved = repo
        .save_workflow_point_choice(
            first,
            id(66),
            &choice(&6),
            MaintenanceLimits::default(),
            &mut cx(),
        )
        .unwrap();
    assert_eq!(
        inspect(
            repo,
            WorkspaceAt {
                checkpoint: saved.revision,
                ..first
            }
        )
        .choices,
        1
    );
    assert_eq!(repo.head("preview-target").unwrap(), Some(ours));
    assert_eq!(repo.head("preview-source").unwrap(), Some(theirs));
    let witness = fixture.witness();
    assert!(
        RecordEditSession::open_merge(
            repo,
            "preview-target".into(),
            RecordMergeContext {
                project: project(),
                declaration: ContentId::hash(&fixture.manifest),
                base,
                ours,
                theirs
            },
            SessionPendingLimits::default(),
            &mut cx(),
        )
        .is_err()
    );
    assert_eq!(fixture.witness(), witness);

    let theirs = commit(
        repo,
        "preview-source",
        64,
        vec![Change {
            element: bad,
            expected: Some(crate::draft::blob_id(b"invalid generic record")),
            value: Some(b"different invalid record".to_vec()),
        }],
    );
    let second = start(theirs, "second-preview-workspace", 65);
    let witness = fixture.witness();
    assert!(
        repo.visit_workflow_preview_sparse(
            second,
            RecordMergeLimits::default(),
            MaintenanceLimits::default(),
            &mut cx(),
            |_, _, _| Ok(()),
        )
        .is_err()
    );
    assert_eq!(fixture.witness(), witness);
}

fn selected(
    ctx: ContentId,
    step: Step,
    predecessor: ContentId,
    key: &u8,
    selection: Selection<'_>,
) -> Vec<u8> {
    encode(
        Record::Choice(RecordChoice {
            context: ctx,
            step,
            introduction_predecessor: predecessor,
            address: address(key),
            selection,
        }),
        &mut cx(),
    )
    .unwrap()
}

fn inspect(repo: &Repository, at: WorkspaceAt) -> crate::workflow::WorkflowWorkspaceInspection {
    repo.inspect_workflow_workspace(at, MaintenanceLimits::default(), &mut cx())
        .unwrap()
}

fn model<T>(
    fixture: &Fixture,
    branch: &str,
    base: ContentId,
    f: impl FnOnce(&RecordMergePlan<'_, '_>) -> T,
) -> T {
    let mut cx = cx();
    let base = NativeRecordSnapshot::open(&fixture.repo, base, &mut cx).unwrap();
    let theirs = NativeRecordSnapshot::open(&fixture.repo, fixture.incoming, &mut cx).unwrap();
    let ours = RecordEditSession::open(
        &fixture.repo,
        branch.into(),
        fixture.target,
        SessionPendingLimits::default(),
        &mut cx,
    )
    .unwrap();
    let plan = ours
        .plan_merge(&base, &theirs, RecordMergeLimits::default(), &mut cx)
        .unwrap();
    f(&plan)
}

#[test]
fn saves_replaces_and_verifies_exact_introductions_after_reopen() {
    let fixture = conflict_fixture(false);
    let bytes = fixture.integration(fixture.base, fixture.target, fixture.incoming);
    let genesis = genesis(&fixture, &bytes, 10);
    let mut at = WorkspaceAt {
        genesis,
        checkpoint: genesis,
    };
    let initial = inspect(&fixture.repo, at);
    assert_eq!(initial.choices, 0);
    let first_choice = selected(
        initial.context,
        initial.step,
        genesis,
        &8,
        Selection::Choose(Choice::Theirs),
    );
    let (first, second, latest) = model(&fixture, "main", fixture.base, |plan| {
        let first = fixture
            .repo
            .save_workflow_point_choice(
                at,
                id(11),
                &first_choice,
                MaintenanceLimits::default(),
                &mut cx(),
            )
            .unwrap();
        assert!(!first.replayed);
        let same = fixture
            .repo
            .save_workflow_choice(
                at,
                id(11),
                &first_choice,
                plan,
                MaintenanceLimits::default(),
                &mut cx(),
            )
            .unwrap();
        assert!(same.replayed);
        assert_eq!(same.revision, first.revision);
        at.checkpoint = first.revision;
        let mut complete = Vec::new();
        let mut sparse = Vec::new();
        let collect = |rows: &mut Vec<_>, row: RecordMergeRowRef<'_>, retained| {
            rows.push((
                row.address.key.to_vec(),
                row.base,
                row.ours,
                row.theirs,
                row.decision,
                retained,
            ));
            Ok(())
        };
        fixture
            .repo
            .visit_workflow_conflicts(
                at,
                plan,
                MaintenanceLimits::default(),
                &mut cx(),
                |row, retained, _| collect(&mut complete, row, retained),
            )
            .unwrap();
        fixture
            .repo
            .visit_workflow_conflicts_sparse(
                at,
                RecordMergeLimits::default(),
                MaintenanceLimits::default(),
                &mut cx(),
                |row, retained, _| collect(&mut sparse, row, retained),
            )
            .unwrap();
        assert_eq!(sparse, complete);
        assert_eq!(sparse.iter().filter(|row| row.5).count(), 1);
        let second_choice = selected(
            initial.context,
            initial.step,
            first.revision,
            &9,
            Selection::Edited(&[]),
        );
        let second = fixture
            .repo
            .save_workflow_choice(
                at,
                id(12),
                &second_choice,
                plan,
                MaintenanceLimits::default(),
                &mut cx(),
            )
            .unwrap();
        at.checkpoint = second.revision;
        let replace = selected(
            initial.context,
            initial.step,
            second.revision,
            &8,
            Selection::Choose(Choice::Base),
        );
        let latest = fixture
            .repo
            .save_workflow_choice(
                at,
                id(13),
                &replace,
                plan,
                MaintenanceLimits::default(),
                &mut cx(),
            )
            .unwrap();
        assert!(!latest.replayed);
        (first.revision, second.revision, latest.revision)
    });
    at.checkpoint = latest;
    assert_eq!(inspect(&fixture.repo, at).choices, 2);
    let choices: Vec<_> = fixture
        .repo
        .records(latest, crate::RecordReadLimits::default())
        .unwrap()
        .into_iter()
        .filter_map(|(_, bytes)| match decode(&bytes, &mut cx()).unwrap() {
            Record::Choice(choice) => {
                Some((choice.address.key[0], choice.introduction_predecessor))
            }
            _ => None,
        })
        .collect();
    assert!(choices.contains(&(8, second)));
    assert!(choices.contains(&(9, first)));
    assert_eq!(fixture.repo.head("main").unwrap(), Some(fixture.target));

    let Fixture { dir, repo, .. } = fixture;
    let path = dir.path().join("project");
    drop(repo);
    let repo = Repository::open(&path).unwrap();
    let before = std::fs::read(path.join(".bimv-storage/witness.json")).unwrap();
    let original = WorkspaceAt {
        genesis,
        checkpoint: genesis,
    };
    let retained = repo
        .retained_workflow_choice(
            original,
            id(11),
            &first_choice,
            MaintenanceLimits::default(),
            &mut cx(),
        )
        .unwrap()
        .unwrap();
    assert!(retained.replayed);
    assert_eq!(retained.revision, first);
    assert_eq!(inspect(&repo, at).choices, 2);
    assert_eq!(repo.head("review").unwrap(), Some(latest));
    assert_eq!(
        std::fs::read(path.join(".bimv-storage/witness.json")).unwrap(),
        before
    );

    let backup = dir.path().join("workspace.backup");
    let mut archive = std::fs::File::create(&backup).unwrap();
    repo.write_backup(&mut archive, MaintenanceLimits::default())
        .unwrap();
    drop(archive);
    drop(repo);
    std::fs::remove_dir_all(&path).unwrap();
    let (restored, _) = Repository::restore_backup(
        &backup,
        dir.path().join("restored"),
        None,
        MaintenanceLimits::default(),
    )
    .unwrap();
    assert_eq!(inspect(&restored, at).choices, 2);
    assert_eq!(
        restored
            .retained_workflow_choice(
                original,
                id(11),
                &first_choice,
                MaintenanceLimits::default(),
                &mut cx()
            )
            .unwrap()
            .unwrap()
            .revision,
        first
    );
}

#[test]
fn rejects_nonconflicts_misbound_inputs_stale_refs_and_budget_overruns() {
    let fixture = conflict_fixture(false);
    let bytes = fixture.integration(fixture.base, fixture.target, fixture.incoming);
    let genesis = genesis(&fixture, &bytes, 10);
    let at = WorkspaceAt {
        genesis,
        checkpoint: genesis,
    };
    let initial = inspect(&fixture.repo, at);
    let valid = selected(
        initial.context,
        initial.step,
        genesis,
        &8,
        Selection::Choose(Choice::Ours),
    );
    let before = fixture.witness();
    model(&fixture, "main", fixture.base, |plan| {
        for (context_id, predecessor, key) in [
            (initial.context, genesis, 2), // Automatic row.
            (initial.context, genesis, 100),
            (initial.context, fixture.target, 8),
            (fixture.target, genesis, 8),
        ] {
            let wrong = selected(
                context_id,
                initial.step,
                predecessor,
                &key,
                Selection::Choose(Choice::Ours),
            );
            assert!(
                fixture
                    .repo
                    .save_workflow_choice(
                        at,
                        id(11),
                        &wrong,
                        plan,
                        MaintenanceLimits::default(),
                        &mut cx()
                    )
                    .is_err()
            );
        }
        assert_eq!(fixture.witness(), before);
        let result = fixture
            .repo
            .save_workflow_choice(
                at,
                id(11),
                &valid,
                plan,
                MaintenanceLimits::default(),
                &mut cx(),
            )
            .unwrap();
        assert!(matches!(
            fixture.repo.save_workflow_choice(
                at,
                id(12),
                &valid,
                plan,
                MaintenanceLimits::default(),
                &mut cx()
            ),
            Err(Error::HeadChanged)
        ));
        let wrong_retry = selected(
            initial.context,
            initial.step,
            genesis,
            &8,
            Selection::Choose(Choice::Theirs),
        );
        assert!(matches!(
            fixture.repo.retained_workflow_choice(
                at,
                id(11),
                &wrong_retry,
                MaintenanceLimits::default(),
                &mut cx()
            ),
            Err(Error::TransactionReused)
        ));
        let after = WorkspaceAt {
            checkpoint: result.revision,
            ..at
        };
        let narrow = MaintenanceLimits {
            rebase_audit: RebaseAuditLimits {
                max_workspace_revisions: 1,
                ..RebaseAuditLimits::default()
            },
            ..MaintenanceLimits::default()
        };
        assert!(matches!(
            fixture
                .repo
                .inspect_workflow_workspace(after, narrow, &mut cx()),
            Err(Error::Limit("rebase audit workspace revisions"))
        ));
        assert!(
            fixture
                .repo
                .retained_workflow_choice(
                    at,
                    id(12),
                    &valid,
                    MaintenanceLimits::default(),
                    &mut cx()
                )
                .unwrap()
                .is_none()
        );
    });
}

#[test]
fn replay_choices_bind_original_source_and_live_candidate_branch() {
    let fixture = conflict_fixture(true);
    // Retain both original source steps, including the first one that only adds key 3.
    let prior = fixture
        .repo
        .revision(fixture.incoming)
        .unwrap()
        .parent
        .unwrap();
    let bytes = fixture.replay(&[prior, fixture.incoming], Onto::Pinned(fixture.target));
    let genesis = genesis(&fixture, &bytes, 10);
    let at = WorkspaceAt {
        genesis,
        checkpoint: genesis,
    };
    let inspection = inspect(&fixture.repo, at);
    assert!(matches!(inspection.step, Step::LinearReplay {
        source_index: 0, original_parent, original_revision, mapped_parent,
    } if original_parent == fixture.base && original_revision == prior && mapped_parent == fixture.target));

    let bytes = plan_bytes(
        Inputs::LinearReplay(ReplayInputs {
            boundary: prior,
            original_tip: fixture.incoming,
            onto: Onto::Pinned(fixture.target),
            sources: SourceRevisions::new(&[fixture.incoming]),
        }),
        Roles::LinearReplay {
            source: "topic",
            candidate: "candidate2",
            archive: "archive2",
            workspace: "review2",
        },
        project(),
        ContentId::hash(&fixture.manifest),
    );
    let second = self::genesis(&fixture, &bytes, 14);
    let at = WorkspaceAt {
        genesis: second,
        checkpoint: second,
    };
    let report = inspect(&fixture.repo, at);
    let valid = selected(
        report.context,
        report.step,
        second,
        &8,
        Selection::Choose(Choice::Delete),
    );
    model(&fixture, "main", prior, |plan| {
        assert!(
            fixture
                .repo
                .save_workflow_choice(
                    at,
                    id(11),
                    &valid,
                    plan,
                    MaintenanceLimits::default(),
                    &mut cx()
                )
                .is_err()
        );
    });
    model(&fixture, "candidate2", prior, |plan| {
        let result = fixture
            .repo
            .save_workflow_choice(
                at,
                id(11),
                &valid,
                plan,
                MaintenanceLimits::default(),
                &mut cx(),
            )
            .unwrap();
        assert_eq!(
            inspect(
                &fixture.repo,
                WorkspaceAt {
                    checkpoint: result.revision,
                    ..at
                }
            )
            .choices,
            1
        );
        assert_eq!(
            fixture.repo.head("candidate2").unwrap(),
            Some(fixture.target)
        );
    });
}

#[test]
fn forged_extra_tree_change_fails_even_with_exact_choice_request_and_receipt() {
    let fixture = conflict_fixture(false);
    let bytes = fixture.integration(fixture.base, fixture.target, fixture.incoming);
    let genesis = genesis(&fixture, &bytes, 10);
    let at = WorkspaceAt {
        genesis,
        checkpoint: genesis,
    };
    let initial = inspect(&fixture.repo, at);
    let choice = selected(
        initial.context,
        initial.step,
        genesis,
        &8,
        Selection::Choose(Choice::Ours),
    );
    let saved = model(&fixture, "main", fixture.base, |plan| {
        fixture
            .repo
            .save_workflow_choice(
                at,
                id(11),
                &choice,
                plan,
                MaintenanceLimits::default(),
                &mut cx(),
            )
            .unwrap()
            .revision
    });
    let expected = fixture.repo.revision(saved).unwrap();
    let key: ElementId = expected
        .message
        .strip_prefix("Select workflow record ")
        .unwrap()
        .parse()
        .unwrap();
    fixture
        .repo
        .create_branch("alternate", Some(genesis))
        .unwrap();
    let with_extra = commit(
        &fixture.repo,
        "alternate",
        12,
        vec![
            Change {
                element: key,
                expected: None,
                value: Some(choice.clone()),
            },
            model_change(99, 1),
        ],
    );
    assert!(
        fixture
            .repo
            .inspect_workflow_workspace(
                WorkspaceAt {
                    checkpoint: with_extra,
                    ..at
                },
                MaintenanceLimits::default(),
                &mut cx()
            )
            .is_err()
    );
    let mut forged = expected.clone();
    forged.root = fixture.repo.revision(with_extra).unwrap().root;
    let encoded = forged.encode();
    let forged_id = ContentId::hash(&encoded);
    let tx = fixture.repo.db.raw_write_for_test().unwrap();
    {
        tx.open_table(OBJECTS)
            .unwrap()
            .insert(forged_id.as_bytes().as_slice(), encoded.as_slice())
            .unwrap();
        let row = [
            forged.request.as_bytes().as_slice(),
            forged_id.as_bytes().as_slice(),
        ]
        .concat();
        tx.open_table(TRANSACTIONS)
            .unwrap()
            .insert(id(11).as_bytes().as_slice(), row.as_slice())
            .unwrap();
    }
    tx.commit().unwrap();
    assert!(matches!(
        fixture.repo.inspect_workflow_workspace(WorkspaceAt { checkpoint: forged_id, ..at }, MaintenanceLimits::default(), &mut cx()),
        Err(Error::Integrity(message)) if message.contains("result root mismatch")
    ));
    assert!(matches!(
        fixture.repo.retained_workflow_choice(at, id(11), &choice, MaintenanceLimits::default(), &mut cx()),
        Err(Error::Integrity(message)) if message.contains("result root mismatch")
    ));
}

#[path = "tests/candidate_tests.rs"]
mod candidate_tests;

#[path = "tests/integration_tests.rs"]
mod integration_tests;

#[path = "tests/replay_tests.rs"]
mod replay_tests;
