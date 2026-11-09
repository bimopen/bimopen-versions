// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use crate::{
    ref_event::{RefState, RefUpdateEvent},
    schema::REF_EVENTS,
    workflow::WorkflowReplayPublicationReceipt,
};

const EVENT: u8 = 30;
const WORKSPACE: u8 = 31;

fn ready(fixture: &Fixture) -> (WorkspaceAt, WorkspaceAt, ContentId) {
    let at = start(fixture, &[fixture.incoming]);
    let repo = &fixture.repo;
    let mut session = owner(repo, at);
    let prepared = prepare(repo, &session, at, 20, None);
    let advanced = advance(&mut session, &prepared, 21).unwrap();
    assert_eq!(advanced.state.phase, ReplayPhase::Ready);
    (
        at,
        WorkspaceAt {
            checkpoint: advanced.workspace.revision,
            ..at
        },
        advanced.state.mapped_tip,
    )
}

fn publish(repo: &Repository, at: WorkspaceAt) -> Result<WorkflowReplayPublicationReceipt> {
    repo.publish_workflow_replay(
        at,
        id(EVENT),
        id(WORKSPACE),
        true,
        MaintenanceLimits::default(),
        &mut cx(),
    )
}

fn retained_event(repo: &Repository) -> RefUpdateEvent {
    let read = repo.db.begin_read().unwrap();
    let events = read.open_table(REF_EVENTS).unwrap();
    let bytes = events
        .get(id(EVENT).as_bytes().as_slice())
        .unwrap()
        .unwrap();
    RefUpdateEvent::decode(bytes.value()).unwrap()
}

#[test]
fn publishes_ready_source_and_verifies_the_event_after_movement_and_restore() {
    let fixture = Fixture::structured();
    fixture.activate(true);
    let (active, ready, mapped) = ready(&fixture);
    let repo = &fixture.repo;
    let before = fixture.witness();
    assert!(publish(repo, active).is_err());
    assert!(
        repo.publish_workflow_replay(
            ready,
            id(EVENT),
            id(WORKSPACE),
            false,
            MaintenanceLimits::default(),
            &mut cx(),
        )
        .is_err()
    );
    assert_eq!(fixture.witness(), before);
    let published = publish(repo, ready).unwrap();
    assert!(!published.workspace.replayed && !published.semantically_validated());
    let ReplayPhase::Published(fields) = published.state.phase else {
        panic!("expected Published");
    };
    assert_eq!(fields.workspace_predecessor, ready.checkpoint);
    assert_eq!(fields.transaction, id(EVENT));
    assert_eq!(fields.event, published.event);
    assert_eq!(repo.head("topic").unwrap(), Some(mapped));
    assert_eq!(repo.head("archive").unwrap(), Some(fixture.incoming));
    assert_eq!(repo.head("candidate").unwrap(), Some(mapped));
    assert_eq!(repo.head("main").unwrap(), Some(fixture.target));
    assert_eq!(raw_value(repo, mapped, 3), [3]);
    let completion = WorkspaceAt {
        checkpoint: published.workspace.revision,
        ..ready
    };
    assert_eq!(
        inspect(repo, completion).state,
        State::LinearReplay(published.state)
    );
    let event = retained_event(repo);
    assert_eq!(event.id().unwrap(), published.event);
    assert_eq!(event.request.plan_checkpoint, ready.genesis);
    assert_eq!(event.request.ownership_checkpoint, ready.genesis);
    assert_eq!(event.request.mapping_checkpoint, ready.checkpoint);
    assert_eq!(event.request.completion_transaction, id(WORKSPACE));
    assert_eq!(
        event.request.expected_source,
        RefState::Present(fixture.incoming)
    );
    assert_eq!(event.request.replacement_source, RefState::Present(mapped));
    assert_eq!(
        repo.verify(MaintenanceLimits::default())
            .unwrap()
            .ref_events,
        1
    );

    let later = commit(repo, "topic", 32, vec![model_change(32, 1)]);
    assert!(publish(repo, ready).unwrap().workspace.replayed);
    assert_eq!(repo.head("topic").unwrap(), Some(later));
    let mut received =
        Repository::create(fixture.dir.path().join("received"), repo.project()).unwrap();
    received
        .upgrade_merge_dag(MaintenanceLimits::default())
        .unwrap();
    received
        .upgrade_ref_events(MaintenanceLimits::default())
        .unwrap();
    let alias = crate::IncomingRef {
        alias: "received/workspace".into(),
        head: Some(completion.checkpoint),
    };
    let imported = received
        .intake_local_draft(
            repo,
            std::slice::from_ref(&alias),
            None,
            MaintenanceLimits::default(),
        )
        .unwrap();
    assert_eq!(imported.ref_events_inserted, 1);
    assert!(received.head("topic").is_err());
    assert_eq!(received.head(&alias.alias).unwrap(), alias.head);
    assert_eq!(
        received
            .verify(MaintenanceLimits::default())
            .unwrap()
            .ref_events,
        1
    );
    assert_eq!(retained_event(&received), event);
    assert_eq!(
        inspect(&received, completion).state,
        State::LinearReplay(published.state)
    );

    let Fixture { repo, dir, .. } = fixture;
    let backup_path = dir.path().join("published.backup");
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
        restored
            .verify(MaintenanceLimits::default())
            .unwrap()
            .ref_events,
        1
    );
    assert_eq!(retained_event(&restored), event);
    assert_eq!(
        inspect(&restored, completion).state,
        State::LinearReplay(published.state)
    );
    assert!(publish(&restored, ready).unwrap().workspace.replayed);
    assert_eq!(restored.head("topic").unwrap(), Some(later));
}

#[test]
fn rejects_every_moved_ref_and_both_partial_receipt_directions() {
    for branch in ["topic", "main", "candidate", "archive", "review"] {
        let fixture = Fixture::structured();
        fixture.activate(true);
        let (_, ready, _) = ready(&fixture);
        let head = commit(&fixture.repo, branch, 32, vec![model_change(32, 1)]);
        let before = fixture.witness();
        assert!(matches!(
            publish(&fixture.repo, ready),
            Err(Error::HeadChanged)
        ));
        assert_eq!(fixture.repo.head(branch).unwrap(), Some(head));
        assert_eq!(fixture.witness(), before);
    }
    for remove_event in [false, true] {
        let fixture = Fixture::structured();
        fixture.activate(true);
        let (_, ready, _) = ready(&fixture);
        let repo = &fixture.repo;
        let published = publish(repo, ready).unwrap();
        let write = repo.db.raw_write_for_test().unwrap();
        if remove_event {
            write
                .open_table(REF_EVENTS)
                .unwrap()
                .remove(id(EVENT).as_bytes().as_slice())
                .unwrap();
        } else {
            write
                .open_table(TRANSACTIONS)
                .unwrap()
                .remove(id(WORKSPACE).as_bytes().as_slice())
                .unwrap();
        }
        write.commit().unwrap();
        let before = fixture.witness();
        assert!(matches!(
            publish(repo, ready),
            Err(Error::TransactionReused)
        ));
        assert_eq!(fixture.witness(), before);
        let completion = WorkspaceAt {
            checkpoint: published.workspace.revision,
            ..ready
        };
        assert!(
            repo.inspect_workflow_workspace(completion, MaintenanceLimits::default(), &mut cx())
                .is_err()
        );
        if !remove_event {
            assert!(repo.verify(MaintenanceLimits::default()).is_err());
        }
    }
}

#[test]
fn full_verification_refuses_canonical_event_bound_to_the_wrong_inputs() {
    let fixture = Fixture::structured();
    fixture.activate(true);
    let (_, ready, _) = ready(&fixture);
    let repo = &fixture.repo;
    publish(repo, ready).unwrap();
    let mut forged = retained_event(repo);
    forged.request.selected_range_commitment = ContentId::hash(b"another selected input record");
    let bytes = forged.canonical_bytes().unwrap();
    let write = repo.db.raw_write_for_test().unwrap();
    write
        .open_table(REF_EVENTS)
        .unwrap()
        .insert(id(EVENT).as_bytes().as_slice(), bytes.as_slice())
        .unwrap();
    write.commit().unwrap();
    assert!(repo.verify(MaintenanceLimits::default()).is_err());
    assert!(
        repo.write_backup(&mut Vec::new(), MaintenanceLimits::default())
            .is_err()
    );
}

#[test]
fn rechecks_source_and_verifies_competing_exact_publication_inside_writer() {
    for race in [false, true] {
        let fixture = Fixture::structured();
        fixture.activate(true);
        let (_, ready, mapped) = ready(&fixture);
        let repo = &fixture.repo;
        let mut winner = None;
        let mut witness = None;
        let result = repo.publish_workflow_replay_observed(
            ready,
            (id(EVENT), id(WORKSPACE)),
            MaintenanceLimits::default(),
            &mut cx(),
            || {
                if race {
                    winner = Some(publish(repo, ready)?);
                } else {
                    commit(repo, "topic", 32, vec![model_change(32, 1)]);
                }
                witness = Some(fixture.witness());
                Ok(())
            },
        );
        assert_eq!(fixture.witness(), witness.unwrap());
        if let Some(winner) = winner {
            let retained = result.unwrap();
            assert!(retained.workspace.replayed && !winner.workspace.replayed);
            assert_eq!(retained.workspace.revision, winner.workspace.revision);
            assert_eq!(retained.event, winner.event);
            assert_eq!(repo.head("topic").unwrap(), Some(mapped));
        } else {
            assert!(matches!(result, Err(Error::HeadChanged)));
            assert_eq!(repo.head("review").unwrap(), Some(ready.checkpoint));
            assert_ne!(repo.head("topic").unwrap(), Some(mapped));
        }
    }
}

#[test]
#[ignore = "invoked by the workflow publication crash boundary test"]
fn workflow_publication_fault_worker() {
    use crate::native_write::recovery_fault::{Boundary, arm};
    let Some(dir) = std::env::var_os("GITB_WORKFLOW_PUBLICATION_FAULT_DIRECTORY") else {
        return;
    };
    let repo = Repository::open(std::path::PathBuf::from(dir).join("project")).unwrap();
    let checkpoint = repo.head("review").unwrap().unwrap();
    let genesis = repo.bounded_revision(checkpoint).unwrap().parent.unwrap();
    arm(
        match std::env::var("GITB_WORKFLOW_PUBLICATION_FAULT_PHASE")
            .unwrap()
            .as_str()
        {
            "prepared" => Boundary::Prepared,
            "native" => Boundary::NativeCommitted,
            "completed" => Boundary::Completed,
            _ => panic!("unknown publication fault phase"),
        },
    );
    publish(
        &repo,
        WorkspaceAt {
            genesis,
            checkpoint,
        },
    )
    .unwrap();
    panic!("workflow publication fault boundary was not reached");
}

#[test]
fn publication_recovery_preserves_source_event_and_terminal_workspace_together() {
    for phase in ["prepared", "native", "completed"] {
        let fixture = Fixture::structured();
        fixture.activate(true);
        let (_, ready, mapped) = ready(&fixture);
        let Fixture {
            dir,
            repo,
            incoming,
            ..
        } = fixture;
        drop(repo);
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact",
                "workflow::native::tests::workspace_tests::replay_tests::publication_tests::workflow_publication_fault_worker"])
            .env("GITB_WORKFLOW_PUBLICATION_FAULT_DIRECTORY", dir.path())
            .env("GITB_WORKFLOW_PUBLICATION_FAULT_PHASE", phase)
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
        assert_eq!(recovered.head("topic").unwrap(), Some(mapped));
        assert_eq!(recovered.head("archive").unwrap(), Some(incoming));
        assert_eq!(
            recovered
                .verify(MaintenanceLimits::default())
                .unwrap()
                .ref_events,
            1
        );
        let retained = publish(&recovered, ready).unwrap();
        assert!(retained.workspace.replayed);
        assert_eq!(retained_event(&recovered).id().unwrap(), retained.event);
        assert_eq!(
            recovered.head("review").unwrap(),
            Some(retained.workspace.revision)
        );
        assert_eq!(std::fs::read(witness).unwrap(), before);
    }
}
