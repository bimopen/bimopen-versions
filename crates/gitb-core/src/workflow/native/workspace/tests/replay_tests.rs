// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use crate::{
    PreparedRecoveryLimits, RecoveryLimits,
    adapter::codec::{decode_record, record_id},
    workflow::{
        PreparedWorkflowCandidate, ReplayPhase, ReplayState, State, WorkflowCandidateLimits,
        WorkflowReplayReceipt,
    },
};

fn start(fixture: &Fixture, sources: &[ContentId]) -> WorkspaceAt {
    let bytes = fixture.replay(
        sources,
        Onto::Observed {
            branch: "main",
            revision: fixture.target,
        },
    );
    let genesis = genesis(fixture, &bytes, 10);
    WorkspaceAt {
        genesis,
        checkpoint: genesis,
    }
}

fn mapped_parent(step: Step) -> ContentId {
    let Step::LinearReplay { mapped_parent, .. } = step else {
        panic!("expected replay step");
    };
    mapped_parent
}

fn owner(repo: &Repository, at: WorkspaceAt) -> RecordEditSession<'_> {
    RecordEditSession::open(
        repo,
        "candidate".into(),
        mapped_parent(inspect(repo, at).step),
        SessionPendingLimits::default(),
        &mut cx(),
    )
    .unwrap()
}

fn prepare(
    repo: &Repository,
    owner: &RecordEditSession<'_>,
    mut at: WorkspaceAt,
    transaction: u8,
    selection: Option<(u8, Selection<'_>, u8)>,
) -> PreparedWorkflowCandidate {
    let report = inspect(repo, at);
    let Step::LinearReplay {
        original_parent,
        original_revision,
        ..
    } = report.step
    else {
        panic!("expected replay step");
    };
    let base = NativeRecordSnapshot::open(repo, original_parent, &mut cx()).unwrap();
    let incoming = NativeRecordSnapshot::open(repo, original_revision, &mut cx()).unwrap();
    let plan = owner
        .plan_merge(&base, &incoming, RecordMergeLimits::default(), &mut cx())
        .unwrap();
    if let Some((key, selection, choice_transaction)) = selection {
        let choice = selected(report.context, report.step, at.checkpoint, &key, selection);
        at.checkpoint = repo
            .save_workflow_choice(
                at,
                id(choice_transaction),
                &choice,
                &plan,
                MaintenanceLimits::default(),
                &mut cx(),
            )
            .unwrap()
            .revision;
    }
    repo.prepare_workflow_candidate(
        at,
        &plan,
        id(transaction),
        "Replay fixture model",
        WorkflowCandidateLimits::default(),
        &mut cx(),
    )
    .unwrap()
}

fn advance(
    owner: &mut RecordEditSession<'_>,
    prepared: &PreparedWorkflowCandidate,
    transaction: u8,
) -> Result<WorkflowReplayReceipt> {
    owner.advance_workflow_replay(
        prepared,
        id(transaction),
        true,
        MaintenanceLimits::default(),
        &mut cx(),
    )
}

fn replaced(key: u8, previous_size: usize, size: usize) -> Change {
    let before = model_change(key, previous_size);
    Change {
        expected: Some(Repository::blob_id(before.value.as_deref().unwrap())),
        ..model_change(key, size)
    }
}

fn raw_value(repo: &Repository, revision: ContentId, key: u8) -> Vec<u8> {
    let element = record_id(address(&key), &mut cx()).unwrap();
    let bytes = repo
        .value_bounded(revision, element, 1024)
        .unwrap()
        .unwrap();
    decode_record(element, &bytes, &mut cx())
        .unwrap()
        .value
        .to_vec()
}

#[test]
fn skips_then_applies_with_a_new_mapped_parent_and_retains_same_address_choices() {
    let mut fixture = Fixture::structured();
    fixture.activate(true);
    fixture.target = commit(&fixture.repo, "main", 4, vec![model_change(3, 2)]);
    let original_first = fixture.incoming;
    let original_second = commit(&fixture.repo, "topic", 5, vec![replaced(3, 1, 3)]);
    let original_third = commit(&fixture.repo, "topic", 6, vec![replaced(3, 3, 4)]);
    let repo = &fixture.repo;
    let at = start(&fixture, &[original_first, original_second, original_third]);
    let mut owner = owner(repo, at);
    let skipped = prepare(
        repo,
        &owner,
        at,
        20,
        Some((3, Selection::Choose(Choice::Ours), 11)),
    );
    assert!(
        owner
            .advance_workflow_replay(
                &skipped,
                id(21),
                false,
                MaintenanceLimits::default(),
                &mut cx(),
            )
            .is_err()
    );
    let first = advance(&mut owner, &skipped, 21).unwrap();
    assert!(first.model.is_none());
    assert!(!first.workspace.replayed);
    assert!(!first.semantically_validated());
    assert_eq!(first.state.next_index, 1);
    assert_eq!(first.state.phase, ReplayPhase::Active);
    assert_eq!(first.state.mapped_tip, fixture.target);
    assert_eq!(owner.revision(), fixture.target);
    assert_eq!(repo.head("candidate").unwrap(), Some(fixture.target));
    let read = repo.db.begin_read().unwrap();
    assert!(
        read.open_table(TRANSACTIONS)
            .unwrap()
            .get(id(20).as_bytes().as_slice())
            .unwrap()
            .is_none()
    );
    drop(read);

    let second_at = WorkspaceAt {
        checkpoint: first.workspace.revision,
        ..at
    };
    let second_inspection = inspect(repo, second_at);
    assert_eq!(second_inspection.state, State::LinearReplay(first.state));
    assert_eq!(second_inspection.choices, 0);
    let second = prepare(
        repo,
        &owner,
        second_at,
        22,
        Some((3, Selection::Edited(b"edited"), 12)),
    );
    assert_ne!(skipped.choice_digest(), second.choice_digest());
    let second_receipt = advance(&mut owner, &second, 23).unwrap();
    let applied = second_receipt.model.unwrap().revision;
    assert_eq!(raw_value(repo, applied, 3), b"edited");
    assert_eq!(
        repo.bounded_revision_envelope(applied).unwrap().parents(),
        [fixture.target]
    );
    assert_eq!(owner.revision(), applied);

    let third_at = WorkspaceAt {
        checkpoint: second_receipt.workspace.revision,
        ..at
    };
    let third_inspection = inspect(repo, third_at);
    assert_eq!(
        third_inspection.state,
        State::LinearReplay(second_receipt.state)
    );
    assert_eq!(third_inspection.choices, 0);
    assert_eq!(mapped_parent(third_inspection.step), applied);
    let third = prepare(
        repo,
        &owner,
        third_at,
        24,
        Some((3, Selection::Choose(Choice::Theirs), 13)),
    );
    let third_receipt = advance(&mut owner, &third, 25).unwrap();
    let final_model = third_receipt.model.unwrap().revision;
    assert_eq!(raw_value(repo, final_model, 3), [3; 4]);
    assert_eq!(
        repo.bounded_revision_envelope(final_model)
            .unwrap()
            .parents(),
        [applied]
    );
    let ready = WorkspaceAt {
        checkpoint: third_receipt.workspace.revision,
        ..at
    };
    assert_eq!(
        inspect(repo, ready).state,
        State::LinearReplay(third_receipt.state)
    );
    assert_eq!(third_receipt.state.phase, ReplayPhase::Ready);
    assert_eq!(third_receipt.state.next_index, 3);
    assert_eq!(repo.head("topic").unwrap(), Some(original_third));
    assert_eq!(repo.head("archive").unwrap(), Some(original_third));
    assert_eq!(repo.head("main").unwrap(), Some(fixture.target));

    // Ref movement does not prevent exact retry or rewind a newer cursor.
    commit(repo, "topic", 26, vec![model_change(26, 1)]);
    let retained_skip = advance(&mut owner, &skipped, 21).unwrap();
    assert!(retained_skip.workspace.replayed && retained_skip.model.is_none());
    let retained_apply = advance(&mut owner, &second, 23).unwrap();
    assert!(retained_apply.workspace.replayed);
    assert!(retained_apply.model.unwrap().replayed);
    assert_eq!(owner.revision(), final_model);

    drop((owner, skipped, second, third));
    let Fixture { repo, dir, .. } = fixture;
    let backup_path = dir.path().join("replay.backup");
    let mut backup = std::fs::File::create(&backup_path).unwrap();
    repo.write_backup(&mut backup, MaintenanceLimits::default())
        .unwrap();
    drop((backup, repo));
    std::fs::remove_dir_all(dir.path().join("project")).unwrap();
    let (restored, _) = Repository::restore_backup(
        &backup_path,
        dir.path().join("restored"),
        None,
        MaintenanceLimits::default(),
    )
    .unwrap();
    assert_eq!(
        inspect(&restored, ready).state,
        State::LinearReplay(third_receipt.state)
    );
    assert_eq!(raw_value(&restored, final_model, 3), [3; 4]);
}

#[test]
fn replay_driver_returns_a_resumable_checkpoint_and_stops_at_ready() {
    let mut fixture = Fixture::structured();
    fixture.activate(true);
    let first = fixture.incoming;
    let second = commit(&fixture.repo, "topic", 7, vec![model_change(4, 1)]);
    fixture.target = commit(&fixture.repo, "main", 8, vec![model_change(3, 2)]);
    let repo = &fixture.repo;
    let at = start(&fixture, &[first, second]);
    let transactions = [(id(30), id(31)), (id(32), id(33))];
    let before = fixture.witness();
    assert!(
        repo.run_workflow_replay(
            at,
            &transactions[..1],
            MaintenanceLimits::default(),
            &mut cx(),
            |_, _, _| panic!("a wrong transaction count must fail before callbacks"),
        )
        .is_err()
    );
    assert!(
        repo.run_workflow_replay(
            at,
            &[(id(30), id(31)), (id(31), id(33))],
            MaintenanceLimits::default(),
            &mut cx(),
            |_, _, _| panic!("duplicate transaction IDs must fail before callbacks"),
        )
        .is_err()
    );
    assert_eq!(fixture.witness(), before);
    let mut session_owner = owner(repo, at);
    let mut calls = 0;
    let run = repo
        .run_workflow_replay(
            at,
            &transactions,
            MaintenanceLimits::default(),
            &mut cx(),
            |description, (model_transaction, workspace_transaction), cx| {
                calls += 1;
                if calls == 2 {
                    return Err(Error::Invalid("simulated interruption".into()));
                }
                let Step::LinearReplay {
                    original_parent,
                    original_revision,
                    ..
                } = description.inspection.step
                else {
                    return Err(Error::Integrity("expected replay step".into()));
                };
                let base = NativeRecordSnapshot::open(repo, original_parent, cx)?;
                let incoming = NativeRecordSnapshot::open(repo, original_revision, cx)?;
                let plan =
                    session_owner.plan_merge(&base, &incoming, RecordMergeLimits::default(), cx)?;
                let mut step_at = description.inspection.at;
                if matches!(
                    description.inspection.state,
                    State::LinearReplay(ReplayState { next_index: 0, .. })
                ) {
                    let choice = selected(
                        description.inspection.context,
                        description.inspection.step,
                        step_at.checkpoint,
                        &3,
                        Selection::Choose(Choice::Ours),
                    );
                    step_at.checkpoint = repo
                        .save_workflow_choice(
                            step_at,
                            id(40),
                            &choice,
                            &plan,
                            MaintenanceLimits::default(),
                            cx,
                        )?
                        .revision;
                }
                let prepared = repo.prepare_workflow_candidate(
                    step_at,
                    &plan,
                    model_transaction,
                    "Replay driver fixture",
                    WorkflowCandidateLimits::default(),
                    cx,
                )?;
                session_owner.advance_workflow_replay(
                    &prepared,
                    workspace_transaction,
                    true,
                    MaintenanceLimits::default(),
                    cx,
                )
            },
        )
        .unwrap();
    let WorkflowReplayRunOutcome::Failed(failure) = run else {
        panic!("the injected second-step failure must be returned");
    };
    assert!(!failure.requires_reinspection);
    assert!(failure.progress.checkpoint_confirmed);
    assert_eq!(failure.progress.completed_steps, 1);
    assert_eq!(failure.progress.applied_steps, 0);
    assert_eq!(failure.progress.skipped_steps, 1);
    assert_eq!(failure.progress.state.phase, ReplayPhase::Active);
    assert_eq!(failure.progress.state.next_index, 1);
    assert_eq!(
        repo.describe_workflow_workspace(
            failure.progress.at,
            MaintenanceLimits::default(),
            &mut cx()
        )
        .unwrap()
        .remaining_replay_steps,
        Some(1)
    );
    assert_eq!(repo.head("main").unwrap(), Some(fixture.target));

    drop(session_owner);
    let resumed_at = failure.progress.at;
    let mut resumed_owner = owner(repo, resumed_at);
    let resumed = repo
        .run_workflow_replay(
            resumed_at,
            &transactions[1..],
            MaintenanceLimits::default(),
            &mut cx(),
            |description, (model_transaction, workspace_transaction), cx| {
                let Step::LinearReplay {
                    original_parent,
                    original_revision,
                    ..
                } = description.inspection.step
                else {
                    return Err(Error::Integrity("expected replay step".into()));
                };
                let base = NativeRecordSnapshot::open(repo, original_parent, cx)?;
                let incoming = NativeRecordSnapshot::open(repo, original_revision, cx)?;
                let plan =
                    resumed_owner.plan_merge(&base, &incoming, RecordMergeLimits::default(), cx)?;
                let prepared = repo.prepare_workflow_candidate(
                    description.inspection.at,
                    &plan,
                    model_transaction,
                    "Replay driver fixture",
                    WorkflowCandidateLimits::default(),
                    cx,
                )?;
                resumed_owner.advance_workflow_replay(
                    &prepared,
                    workspace_transaction,
                    true,
                    MaintenanceLimits::default(),
                    cx,
                )
            },
        )
        .unwrap();
    let WorkflowReplayRunOutcome::Ready(progress) = resumed else {
        panic!("the resumed replay must reach Ready");
    };
    assert_eq!(progress.completed_steps, 1);
    assert_eq!(progress.applied_steps, 1);
    assert_eq!(progress.skipped_steps, 0);
    assert_eq!(progress.state.phase, ReplayPhase::Ready);
    assert_eq!(progress.state.next_index, 2);
    assert_eq!(progress.at.genesis, at.genesis);
    assert_eq!(
        repo.describe_workflow_workspace(progress.at, MaintenanceLimits::default(), &mut cx())
            .unwrap()
            .remaining_replay_steps,
        Some(0)
    );
    assert!(progress.checkpoint_confirmed);
    assert_eq!(repo.head("main").unwrap(), Some(fixture.target));
}

#[test]
fn rejects_stale_references_foreign_owners_and_partial_apply_receipts() {
    for removed in [None, Some(20), Some(21)] {
        let fixture = Fixture::structured();
        fixture.activate(true);
        let at = start(&fixture, &[fixture.incoming]);
        let repo = &fixture.repo;
        let mut session = owner(repo, at);
        let prepared = prepare(repo, &session, at, 20, None);
        let mut other = owner(repo, at);
        let before = fixture.witness();
        assert!(advance(&mut other, &prepared, 21).is_err());
        assert_eq!(fixture.witness(), before);
        if let Some(removed) = removed {
            let receipt = advance(&mut session, &prepared, 21).unwrap();
            let write = repo.db.raw_write_for_test().unwrap();
            write
                .open_table(TRANSACTIONS)
                .unwrap()
                .remove(id(removed).as_bytes().as_slice())
                .unwrap();
            write.commit().unwrap();
            let before = fixture.witness();
            assert!(matches!(
                advance(&mut session, &prepared, 21),
                Err(Error::TransactionReused)
            ));
            assert_eq!(fixture.witness(), before);
            assert!(
                repo.inspect_workflow_workspace(
                    WorkspaceAt {
                        checkpoint: receipt.workspace.revision,
                        ..at
                    },
                    MaintenanceLimits::default(),
                    &mut cx(),
                )
                .is_err()
            );
        } else {
            commit(repo, "main", 30, vec![model_change(30, 1)]);
            let before = fixture.witness();
            assert!(matches!(
                advance(&mut session, &prepared, 21),
                Err(Error::HeadChanged)
            ));
            assert_eq!(fixture.witness(), before);
            assert_eq!(repo.head("candidate").unwrap(), Some(fixture.target));
            assert_eq!(repo.head("review").unwrap(), Some(at.genesis));
        }
    }
}

#[test]
#[ignore = "invoked by the workflow replay crash boundary test"]
fn workflow_replay_fault_worker() {
    use crate::native_write::recovery_fault::{Boundary, arm};
    let Some(dir) = std::env::var_os("GITB_WORKFLOW_REPLAY_FAULT_DIRECTORY") else {
        return;
    };
    let repo = Repository::open(std::path::PathBuf::from(dir).join("project")).unwrap();
    let genesis = repo.head("review").unwrap().unwrap();
    let at = WorkspaceAt {
        genesis,
        checkpoint: genesis,
    };
    let mut owner = owner(&repo, at);
    let prepared = prepare(&repo, &owner, at, 20, None);
    arm(
        match std::env::var("GITB_WORKFLOW_REPLAY_FAULT_PHASE")
            .unwrap()
            .as_str()
        {
            "prepared" => Boundary::Prepared,
            "native" => Boundary::NativeCommitted,
            "completed" => Boundary::Completed,
            _ => panic!("unknown replay fault phase"),
        },
    );
    advance(&mut owner, &prepared, 21).unwrap();
    panic!("workflow replay fault boundary was not reached");
}

#[test]
fn applied_model_and_workspace_recover_together_across_commit_boundaries() {
    for phase in ["prepared", "native", "completed"] {
        let fixture = Fixture::structured();
        fixture.activate(true);
        let at = start(&fixture, &[fixture.incoming]);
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
                "workflow::native::tests::workspace_tests::replay_tests::workflow_replay_fault_worker"])
            .env("GITB_WORKFLOW_REPLAY_FAULT_DIRECTORY", dir.path())
            .env("GITB_WORKFLOW_REPLAY_FAULT_PHASE", phase)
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
        let candidate = recovered.head("candidate").unwrap().unwrap();
        let workspace = recovered.head("review").unwrap().unwrap();
        assert_ne!(candidate, target);
        assert_eq!(recovered.head("topic").unwrap(), Some(incoming));
        assert_eq!(raw_value(&recovered, candidate, 3), [3]);
        let State::LinearReplay(state) = inspect(
            &recovered,
            WorkspaceAt {
                checkpoint: workspace,
                ..at
            },
        )
        .state
        else {
            panic!("expected replay state")
        };
        assert_eq!(state.phase, ReplayPhase::Ready);
        assert_eq!(state.mapped_tip, candidate);
        let mut owner = owner(&recovered, at);
        let prepared = prepare(&recovered, &owner, at, 20, None);
        let receipt = advance(&mut owner, &prepared, 21).unwrap();
        assert!(receipt.model.unwrap().replayed);
        assert!(receipt.workspace.replayed);
        assert_eq!(receipt.state, state);
        assert_eq!(owner.revision(), target);
        assert_eq!(std::fs::read(witness).unwrap(), before);
    }
}

#[test]
fn rechecks_fresh_guards_and_verifies_competing_apply_and_skip_receipts() {
    for (race, skip) in [(false, false), (true, false), (true, true)] {
        let mut fixture = Fixture::structured();
        fixture.activate(true);
        if skip {
            fixture.target = commit(&fixture.repo, "main", 4, vec![model_change(3, 2)]);
        }
        let at = start(&fixture, &[fixture.incoming]);
        let repo = &fixture.repo;
        let mut owner = owner(repo, at);
        let selection = skip.then_some((3, Selection::Choose(Choice::Ours), 11));
        let prepared = prepare(repo, &owner, at, 20, selection);
        let capabilities = repo.local_draft_capabilities().unwrap();
        let mut winner = None;
        let mut witness = None;
        let result = repo.complete_workflow_replay_observed(
            &prepared,
            id(21),
            (capabilities, fixture.target),
            MaintenanceLimits::default(),
            &mut cx(),
            || {
                if race {
                    winner = Some(advance(&mut owner, &prepared, 21)?);
                } else {
                    commit(repo, "topic", 30, vec![model_change(30, 1)]);
                }
                witness = Some(fixture.witness());
                Ok(())
            },
        );
        assert_eq!(fixture.witness(), witness.unwrap());
        if let Some(winner) = winner {
            let retained = result.unwrap();
            assert!(!winner.workspace.replayed && retained.workspace.replayed);
            assert_eq!(winner.workspace.revision, retained.workspace.revision);
            assert_eq!(winner.state, retained.state);
            assert_eq!(retained.model.is_none(), skip);
            if let Some(model) = retained.model {
                assert!(model.replayed);
                assert_eq!(model.revision, winner.model.unwrap().revision);
            }
        } else {
            assert!(matches!(result, Err(Error::HeadChanged)));
            assert_eq!(repo.head("review").unwrap(), Some(at.genesis));
            assert_eq!(repo.head("candidate").unwrap(), Some(fixture.target));
        }
    }
}

#[path = "replay_publication_tests.rs"]
mod publication_tests;

#[path = "cancel_tests.rs"]
mod cancel_tests;
