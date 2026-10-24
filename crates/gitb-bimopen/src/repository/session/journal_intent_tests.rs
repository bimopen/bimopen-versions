// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Private retained native-intent proof boundaries.
//! Retained intent lookup must prove the stored transition without publishing.
use super::*;
use crate::{
    AdapterLimits, NativeSnapshot, RecordKey,
    repository::session::{NativeRecordChange, SessionLimits},
    repository::{ImportRequest, import_snapshot},
};
use gitb_core::{MaintenanceLimits, ProjectId};
use std::{mem::size_of, path::PathBuf};

struct Fixture {
    repo: gitb_core::Repository,
    base: ContentId,
    path: PathBuf,
    _directory: tempfile::TempDir,
}
impl Fixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("repo");
        let mut repo =
            gitb_core::Repository::create(&path, ProjectId::from_bytes([186; 16])).unwrap();
        let snapshot = NativeSnapshot {
            records: [
                (RecordKey::Meta("format".into()), b"bimopen".to_vec()),
                (
                    RecordKey::Meta("version".into()),
                    2u32.to_le_bytes().to_vec(),
                ),
                (RecordKey::Meta("header".into()), vec![0x80]),
                (RecordKey::Meta("extension".into()), vec![1]),
                (RecordKey::Element(7), vec![1, 0x81, 0xa2, b'i', b'd', 7]),
            ]
            .into(),
        };
        let base = import_snapshot(
            &mut repo,
            &snapshot,
            &ImportRequest {
                branch: "main".into(),
                transaction: TransactionId::from_bytes([1; 16]),
                expected_head: None,
                message: "Read-only native intent fixture".into(),
            },
            AdapterLimits::default(),
        )
        .unwrap()
        .revision
        .unwrap();
        let caps = repo.local_draft_capabilities().unwrap();
        repo.create_branch_in_local_draft_capabilities("save-journal", None, caps)
            .unwrap();
        Self {
            repo,
            base,
            path,
            _directory: directory,
        }
    }
    fn open(&self) -> NativeEditSession<'_> {
        self.open_with_limits(SessionLimits::default())
    }
    fn open_with_limits(&self, limits: SessionLimits) -> NativeEditSession<'_> {
        NativeEditSession::open(&self.repo, "main".into(), self.base, limits).unwrap()
    }
    fn evidence(&self) -> (Vec<u8>, Vec<u8>) {
        let mut backup = Vec::new();
        self.repo
            .write_backup(&mut backup, MaintenanceLimits::default())
            .unwrap();
        (
            backup,
            std::fs::read(self.path.join(".gitb-storage/witness.json")).unwrap(),
        )
    }
}
fn batch(session: &NativeEditSession<'_>) -> NativeBatch {
    let key = RecordKey::Meta("extension".into());
    NativeBatch {
        projection: 1,
        native_version: 2,
        project: session.current.project,
        branch: "main".into(),
        expected_head: session.current.revision,
        transaction: TransactionId::from_bytes([2; 16]),
        message: "Exact native intent payload".into(),
        changes: vec![NativeRecordChange {
            expected_record: session
                .read_record(&key, 1024)
                .unwrap()
                .map(|record| record.expected_record),
            key,
            replacement: Some(vec![2]),
        }],
    }
}
fn prepare(session: &NativeEditSession<'_>) -> (PreparedNativeBatch, PreparedJournal) {
    let prepared = session.prepare(batch(session)).unwrap();
    let journal = session
        .prepare_journal(
            &prepared,
            &batch(session),
            JournalPlan {
                branch: "save-journal".into(),
                intent_transaction: TransactionId::from_bytes([20; 16]),
                completion_transaction: TransactionId::from_bytes([21; 16]),
                consumer: [22; 16],
                generation: 23,
            },
            JournalLimits {
                max_envelope_bytes: 1 << 20,
                max_staging_bytes: 8 << 20,
            },
        )
        .unwrap();
    (prepared, journal)
}
fn failed<T>(result: Result<T>) -> Error {
    match result {
        Ok(_) => panic!("invalid retained intent must be refused"),
        Err(error) => error,
    }
}

#[test]
fn writable_empty_lane_miss_does_not_admit_intent_or_model_or_retain_a_lease() {
    let f = Fixture::new();
    let session = f.open();
    let (prepared, journal) = prepare(&session);
    let before = f.evidence();
    let pending = session.pending().unwrap();
    let current = session.current;
    let evidence = session.evidence;
    for _ in 0..2 {
        assert!(
            session
                .retained_journal_intent(&prepared, &journal)
                .unwrap()
                .is_none()
        );
        assert_eq!(session.pending().unwrap(), pending);
        assert_eq!(session.current, current);
        assert_eq!(session.evidence, evidence);
        assert_eq!(f.evidence(), before);
    }
    assert_eq!(f.repo.head("main").unwrap(), Some(f.base));
    assert_eq!(f.repo.head("save-journal").unwrap(), None);
    assert!(
        f.repo
            .retained_draft_receipt_capabilities(&journal.stage, session.owner.capabilities())
            .unwrap()
            .is_none()
    );
    assert!(
        f.repo
            .retained_draft_receipt_capabilities(&prepared.request, session.owner.capabilities())
            .unwrap()
            .is_none()
    );
    // Only this explicit admission may publish the missing intent. The earlier
    // lookups were performed on a writable lane and still never fell through.
    let admitted = session.admit_journal(&prepared, &journal).unwrap();
    assert_eq!(
        f.repo.head("save-journal").unwrap(),
        Some(admitted.intent_revision())
    );
    assert_eq!(f.repo.head("main").unwrap(), Some(f.base));
}

#[test]
fn actual_historical_stage_after_both_heads_advance_returns_only_a_fixed_owned_proof_lease() {
    let f = Fixture::new();
    let mut session = f.open();
    let (prepared, journal) = prepare(&session);
    let original = session.admit_journal(&prepared, &journal).unwrap();
    let original_revision = original.intent_revision();
    drop(original);
    let model = session.commit(&prepared).unwrap().receipt.revision;
    let later = f
        .repo
        .commit_in_local_draft_capabilities(
            &CommitRequest {
                branch: "save-journal".into(),
                transaction: TransactionId::from_bytes([30; 16]),
                expected_head: Some(original_revision),
                changes: vec![Change {
                    element: ElementId::from_bytes([31; 16]),
                    expected: None,
                    value: Some(b"later independent lane row".to_vec()),
                }],
                message: "Advance journal after retained intent".into(),
            },
            session.owner.capabilities(),
        )
        .unwrap();
    let before = f.evidence();
    let pending = session.pending().unwrap();
    let current = session.current;
    let evidence = session.evidence;
    let retained = session
        .retained_journal_intent(&prepared, &journal)
        .unwrap()
        .unwrap();
    assert_eq!(retained.intent_revision(), original_revision);
    assert_eq!(retained.consumer(), [22; 16]);
    assert_eq!(retained.generation(), 23);
    let held = session.pending().unwrap();
    assert_eq!(held.batches, pending.batches + 1);
    assert_eq!(
        held.bytes,
        pending.bytes + size_of::<VerifiedJournalIntent>()
    );
    assert_eq!(session.current, current);
    assert_eq!(session.evidence, evidence);
    assert_eq!(session.current.revision, model);
    assert_eq!(f.repo.head("save-journal").unwrap(), Some(later.revision));
    assert_eq!(f.evidence(), before);
    drop(retained);
    assert_eq!(session.pending().unwrap(), pending);
    assert_eq!(f.evidence(), before);
}

#[test]
fn held_fixed_proof_exhausts_shared_ledger_without_leaking_or_retiring_on_refusal() {
    let f = Fixture::new();
    let session = f.open_with_limits(SessionLimits {
        max_pending_batches: 3,
        ..SessionLimits::default()
    });
    let (prepared, journal) = prepare(&session);
    let admitted = session.admit_journal(&prepared, &journal).unwrap();
    let revision = admitted.intent_revision();
    drop(admitted);
    let original = session.pending().unwrap();
    assert_eq!(original.batches, 2);
    let retained = session
        .retained_journal_intent(&prepared, &journal)
        .unwrap()
        .unwrap();
    let held = session.pending().unwrap();
    let before = f.evidence();
    assert!(matches!(
        failed(session.retained_journal_intent(&prepared, &journal)),
        Error::Limit(_)
    ));
    assert!(!session.owner.is_retired());
    assert_eq!(session.pending().unwrap(), held);
    assert_eq!(f.evidence(), before);
    assert_eq!(retained.intent_revision(), revision);
    drop(retained);
    assert_eq!(session.pending().unwrap(), original);
    let retry = session
        .retained_journal_intent(&prepared, &journal)
        .unwrap()
        .unwrap();
    assert_eq!(retry.intent_revision(), revision);
    drop(retry);
    assert_eq!(session.pending().unwrap(), original);
}

#[test]
fn identical_public_context_cannot_substitute_another_sessions_private_preparation() {
    let f = Fixture::new();
    let session = f.open();
    let foreign = f.open();
    let (prepared, journal) = prepare(&session);
    let intent = session.admit_journal(&prepared, &journal).unwrap();
    let (foreign_prepared, foreign_journal) = prepare(&foreign);
    let before = f.evidence();
    let pending = foreign.pending().unwrap();
    assert!(
        foreign
            .retained_journal_intent(&prepared, &journal)
            .is_err()
    );
    assert!(
        foreign
            .retained_journal_intent(&foreign_prepared, &journal)
            .is_err()
    );
    assert!(
        foreign
            .retained_journal_intent(&prepared, &foreign_journal)
            .is_err()
    );
    assert_eq!(foreign.pending().unwrap(), pending);
    assert!(!foreign.owner.is_retired());
    assert_eq!(f.evidence(), before);
    // Re-preparation on the correct owner may prove the identical real stage;
    // public context equality alone never imported the other owner's token.
    let own = foreign
        .retained_journal_intent(&foreign_prepared, &foreign_journal)
        .unwrap()
        .unwrap();
    assert_eq!(own.intent_revision(), intent.intent_revision());
}

#[test]
fn conflicting_intent_transaction_is_not_a_miss_and_never_publishes_a_replacement() {
    let f = Fixture::new();
    let session = f.open();
    let (prepared, journal) = prepare(&session);
    f.repo
        .create_branch_in_local_draft_capabilities("unrelated", None, session.owner.capabilities())
        .unwrap();
    let occupied = f
        .repo
        .commit_in_local_draft_capabilities(
            &CommitRequest {
                branch: "unrelated".into(),
                transaction: journal.plan.intent_transaction,
                expected_head: None,
                changes: vec![Change {
                    element: ElementId::from_bytes([32; 16]),
                    expected: None,
                    value: Some(b"unrelated retained operation".to_vec()),
                }],
                message: "Different intent transaction context".into(),
            },
            session.owner.capabilities(),
        )
        .unwrap();
    let before = f.evidence();
    let pending = session.pending().unwrap();
    let error = failed(session.retained_journal_intent(&prepared, &journal));
    assert!(matches!(
        error,
        Error::Core(gitb_core::Error::TransactionReused)
    ));
    assert!(!session.owner.is_retired());
    assert_eq!(session.pending().unwrap(), pending);
    assert_eq!(f.repo.head("save-journal").unwrap(), None);
    assert_eq!(f.repo.head("unrelated").unwrap(), Some(occupied.revision));
    assert_eq!(f.evidence(), before);
}

#[test]
fn full_capability_change_refuses_both_stored_and_missing_intents_and_retires_owner() {
    for retained in [false, true] {
        let f = Fixture::new();
        let session = f.open();
        let (prepared, journal) = prepare(&session);
        if retained {
            drop(session.admit_journal(&prepared, &journal).unwrap());
        }
        f.repo
            .upgrade_merge_dag(MaintenanceLimits::default())
            .unwrap();
        let before = f.evidence();
        let pending = session.pending().unwrap();
        let current = session.current;
        assert!(
            session
                .retained_journal_intent(&prepared, &journal)
                .is_err()
        );
        assert!(session.owner.is_retired());
        assert_eq!(session.pending().unwrap(), pending);
        assert_eq!(session.current, current);
        assert_eq!(f.evidence(), before);
    }
}

#[test]
fn removed_witness_refuses_hits_and_misses_without_repair_or_a_retained_lease() {
    for retained in [false, true] {
        let f = Fixture::new();
        let session = f.open();
        let (prepared, journal) = prepare(&session);
        if retained {
            drop(session.admit_journal(&prepared, &journal).unwrap());
        }
        let witness_path = f.path.join(".gitb-storage/witness.json");
        let witness = std::fs::read(&witness_path).unwrap();
        let database = std::fs::read(f.path.join("repository.redb")).unwrap();
        std::fs::remove_file(&witness_path).unwrap();
        let pending = session.pending().unwrap();
        assert!(
            session
                .retained_journal_intent(&prepared, &journal)
                .is_err()
        );
        assert!(session.owner.is_retired());
        assert_eq!(session.pending().unwrap(), pending);
        assert_eq!(
            std::fs::read(f.path.join("repository.redb")).unwrap(),
            database
        );
        assert!(!witness_path.exists());
        std::fs::write(&witness_path, &witness).unwrap();
        assert!(
            session
                .retained_journal_intent(&prepared, &journal)
                .is_err()
        );
        assert_eq!(std::fs::read(&witness_path).unwrap(), witness);
    }
}

fn corrupt_stage(missing_blob: bool) {
    use redb::ReadableTable;
    let f = Fixture::new();
    let (stage, pending_blob) = {
        let session = f.open();
        let (prepared, journal) = prepare(&session);
        let admitted = session.admit_journal(&prepared, &journal).unwrap();
        (
            admitted.intent_revision(),
            gitb_core::Repository::blob_id(journal.envelope()),
        )
    };
    drop(f.repo);
    // This explicitly weak legacy/read-only fixture tests intrinsic transition
    // proof. It does not manufacture a protected floor or qualify protected
    // corruption detection, repair, process interruption or physical power loss.
    let database = redb::Database::open(f.path.join("repository.redb")).unwrap();
    let write = database.begin_write().unwrap();
    let objects = redb::TableDefinition::<&[u8], &[u8]>::new("objects");
    let transactions = redb::TableDefinition::<&[u8], &[u8]>::new("transactions");
    let claimed = if missing_blob {
        assert!(
            write
                .open_table(objects)
                .unwrap()
                .remove(pending_blob.as_bytes().as_slice())
                .unwrap()
                .is_some()
        );
        stage
    } else {
        let mut bytes = write
            .open_table(objects)
            .unwrap()
            .get(stage.as_bytes().as_slice())
            .unwrap()
            .unwrap()
            .value()
            .to_vec();
        assert_eq!(&bytes[..4], b"GB\x01\x02");
        // A genuine intent is a genesis revision: parentNone at36, then root.
        assert_eq!(bytes[36], 0);
        assert_eq!(bytes[37], 1);
        bytes[37] = 0;
        bytes.drain(38..70);
        let forged = ContentId::hash(&bytes);
        write
            .open_table(objects)
            .unwrap()
            .insert(forged.as_bytes().as_slice(), bytes.as_slice())
            .unwrap();
        let mut receipt = write
            .open_table(transactions)
            .unwrap()
            .get(TransactionId::from_bytes([20; 16]).as_bytes().as_slice())
            .unwrap()
            .unwrap()
            .value()
            .to_vec();
        assert_eq!(receipt.len(), 64);
        receipt[32..].copy_from_slice(forged.as_bytes());
        write
            .open_table(transactions)
            .unwrap()
            .insert(
                TransactionId::from_bytes([20; 16]).as_bytes().as_slice(),
                receipt.as_slice(),
            )
            .unwrap();
        forged
    };
    write
        .open_table(redb::TableDefinition::<&str, &[u8]>::new("metadata"))
        .unwrap()
        .remove("storage")
        .unwrap();
    write.commit().unwrap();
    drop(database);
    std::fs::remove_dir_all(f.path.join(".gitb-storage")).unwrap();
    assert_eq!(
        gitb_core::Repository::storage_status(&f.path)
            .unwrap()
            .state,
        "legacy_read_only"
    );
    let repo = gitb_core::Repository::open(&f.path).unwrap();
    let session =
        NativeEditSession::open(&repo, "main".into(), f.base, SessionLimits::default()).unwrap();
    let (prepared, journal) = prepare(&session);
    // Exact transaction/fingerprint/header context passes. The new factory
    // must still prove the real result tree before minting any private token.
    let header = repo
        .retained_draft_receipt_capabilities(&journal.stage, session.owner.capabilities())
        .unwrap()
        .unwrap();
    assert_eq!(header.revision, claimed);
    let pending = session.pending().unwrap();
    let current = session.current;
    let before = std::fs::read(f.path.join("repository.redb")).unwrap();
    let error = failed(session.retained_journal_intent(&prepared, &journal));
    if missing_blob {
        assert!(matches!(error, Error::Core(gitb_core::Error::Missing(id)) if id == pending_blob));
    } else {
        assert!(
            matches!(error, Error::Core(gitb_core::Error::Integrity(_))),
            "{error}"
        );
    }
    assert!(session.owner.is_retired());
    assert_eq!(session.pending().unwrap(), pending);
    assert_eq!(session.current, current);
    assert_eq!(
        std::fs::read(f.path.join("repository.redb")).unwrap(),
        before
    );
    assert!(
        session
            .retained_journal_intent(&prepared, &journal)
            .is_err()
    );
}

#[test]
fn matching_stage_header_with_forged_genesis_result_root_cannot_mint_private_intent() {
    corrupt_stage(false);
}

#[test]
fn matching_stage_header_with_missing_pending_blob_cannot_mint_private_intent() {
    corrupt_stage(true);
}
