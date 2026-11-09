// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use crate::{Revision, repository::OBJECTS, workflow::IntegrationPhase};

const CANCELLATION: u8 = 29;

fn integration(fixture: &Fixture) -> WorkspaceAt {
    let bytes = fixture.integration(fixture.base, fixture.target, fixture.incoming);
    let genesis = genesis(fixture, &bytes, 10);
    WorkspaceAt {
        genesis,
        checkpoint: genesis,
    }
}

fn cancel(repo: &Repository, at: WorkspaceAt) -> Result<crate::Receipt> {
    repo.cancel_workflow(
        at,
        id(CANCELLATION),
        MaintenanceLimits::default(),
        &mut cx(),
    )
}

#[test]
fn cancels_integration_with_retained_choices_and_independently_moved_model_heads() {
    let fixture = conflict_fixture(false);
    let repo = &fixture.repo;
    let first = integration(&fixture);
    let report = inspect(repo, first);
    let bytes = selected(
        report.context,
        report.step,
        first.checkpoint,
        &8,
        Selection::Choose(Choice::Theirs),
    );
    let choice = model(&fixture, "main", fixture.base, |plan| {
        repo.save_workflow_choice(
            first,
            id(11),
            &bytes,
            plan,
            MaintenanceLimits::default(),
            &mut cx(),
        )
        .unwrap()
        .revision
    });
    let at = WorkspaceAt {
        checkpoint: choice,
        ..first
    };
    let target = commit(repo, "main", 30, vec![model_change(30, 1)]);
    let source = commit(repo, "topic", 31, vec![model_change(31, 1)]);
    let result = cancel(repo, at).unwrap();
    assert!(!result.replayed);
    let terminal = WorkspaceAt {
        checkpoint: result.revision,
        ..at
    };
    let cancelled = inspect(repo, terminal);
    let State::Integration(state) = cancelled.state else {
        panic!("expected integration")
    };
    assert_eq!(
        state.phase,
        IntegrationPhase::Cancelled {
            workspace_predecessor: choice
        }
    );
    assert_eq!(cancelled.choices, 1);
    assert_eq!(cancelled.context, report.context);
    assert_eq!(cancelled.step, report.step);
    assert_eq!(inspect(repo, at).choices, 1);
    assert_eq!(repo.head("main").unwrap(), Some(target));
    assert_eq!(repo.head("topic").unwrap(), Some(source));

    let witness = fixture.witness();
    assert!(cancel(repo, at).unwrap().replayed);
    assert!(matches!(cancel(repo, terminal), Err(Error::Invalid(_))));
    assert!(matches!(
        repo.cancel_workflow(at, id(32), MaintenanceLimits::default(), &mut cx()),
        Err(Error::HeadChanged)
    ));
    model(&fixture, "main", fixture.base, |plan| {
        assert!(
            repo.prepare_workflow_candidate(
                terminal,
                plan,
                id(33),
                "Closed operation",
                WorkflowCandidateLimits::default(),
                &mut cx(),
            )
            .is_err()
        );
    });
    assert_eq!(fixture.witness(), witness);

    let Fixture { repo, dir, .. } = fixture;
    let path = dir.path().join("cancelled.backup");
    let mut backup = std::fs::File::create(&path).unwrap();
    repo.write_backup(&mut backup, MaintenanceLimits::default())
        .unwrap();
    drop((repo, backup));
    std::fs::remove_dir_all(dir.path().join("project")).unwrap();
    let (restored, _) = Repository::restore_backup(
        &path,
        dir.path().join("restored"),
        None,
        MaintenanceLimits::default(),
    )
    .unwrap();
    assert_eq!(inspect(&restored, terminal), cancelled);
    assert!(cancel(&restored, at).unwrap().replayed);
    assert_eq!(restored.head("main").unwrap(), Some(target));
    assert_eq!(restored.head("topic").unwrap(), Some(source));
}

#[test]
fn cancels_active_and_ready_replay_preserving_the_mapping_and_every_model_ref() {
    for expected_phase in [ReplayPhase::Active, ReplayPhase::Ready] {
        let fixture = Fixture::structured();
        fixture.activate(true);
        let repo = &fixture.repo;
        let first = fixture.incoming;
        let mut sources = vec![first];
        if expected_phase == ReplayPhase::Active {
            sources.push(commit(repo, "topic", 4, vec![model_change(4, 1)]));
        }
        let initial = start(&fixture, &sources);
        let mut owner = owner(repo, initial);
        let candidate = prepare(repo, &owner, initial, 20, None);
        let advanced = advance(&mut owner, &candidate, 21).unwrap();
        assert_eq!(advanced.state.phase, expected_phase);
        let at = WorkspaceAt {
            checkpoint: advanced.workspace.revision,
            ..initial
        };

        let moved_candidate = commit(repo, "candidate", 30, vec![model_change(30, 1)]);
        let moved_onto = commit(repo, "main", 31, vec![model_change(31, 1)]);
        let receipt = cancel(repo, at).unwrap();
        let terminal = WorkspaceAt {
            checkpoint: receipt.revision,
            ..at
        };
        let State::LinearReplay(state) = inspect(repo, terminal).state else {
            panic!("expected replay");
        };
        assert_eq!(
            state.phase,
            ReplayPhase::Cancelled {
                workspace_predecessor: at.checkpoint
            }
        );
        assert_eq!(state.next_index, advanced.state.next_index);
        assert_eq!(state.mapping_digest, advanced.state.mapping_digest);
        assert_eq!(state.mapped_tip, advanced.state.mapped_tip);
        assert_eq!(inspect(repo, at).state, State::LinearReplay(advanced.state));
        assert_eq!(repo.head("topic").unwrap(), sources.last().copied());
        assert_eq!(repo.head("archive").unwrap(), sources.last().copied());
        assert_eq!(repo.head("candidate").unwrap(), Some(moved_candidate));
        assert_eq!(repo.head("main").unwrap(), Some(moved_onto));
        assert!(cancel(repo, at).unwrap().replayed);
        assert!(matches!(cancel(repo, terminal), Err(Error::Invalid(_))));
        assert!(
            repo.publish_workflow_replay(
                terminal,
                id(40),
                id(41),
                true,
                MaintenanceLimits::default(),
                &mut cx(),
            )
            .is_err()
        );
        assert_eq!(
            repo.verify(MaintenanceLimits::default())
                .unwrap()
                .ref_events,
            0
        );
    }
}

#[test]
fn verifies_a_raced_receipt_and_rechecks_the_live_workspace_inside_the_writer() {
    for race in [false, true] {
        let fixture = Fixture::structured();
        fixture.activate(false);
        let at = integration(&fixture);
        let repo = &fixture.repo;
        let mut winner = None;
        let mut witness = None;
        let result = repo.cancel_workflow_observed(
            at,
            id(CANCELLATION),
            MaintenanceLimits::default(),
            &mut cx(),
            || {
                if race {
                    winner = Some(cancel(repo, at)?);
                } else {
                    commit(repo, "review", 30, vec![model_change(30, 1)]);
                }
                witness = Some(fixture.witness());
                Ok(())
            },
        );
        assert_eq!(fixture.witness(), witness.unwrap());
        if let Some(winner) = winner {
            let retained = result.unwrap();
            assert!(retained.replayed && !winner.replayed);
            assert_eq!(retained.revision, winner.revision);
        } else {
            assert!(matches!(result, Err(Error::HeadChanged)));
        }
        assert_eq!(repo.head("main").unwrap(), Some(fixture.target));
        assert_eq!(repo.head("topic").unwrap(), Some(fixture.incoming));
    }
}

#[test]
fn refuses_a_forged_extra_workspace_row_even_with_the_exact_request_fingerprint() {
    let fixture = Fixture::structured();
    fixture.activate(false);
    let repo = &fixture.repo;
    let at = integration(&fixture);
    let result = cancel(repo, at).unwrap();
    repo.create_branch("forged", Some(result.revision)).unwrap();
    let changed = commit(repo, "forged", 30, vec![model_change(30, 1)]);
    let revision = Revision {
        root: repo.bounded_revision(changed).unwrap().root,
        ..repo.bounded_revision(result.revision).unwrap()
    };
    let bytes = revision.encode();
    let forged = ContentId::hash(&bytes);
    let receipt = [revision.request.as_bytes().as_slice(), forged.as_bytes()].concat();
    let write = repo.db.raw_write_for_test().unwrap();
    write
        .open_table(OBJECTS)
        .unwrap()
        .insert(forged.as_bytes().as_slice(), bytes.as_slice())
        .unwrap();
    write
        .open_table(TRANSACTIONS)
        .unwrap()
        .insert(id(CANCELLATION).as_bytes().as_slice(), receipt.as_slice())
        .unwrap();
    write.commit().unwrap();
    assert!(matches!(
        repo.inspect_workflow_workspace(
            WorkspaceAt { checkpoint: forged, ..at }, MaintenanceLimits::default(), &mut cx(),
        ),
        Err(Error::Integrity(message)) if message.contains("result root mismatch")
    ));
    assert!(matches!(
        cancel(repo, at),
        Err(Error::Integrity(message)) if message.contains("result root mismatch")
    ));
}

#[test]
#[ignore = "invoked by the workflow cancellation crash boundary test"]
fn workflow_cancellation_fault_worker() {
    use crate::native_write::recovery_fault::{Boundary, arm};
    let Some(dir) = std::env::var_os("GITB_WORKFLOW_CANCELLATION_FAULT_DIRECTORY") else {
        return;
    };
    let repo = Repository::open(std::path::PathBuf::from(dir).join("project")).unwrap();
    let genesis = repo.head("review").unwrap().unwrap();
    arm(
        match std::env::var("GITB_WORKFLOW_CANCELLATION_FAULT_PHASE")
            .unwrap()
            .as_str()
        {
            "prepared" => Boundary::Prepared,
            "native" => Boundary::NativeCommitted,
            "completed" => Boundary::Completed,
            _ => panic!("unknown cancellation fault phase"),
        },
    );
    cancel(
        &repo,
        WorkspaceAt {
            genesis,
            checkpoint: genesis,
        },
    )
    .unwrap();
    panic!("workflow cancellation fault boundary was not reached");
}

#[test]
fn recovery_keeps_the_exact_cancellation_and_original_model_refs() {
    for phase in ["prepared", "native", "completed"] {
        let fixture = Fixture::structured();
        fixture.activate(false);
        let at = integration(&fixture);
        let Fixture {
            dir,
            repo,
            target,
            incoming,
            ..
        } = fixture;
        drop(repo);
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact",
                "workflow::native::tests::workspace_tests::replay_tests::cancel_tests::workflow_cancellation_fault_worker"])
            .env("GITB_WORKFLOW_CANCELLATION_FAULT_DIRECTORY", dir.path())
            .env("GITB_WORKFLOW_CANCELLATION_FAULT_PHASE", phase)
            .output().unwrap();
        assert_eq!(
            output.status.code(),
            Some(87),
            "{phase}: {} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        let source = dir.path().join("project");
        let destination = dir.path().join("recovered");
        let witness = source.join(".gitb-storage/witness.json");
        let before = std::fs::read(&witness).unwrap();
        let recovered = if phase == "completed" {
            Repository::recover_completed_storage(&source, &destination, RecoveryLimits::default())
                .unwrap()
                .0
        } else {
            assert!(matches!(
                Repository::open(&source),
                Err(Error::StorageQuarantined(_))
            ));
            let recovery =
                Repository::prepare_storage_recovery(&source, PreparedRecoveryLimits::default())
                    .unwrap();
            let confirmation = recovery.summary().confirmation;
            recovery
                .publish_proposed(&destination, confirmation)
                .unwrap()
                .0
        };
        let result = cancel(&recovered, at).unwrap();
        assert!(result.replayed);
        assert_eq!(recovered.head("review").unwrap(), Some(result.revision));
        assert_eq!(recovered.head("main").unwrap(), Some(target));
        assert_eq!(recovered.head("topic").unwrap(), Some(incoming));
        let terminal = WorkspaceAt {
            checkpoint: result.revision,
            ..at
        };
        let State::Integration(state) = inspect(&recovered, terminal).state else {
            panic!("expected integration");
        };
        assert_eq!(
            state.phase,
            IntegrationPhase::Cancelled {
                workspace_predecessor: at.genesis
            }
        );
        assert_eq!(std::fs::read(witness).unwrap(), before);
    }
}
