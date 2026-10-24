// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Retained Applied retries must prove their complete immutable outcome.
use super::*;
use crate::{
    Change, ElementId, ProjectId, RebaseOperationId,
    rebase_data::{self, RebaseMode},
    ref_event::RefOnto,
};
use std::{fs, path::PathBuf};

fn transaction(mark: u8) -> TransactionId {
    TransactionId::from_bytes([mark; 16])
}
fn element(mark: u8) -> ElementId {
    ElementId::from_bytes([mark; 16])
}
struct Fixture {
    // Close the backend before deleting the parent on mandatory-lock systems.
    repository: Repository,
    path: PathBuf,
    genesis: ContentId,
    chosen: ContentId,
    model: CommitRequest,
    model_receipt: Receipt,
    completion: Receipt,
    shared_blob: ContentId,
    _directory: tempfile::TempDir,
}
impl Fixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("applied-retry");
        let repository = Repository::create(&path, ProjectId::from_bytes([81; 16])).unwrap();
        let boundary = repository
            .commit(&CommitRequest {
                branch: "main".into(),
                transaction: transaction(1),
                expected_head: None,
                changes: vec![
                    Change {
                        element: element(1),
                        expected: None,
                        value: Some(b"base".to_vec()),
                    },
                    Change {
                        element: element(2),
                        expected: None,
                        value: Some(b"retained untouched payload".to_vec()),
                    },
                ],
                message: "Boundary".into(),
            })
            .unwrap()
            .revision;
        let original = repository
            .commit(&CommitRequest {
                branch: "main".into(),
                transaction: transaction(2),
                expected_head: Some(boundary),
                changes: vec![Change {
                    element: element(1),
                    expected: Some(Repository::blob_id(b"base")),
                    value: Some(b"original".to_vec()),
                }],
                message: "Original selected transition".into(),
            })
            .unwrap()
            .revision;
        repository
            .upgrade_merge_dag(MaintenanceLimits::default())
            .unwrap();
        repository
            .upgrade_ref_events(MaintenanceLimits::default())
            .unwrap();
        let operation = RebaseOperationId::from_bytes([82; 16]);
        let sources = vec![original];
        let plan = RebasePlan {
            project: repository.project(),
            operation,
            adapter_profile: 1,
            native_codec: 2,
            projection: 1,
            replay_mode: RebaseMode::LinearSource,
            source: "main".into(),
            original_tip: original,
            boundary,
            onto: RefOnto::PinnedRevision { revision: boundary },
            candidate: "candidate".into(),
            archive: "archive".into(),
            workspace: "workspace".into(),
            selected_range_commitment: rebase_data::range_commitment(
                repository.project(),
                operation,
                boundary,
                &sources,
            )
            .unwrap(),
            sources,
        };
        let genesis = {
            let prepared = repository
                .prepare_rebase_start(&plan, MaintenanceLimits::default())
                .unwrap();
            repository
                .start_rebase(&prepared, transaction(10))
                .unwrap()
                .revision
        };
        let chosen = {
            let prepared = repository
                .prepare_rebase_workspace(genesis, genesis, MaintenanceLimits::default())
                .unwrap();
            let decision = RebaseDecision {
                context: prepared
                    .step_context(ContentId::hash(b"opaque explicit replay context"))
                    .unwrap(),
                decision_profile: 1,
                payload: b"Retained generic changed-only result".to_vec(),
            };
            repository
                .record_rebase_decision(&prepared, &decision, transaction(11))
                .unwrap()
                .revision
        };
        let model = CommitRequest {
            branch: "candidate".into(),
            transaction: transaction(12),
            expected_head: Some(boundary),
            changes: vec![Change {
                element: element(1),
                expected: Some(Repository::blob_id(b"base")),
                value: Some(b"applied".to_vec()),
            }],
            message: "Actual normalized reapplied transition".into(),
        };
        let (model_receipt, completion) = {
            let prepared = repository
                .prepare_rebase_workspace(genesis, chosen, MaintenanceLimits::default())
                .unwrap();
            repository
                .apply_rebase_step(&prepared, &model, transaction(13))
                .unwrap()
        };
        repository.verify(MaintenanceLimits::default()).unwrap();
        Self {
            repository,
            path,
            genesis,
            chosen,
            model,
            model_receipt,
            completion,
            shared_blob: Repository::blob_id(b"retained untouched payload"),
            _directory: directory,
        }
    }
    fn witness(&self) -> Vec<u8> {
        fs::read(self.path.join(".gitb-storage/witness.json")).unwrap()
    }
}

#[test]
fn retained_applied_matching_fingerprint_wrong_tree_and_coherent_completion_cannot_ack() {
    let fixture = Fixture::new();
    let repository = &fixture.repository;
    let prepared = repository
        .prepare_rebase_workspace(
            fixture.genesis,
            fixture.chosen,
            MaintenanceLimits::default(),
        )
        .unwrap();
    let original = repository
        .bounded_revision(fixture.model_receipt.revision)
        .unwrap();
    let forged = Revision {
        root: None,
        ..original
    };
    let encoded = forged.encode();
    let forged_id = ContentId::hash(&encoded);
    assert_ne!(forged_id, fixture.model_receipt.revision);
    let mapping = prepared
        .mapping(MappingOutcome::Applied {
            result_revision: forged_id,
            model_transaction: fixture.model.transaction,
            request_commitment: forged.request,
        })
        .unwrap();
    let completion = rebase_request::mapping_completion_request(
        prepared.plan(),
        prepared.state(),
        fixture.chosen,
        prepared.decision().unwrap(),
        &mapping,
        transaction(13),
    )
    .unwrap();
    let fp = rebase_guarded::guarded_request_commitment(
        &context(&prepared, RebasePurpose::AppliedCompletion),
        &completion,
        repository.draft_limits(),
    )
    .unwrap();
    // Deliberately forge model, receipt and the whole typed completion together.
    // The ordinary recorder keeps the independent floor and all row counts
    // coherent; failure must come from exact Applied replay, not storage health.
    let write = repository.db.begin_write().unwrap();
    write
        .open_table(OBJECTS)
        .unwrap()
        .insert(forged_id.as_bytes().as_slice(), encoded.as_slice())
        .unwrap();
    let mut receipt = forged.request.as_bytes().to_vec();
    receipt.extend_from_slice(forged_id.as_bytes());
    write
        .open_table(TRANSACTIONS)
        .unwrap()
        .insert(
            fixture.model.transaction.as_bytes().as_slice(),
            receipt.as_slice(),
        )
        .unwrap();
    write
        .open_table(TRANSACTIONS)
        .unwrap()
        .remove(transaction(13).as_bytes().as_slice())
        .unwrap();
    write
        .open_table(REFS)
        .unwrap()
        .insert("candidate", forged_id.as_bytes().as_slice())
        .unwrap();
    write
        .open_table(REFS)
        .unwrap()
        .insert("workspace", fixture.chosen.as_bytes().as_slice())
        .unwrap();
    let forged_completion = repository
        .draft_in_transaction(&write, &completion, fp, &mut tree::EditBudget::default())
        .unwrap();
    assert_ne!(forged_completion.revision, fixture.completion.revision);
    write.commit().unwrap();
    repository.check_storage_health().unwrap();
    let before = fixture.witness();
    let error = repository
        .apply_rebase_step(&prepared, &fixture.model, transaction(13))
        .unwrap_err();
    assert!(
        matches!(error,Error::Integrity(ref message) if message == "applied rebase request is not its complete changed-only delta"),
        "{error}"
    );
    assert_eq!(fixture.witness(), before);
    assert_eq!(repository.head("candidate").unwrap(), Some(forged_id));
    assert_eq!(
        repository.head("workspace").unwrap(),
        Some(forged_completion.revision)
    );
}

#[test]
fn retained_applied_exact_retry_cannot_ignore_an_untouched_missing_model_blob() {
    let fixture = Fixture::new();
    let repository = &fixture.repository;
    let prepared = repository
        .prepare_rebase_workspace(
            fixture.genesis,
            fixture.chosen,
            MaintenanceLimits::default(),
        )
        .unwrap();
    let write = repository.db.begin_write().unwrap();
    assert!(
        write
            .open_table(OBJECTS)
            .unwrap()
            .remove(fixture.shared_blob.as_bytes().as_slice())
            .unwrap()
            .is_some()
    );
    write.commit().unwrap();
    repository.check_storage_health().unwrap();
    let before = fixture.witness();
    let error = repository
        .apply_rebase_step(&prepared, &fixture.model, transaction(13))
        .unwrap_err();
    assert!(
        matches!(error,Error::Missing(id) if id==fixture.shared_blob),
        "{error}"
    );
    assert_eq!(fixture.witness(), before);
    assert_eq!(
        repository.head("candidate").unwrap(),
        Some(fixture.model_receipt.revision)
    );
    assert_eq!(
        repository.head("workspace").unwrap(),
        Some(fixture.completion.revision)
    );
}
