// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use crate::{
    adapter::codec::decode_record,
    workflow::{
        IntegrationPhase, PreparedWorkflowCandidate, State, WorkflowCandidateLimits,
        WorkflowIntegrationLimits,
    },
};
use std::collections::BTreeMap;

const MODEL: u8 = 20;
const COMPLETION: u8 = 21;

fn initial(fixture: &Fixture) -> WorkspaceAt {
    let bytes = fixture.integration(fixture.base, fixture.target, fixture.incoming);
    let genesis = genesis(fixture, &bytes, 10);
    WorkspaceAt {
        genesis,
        checkpoint: genesis,
    }
}

fn prepare<'repo>(
    repo: &'repo Repository,
    at: WorkspaceAt,
    selections: &[(u8, Selection<'_>)],
) -> (RecordEditSession<'repo>, PreparedWorkflowCandidate) {
    let report = inspect(repo, at);
    let Step::Integration(endpoints) = report.step else {
        panic!("expected integration");
    };
    let owner = RecordEditSession::open(
        repo,
        "main".into(),
        endpoints.ours,
        SessionPendingLimits::default(),
        &mut cx(),
    )
    .unwrap();
    let base = NativeRecordSnapshot::open(repo, endpoints.base, &mut cx()).unwrap();
    let theirs = NativeRecordSnapshot::open(repo, endpoints.theirs, &mut cx()).unwrap();
    let plan = owner
        .plan_merge(&base, &theirs, RecordMergeLimits::default(), &mut cx())
        .unwrap();
    let mut at = at;
    for (index, (key, selection)) in selections.iter().enumerate() {
        let bytes = selected(report.context, report.step, at.checkpoint, key, *selection);
        at.checkpoint = repo
            .save_workflow_choice(
                at,
                id(11 + index as u8),
                &bytes,
                &plan,
                MaintenanceLimits::default(),
                &mut cx(),
            )
            .unwrap()
            .revision;
    }
    let prepared = repo
        .prepare_workflow_candidate(
            at,
            &plan,
            id(MODEL),
            "Resolved workflow integration",
            WorkflowCandidateLimits::default(),
            &mut cx(),
        )
        .unwrap();
    drop(plan);
    (owner, prepared)
}

fn finish(
    owner: &mut RecordEditSession<'_>,
    prepared: &PreparedWorkflowCandidate,
) -> Result<crate::workflow::WorkflowIntegrationReceipt> {
    owner.finalize_workflow_integration(
        prepared,
        id(COMPLETION),
        true,
        WorkflowIntegrationLimits::default(),
        &mut cx(),
    )
}

fn check_completed(
    repo: &Repository,
    at: WorkspaceAt,
    completion: ContentId,
    model: ContentId,
    parents: [ContentId; 2],
    digest: ContentId,
) {
    let report = inspect(
        repo,
        WorkspaceAt {
            checkpoint: completion,
            ..at
        },
    );
    let State::Integration(state) = report.state else {
        panic!("expected integration state");
    };
    let IntegrationPhase::Finalized(finalized) = state.phase else {
        panic!("expected finalized state");
    };
    assert_eq!(finalized.workspace_predecessor, at.checkpoint);
    assert_eq!(finalized.choices, digest);
    assert_eq!(finalized.model.revision, model);
    assert_eq!(finalized.model.transaction, id(MODEL));
    let revision = repo.bounded_revision_envelope(model).unwrap();
    assert_eq!(revision.parents(), parents);
    assert_eq!(revision.request(), finalized.model.request);
}

#[test]
fn writes_exact_model_and_terminal_state_and_retries_after_source_deleted_restore() {
    let fixture = conflict_fixture(false);
    let (mut owner, prepared) = prepare(
        &fixture.repo,
        initial(&fixture),
        &[
            (8, Selection::Choose(Choice::Theirs)),
            (9, Selection::Edited(&[])),
        ],
    );
    let at = prepared.workspace().at;
    let parents = [fixture.target, fixture.incoming];
    let txs = (id(MODEL), id(COMPLETION));
    assert!(
        fixture
            .repo
            .retained_workflow_integration(
                at,
                txs,
                "Resolved workflow integration",
                WorkflowCandidateLimits::default(),
                &mut cx(),
            )
            .unwrap()
            .is_none()
    );
    let before = fixture.witness();
    assert!(
        owner
            .finalize_workflow_integration(
                &prepared,
                id(COMPLETION),
                false,
                WorkflowIntegrationLimits::default(),
                &mut cx(),
            )
            .is_err()
    );
    assert_eq!(fixture.witness(), before);
    let completed = finish(&mut owner, &prepared).unwrap();
    assert!(!completed.model.replayed && !completed.workspace.replayed);
    assert!(!completed.semantically_validated());
    assert_eq!(owner.revision(), completed.model.revision);
    assert_eq!(
        fixture.repo.head("main").unwrap(),
        Some(completed.model.revision)
    );
    assert_eq!(
        fixture.repo.head("review").unwrap(),
        Some(completed.workspace.revision)
    );
    assert_eq!(fixture.repo.head("topic").unwrap(), Some(fixture.incoming));
    let digest = prepared.choice_digest();
    check_completed(
        &fixture.repo,
        at,
        completed.workspace.revision,
        completed.model.revision,
        parents,
        digest,
    );

    let mut actual = BTreeMap::new();
    for (key, bytes) in fixture
        .repo
        .records(completed.model.revision, crate::RecordReadLimits::default())
        .unwrap()
    {
        if key == adapter_codec::manifest_id() {
            assert_eq!(bytes, fixture.manifest);
        } else {
            let record = decode_record(key, &bytes, &mut cx()).unwrap();
            assert_eq!(record.address.namespace, b"elements");
            actual.insert(record.address.key[0], record.value.to_vec());
        }
    }
    assert_eq!(
        actual,
        BTreeMap::from([
            (1, vec![1; 64 << 10]),
            (2, vec![2]),
            (3, vec![3]),
            (8, vec![8; 3]),
            (9, vec![]),
        ])
    );

    let later = commit(&fixture.repo, "main", 22, vec![model_change(22, 1)]);
    let before = fixture.witness();
    let retry = finish(&mut owner, &prepared).unwrap();
    assert!(retry.model.replayed && retry.workspace.replayed);
    assert_eq!(retry.model.revision, completed.model.revision);
    assert_eq!(retry.workspace.revision, completed.workspace.revision);
    assert_eq!(owner.revision(), completed.model.revision);
    assert_eq!(fixture.repo.head("main").unwrap(), Some(later));
    assert_eq!(fixture.witness(), before);

    drop((owner, prepared));
    let Fixture { dir, repo, .. } = fixture;
    let source = dir.path().join("project");
    let archive = dir.path().join("project.backup");
    let mut file = std::fs::File::create(&archive).unwrap();
    repo.write_backup(&mut file, MaintenanceLimits::default())
        .unwrap();
    drop(file);
    drop(repo);
    std::fs::remove_dir_all(source).unwrap();
    let (restored, _) = Repository::restore_backup(
        archive,
        dir.path().join("restored"),
        None,
        MaintenanceLimits::default(),
    )
    .unwrap();
    check_completed(
        &restored,
        at,
        completed.workspace.revision,
        completed.model.revision,
        parents,
        digest,
    );
    let witness = std::fs::read(dir.path().join("restored/.gitb-storage/witness.json")).unwrap();
    let narrow = || {
        context(OperationLimits {
            max_record_bytes: 4096,
            ..OperationLimits::default()
        })
    };
    let (retained, choices) = restored
        .retained_workflow_integration(
            at,
            txs,
            "Resolved workflow integration",
            WorkflowCandidateLimits::default(),
            &mut narrow(),
        )
        .unwrap()
        .unwrap();
    assert!(retained.model.replayed && retained.workspace.replayed);
    assert_eq!(retained.model.revision, completed.model.revision);
    assert_eq!(retained.workspace.revision, completed.workspace.revision);
    assert_eq!(choices, digest);
    assert!(matches!(
        restored.retained_workflow_integration(
            at,
            txs,
            "Different message",
            WorkflowCandidateLimits::default(),
            &mut narrow(),
        ),
        Err(Error::TransactionReused)
    ));
    assert!(matches!(
        restored.retained_workflow_integration(
            at,
            (txs.0, id(99)),
            "Resolved workflow integration",
            WorkflowCandidateLimits::default(),
            &mut narrow(),
        ),
        Err(Error::TransactionReused)
    ));
    assert_eq!(
        std::fs::read(dir.path().join("restored/.gitb-storage/witness.json")).unwrap(),
        witness
    );
    let (mut historical_owner, reconstructed) = prepare(&restored, at, &[]);
    let retry = finish(&mut historical_owner, &reconstructed).unwrap();
    assert!(retry.model.replayed && retry.workspace.replayed);
    assert_eq!(retry.model.revision, completed.model.revision);
    assert_eq!(historical_owner.revision(), parents[0]);
    assert_eq!(restored.head("main").unwrap(), Some(later));
}

#[test]
fn zero_delta_integration_preserves_both_ordered_parents() {
    let mut fixture = Fixture::structured();
    fixture.activate(false);
    fixture.target = commit(&fixture.repo, "main", 4, vec![model_change(3, 1)]);
    let (mut owner, prepared) = prepare(
        &fixture.repo,
        initial(&fixture),
        &[(3, Selection::Choose(Choice::Ours))],
    );
    assert_eq!(prepared.model_candidate().changes(), 0);
    let result = finish(&mut owner, &prepared).unwrap();
    let revision = fixture
        .repo
        .bounded_revision_envelope(result.model.revision)
        .unwrap();
    let original = fixture.repo.revision(fixture.target).unwrap();
    assert_eq!(revision.root(), original.root);
    let (retry, choices) = fixture
        .repo
        .retained_workflow_integration(
            prepared.workspace().at,
            (id(MODEL), id(COMPLETION)),
            "Resolved workflow integration",
            WorkflowCandidateLimits::default(),
            &mut cx(),
        )
        .unwrap()
        .unwrap();
    assert_eq!(retry.model.revision, result.model.revision);
    assert_eq!(retry.workspace.revision, result.workspace.revision);
    assert_eq!(choices, prepared.choice_digest());
    check_completed(
        &fixture.repo,
        prepared.workspace().at,
        result.workspace.revision,
        result.model.revision,
        [fixture.target, fixture.incoming],
        prepared.choice_digest(),
    );
}

#[test]
fn refuses_both_partial_receipt_directions_and_another_owner() {
    for removed in [MODEL, COMPLETION] {
        let fixture = Fixture::structured();
        fixture.activate(false);
        let at = initial(&fixture);
        let (mut owner, prepared) = prepare(&fixture.repo, at, &[]);
        let (mut other, _) = prepare(&fixture.repo, at, &[]);
        let before = fixture.witness();
        assert!(finish(&mut other, &prepared).is_err());
        assert_eq!(fixture.witness(), before);
        let result = finish(&mut owner, &prepared).unwrap();
        let tx = fixture.repo.db.raw_write_for_test().unwrap();
        tx.open_table(TRANSACTIONS)
            .unwrap()
            .remove(id(removed).as_bytes().as_slice())
            .unwrap();
        tx.commit().unwrap();
        let before = fixture.witness();
        assert!(matches!(
            finish(&mut owner, &prepared),
            Err(Error::TransactionReused)
        ));
        assert_eq!(fixture.witness(), before);
        assert_eq!(
            fixture.repo.head("main").unwrap(),
            Some(result.model.revision)
        );
        assert_eq!(
            fixture.repo.head("review").unwrap(),
            Some(result.workspace.revision)
        );
    }
}

#[test]
fn writer_rechecks_moved_source_and_independently_verifies_a_raced_pair() {
    for race in [false, true] {
        let fixture = Fixture::structured();
        fixture.activate(false);
        let at = initial(&fixture);
        let (_owner, prepared) = prepare(&fixture.repo, at, &[]);
        let capabilities = fixture.repo.local_draft_capabilities().unwrap();
        let mut winner = None;
        let mut witness = None;
        let receipt = fixture.repo.complete_workflow_integration_observed(
            &prepared,
            id(COMPLETION),
            (capabilities, fixture.target),
            WorkflowIntegrationLimits::default(),
            &mut cx(),
            || {
                if race {
                    winner = Some(fixture.repo.complete_workflow_integration(
                        &prepared,
                        id(COMPLETION),
                        capabilities,
                        fixture.target,
                        WorkflowIntegrationLimits::default(),
                        &mut cx(),
                    )?);
                } else {
                    commit(&fixture.repo, "topic", 23, vec![model_change(23, 1)]);
                }
                witness = Some(fixture.witness());
                Ok(())
            },
        );
        assert_eq!(fixture.witness(), witness.unwrap());
        if race {
            let winner = winner.unwrap();
            let receipt = receipt.unwrap();
            assert!(!winner.model.replayed);
            assert!(receipt.model.replayed && receipt.workspace.replayed);
            assert_eq!(receipt.model.revision, winner.model.revision);
            assert_eq!(receipt.workspace.revision, winner.workspace.revision);
        } else {
            assert!(matches!(receipt, Err(Error::HeadChanged)));
            assert_eq!(fixture.repo.head("main").unwrap(), Some(fixture.target));
            assert_eq!(fixture.repo.head("review").unwrap(), Some(at.genesis));
        }
    }
}

#[test]
#[ignore = "invoked by the workflow integration crash boundary test"]
fn workflow_integration_fault_worker() {
    use crate::native_write::recovery_fault::{Boundary, arm};
    let Some(dir) = std::env::var_os("GITB_WORKFLOW_INTEGRATION_FAULT_DIRECTORY") else {
        return;
    };
    let repo = Repository::open(std::path::PathBuf::from(dir).join("project")).unwrap();
    let genesis = repo.head("review").unwrap().unwrap();
    let at = WorkspaceAt {
        genesis,
        checkpoint: genesis,
    };
    let (mut owner, prepared) = prepare(&repo, at, &[]);
    arm(
        match std::env::var("GITB_WORKFLOW_INTEGRATION_FAULT_PHASE")
            .unwrap()
            .as_str()
        {
            "prepared" => Boundary::Prepared,
            "native" => Boundary::NativeCommitted,
            "completed" => Boundary::Completed,
            _ => panic!("unknown integration fault phase"),
        },
    );
    finish(&mut owner, &prepared).unwrap();
    panic!("workflow integration fault boundary was not reached");
}

#[test]
fn integration_model_and_workspace_recover_together_across_commit_boundaries() {
    use crate::{PreparedRecoveryLimits, RecoveryLimits};
    for phase in ["prepared", "native", "completed"] {
        let fixture = Fixture::structured();
        fixture.activate(false);
        let at = initial(&fixture);
        let (_owner, prepared) = prepare(&fixture.repo, at, &[]);
        let digest = prepared.choice_digest();
        drop((_owner, prepared));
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
                "workflow::native::tests::workspace_tests::integration_tests::workflow_integration_fault_worker"])
            .env("GITB_WORKFLOW_INTEGRATION_FAULT_DIRECTORY", dir.path())
            .env("GITB_WORKFLOW_INTEGRATION_FAULT_PHASE", phase)
            .output().unwrap();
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
        let model = recovered.head("main").unwrap().unwrap();
        let completion = recovered.head("review").unwrap().unwrap();
        check_completed(
            &recovered,
            at,
            completion,
            model,
            [target, incoming],
            digest,
        );
        let (mut owner, prepared) = prepare(&recovered, at, &[]);
        let retry = finish(&mut owner, &prepared).unwrap();
        assert!(retry.model.replayed && retry.workspace.replayed);
        assert_eq!(retry.model.revision, model);
        assert_eq!(retry.workspace.revision, completion);
        assert_eq!(
            std::fs::read(source.join(".gitb-storage/witness.json")).unwrap(),
            before
        );
    }
}
