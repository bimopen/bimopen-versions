// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Private paired native-save boundaries; generic receipt headers are not proofs.
use super::*;
use crate::{
    NativeSnapshot,
    repository::{ImportRequest, import_snapshot},
};
use gitb_core::MaintenanceLimits;
use journal::{JournalLimits, JournalPlan, PreparedJournal, VerifiedJournalIntent};
use std::{cell::Cell, path::PathBuf};

struct Fixture {
    repo: Repository,
    base: ContentId,
    path: PathBuf,
    _directory: tempfile::TempDir,
}
impl Fixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("repo");
        let mut repo = Repository::create(&path, ProjectId::from_bytes([185; 16])).unwrap();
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
                message: "Paired native journal fixture".into(),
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
        NativeEditSession::open(
            &self.repo,
            "main".into(),
            self.base,
            SessionLimits::default(),
        )
        .unwrap()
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
fn batch(session: &NativeEditSession<'_>, transaction: u8, value: u8) -> NativeBatch {
    let key = RecordKey::Meta("extension".into());
    NativeBatch {
        projection: 1,
        native_version: 2,
        project: session.current.project,
        branch: "main".into(),
        expected_head: session.current.revision,
        transaction: TransactionId::from_bytes([transaction; 16]),
        message: format!("Paired native save {transaction}"),
        changes: vec![NativeRecordChange {
            expected_record: session
                .read_record(&key, 1024)
                .unwrap()
                .map(|record| record.expected_record),
            key,
            replacement: Some(vec![value]),
        }],
    }
}
fn prepare(
    session: &NativeEditSession<'_>,
) -> (PreparedNativeBatch, PreparedJournal, VerifiedJournalIntent) {
    let prepared = session.prepare(batch(session, 2, 2)).unwrap();
    let journal = session
        .prepare_journal(
            &prepared,
            &batch(session, 2, 2),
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
    let intent = session.admit_journal(&prepared, &journal).unwrap();
    (prepared, journal, intent)
}
fn failed<T>(result: Result<T>) -> Error {
    match result {
        Ok(_) => panic!("invalid paired outcome must be refused"),
        Err(error) => error,
    }
}

#[test]
fn exact_pair_retained_between_lookup_and_writer_is_verified_without_cursor_advance() {
    let f = Fixture::new();
    let mut session = f.open();
    let (prepared, journal, intent) = prepare(&session);
    let baseline = session.current;
    let evidence = session.evidence;
    let pending = session.pending().unwrap();
    let calls = Cell::new(0);
    let competing = std::cell::RefCell::new(None);
    let completion =
        journal::completion_request(&journal, &intent, ContentId::from_bytes([0; 32])).unwrap();
    let caps = session.owner.capabilities();
    let result = session
        .commit_with_journal_observed(&prepared, &journal, &intent, || {
            calls.set(calls.get() + 1);
            let mut completion = completion;
            let pair = f
                .repo
                .commit_pair_in_local_draft_capabilities(&prepared.request, caps, move |revision| {
                    journal::stamp_model(&mut completion, revision);
                    Ok(completion)
                })
                .unwrap();
            assert!(!pair.0.replayed && !pair.1.replayed);
            *competing.borrow_mut() = Some((pair.0.revision, pair.1.revision));
            Ok(())
        })
        .unwrap();
    assert_eq!(calls.get(), 1);
    assert!(result.model.receipt.replayed && result.journal.replayed);
    assert_eq!(
        Some((result.model.receipt.revision, result.journal.revision)),
        *competing.borrow()
    );
    assert_eq!(session.current, baseline);
    assert_eq!(session.evidence, evidence);
    assert_eq!(session.pending().unwrap(), pending);
    assert_eq!(result.model.session_revision, f.base);
    assert_eq!(
        f.repo.head("main").unwrap(),
        Some(result.model.receipt.revision)
    );
    assert_eq!(
        f.repo.head("save-journal").unwrap(),
        Some(result.journal.revision)
    );
    let before = f.evidence();
    let replay = session
        .commit_with_journal_observed(&prepared, &journal, &intent, || {
            panic!("historical pair must precede the fresh callback")
        })
        .unwrap();
    assert_eq!(replay.model.receipt.revision, result.model.receipt.revision);
    assert_eq!(session.current, baseline);
    assert_eq!(f.evidence(), before);
}

#[test]
fn refused_fresh_guard_publishes_neither_then_success_advances_once_and_old_retry_stays_old() {
    let f = Fixture::new();
    let mut session = f.open();
    let (prepared, journal, intent) = prepare(&session);
    let before = f.evidence();
    let baseline = session.current;
    let pending = session.pending().unwrap();
    assert!(matches!(
        failed(
            session.commit_with_journal_observed(&prepared, &journal, &intent, || Err(
                Error::Invalid("private fresh guard refused")
            ))
        ),
        Error::Invalid("private fresh guard refused")
    ));
    assert_eq!(session.current, baseline);
    assert_eq!(session.pending().unwrap(), pending);
    assert_eq!(f.evidence(), before);
    assert!(
        session
            .retained_journal_receipt(&prepared, &journal, &intent)
            .unwrap()
            .is_none()
    );
    let calls = Cell::new(0);
    let first = session
        .commit_with_journal_observed(&prepared, &journal, &intent, || {
            calls.set(calls.get() + 1);
            assert_eq!(f.repo.head("main").unwrap(), Some(f.base));
            Ok(())
        })
        .unwrap();
    assert_eq!(calls.get(), 1);
    assert!(!first.model.receipt.replayed && !first.journal.replayed);
    assert_eq!(session.current.revision, first.model.receipt.revision);
    assert_eq!(session.evidence.revision, first.model.receipt.revision);
    assert_eq!(session.evidence.clean, prepared.next_clean);
    let later = session.prepare(batch(&session, 3, 3)).unwrap();
    let latest = session.commit(&later).unwrap().receipt.revision;
    let current = session.current;
    let evidence = session.evidence;
    let pending = session.pending().unwrap();
    let before = f.evidence();
    let replay = session
        .commit_with_journal_observed(&prepared, &journal, &intent, || {
            panic!("old historical pair must never call a fresh guard")
        })
        .unwrap();
    assert_eq!(replay.model.receipt.revision, first.model.receipt.revision);
    assert_eq!(replay.journal.revision, first.journal.revision);
    assert_eq!(replay.model.session_revision, latest);
    assert_eq!(session.current, current);
    assert_eq!(session.evidence, evidence);
    assert_eq!(session.pending().unwrap(), pending);
    assert_eq!(f.evidence(), before);
}

#[test]
fn retained_model_without_completion_refuses_before_fresh_guard_and_never_advances() {
    let f = Fixture::new();
    let mut session = f.open();
    let (prepared, journal, intent) = prepare(&session);
    let model = f
        .repo
        .commit_in_local_draft_capabilities(&prepared.request, session.owner.capabilities())
        .unwrap();
    let current = session.current;
    let evidence = session.evidence;
    let pending = session.pending().unwrap();
    let before = f.evidence();
    let error = failed(
        session.commit_with_journal_observed(&prepared, &journal, &intent, || {
            panic!("partial retention must not reach the fresh writer")
        }),
    );
    assert!(matches!(
        error,
        Error::Invalid("native model retained without its exact journal outcome")
    ));
    assert!(!session.owner.is_retired());
    assert_eq!(session.current, current);
    assert_eq!(session.evidence, evidence);
    assert_eq!(session.pending().unwrap(), pending);
    assert_eq!(f.repo.head("main").unwrap(), Some(model.revision));
    assert_eq!(
        f.repo.head("save-journal").unwrap(),
        Some(intent.intent_revision())
    );
    assert_eq!(f.evidence(), before);
}

#[test]
fn completion_marker_without_model_is_a_miss_and_cannot_create_its_missing_model() {
    let f = Fixture::new();
    let mut session = f.open();
    let (prepared, journal, intent) = prepare(&session);
    // A generic writer can retain this structurally valid journal transition.
    // Its claimed model CID is not privately verified native success, and the
    // marker must never authorize creating or repairing the absent model.
    let claimed_model = ContentId::from_bytes([199; 32]);
    let completion = journal::completion_request(&journal, &intent, claimed_model).unwrap();
    let recorded = f
        .repo
        .commit_in_local_draft_capabilities(&completion, session.owner.capabilities())
        .unwrap();
    assert!(!recorded.replayed);
    let stored = f
        .repo
        .value(recorded.revision, completion.changes[0].element)
        .unwrap()
        .unwrap();
    assert_eq!(
        journal::decode_journal(&stored, JournalLimits::default())
            .unwrap()
            .model_revision,
        Some(claimed_model)
    );
    assert!(
        f.repo
            .retained_draft_receipt_capabilities(&prepared.request, session.owner.capabilities())
            .unwrap()
            .is_none()
    );
    let current = session.current;
    let evidence = session.evidence;
    let pending = session.pending().unwrap();
    let before = f.evidence();
    // None means specifically that no model receipt was observed, even though
    // a completion transaction demonstrably exists in this same repository.
    assert!(
        session
            .retained_journal_receipt(&prepared, &journal, &intent)
            .unwrap()
            .is_none()
    );
    assert_eq!(f.evidence(), before);
    let error = failed(session.commit_with_journal(&prepared, &journal, &intent));
    assert!(matches!(
        error,
        Error::Core(gitb_core::Error::TransactionReused)
    ));
    assert!(!session.owner.is_retired());
    assert_eq!(session.current, current);
    assert_eq!(session.evidence, evidence);
    assert_eq!(session.pending().unwrap(), pending);
    assert_eq!(f.repo.head("main").unwrap(), Some(f.base));
    assert_eq!(
        f.repo.head("save-journal").unwrap(),
        Some(recorded.revision)
    );
    assert!(
        f.repo
            .retained_draft_receipt_capabilities(&prepared.request, session.owner.capabilities())
            .unwrap()
            .is_none()
    );
    assert_eq!(
        f.repo
            .retained_draft_receipt_capabilities(&completion, session.owner.capabilities())
            .unwrap()
            .unwrap()
            .revision,
        recorded.revision
    );
    assert_eq!(f.evidence(), before);
}

fn corrupt_completion(missing_blob: bool) {
    use redb::ReadableTable;
    let f = Fixture::new();
    let (model, recorded, completion_blob) = {
        let mut session = f.open();
        let (prepared, journal, intent) = prepare(&session);
        let saved = session
            .commit_with_journal(&prepared, &journal, &intent)
            .unwrap();
        let completion =
            journal::completion_request(&journal, &intent, saved.model.receipt.revision).unwrap();
        let blob = Repository::blob_id(completion.changes[0].value.as_ref().unwrap());
        (saved.model.receipt.revision, saved.journal.revision, blob)
    };
    drop(f.repo);
    // Deliberately convert to a weak legacy/read-only fixture, as other
    // intrinsic-proof adversarial tests do. This does not fabricate a valid
    // protected floor or qualify coherent-corruption recovery.
    let database = redb::Database::open(f.path.join("repository.redb")).unwrap();
    let write = database.begin_write().unwrap();
    let objects = redb::TableDefinition::<&[u8], &[u8]>::new("objects");
    let transactions = redb::TableDefinition::<&[u8], &[u8]>::new("transactions");
    let claimed = if missing_blob {
        assert!(
            write
                .open_table(objects)
                .unwrap()
                .remove(completion_blob.as_bytes().as_slice())
                .unwrap()
                .is_some()
        );
        recorded
    } else {
        let mut bytes = write
            .open_table(objects)
            .unwrap()
            .get(recorded.as_bytes().as_slice())
            .unwrap()
            .unwrap()
            .value()
            .to_vec();
        assert_eq!(&bytes[..4], b"GB\x01\x02");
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
            .get(TransactionId::from_bytes([21; 16]).as_bytes().as_slice())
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
                TransactionId::from_bytes([21; 16]).as_bytes().as_slice(),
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
        Repository::storage_status(&f.path).unwrap().state,
        "legacy_read_only"
    );
    let repo = Repository::open(&f.path).unwrap();
    let session =
        NativeEditSession::open(&repo, "main".into(), f.base, SessionLimits::default()).unwrap();
    let (prepared, journal, intent) = prepare(&session);
    let completion = journal::completion_request(&journal, &intent, model).unwrap();
    // Both exact header lookups succeed. Only real completion transition proof
    // detects the altered result; a genuine model proof alone is insufficient.
    assert_eq!(
        repo.retained_draft_receipt_capabilities(&prepared.request, session.owner.capabilities())
            .unwrap()
            .unwrap()
            .revision,
        model
    );
    assert_eq!(
        repo.retained_draft_receipt_capabilities(&completion, session.owner.capabilities())
            .unwrap()
            .unwrap()
            .revision,
        claimed
    );
    let before = std::fs::read(f.path.join("repository.redb")).unwrap();
    let pending = session.pending().unwrap();
    let current = session.current;
    let error = failed(session.retained_journal_receipt(&prepared, &journal, &intent));
    if missing_blob {
        assert!(
            matches!(error, Error::Core(gitb_core::Error::Missing(id)) if id == completion_blob)
        );
    } else {
        assert!(
            matches!(error, Error::Core(gitb_core::Error::Integrity(_))),
            "{error}"
        );
    }
    assert!(session.owner.is_retired());
    assert_eq!(session.current, current);
    assert_eq!(session.pending().unwrap(), pending);
    assert_eq!(
        std::fs::read(f.path.join("repository.redb")).unwrap(),
        before
    );
    assert!(
        session
            .retained_journal_receipt(&prepared, &journal, &intent)
            .is_err()
    );
}

#[test]
fn matching_model_and_completion_header_with_forged_completion_root_is_refused() {
    corrupt_completion(false);
}

#[test]
fn matching_model_and_completion_header_with_missing_written_outcome_blob_is_refused() {
    corrupt_completion(true);
}
