// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
#![cfg(all(feature = "native", not(target_family = "wasm")))]
//! Cross-layer native validity, exact replay and bounded session-state regressions.
use gitb_bimopen::{
    AdapterLimits, NativeSnapshot, RecordKey,
    repository::session::{NativeBatch, NativeEditSession, NativeRecordChange, SessionLimits},
    repository::{ImportRequest, import_snapshot, load_snapshot},
};
use gitb_core::{ContentId, ProjectId, Repository, TransactionId};

const HIGH: u64 = u64::MAX - 3;
fn envelope(id: u64, marker: u8) -> Vec<u8> {
    let mut bytes = vec![1, 0x83, 0xa2, b'i', b'd', 0xcf];
    bytes.extend(id.to_be_bytes());
    bytes.extend([
        0xa7, b'e', b'l', b'e', b'm', b'e', b'n', b't', 0xa4, b'W', b'a', b'l', b'l', 0xa1, b'x',
        marker,
    ]);
    bytes
}
fn fixture_snapshot() -> NativeSnapshot {
    NativeSnapshot {
        records: [
            (RecordKey::Meta("format".into()), b"bimopen".to_vec()),
            (
                RecordKey::Meta("version".into()),
                2u32.to_le_bytes().to_vec(),
            ),
            (RecordKey::Meta("header".into()), vec![0x81, 0xa1, b'x', 1]),
            (RecordKey::Meta("extension".into()), vec![0, 255, 0xc1]),
            (RecordKey::Element(HIGH), envelope(HIGH, 1)),
            (RecordKey::Type(3), envelope(3, 2)),
            (RecordKey::View(4), envelope(4, 3)),
            (RecordKey::Blob(vec![0, 255, 128]), vec![0, 255, 1]),
            (RecordKey::Family(5), vec![0xc1, 255]),
            (RecordKey::Journal(HIGH), Vec::new()),
        ]
        .into(),
    }
}
fn key_bytes(key: &RecordKey) -> Vec<u8> {
    let (tag, raw) = match key {
        RecordKey::Meta(name) => (0, name.as_bytes().to_vec()),
        RecordKey::Element(id) => (1, id.to_be_bytes().to_vec()),
        RecordKey::Type(id) => (2, id.to_be_bytes().to_vec()),
        RecordKey::View(id) => (3, id.to_be_bytes().to_vec()),
        RecordKey::Blob(key) => (4, key.clone()),
        RecordKey::Family(id) => (5, id.to_be_bytes().to_vec()),
        RecordKey::Journal(id) => (6, id.to_be_bytes().to_vec()),
    };
    let mut encoded = vec![tag];
    encoded.extend(raw);
    encoded
}
fn preimage(key: &RecordKey, value: &[u8]) -> ContentId {
    let key = key_bytes(key);
    let mut envelope = b"gbbr\x01".to_vec();
    envelope.extend(u32::try_from(key.len()).unwrap().to_be_bytes());
    envelope.extend(key);
    envelope.extend(value);
    Repository::blob_id(&envelope)
}
fn replacement(
    snapshot: &NativeSnapshot,
    key: RecordKey,
    value: Option<Vec<u8>>,
) -> NativeRecordChange {
    NativeRecordChange {
        expected_record: snapshot.records.get(&key).map(|old| preimage(&key, old)),
        key,
        replacement: value,
    }
}
fn batch(
    project: ProjectId,
    head: ContentId,
    tx: u8,
    changes: Vec<NativeRecordChange>,
) -> NativeBatch {
    NativeBatch {
        projection: 1,
        native_version: 2,
        project,
        branch: "main".into(),
        expected_head: head,
        transaction: TransactionId::from_bytes([tx; 16]),
        message: format!("Checked native batch {tx}"),
        changes,
    }
}
struct Fixture {
    _directory: tempfile::TempDir,
    path: std::path::PathBuf,
    repo: Repository,
    initial: ContentId,
    snapshot: NativeSnapshot,
}
impl Fixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("repo");
        let mut repo = Repository::create(&path, ProjectId::from_bytes([91; 16])).unwrap();
        let snapshot = fixture_snapshot();
        let initial = import_snapshot(
            &mut repo,
            &snapshot,
            &ImportRequest {
                branch: "main".into(),
                transaction: TransactionId::from_bytes([1; 16]),
                expected_head: None,
                message: "Initial complete native fixture".into(),
            },
            AdapterLimits::default(),
        )
        .unwrap()
        .revision
        .unwrap();
        Self {
            _directory: directory,
            path,
            repo,
            initial,
            snapshot,
        }
    }
}

#[test]
fn every_namespace_and_atomic_high_id_placement_move_match_full_reference() {
    let mut fixture = Fixture::new();
    let project = fixture.repo.project();
    let mut expected = fixture.snapshot.clone();
    let changes = vec![
        replacement(
            &expected,
            RecordKey::Meta("extension".into()),
            Some(vec![255, 0, 255]),
        ),
        replacement(&expected, RecordKey::Element(HIGH), None),
        replacement(&expected, RecordKey::Type(HIGH), Some(envelope(HIGH, 8))),
        replacement(&expected, RecordKey::View(4), Some(envelope(4, 9))),
        replacement(
            &expected,
            RecordKey::Blob(vec![0, 255, 128]),
            Some(Vec::new()),
        ),
        replacement(&expected, RecordKey::Family(5), Some(vec![255, 0xc1, 0])),
        replacement(&expected, RecordKey::Journal(HIGH), Some(envelope(HIGH, 7))),
        replacement(
            &expected,
            RecordKey::Meta("header".into()),
            Some(vec![0x81, 0xa1, b'x', 2]),
        ),
    ];
    for change in &changes {
        match &change.replacement {
            Some(value) => {
                expected.records.insert(change.key.clone(), value.clone());
            }
            None => {
                expected.records.remove(&change.key);
            }
        }
    }
    let mut session = NativeEditSession::open(
        &mut fixture.repo,
        "main".into(),
        fixture.initial,
        SessionLimits::default(),
    )
    .unwrap();
    let prepared = session
        .prepare(batch(project, fixture.initial, 2, changes))
        .unwrap();
    let result = session.commit(&prepared).unwrap();
    assert!(!result.receipt.replayed);
    assert_eq!(result.session_revision, result.receipt.revision);
    let revision = result.receipt.revision;
    drop(session);
    assert_eq!(
        load_snapshot(&fixture.repo, revision, AdapterLimits::default()).unwrap(),
        expected
    );
    // An independent full importer of the same expected rows computes exactly
    // the same immutable model root without consulting session evidence.
    fixture
        .repo
        .create_branch("reference", Some(fixture.initial))
        .unwrap();
    let reference = import_snapshot(
        &mut fixture.repo,
        &expected,
        &ImportRequest {
            branch: "reference".into(),
            transaction: TransactionId::from_bytes([3; 16]),
            expected_head: Some(fixture.initial),
            message: "Independent full reference".into(),
        },
        AdapterLimits::default(),
    )
    .unwrap()
    .revision
    .unwrap();
    assert_eq!(
        fixture.repo.revision(reference).unwrap().root,
        fixture.repo.revision(revision).unwrap().root
    );
}

#[test]
fn exact_old_success_returns_original_receipt_without_rewinding_session() {
    let mut fixture = Fixture::new();
    let project = fixture.repo.project();
    let key = RecordKey::Meta("extension".into());
    let first = batch(
        project,
        fixture.initial,
        2,
        vec![replacement(&fixture.snapshot, key.clone(), Some(vec![2]))],
    );
    let mut session = NativeEditSession::open(
        &mut fixture.repo,
        "main".into(),
        fixture.initial,
        SessionLimits::default(),
    )
    .unwrap();
    let first = session.prepare(first).unwrap();
    let first_result = session.commit(&first).unwrap();
    let mut after = fixture.snapshot.clone();
    after.records.insert(key.clone(), vec![2]);
    let second = session
        .prepare(batch(
            project,
            first_result.receipt.revision,
            3,
            vec![replacement(&after, key, Some(vec![3]))],
        ))
        .unwrap();
    let latest = session.commit(&second).unwrap();
    let witness_before = std::fs::read(fixture.path.join(".gitb-storage/witness.json")).unwrap();
    let replay = session.commit(&first).unwrap();
    assert!(replay.receipt.replayed);
    assert_eq!(replay.receipt.revision, first_result.receipt.revision);
    assert_eq!(replay.session_revision, latest.receipt.revision);
    assert_eq!(session.baseline().revision, latest.receipt.revision);
    assert_eq!(
        std::fs::read(fixture.path.join(".gitb-storage/witness.json")).unwrap(),
        witness_before
    );
    drop(session);
    assert_eq!(
        fixture.repo.head("main").unwrap(),
        Some(latest.receipt.revision)
    );
}

#[test]
fn prepared_operations_are_not_transferable_to_a_new_session() {
    let mut fixture = Fixture::new();
    let project = fixture.repo.project();
    let request = batch(
        project,
        fixture.initial,
        2,
        vec![replacement(
            &fixture.snapshot,
            RecordKey::Meta("extension".into()),
            Some(vec![2]),
        )],
    );
    let prepared = {
        let session = NativeEditSession::open(
            &mut fixture.repo,
            "main".into(),
            fixture.initial,
            SessionLimits::default(),
        )
        .unwrap();
        session.prepare(request).unwrap()
    };
    let witness = std::fs::read(fixture.path.join(".gitb-storage/witness.json")).unwrap();
    let mut next = NativeEditSession::open(
        &mut fixture.repo,
        "main".into(),
        fixture.initial,
        SessionLimits::default(),
    )
    .unwrap();
    assert!(next.commit(&prepared).is_err());
    assert_eq!(next.baseline().revision, fixture.initial);
    assert_eq!(
        std::fs::read(fixture.path.join(".gitb-storage/witness.json")).unwrap(),
        witness
    );
}

#[test]
fn final_duplicate_placement_and_bad_markers_fail_without_publication() {
    let mut fixture = Fixture::new();
    let project = fixture.repo.project();
    let witness = std::fs::read(fixture.path.join(".gitb-storage/witness.json")).unwrap();
    let session = NativeEditSession::open(
        &mut fixture.repo,
        "main".into(),
        fixture.initial,
        SessionLimits::default(),
    )
    .unwrap();
    let invalid = [
        vec![replacement(
            &fixture.snapshot,
            RecordKey::Type(HIGH),
            Some(envelope(HIGH, 1)),
        )],
        vec![replacement(
            &fixture.snapshot,
            RecordKey::Element(HIGH),
            Some(envelope(HIGH - 1, 1)),
        )],
        vec![replacement(
            &fixture.snapshot,
            RecordKey::Meta("format".into()),
            None,
        )],
        vec![replacement(
            &fixture.snapshot,
            RecordKey::Meta("version".into()),
            Some(3u32.to_le_bytes().to_vec()),
        )],
        vec![replacement(
            &fixture.snapshot,
            RecordKey::Meta("header".into()),
            Some(vec![0xc0]),
        )],
    ];
    for (index, changes) in invalid.into_iter().enumerate() {
        assert!(
            session
                .prepare(batch(project, fixture.initial, index as u8 + 2, changes))
                .is_err()
        );
        assert_eq!(session.baseline().revision, fixture.initial);
    }
    drop(session);
    assert_eq!(fixture.repo.head("main").unwrap(), Some(fixture.initial));
    assert_eq!(
        std::fs::read(fixture.path.join(".gitb-storage/witness.json")).unwrap(),
        witness
    );
}

#[test]
fn historical_valid_baseline_does_not_authorize_a_fresh_stale_write() {
    let mut fixture = Fixture::new();
    let project = fixture.repo.project();
    let mut competing = fixture.snapshot.clone();
    competing
        .records
        .insert(RecordKey::Meta("extension".into()), vec![88]);
    let latest = import_snapshot(
        &mut fixture.repo,
        &competing,
        &ImportRequest {
            branch: "main".into(),
            transaction: TransactionId::from_bytes([9; 16]),
            expected_head: Some(fixture.initial),
            message: "Independent competing native edit".into(),
        },
        AdapterLimits::default(),
    )
    .unwrap()
    .revision
    .unwrap();
    let witness = std::fs::read(fixture.path.join(".gitb-storage/witness.json")).unwrap();
    let mut session = NativeEditSession::open(
        &mut fixture.repo,
        "main".into(),
        fixture.initial,
        SessionLimits::default(),
    )
    .unwrap();
    let prepared = session
        .prepare(batch(
            project,
            fixture.initial,
            2,
            vec![replacement(
                &fixture.snapshot,
                RecordKey::Meta("extension".into()),
                Some(vec![2]),
            )],
        ))
        .unwrap();
    assert!(session.commit(&prepared).is_err());
    assert_eq!(session.baseline().revision, fixture.initial);
    drop(session);
    assert_eq!(fixture.repo.head("main").unwrap(), Some(latest));
    assert_eq!(
        std::fs::read(fixture.path.join(".gitb-storage/witness.json")).unwrap(),
        witness
    );
}

#[test]
fn a_retained_manifest_and_later_repair_do_not_validate_a_foreign_baseline() {
    let mut fixture = Fixture::new();
    let foreign_id = gitb_core::ElementId::from_bytes([197; 16]);
    let invalid = fixture
        .repo
        .commit(&gitb_core::CommitRequest {
            branch: "main".into(),
            transaction: TransactionId::from_bytes([9; 16]),
            expected_head: Some(fixture.initial),
            changes: vec![gitb_core::Change {
                element: foreign_id,
                expected: None,
                value: Some(b"foreign generic row".to_vec()),
            }],
            message: "Generic core row, not native validation".into(),
        })
        .unwrap();
    assert!(
        NativeEditSession::open(
            &mut fixture.repo,
            "main".into(),
            invalid.revision,
            SessionLimits::default()
        )
        .is_err()
    );
    let repaired = fixture
        .repo
        .commit(&gitb_core::CommitRequest {
            branch: "main".into(),
            transaction: TransactionId::from_bytes([10; 16]),
            expected_head: Some(invalid.revision),
            changes: vec![gitb_core::Change {
                element: foreign_id,
                expected: Some(Repository::blob_id(b"foreign generic row")),
                value: None,
            }],
            message: "Remove the generic row".into(),
        })
        .unwrap();
    let repaired_session = NativeEditSession::open(
        &mut fixture.repo,
        "main".into(),
        repaired.revision,
        SessionLimits::default(),
    )
    .unwrap();
    assert_eq!(repaired_session.baseline().revision, repaired.revision);
    drop(repaired_session);
    assert!(
        NativeEditSession::open(
            &mut fixture.repo,
            "main".into(),
            invalid.revision,
            SessionLimits::default()
        )
        .is_err()
    );
}

#[test]
fn missing_independent_witness_blocks_a_warmed_session_without_cursor_adoption() {
    let mut fixture = Fixture::new();
    let project = fixture.repo.project();
    let mut session = NativeEditSession::open(
        &mut fixture.repo,
        "main".into(),
        fixture.initial,
        SessionLimits::default(),
    )
    .unwrap();
    let prepared = session
        .prepare(batch(
            project,
            fixture.initial,
            2,
            vec![replacement(
                &fixture.snapshot,
                RecordKey::Meta("extension".into()),
                Some(vec![2]),
            )],
        ))
        .unwrap();
    std::fs::remove_file(fixture.path.join(".gitb-storage/witness.json")).unwrap();
    assert!(session.commit(&prepared).is_err());
    // No acknowledged replacement baseline is manufactured from cached evidence.
    // Depending on the final API, baseline() may instead reject an invalidated
    // session; in either form it must not return a newly acknowledged revision.
    assert_eq!(session.baseline().revision, fixture.initial);
}

#[test]
fn bounded_record_preview_preserves_absent_versus_empty_and_exact_preimage() {
    let mut fixture = Fixture::new();
    let session = NativeEditSession::open(
        &mut fixture.repo,
        "main".into(),
        fixture.initial,
        SessionLimits::default(),
    )
    .unwrap();
    let tombstone = RecordKey::Journal(HIGH);
    let preview = session.read_record(&tombstone, 0).unwrap().unwrap();
    assert!(preview.value.is_empty());
    assert_eq!(preview.expected_record, preimage(&tombstone, &[]));
    assert!(
        session
            .read_record(&RecordKey::Journal(HIGH - 1), 0)
            .unwrap()
            .is_none()
    );
    let blob = RecordKey::Blob(vec![0, 255, 128]);
    let preview = session.read_record(&blob, 3).unwrap().unwrap();
    assert_eq!(preview.value, vec![0, 255, 1]);
    assert_eq!(preview.expected_record, preimage(&blob, &[0, 255, 1]));
    assert!(session.read_record(&blob, 2).is_err());
    assert_eq!(session.baseline().revision, fixture.initial);
}

#[test]
fn prepared_count_and_owned_bytes_are_reserved_until_drop_without_leaks() {
    let mut fixture = Fixture::new();
    let project = fixture.repo.project();
    let limits = SessionLimits {
        max_pending_batches: 1,
        ..SessionLimits::default()
    };
    let request = || {
        batch(
            project,
            fixture.initial,
            2,
            vec![replacement(
                &fixture.snapshot,
                RecordKey::Meta("extension".into()),
                Some(vec![2, 3, 4]),
            )],
        )
    };
    let session =
        NativeEditSession::open(&mut fixture.repo, "main".into(), fixture.initial, limits).unwrap();
    assert_eq!(session.pending().unwrap().batches, 0);
    assert_eq!(session.pending().unwrap().bytes, 0);
    let first = session.prepare(request()).unwrap();
    let reserved = session.pending().unwrap();
    assert_eq!(reserved.batches, 1);
    assert!(reserved.bytes > 0);
    assert!(session.prepare(request()).is_err());
    assert_eq!(session.pending().unwrap().batches, 1);
    assert_eq!(session.pending().unwrap().bytes, reserved.bytes);
    drop(first);
    assert_eq!(session.pending().unwrap().batches, 0);
    assert_eq!(session.pending().unwrap().bytes, 0);
    let mut bad = request();
    bad.changes[0].expected_record = Some(ContentId::hash(b"wrong preimage"));
    assert!(session.prepare(bad).is_err());
    assert_eq!(session.pending().unwrap().batches, 0);
    assert_eq!(session.pending().unwrap().bytes, 0);
    drop(session);
    // The same deterministic request has exact retained-byte boundary behavior.
    let exact = SessionLimits {
        max_pending_bytes: reserved.bytes,
        ..SessionLimits::default()
    };
    let session =
        NativeEditSession::open(&mut fixture.repo, "main".into(), fixture.initial, exact).unwrap();
    let prepared = session.prepare(request()).unwrap();
    assert_eq!(session.pending().unwrap().bytes, reserved.bytes);
    drop(prepared);
    drop(session);
    let short = SessionLimits {
        max_pending_bytes: reserved.bytes - 1,
        ..SessionLimits::default()
    };
    let session =
        NativeEditSession::open(&mut fixture.repo, "main".into(), fixture.initial, short).unwrap();
    assert!(session.prepare(request()).is_err());
    assert_eq!(session.pending().unwrap().batches, 0);
    assert_eq!(session.pending().unwrap().bytes, 0);
}

fn measured_metadata_commit(
    limits: SessionLimits,
    expected_success: bool,
) -> Option<(usize, usize)> {
    let mut fixture = Fixture::new();
    let project = fixture.repo.project();
    let witness = std::fs::read(fixture.path.join(".gitb-storage/witness.json")).unwrap();
    let mut session =
        match NativeEditSession::open(&mut fixture.repo, "main".into(), fixture.initial, limits) {
            Ok(session) => session,
            Err(gitb_bimopen::Error::Invalid(_))
                if !expected_success && limits.max_point_reads == 0 =>
            {
                return None;
            }
            Err(error) => panic!("unexpected baseline validation error: {error}"),
        };
    let prepared = session.prepare(batch(
        project,
        fixture.initial,
        2,
        vec![replacement(
            &fixture.snapshot,
            RecordKey::Meta("extension".into()),
            Some(vec![2]),
        )],
    ));
    if !expected_success {
        assert!(prepared.is_err());
        assert_eq!(session.baseline().revision, fixture.initial);
        assert_eq!(session.pending().unwrap().batches, 0);
        drop(session);
        assert_eq!(fixture.repo.head("main").unwrap(), Some(fixture.initial));
        assert_eq!(
            std::fs::read(fixture.path.join(".gitb-storage/witness.json")).unwrap(),
            witness
        );
        return None;
    }
    let receipt = session.commit(&prepared.unwrap()).unwrap();
    Some((receipt.work.point_reads, receipt.work.preimage_bytes))
}

#[test]
fn point_and_preimage_budgets_have_exact_success_and_one_below_failure() {
    let (points, bytes) = measured_metadata_commit(SessionLimits::default(), true).unwrap();
    assert!(points > 0 && bytes > 0);
    let exact = SessionLimits {
        max_point_reads: points,
        max_preimage_bytes: bytes,
        ..SessionLimits::default()
    };
    assert_eq!(measured_metadata_commit(exact, true), Some((points, bytes)));
    let short = SessionLimits {
        max_point_reads: points - 1,
        ..SessionLimits::default()
    };
    measured_metadata_commit(short, false);
    let short = SessionLimits {
        max_preimage_bytes: bytes - 1,
        ..SessionLimits::default()
    };
    measured_metadata_commit(short, false);
}

#[test]
fn a_small_metadata_batch_does_not_load_an_unchanged_large_blob() {
    let mut fixture = Fixture::new();
    let project = fixture.repo.project();
    let mut large = fixture.snapshot.clone();
    large
        .records
        .insert(RecordKey::Blob(vec![254, 0, 128]), vec![73; 1 << 20]);
    let initial = import_snapshot(
        &mut fixture.repo,
        &large,
        &ImportRequest {
            branch: "main".into(),
            transaction: TransactionId::from_bytes([9; 16]),
            expected_head: Some(fixture.initial),
            message: "Unrelated opaque shared payload".into(),
        },
        AdapterLimits::default(),
    )
    .unwrap()
    .revision
    .unwrap();
    let mut session = NativeEditSession::open(
        &mut fixture.repo,
        "main".into(),
        initial,
        SessionLimits::default(),
    )
    .unwrap();
    let prepared = session
        .prepare(batch(
            project,
            initial,
            2,
            vec![replacement(
                &large,
                RecordKey::Meta("extension".into()),
                Some(vec![2]),
            )],
        ))
        .unwrap();
    let receipt = session.commit(&prepared).unwrap();
    assert!(receipt.work.point_reads < 32);
    assert!(receipt.work.preimage_bytes < 4096);
    drop(session);
    let result = load_snapshot(
        &fixture.repo,
        receipt.receipt.revision,
        AdapterLimits::default(),
    )
    .unwrap();
    assert_eq!(
        result.records[&RecordKey::Blob(vec![254, 0, 128])],
        vec![73; 1 << 20]
    );
}

fn added_metadata(limits: SessionLimits, success: bool) {
    let mut fixture = Fixture::new();
    let project = fixture.repo.project();
    let witness = std::fs::read(fixture.path.join(".gitb-storage/witness.json")).unwrap();
    let mut session =
        NativeEditSession::open(&mut fixture.repo, "main".into(), fixture.initial, limits).unwrap();
    let prepared = session.prepare(batch(
        project,
        fixture.initial,
        2,
        vec![NativeRecordChange {
            key: RecordKey::Meta("extra".into()),
            expected_record: None,
            replacement: Some(vec![1, 2, 3]),
        }],
    ));
    if success {
        let prepared = prepared.unwrap();
        let result = session.commit(&prepared).unwrap();
        assert_eq!(
            session.baseline().records,
            fixture.snapshot.records.len() + 1
        );
        assert_eq!(session.baseline().revision, result.receipt.revision);
    } else {
        assert!(prepared.is_err());
        assert_eq!(session.baseline().revision, fixture.initial);
        assert_eq!(session.pending().unwrap().batches, 0);
        drop(session);
        assert_eq!(fixture.repo.head("main").unwrap(), Some(fixture.initial));
        assert_eq!(
            std::fs::read(fixture.path.join(".gitb-storage/witness.json")).unwrap(),
            witness
        );
    }
}
#[test]
fn final_row_byte_and_declared_batch_caps_have_exact_boundaries() {
    let baseline = fixture_snapshot();
    let base_bytes: usize = baseline
        .records
        .iter()
        .map(|(key, value)| key_bytes(key).len() - 1 + value.len())
        .sum();
    let exact = SessionLimits {
        adapter: AdapterLimits {
            max_records: baseline.records.len() + 1,
            ..AdapterLimits::default()
        },
        ..SessionLimits::default()
    };
    added_metadata(exact, true);
    let short = SessionLimits {
        adapter: AdapterLimits {
            max_records: baseline.records.len(),
            ..AdapterLimits::default()
        },
        ..SessionLimits::default()
    };
    added_metadata(short, false);
    let exact = SessionLimits {
        adapter: AdapterLimits {
            max_total_bytes: base_bytes + 5 + 3,
            ..AdapterLimits::default()
        },
        ..SessionLimits::default()
    };
    added_metadata(exact, true);
    let short = SessionLimits {
        adapter: AdapterLimits {
            max_total_bytes: base_bytes + 5 + 3 - 1,
            ..AdapterLimits::default()
        },
        ..SessionLimits::default()
    };
    added_metadata(short, false);
    let bytes = "main".len() + "Checked native batch 2".len() + 5 + 3;
    let exact = SessionLimits {
        max_batch_bytes: bytes,
        ..SessionLimits::default()
    };
    added_metadata(exact, true);
    let short = SessionLimits {
        max_batch_bytes: bytes - 1,
        ..SessionLimits::default()
    };
    added_metadata(short, false);
}

#[test]
fn rejected_preview_budget_does_not_poison_later_valid_preparation() {
    let mut fixture = Fixture::new();
    let project = fixture.repo.project();
    let mut session = NativeEditSession::open(
        &mut fixture.repo,
        "main".into(),
        fixture.initial,
        SessionLimits::default(),
    )
    .unwrap();
    let key = RecordKey::Blob(vec![0, 255, 128]);
    assert!(session.read_record(&key, 2).is_err());
    assert_eq!(
        session.read_record(&key, 3).unwrap().unwrap().value,
        vec![0, 255, 1]
    );
    let prepared = session
        .prepare(batch(
            project,
            fixture.initial,
            2,
            vec![replacement(
                &fixture.snapshot,
                RecordKey::Meta("extension".into()),
                Some(vec![2]),
            )],
        ))
        .unwrap();
    let result = session.commit(&prepared).unwrap();
    assert_eq!(session.baseline().revision, result.receipt.revision);
}

#[test]
fn numeric_identity_can_move_through_all_saved_namespaces_in_atomic_overlays() {
    let mut fixture = Fixture::new();
    let project = fixture.repo.project();
    let mut expected = fixture.snapshot.clone();
    let mut latest = fixture.initial;
    let mut session = NativeEditSession::open(
        &mut fixture.repo,
        "main".into(),
        latest,
        SessionLimits::default(),
    )
    .unwrap();
    for (index, (before, after)) in [
        (RecordKey::Element(HIGH), RecordKey::Type(HIGH)),
        (RecordKey::Type(HIGH), RecordKey::View(HIGH)),
        (RecordKey::View(HIGH), RecordKey::Element(HIGH)),
    ]
    .into_iter()
    .enumerate()
    {
        let raw = envelope(HIGH, index as u8 + 5);
        // Add first deliberately: only the complete final overlay determines
        // placement validity, rather than a transient duplicate during staging.
        let changes = vec![
            replacement(&expected, after.clone(), Some(raw.clone())),
            replacement(&expected, before.clone(), None),
        ];
        let prepared = session
            .prepare(batch(project, latest, index as u8 + 2, changes))
            .unwrap();
        latest = session.commit(&prepared).unwrap().receipt.revision;
        expected.records.remove(&before);
        expected.records.insert(after, raw);
        assert_eq!(session.baseline().records, fixture.snapshot.records.len());
        assert_eq!(session.baseline().revision, latest);
    }
    drop(session);
    assert_eq!(
        load_snapshot(&fixture.repo, latest, AdapterLimits::default()).unwrap(),
        expected
    );
}

#[test]
fn changed_intent_under_retained_transaction_fails_without_cursor_rewind() {
    let mut fixture = Fixture::new();
    let project = fixture.repo.project();
    let mut session = NativeEditSession::open(
        &mut fixture.repo,
        "main".into(),
        fixture.initial,
        SessionLimits::default(),
    )
    .unwrap();
    let first = session
        .prepare(batch(
            project,
            fixture.initial,
            2,
            vec![replacement(
                &fixture.snapshot,
                RecordKey::Meta("extension".into()),
                Some(vec![2]),
            )],
        ))
        .unwrap();
    let altered = session
        .prepare(batch(
            project,
            fixture.initial,
            2,
            vec![replacement(
                &fixture.snapshot,
                RecordKey::Meta("extension".into()),
                Some(vec![3]),
            )],
        ))
        .unwrap();
    let result = session.commit(&first).unwrap();
    let witness = std::fs::read(fixture.path.join(".gitb-storage/witness.json")).unwrap();
    assert!(session.commit(&altered).is_err());
    assert_eq!(session.baseline().revision, result.receipt.revision);
    assert_eq!(
        std::fs::read(fixture.path.join(".gitb-storage/witness.json")).unwrap(),
        witness
    );
    let replay = session.commit(&first).unwrap();
    assert!(replay.receipt.replayed);
    assert_eq!(replay.session_revision, result.receipt.revision);
}

#[test]
fn duplicate_declared_keys_fail_and_release_reservations() {
    let mut fixture = Fixture::new();
    let project = fixture.repo.project();
    let session = NativeEditSession::open(
        &mut fixture.repo,
        "main".into(),
        fixture.initial,
        SessionLimits::default(),
    )
    .unwrap();
    let key = RecordKey::Meta("extension".into());
    let request = batch(
        project,
        fixture.initial,
        2,
        vec![
            replacement(&fixture.snapshot, key.clone(), Some(vec![2])),
            replacement(&fixture.snapshot, key, Some(vec![3])),
        ],
    );
    assert!(session.prepare(request).is_err());
    assert_eq!(session.pending().unwrap().batches, 0);
    assert_eq!(session.pending().unwrap().bytes, 0);
    assert_eq!(session.baseline().revision, fixture.initial);
}

#[test]
fn pending_storage_invalidates_warmed_sessions_and_exact_replays() {
    let mut fixture = Fixture::new();
    let project = fixture.repo.project();
    let mut session = NativeEditSession::open(
        &mut fixture.repo,
        "main".into(),
        fixture.initial,
        SessionLimits::default(),
    )
    .unwrap();
    let prepared = session
        .prepare(batch(
            project,
            fixture.initial,
            2,
            vec![replacement(
                &fixture.snapshot,
                RecordKey::Meta("extension".into()),
                Some(vec![2]),
            )],
        ))
        .unwrap();
    let acknowledged = session.commit(&prepared).unwrap().receipt.revision;
    let root = fixture.path.join(".gitb-storage");
    let completed: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.join("witness.json")).unwrap()).unwrap();
    let previous = completed["witness"]["floor"]["previous"].as_str().unwrap();
    // Retain original canonical floor preimages instead of serializing a map
    // with potentially different field ordering. This is an isolated public
    // Prepared-envelope fixture, not an actual crash or I/O-failure claim.
    let prior_floor =
        std::fs::read_to_string(root.join("floors").join(format!("{previous}.json"))).unwrap();
    // The stored Completed envelope is parsed only to select its canonical
    // latest floor file; storage_status cannot be used through the live owner.
    let floor_file = std::fs::read_dir(root.join("floors"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            let bytes = std::fs::read(path).unwrap();
            let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            value == completed["witness"]["floor"]
        })
        .unwrap();
    let next_floor = std::fs::read_to_string(floor_file).unwrap();
    let witness =
        format!("{{\"state\":\"prepared\",\"prior\":{prior_floor},\"next\":{next_floor}}}");
    let body = format!("{{\"version\":1,\"witness\":{witness}}}");
    let mut bytes = b"gitb/storage-witness/v1\0".to_vec();
    bytes.extend(body.as_bytes());
    let checksum = ContentId::hash(&bytes);
    let envelope = format!("{{\"version\":1,\"witness\":{witness},\"checksum\":\"{checksum}\"}}");
    std::fs::write(root.join("witness.json"), envelope).unwrap();
    assert!(session.commit(&prepared).is_err());
    assert!(
        session
            .read_record(&RecordKey::Meta("extension".into()), 16)
            .is_err()
    );
    assert_eq!(session.baseline().revision, acknowledged);
}

#[test]
fn legacy_read_only_storage_cannot_gain_a_writer_through_native_sessions() {
    let fixture = Fixture::new();
    let Fixture {
        _directory: directory,
        path,
        repo,
        initial,
        snapshot,
    } = fixture;
    let project = repo.project();
    drop(repo);
    // Deliberately construct the exact pre-guard logical profile in an owned
    // fixture. Native sessions must not turn this explicit read-only mode into
    // a guarded write or silently manufacture new independent evidence.
    let database = redb::Database::open(path.join("repository.redb")).unwrap();
    let transaction = database.begin_write().unwrap();
    transaction
        .open_table(redb::TableDefinition::<&str, &[u8]>::new("metadata"))
        .unwrap()
        .remove("storage")
        .unwrap();
    transaction.commit().unwrap();
    drop(database);
    std::fs::remove_dir_all(path.join(".gitb-storage")).unwrap();
    let mut repo = Repository::open(&path).unwrap();
    {
        let session =
            NativeEditSession::open(&mut repo, "main".into(), initial, SessionLimits::default());
        if let Ok(mut session) = session {
            let prepared = session
                .prepare(batch(
                    project,
                    initial,
                    2,
                    vec![replacement(
                        &snapshot,
                        RecordKey::Meta("extension".into()),
                        Some(vec![2]),
                    )],
                ))
                .unwrap();
            assert!(session.commit(&prepared).is_err());
            assert_eq!(session.baseline().revision, initial);
        }
    }
    assert_eq!(repo.head("main").unwrap(), Some(initial));
    assert_eq!(
        load_snapshot(&repo, initial, AdapterLimits::default()).unwrap(),
        snapshot
    );
    drop(repo);
    assert!(!path.join(".gitb-storage").exists());
    drop(directory);
}

#[test]
fn deterministic_mixed_batches_match_full_import_roots_and_exact_aggregates() {
    let mut fixture = Fixture::new();
    let project = fixture.repo.project();
    fixture
        .repo
        .create_branch("full-reference", Some(fixture.initial))
        .unwrap();
    let limits = SessionLimits {
        adapter: AdapterLimits {
            max_records: 64,
            max_record_bytes: 128,
            max_total_bytes: 8192,
            max_key_bytes: 32,
            ..AdapterLimits::default()
        },
        max_batch_changes: 16,
        ..SessionLimits::default()
    };
    let mut expected = fixture.snapshot.clone();
    let mut head = fixture.initial;
    let mut active = RecordKey::Element(HIGH);
    let mut seed = 0x8f3d_219a_67bc_e405u64;
    let mut completed = Vec::new();
    let mut session =
        NativeEditSession::open(&mut fixture.repo, "main".into(), head, limits).unwrap();
    for round in 0..24u8 {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        let marker = (seed & 0x7f) as u8;
        let destination = match round % 3 {
            0 => RecordKey::Type(HIGH),
            1 => RecordKey::View(HIGH),
            _ => RecordKey::Element(HIGH),
        };
        let mut changes = vec![
            replacement(
                &expected,
                RecordKey::Meta("extension".into()),
                Some(vec![round, 255, 0, marker]),
            ),
            replacement(
                &expected,
                RecordKey::Meta("header".into()),
                Some(vec![0x81, 0xa1, b'x', marker]),
            ),
            replacement(
                &expected,
                RecordKey::Meta("journal_header".into()),
                Some(vec![0x81, 0xa1, b'x', marker]),
            ),
            replacement(
                &expected,
                RecordKey::Blob(vec![255, 0, (seed % 5) as u8]),
                Some(vec![0, 255, round, marker]),
            ),
            replacement(
                &expected,
                RecordKey::Family(5),
                if round % 4 == 3 {
                    None
                } else {
                    Some(vec![0xc1, 255, round])
                },
            ),
            replacement(
                &expected,
                RecordKey::Journal(HIGH),
                Some(if round % 2 == 0 {
                    Vec::new()
                } else {
                    envelope(HIGH, marker)
                }),
            ),
            replacement(&expected, RecordKey::Type(3), Some(envelope(3, marker))),
            replacement(&expected, RecordKey::View(4), Some(envelope(4, marker))),
            replacement(&expected, destination.clone(), Some(envelope(HIGH, marker))),
        ];
        if destination != active {
            changes.push(replacement(&expected, active.clone(), None));
        }
        for index in (1..changes.len()).rev() {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            changes.swap(index, (seed as usize) % (index + 1));
        }
        let replacement_bytes: usize = changes
            .iter()
            .filter_map(|change| change.replacement.as_ref())
            .map(Vec::len)
            .sum();
        let changed_records = changes
            .iter()
            .filter(|change| expected.records.get(&change.key) != change.replacement.as_ref())
            .count();
        let declared_records = changes.len();
        let prepared = session
            .prepare(batch(
                project,
                head,
                round + 2,
                changes
                    .iter()
                    .map(|change| NativeRecordChange {
                        key: change.key.clone(),
                        expected_record: change.expected_record,
                        replacement: change.replacement.clone(),
                    })
                    .collect(),
            ))
            .unwrap();
        assert_eq!(prepared.work().replacement_bytes, replacement_bytes);
        assert!(prepared.work().point_reads <= declared_records + 6);
        assert!(prepared.work().preimage_bytes < 4096);
        let result = session.commit(&prepared).unwrap();
        assert_eq!(result.declared_records, declared_records);
        assert_eq!(result.changed_records, changed_records);
        for change in changes {
            match change.replacement {
                Some(value) => {
                    expected.records.insert(change.key, value);
                }
                None => {
                    expected.records.remove(&change.key);
                }
            }
        }
        active = destination;
        head = result.receipt.revision;
        let summary = session.baseline();
        let bytes: usize = expected
            .records
            .iter()
            .map(|(key, value)| key_bytes(key).len() - 1 + value.len())
            .sum();
        assert_eq!(summary.records, expected.records.len());
        assert_eq!(summary.bytes, bytes);
        assert!(
            summary.max_key_bytes_upper_bound
                >= expected
                    .records
                    .keys()
                    .map(|key| key_bytes(key).len() - 1)
                    .max()
                    .unwrap()
        );
        assert!(
            summary.max_record_bytes_upper_bound
                >= expected.records.values().map(Vec::len).max().unwrap()
        );
        completed.push((head, expected.clone()));
        assert_eq!(session.pending().unwrap().batches, 1);
        drop(prepared);
        assert_eq!(session.pending().unwrap().batches, 0);
        assert_eq!(session.pending().unwrap().bytes, 0);
    }
    drop(session);
    let mut reference = fixture.initial;
    for (index, (revision, expected)) in completed.into_iter().enumerate() {
        let result = import_snapshot(
            &mut fixture.repo,
            &expected,
            &ImportRequest {
                branch: "full-reference".into(),
                transaction: TransactionId::from_bytes([index as u8 + 100; 16]),
                expected_head: Some(reference),
                message: format!("Independent complete reference {index}"),
            },
            limits.adapter,
        )
        .unwrap();
        reference = result.revision.unwrap();
        assert_eq!(
            fixture.repo.revision(revision).unwrap().root,
            fixture.repo.revision(reference).unwrap().root
        );
        assert_eq!(
            load_snapshot(&fixture.repo, revision, limits.adapter).unwrap(),
            expected
        );
    }
    assert_eq!(fixture.repo.head("main").unwrap(), Some(head));
}
