// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use crate::{ElementId, RebaseAuditLimits, Receipt, repository::TRANSACTIONS, workflow::State};
use sha2::{Digest, Sha256};

fn start(repo: &Repository, proof: &PreparedWorkflowStart<'_, '_>, mark: u8) -> Result<Receipt> {
    repo.start_workflow(
        proof,
        id(mark),
        MaintenanceLimits::default(),
        &mut context(OperationLimits::default()),
    )
}

fn retained(repo: &Repository, bytes: &Bytes, mark: u8) -> Result<Option<Receipt>> {
    repo.retained_workflow_start(
        &bytes.context,
        &bytes.inputs,
        id(mark),
        MaintenanceLimits::default(),
        &mut context(OperationLimits::default()),
    )
}

fn prepare<'repo, 'plan>(
    repo: &'repo Repository,
    bytes: &'plan Bytes,
) -> PreparedWorkflowStart<'repo, 'plan> {
    bytes
        .prepare(repo, GraphLimits::default(), OperationLimits::default())
        .unwrap()
}

fn expected_key(tag: &[u8]) -> ElementId {
    let bytes = [b"gitb/workflow-workspace-key/v1\0".as_slice(), tag].concat();
    ElementId::from_bytes(ContentId::hash(&bytes).as_bytes()[..16].try_into().unwrap())
}

fn raw_genesis(bytes: &Bytes, mark: u8, state: State) -> CommitRequest {
    let values = [
        (b"context".as_slice(), bytes.context.clone()),
        (b"inputs".as_slice(), bytes.inputs.clone()),
        (
            b"state".as_slice(),
            encode(
                Record::State(state),
                &mut context(OperationLimits::default()),
            )
            .unwrap(),
        ),
    ];
    CommitRequest {
        branch: "review".into(),
        transaction: id(mark),
        expected_head: None,
        changes: values
            .into_iter()
            .map(|(tag, value)| Change {
                element: expected_key(tag),
                expected: None,
                value: Some(value),
            })
            .collect(),
        message: "Start generic workflow".into(),
    }
}

#[test]
fn integration_genesis_is_exact_and_replays_after_later_changes_without_writes() {
    let fixture = Fixture::structured();
    fixture.activate(false);
    let bytes = fixture.integration(fixture.base, fixture.target, fixture.incoming);
    let proof = prepare(&fixture.repo, &bytes);
    assert!(retained(&fixture.repo, &bytes, 7).unwrap().is_none());
    let first = start(&fixture.repo, &proof, 7).unwrap();
    assert!(!first.replayed);
    assert_eq!(fixture.repo.head("review").unwrap(), Some(first.revision));
    assert_eq!(fixture.repo.head("main").unwrap(), Some(fixture.target));
    assert_eq!(fixture.repo.head("topic").unwrap(), Some(fixture.incoming));

    let request = raw_genesis(&bytes, 7, proof.plan().initial_state());
    let ordinary =
        crate::draft::request_bytes(project(), &request, fixture.repo.draft_limits()).unwrap();
    let mut hash = Sha256::new();
    hash.update(b"gitb/workflow-guarded-request/v1\0");
    hash.update([0, 0]);
    hash.update(ContentId::hash(&bytes.context).as_bytes());
    hash.update((ordinary.len() as u64).to_be_bytes());
    hash.update(&ordinary);
    let revision = fixture.repo.revision(first.revision).unwrap();
    assert_eq!(
        revision.request,
        ContentId::from_bytes(hash.finalize().into())
    );
    assert_ne!(revision.request, ContentId::hash(&ordinary));
    assert_eq!(revision.parent, None);
    assert_eq!(revision.transaction, id(7));
    assert_eq!(revision.project, project());
    let mut expected: Vec<_> = request
        .changes
        .into_iter()
        .map(|change| (change.element, change.value.unwrap()))
        .collect();
    expected.sort_unstable_by_key(|(element, _)| *element);
    assert_eq!(
        fixture
            .repo
            .records(first.revision, crate::RecordReadLimits::default())
            .unwrap(),
        expected
    );

    let later = commit(&fixture.repo, "review", 8, vec![model_change(8, 2)]);
    let moved = commit(&fixture.repo, "topic", 9, vec![model_change(9, 2)]);
    let witness = fixture.witness();
    for retry in [
        start(&fixture.repo, &proof, 7).unwrap(),
        retained(&fixture.repo, &bytes, 7).unwrap().unwrap(),
    ] {
        assert!(retry.replayed);
        assert_eq!(retry.revision, first.revision);
    }
    assert!(matches!(
        start(&fixture.repo, &proof, 10),
        Err(Error::HeadChanged)
    ));
    assert_eq!(fixture.repo.head("review").unwrap(), Some(later));
    assert_eq!(fixture.repo.head("topic").unwrap(), Some(moved));
    assert_eq!(fixture.witness(), witness);
}

#[test]
fn replay_creates_all_roles_and_exact_lookup_survives_reopen_and_source_deleted_restore() {
    let fixture = Fixture::structured();
    fixture.activate(true);
    let bytes = fixture.replay(&[fixture.incoming], Onto::Pinned(fixture.target));
    let first = start(&fixture.repo, &prepare(&fixture.repo, &bytes), 7).unwrap();
    assert!(!first.replayed);
    assert_eq!(fixture.repo.head("review").unwrap(), Some(first.revision));
    assert_eq!(
        fixture.repo.head("archive").unwrap(),
        Some(fixture.incoming)
    );
    assert_eq!(
        fixture.repo.head("candidate").unwrap(),
        Some(fixture.target)
    );
    let candidate = commit(&fixture.repo, "candidate", 8, vec![model_change(8, 1)]);

    let Fixture { dir, repo, .. } = fixture;
    let source = dir.path().join("project");
    drop(repo);
    let repo = Repository::open(&source).unwrap();
    let reopened = retained(&repo, &bytes, 7).unwrap().unwrap();
    assert_eq!(reopened.revision, first.revision);
    assert!(reopened.replayed);
    let archive = dir.path().join("backup");
    let mut output = std::fs::File::create(&archive).unwrap();
    repo.write_backup(&mut output, MaintenanceLimits::default())
        .unwrap();
    drop(output);
    drop(repo);
    std::fs::remove_dir_all(&source).unwrap();
    let destination = dir.path().join("restored");
    let (restored, _) =
        Repository::restore_backup(archive, &destination, None, MaintenanceLimits::default())
            .unwrap();
    let before = std::fs::read(destination.join(".gitb-storage/witness.json")).unwrap();
    let found = retained(&restored, &bytes, 7).unwrap().unwrap();
    assert_eq!(found.revision, first.revision);
    assert!(found.replayed);
    assert_eq!(restored.head("candidate").unwrap(), Some(candidate));
    assert_eq!(
        std::fs::read(destination.join(".gitb-storage/witness.json")).unwrap(),
        before
    );
}

#[test]
fn ordinary_workspace_bytes_and_wrong_exact_requests_cannot_supply_guarded_genesis() {
    let fixture = Fixture::structured();
    fixture.activate(false);
    let bytes = fixture.integration(fixture.base, fixture.target, fixture.incoming);
    let proof = prepare(&fixture.repo, &bytes);
    fixture.repo.create_branch("review", None).unwrap();
    fixture
        .repo
        .commit(&raw_genesis(&bytes, 7, proof.plan().initial_state()))
        .unwrap();
    let witness = fixture.witness();
    assert!(matches!(
        start(&fixture.repo, &proof, 7),
        Err(Error::TransactionReused)
    ));
    assert!(matches!(
        retained(&fixture.repo, &bytes, 7),
        Err(Error::TransactionReused)
    ));
    assert!(retained(&fixture.repo, &bytes, 8).unwrap().is_none());
    assert_eq!(fixture.witness(), witness);

    let fixture = Fixture::structured();
    fixture.activate(false);
    let bytes = fixture.integration(fixture.base, fixture.target, fixture.incoming);
    let proof = prepare(&fixture.repo, &bytes);
    start(&fixture.repo, &proof, 7).unwrap();
    let mut changed = bytes.context.clone();
    changed[24] ^= 1; // Change only the operation ID.
    let wrong = Bytes {
        context: changed,
        inputs: bytes.inputs.clone(),
    };
    assert!(matches!(
        retained(&fixture.repo, &wrong, 7),
        Err(Error::TransactionReused)
    ));

    // Corrupt the immutable receipt target without changing its row count.
    let tx = fixture.repo.db.raw_write_for_test().unwrap();
    {
        let mut table = tx.open_table(TRANSACTIONS).unwrap();
        let row = table.get(id(7).as_bytes().as_slice()).unwrap().unwrap();
        let mut bytes = row.value().to_vec();
        drop(row);
        bytes[63] ^= 1;
        table
            .insert(id(7).as_bytes().as_slice(), bytes.as_slice())
            .unwrap();
    }
    tx.commit().unwrap();
    let witness = fixture.witness();
    assert!(matches!(
        retained(&fixture.repo, &bytes, 7),
        Err(Error::Integrity(_))
    ));
    assert_eq!(fixture.witness(), witness);
}

#[test]
fn retained_race_is_checked_after_writer_acquisition() {
    let fixture = Fixture::structured();
    fixture.activate(true);
    let bytes = fixture.replay(&[fixture.incoming], Onto::Pinned(fixture.target));
    let proof = prepare(&fixture.repo, &bytes);
    let mut winner = None;
    let mut witness = None;
    let raced = fixture
        .repo
        .start_workflow_observed(
            &proof,
            id(7),
            MaintenanceLimits::default(),
            &mut context(OperationLimits::default()),
            || {
                winner = Some(start(&fixture.repo, &proof, 7)?);
                witness = Some(fixture.witness());
                Ok(())
            },
        )
        .unwrap();
    let winner = winner.unwrap();
    assert!(!winner.replayed);
    assert!(raced.replayed);
    assert_eq!(raced.revision, winner.revision);
    assert_eq!(fixture.witness(), witness.unwrap());
}

#[test]
fn closure_failure_and_writer_refusal_preserve_every_role_and_receipt() {
    let fixture = Fixture::structured();
    fixture.activate(true);
    let bytes = fixture.replay(&[fixture.incoming], Onto::Pinned(fixture.target));
    let proof = prepare(&fixture.repo, &bytes);
    let baseline = fixture.witness();
    for limits in [
        MaintenanceLimits {
            max_object_bytes: 1024,
            ..MaintenanceLimits::default()
        },
        MaintenanceLimits {
            // Both probes and four branch guards are admitted. The first
            // workspace row then exceeds the allowance after ref staging.
            rebase_audit: RebaseAuditLimits {
                max_row_work: 6,
                ..RebaseAuditLimits::default()
            },
            ..MaintenanceLimits::default()
        },
    ] {
        assert!(matches!(
            fixture.repo.start_workflow(
                &proof,
                id(7),
                limits,
                &mut context(OperationLimits::default())
            ),
            Err(Error::Limit(_))
        ));
        for branch in ["review", "candidate", "archive"] {
            assert!(matches!(
                fixture.repo.head(branch),
                Err(Error::BranchMissing(_))
            ));
        }
        assert!(retained(&fixture.repo, &bytes, 7).unwrap().is_none());
        assert_eq!(fixture.witness(), baseline);
    }
    assert!(!start(&fixture.repo, &proof, 7).unwrap().replayed);
}

#[test]
#[ignore = "invoked by the workflow genesis crash boundary test"]
fn workflow_genesis_fault_worker() {
    use crate::native_write::recovery_fault::{Boundary, arm};
    let Some(dir) = std::env::var_os("GITB_WORKFLOW_GENESIS_FAULT_DIRECTORY") else {
        return;
    };
    let dir = std::path::PathBuf::from(dir);
    let bytes = Bytes {
        context: std::fs::read(dir.join("context")).unwrap(),
        inputs: std::fs::read(dir.join("inputs")).unwrap(),
    };
    let repo = Repository::open(dir.join("project")).unwrap();
    let prepared = prepare(&repo, &bytes);
    let phase = std::env::var("GITB_WORKFLOW_GENESIS_FAULT_PHASE").unwrap();
    arm(match phase.as_str() {
        "prepared" => Boundary::Prepared,
        "native" => Boundary::NativeCommitted,
        "completed" => Boundary::Completed,
        _ => panic!("unknown workflow genesis crash boundary"),
    });
    start(&repo, &prepared, 7).unwrap();
    panic!("armed workflow genesis crash boundary was not reached");
}

#[test]
fn genesis_refs_and_receipt_recover_together_across_commit_boundaries() {
    use crate::{PreparedRecoveryLimits, RecoveryLimits};
    for phase in ["prepared", "native", "completed"] {
        let fixture = Fixture::structured();
        fixture.activate(true);
        let bytes = fixture.replay(&[fixture.incoming], Onto::Pinned(fixture.target));
        let Fixture {
            dir,
            repo,
            incoming,
            target,
            ..
        } = fixture;
        drop(repo);
        std::fs::write(dir.path().join("context"), &bytes.context).unwrap();
        std::fs::write(dir.path().join("inputs"), &bytes.inputs).unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "workflow::native::tests::genesis_tests::workflow_genesis_fault_worker",
            ])
            .env("GITB_WORKFLOW_GENESIS_FAULT_DIRECTORY", dir.path())
            .env("GITB_WORKFLOW_GENESIS_FAULT_PHASE", phase)
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(87),
            "{phase}: {} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );

        let source = dir.path().join("project");
        let destination = dir.path().join("recovered");
        let before = std::fs::read(source.join(".gitb-storage/witness.json")).unwrap();
        let restored = if phase == "completed" {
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
        let receipt = retained(&restored, &bytes, 7).unwrap().unwrap();
        assert!(receipt.replayed);
        assert_eq!(restored.head("review").unwrap(), Some(receipt.revision));
        assert_eq!(restored.head("candidate").unwrap(), Some(target));
        assert_eq!(restored.head("archive").unwrap(), Some(incoming));
        assert_eq!(
            std::fs::read(source.join(".gitb-storage/witness.json")).unwrap(),
            before
        );
    }
}
