// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Read-only retained-batch outcomes must not become implicit fresh publication.
use super::*;
use crate::{
    NativeSnapshot,
    repository::{ImportRequest, import_snapshot},
};
use bimv_core::MaintenanceLimits;
use std::{cell::Cell, path::PathBuf};

struct Fixture {
    repo: Repository,
    base: ContentId,
    path: PathBuf,
    _directory: tempfile::TempDir,
}
impl Fixture {
    fn new(dirty: bool) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("repo");
        let mut repo = Repository::create(&path, ProjectId::from_bytes([184; 16])).unwrap();
        let mut snapshot = NativeSnapshot {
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
        if dirty {
            snapshot.records.insert(RecordKey::Journal(7), vec![]);
        }
        let base = import_snapshot(
            &mut repo,
            &snapshot,
            &ImportRequest {
                branch: "main".into(),
                transaction: TransactionId::from_bytes([1; 16]),
                expected_head: None,
                message: "Retained native receipt fixture".into(),
            },
            AdapterLimits::default(),
        )
        .unwrap()
        .revision
        .unwrap();
        Self {
            repo,
            base,
            path,
            _directory: directory,
        }
    }
    fn open(&self) -> NativeEditSession<'_> {
        NativeEditSession::open(
            &self.repo,
            "main".into(),
            self.base,
            SessionLimits::default(),
        )
        .unwrap()
    }
    fn evidence(&self) -> (Vec<u8>, Vec<u8>) {
        let mut bytes = Vec::new();
        self.repo
            .write_backup(&mut bytes, MaintenanceLimits::default())
            .unwrap();
        (
            bytes,
            std::fs::read(self.path.join(".bimv-storage/witness.json")).unwrap(),
        )
    }
}
fn batch(session: &NativeEditSession<'_>, transaction: u8, value: u8) -> NativeBatch {
    let key = RecordKey::Meta("extension".into());
    NativeBatch {
        projection: 1,
        native_version: 2,
        project: session.current.project,
        branch: "main".into(),
        expected_head: session.current.revision,
        transaction: TransactionId::from_bytes([transaction; 16]),
        message: format!("Exact retained native save {transaction}"),
        changes: vec![NativeRecordChange {
            expected_record: session
                .read_record(&key, 1024)
                .unwrap()
                .map(|value| value.expected_record),
            key,
            replacement: Some(vec![value]),
        }],
    }
}
fn failed<T>(result: Result<T>) -> Error {
    match result {
        Ok(_) => panic!("lookup must refuse invalid retained evidence"),
        Err(error) => error,
    }
}

#[test]
fn missing_receipt_is_read_only_even_when_the_original_head_is_writable() {
    let f = Fixture::new(false);
    let mut session = f.open();
    let prepared = session.prepare(batch(&session, 2, 2)).unwrap();
    let before = f.evidence();
    let pending = session.pending().unwrap();
    let baseline = session.current;
    let evidence = session.evidence;
    assert!(session.retained_receipt(&prepared).unwrap().is_none());
    assert_eq!(f.repo.head("main").unwrap(), Some(f.base));
    assert_eq!(session.pending().unwrap(), pending);
    assert_eq!(session.current, baseline);
    assert_eq!(session.evidence, evidence);
    assert_eq!(f.evidence(), before);
    // The later actual fresh path still invokes its guard. Receipt lookup does
    // not call it, acknowledge missing work, or secretly consume preparation.
    let calls = Cell::new(0);
    assert!(matches!(
        failed(session.commit_observed(&prepared, || {
            calls.set(calls.get() + 1);
            Err(Error::Invalid("fresh guard refused"))
        })),
        Error::Invalid("fresh guard refused")
    ));
    assert_eq!(calls.get(), 1);
    assert_eq!(f.evidence(), before);
    assert!(session.retained_receipt(&prepared).unwrap().is_none());
}

#[test]
fn historical_success_preserves_newer_cursor_private_evidence_and_pending_usage() {
    let f = Fixture::new(false);
    let mut session = f.open();
    let first = session.prepare(batch(&session, 2, 2)).unwrap();
    let original = session.commit(&first).unwrap().receipt.revision;
    let second = session.prepare(batch(&session, 3, 3)).unwrap();
    let latest = session.commit(&second).unwrap().receipt.revision;
    let before = f.evidence();
    let pending = session.pending().unwrap();
    let baseline = session.current;
    let evidence = session.evidence;
    let receipt = session.retained_receipt(&first).unwrap().unwrap();
    assert_eq!(receipt.receipt.revision, original);
    assert!(receipt.receipt.replayed);
    assert_eq!(receipt.receipt.attribution, "unattributed-draft");
    assert_eq!(receipt.session_revision, latest);
    assert_eq!(receipt.work, first.work);
    assert_eq!(session.current, baseline);
    assert_eq!(session.evidence, evidence);
    assert_eq!(session.pending().unwrap(), pending);
    let again = session
        .commit_observed(&first, || {
            panic!("retained lookup must precede fresh callbacks")
        })
        .unwrap();
    assert_eq!(again.receipt.revision, original);
    assert_eq!(session.current, baseline);
    assert_eq!(f.evidence(), before);
}

#[test]
fn foreign_session_cannot_query_a_private_batch_even_with_identical_public_context() {
    let f = Fixture::new(false);
    let session = f.open();
    let foreign = f.open();
    let prepared = session.prepare(batch(&session, 2, 2)).unwrap();
    f.repo
        .commit_in_local_draft_capabilities(&prepared.request, session.owner.capabilities())
        .unwrap();
    let before = f.evidence();
    let pending = foreign.pending().unwrap();
    assert!(matches!(
        failed(foreign.retained_receipt(&prepared)),
        Error::Invalid("prepared operation belongs to another native session")
    ));
    assert!(!foreign.owner.is_retired());
    assert_eq!(foreign.pending().unwrap(), pending);
    assert_eq!(foreign.current.revision, f.base);
    assert_eq!(f.evidence(), before);
    assert!(session.retained_receipt(&prepared).unwrap().is_some());
}

#[test]
fn conflicting_transaction_is_an_error_not_a_miss_or_session_retirement() {
    let f = Fixture::new(false);
    let session = f.open();
    let original = session.prepare(batch(&session, 2, 2)).unwrap();
    let different = session.prepare(batch(&session, 2, 3)).unwrap();
    let written = f
        .repo
        .commit_in_local_draft_capabilities(&original.request, session.owner.capabilities())
        .unwrap();
    let before = f.evidence();
    let pending = session.pending().unwrap();
    assert!(matches!(
        failed(session.retained_receipt(&different)),
        Error::Core(bimv_core::Error::TransactionReused)
    ));
    assert!(!session.owner.is_retired());
    assert_eq!(session.pending().unwrap(), pending);
    assert_eq!(
        session
            .retained_receipt(&original)
            .unwrap()
            .unwrap()
            .receipt
            .revision,
        written.revision
    );
    assert_eq!(session.current.revision, f.base);
    assert_eq!(f.evidence(), before);
}

#[test]
fn changed_full_capability_refuses_hits_and_misses_and_retires_the_owner() {
    for retained in [false, true] {
        let f = Fixture::new(false);
        let session = f.open();
        let prepared = session.prepare(batch(&session, 2, 2)).unwrap();
        if retained {
            f.repo
                .commit_in_local_draft_capabilities(&prepared.request, session.owner.capabilities())
                .unwrap();
        }
        let baseline = session.current;
        let evidence = session.evidence;
        let pending = session.pending().unwrap();
        f.repo
            .upgrade_merge_dag(MaintenanceLimits::default())
            .unwrap();
        let before = f.evidence();
        let error = failed(session.retained_receipt(&prepared));
        assert!(error.to_string().contains("capability changed"), "{error}");
        assert!(session.owner.is_retired());
        assert_eq!(session.current, baseline);
        assert_eq!(session.evidence, evidence);
        assert_eq!(session.pending().unwrap(), pending);
        assert_eq!(f.evidence(), before);
    }
}

#[test]
fn missing_live_witness_is_never_reported_as_a_hit_or_missing_receipt() {
    for retained in [false, true] {
        let f = Fixture::new(false);
        let session = f.open();
        let prepared = session.prepare(batch(&session, 2, 2)).unwrap();
        if retained {
            f.repo
                .commit_in_local_draft_capabilities(&prepared.request, session.owner.capabilities())
                .unwrap();
        }
        let baseline = session.current;
        let pending = session.pending().unwrap();
        let database = std::fs::read(f.path.join("repository.redb")).unwrap();
        let witness_path = f.path.join(".bimv-storage/witness.json");
        let witness = std::fs::read(&witness_path).unwrap();
        std::fs::remove_file(&witness_path).unwrap();
        assert!(matches!(
            failed(session.retained_receipt(&prepared)),
            Error::Core(_)
        ));
        assert!(session.owner.is_retired());
        assert_eq!(session.current, baseline);
        assert_eq!(session.pending().unwrap(), pending);
        assert_eq!(
            std::fs::read(f.path.join("repository.redb")).unwrap(),
            database
        );
        assert!(!witness_path.exists());
        std::fs::write(&witness_path, &witness).unwrap();
        assert!(
            session.retained_receipt(&prepared).is_err(),
            "restoring a fixture witness does not revive a retired owner"
        );
        assert_eq!(std::fs::read(&witness_path).unwrap(), witness);
    }
}

#[test]
fn ordinary_dirty_native_archive_lookup_keeps_existing_native_scope() {
    let f = Fixture::new(true);
    let mut session = f.open();
    assert!(!session.evidence.clean.is_clean());
    let prepared = session.prepare(batch(&session, 2, 2)).unwrap();
    assert!(!prepared.next_clean.is_clean());
    assert!(session.retained_receipt(&prepared).unwrap().is_none());
    let written = session.commit(&prepared).unwrap().receipt.revision;
    let before = f.evidence();
    let pending = session.pending().unwrap();
    let receipt = session.retained_receipt(&prepared).unwrap().unwrap();
    assert_eq!(receipt.receipt.revision, written);
    assert_eq!(receipt.session_revision, written);
    assert!(!session.evidence.clean.is_clean());
    assert_eq!(session.pending().unwrap(), pending);
    assert_eq!(f.evidence(), before);
}

#[test]
fn genuine_header_receipt_with_wrong_root_or_missing_written_blob_cannot_be_acknowledged() {
    use redb::ReadableTable;
    for missing_blob in [false, true] {
        let f = Fixture::new(false);
        let (result, written_blob) = {
            let session = f.open();
            let prepared = session.prepare(batch(&session, 2, 2)).unwrap();
            let written_blob =
                Repository::blob_id(prepared.request.changes[0].value.as_ref().unwrap());
            let result = f
                .repo
                .commit_in_local_draft_capabilities(&prepared.request, session.owner.capabilities())
                .unwrap()
                .revision;
            (result, written_blob)
        };
        drop(f.repo);
        // This deliberately weak test fixture follows existing adapter
        // adversarial tests. It is legacy/read-only, not a protected store
        // that acknowledges coherent corruption or manufactures a new floor.
        let database = redb::Database::open(f.path.join("repository.redb")).unwrap();
        let write = database.begin_write().unwrap();
        let objects = redb::TableDefinition::<&[u8], &[u8]>::new("objects");
        let transactions = redb::TableDefinition::<&[u8], &[u8]>::new("transactions");
        let claimed = if missing_blob {
            assert!(
                write
                    .open_table(objects)
                    .unwrap()
                    .remove(written_blob.as_bytes().as_slice())
                    .unwrap()
                    .is_some()
            );
            result
        } else {
            let mut bytes = write
                .open_table(objects)
                .unwrap()
                .get(result.as_bytes().as_slice())
                .unwrap()
                .unwrap()
                .value()
                .to_vec();
            assert_eq!(&bytes[..4], b"GB\x01\x02");
            // Parent is present: fixed36 + parent(tag+32) then root(tag+32).
            assert_eq!(bytes[36], 1);
            assert_eq!(bytes[69], 1);
            bytes[69] = 0;
            bytes.drain(70..102);
            let forged = ContentId::hash(&bytes);
            write
                .open_table(objects)
                .unwrap()
                .insert(forged.as_bytes().as_slice(), bytes.as_slice())
                .unwrap();
            let mut receipt = write
                .open_table(transactions)
                .unwrap()
                .get(TransactionId::from_bytes([2; 16]).as_bytes().as_slice())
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
                    TransactionId::from_bytes([2; 16]).as_bytes().as_slice(),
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
        std::fs::remove_dir_all(f.path.join(".bimv-storage")).unwrap();
        assert_eq!(
            Repository::storage_status(&f.path).unwrap().state,
            "legacy_read_only"
        );
        let repository = Repository::open(&f.path).unwrap();
        let session =
            NativeEditSession::open(&repository, "main".into(), f.base, SessionLimits::default())
                .unwrap();
        let prepared = session.prepare(batch(&session, 2, 2)).unwrap();
        // Header, exact fingerprint and Tx all match. This proves the adapter
        // must invoke real transition verification rather than trust that row.
        let header = repository
            .retained_draft_receipt_capabilities(&prepared.request, session.owner.capabilities())
            .unwrap()
            .unwrap();
        assert_eq!(header.revision, claimed);
        let before = std::fs::read(f.path.join("repository.redb")).unwrap();
        let pending = session.pending().unwrap();
        let error = failed(session.retained_receipt(&prepared));
        if missing_blob {
            assert!(matches!(error,Error::Core(bimv_core::Error::Missing(id)) if id==written_blob));
        } else {
            assert!(
                matches!(error, Error::Core(bimv_core::Error::Integrity(_))),
                "{error}"
            );
        }
        assert!(session.owner.is_retired());
        assert_eq!(session.current.revision, f.base);
        assert_eq!(session.pending().unwrap(), pending);
        assert_eq!(
            std::fs::read(f.path.join("repository.redb")).unwrap(),
            before
        );
        assert!(session.retained_receipt(&prepared).is_err());
    }
}
