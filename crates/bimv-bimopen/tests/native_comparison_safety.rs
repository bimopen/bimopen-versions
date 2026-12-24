// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
#![cfg(all(feature = "native", not(target_family = "wasm")))]
//! Cross-layer evidence, cursor and resource safety beyond full-diff equivalence.
use bimv_bimopen::{
    AdapterLimits, NativeSnapshot, NativeState, RecordKey,
    repository::{
        ImportRequest, import_snapshot, load_snapshot,
        session::{
            NativeBatch, NativeEditSession, NativeRecordChange, SessionLimits,
            comparison::ComparisonLimits,
        },
    },
};
use bimv_core::{
    Change, CommitRequest, ContentId, ElementId, Limits, MaintenanceLimits, ProjectId,
    RecordReadLimits, Repository, TransactionId, tree,
};
use sha2::{Digest, Sha256};
use std::{fs, path::PathBuf};

fn tx(number: u128) -> TransactionId {
    TransactionId::from_bytes(number.to_be_bytes())
}
fn element(id: u8, marker: u8) -> Vec<u8> {
    vec![1, 0x82, 0xa2, b'i', b'd', id, 0xa1, b'x', marker]
}
fn base() -> NativeSnapshot {
    NativeSnapshot {
        records: [
            (RecordKey::Meta("format".into()), b"bimopen".to_vec()),
            (
                RecordKey::Meta("version".into()),
                2u32.to_le_bytes().to_vec(),
            ),
            (RecordKey::Meta("header".into()), vec![0x80]),
            (RecordKey::Meta("marker".into()), vec![1]),
            (RecordKey::Element(7), element(7, 1)),
            (RecordKey::Type(8), element(8, 2)),
            (RecordKey::View(9), element(9, 3)),
            (RecordKey::Blob(vec![0, 255]), vec![255, 0, 0xc1]),
            (RecordKey::Family(10), vec![0xc1, 255]),
            (RecordKey::Journal(7), vec![]),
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
    let mut bytes = vec![tag];
    bytes.extend(raw);
    bytes
}
fn id(bytes: &[u8]) -> ElementId {
    ElementId::from_bytes(ContentId::hash(bytes).as_bytes()[..16].try_into().unwrap())
}
fn projection(key: &RecordKey, raw: &[u8]) -> (ElementId, Vec<u8>) {
    let key = key_bytes(key);
    let mut identity = b"bimv/bimopen-record-id/v1\0".to_vec();
    identity.extend(&key);
    let mut bytes = b"gbbr\x01".to_vec();
    bytes.extend(u32::try_from(key.len()).unwrap().to_be_bytes());
    bytes.extend(key);
    bytes.extend(raw);
    (id(&identity), bytes)
}
fn manifest_id() -> ElementId {
    id(b"bimv/bimopen-manifest-id/v1\0")
}
fn priority(key: ElementId) -> ([u8; 32], ElementId) {
    let mut hash = Sha256::new();
    hash.update(b"bimv/treap-priority/v1\0");
    hash.update(key.as_bytes());
    (hash.finalize().into(), key)
}
struct Fixture {
    repository: Repository,
    path: PathBuf,
    initial: ContentId,
    snapshot: NativeSnapshot,
    _directory: tempfile::TempDir,
}
impl Fixture {
    fn new(snapshot: NativeSnapshot) -> Self {
        let mut builder = tempfile::Builder::new();
        builder.prefix("native-comparison-safety-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(fs::Permissions::from_mode(0o700));
        }
        let directory = builder.tempdir().unwrap();
        let path = directory.path().join("repository");
        let mut repository = Repository::create(&path, ProjectId::from_bytes([86; 16])).unwrap();
        let initial = import_snapshot(
            &mut repository,
            &snapshot,
            &ImportRequest {
                branch: "main".into(),
                transaction: tx(1),
                expected_head: None,
                message: "Safety baseline".into(),
            },
            AdapterLimits::default(),
        )
        .unwrap()
        .revision
        .unwrap();
        Self {
            repository,
            path,
            initial,
            snapshot,
            _directory: directory,
        }
    }
    fn witness(&self) -> Vec<u8> {
        fs::read(self.path.join(".bimv-storage/witness.json")).unwrap()
    }
    fn import(
        &mut self,
        branch: &str,
        head: ContentId,
        number: u128,
        message: &str,
        snapshot: &NativeSnapshot,
    ) -> ContentId {
        import_snapshot(
            &mut self.repository,
            snapshot,
            &ImportRequest {
                branch: branch.into(),
                transaction: tx(number),
                expected_head: Some(head),
                message: message.into(),
            },
            AdapterLimits::default(),
        )
        .unwrap()
        .revision
        .unwrap()
    }
    fn reopen(self) -> Self {
        let Self {
            repository,
            path,
            initial,
            snapshot,
            _directory,
        } = self;
        drop(repository);
        let repository = Repository::open(&path).unwrap();
        Self {
            repository,
            path,
            initial,
            snapshot,
            _directory,
        }
    }
}
fn model_change(
    snapshot: &NativeSnapshot,
    key: RecordKey,
    replacement: Option<Vec<u8>>,
) -> NativeRecordChange {
    let expected_record = snapshot
        .records
        .get(&key)
        .map(|value| Repository::blob_id(&projection(&key, value).1));
    NativeRecordChange {
        key,
        expected_record,
        replacement,
    }
}
fn batch(
    project: ProjectId,
    head: ContentId,
    number: u128,
    message: &str,
    changes: Vec<NativeRecordChange>,
) -> NativeBatch {
    NativeBatch {
        projection: 1,
        native_version: 2,
        project,
        branch: "main".into(),
        expected_head: head,
        transaction: tx(number),
        message: message.into(),
        changes,
    }
}

#[test]
fn structural_ack_bound_allows_zero_shift_and_requires_revalidation_for_positive_shift() {
    let mut initial = base();
    for number in 0..128 {
        initial.records.insert(
            RecordKey::Meta(format!("opaque {number:03}")),
            vec![number as u8],
        );
    }
    let mut fixture = Fixture::new(initial.clone());
    let structural_key = RecordKey::Meta("fresh structural row".into());
    let mut structural = initial.clone();
    structural.records.insert(structural_key.clone(), vec![1]);
    fixture
        .repository
        .create_branch("reference", Some(fixture.initial))
        .unwrap();
    let reference = fixture.import(
        "reference",
        fixture.initial,
        2,
        "Reference structural root",
        &structural,
    );
    let best_existing = structural
        .records
        .keys()
        .map(|key| projection(key, &[]).0)
        .chain([manifest_id()])
        .map(priority)
        .min()
        .unwrap();
    let promoted_key = (0..100_000)
        .map(|n| RecordKey::Meta(format!("priority candidate {n}")))
        .find(|key| {
            !structural.records.contains_key(key)
                && priority(projection(key, &[]).0) < best_existing
        })
        .expect("bounded deterministic search for a new global root");
    let mut promoted = structural.clone();
    promoted.records.insert(promoted_key, vec![2]);
    fixture
        .repository
        .create_branch("promoted", Some(fixture.initial))
        .unwrap();
    let promoted_revision = fixture.import(
        "promoted",
        fixture.initial,
        3,
        "Valid promoted target",
        &promoted,
    );
    let mut value_target = structural.clone();
    value_target
        .records
        .insert(RecordKey::Meta("marker".into()), vec![2]);
    fixture
        .repository
        .create_branch("values", Some(fixture.initial))
        .unwrap();
    let value_revision = fixture.import(
        "values",
        fixture.initial,
        4,
        "Same-shape value target",
        &value_target,
    );
    let shifted = fixture
        .repository
        .visit_changes(
            reference,
            promoted_revision,
            tree::ChangeLimits::default(),
            |_, _, _| Ok(()),
        )
        .unwrap();
    assert!(shifted.equal_subtrees_skipped > 0 && shifted.max_positive_skipped_depth_shift > 0);
    let actual_depth = fixture
        .repository
        .visit_records(
            promoted_revision,
            RecordReadLimits::default(),
            |_, _| Ok(()),
        )
        .unwrap()
        .max_depth
        .unwrap();
    assert!(
        actual_depth < tree::MAX_DEPTH,
        "refusal below is conservative, not a malformed target"
    );
    let zero = fixture
        .repository
        .visit_changes(
            reference,
            value_revision,
            tree::ChangeLimits::default(),
            |_, _, _| Ok(()),
        )
        .unwrap();
    assert_eq!(zero.max_positive_skipped_depth_shift, 0);
    let project = fixture.repository.project();
    let mut session = NativeEditSession::open(
        &fixture.repository,
        "main".into(),
        fixture.initial,
        SessionLimits::default(),
    )
    .unwrap();
    let prepared = session
        .prepare(batch(
            project,
            fixture.initial,
            5,
            "Fresh structural ACK",
            vec![model_change(&initial, structural_key, Some(vec![1]))],
        ))
        .unwrap();
    let current = session.commit(&prepared).unwrap();
    assert!(!current.receipt.replayed);
    let structural_revision = current.session_revision;
    // A conservative upper bound256 is enough for zero-shift skips; this is not
    // an assertion that the actual observed tree depth equals256.
    let zero = session
        .prepare_comparison(
            value_revision,
            NativeState::Saved,
            ComparisonLimits::default(),
        )
        .unwrap();
    assert_eq!(zero.work().core.max_positive_skipped_depth_shift, 0);
    drop(zero);
    assert!(
        session
            .prepare_comparison(
                promoted_revision,
                NativeState::Saved,
                ComparisonLimits::default()
            )
            .is_err()
    );
    assert_eq!(session.baseline().revision, structural_revision);
    assert_eq!(session.pending().unwrap().batches, 1); // Only the original model operation remains.
    drop(prepared);
    assert_eq!(session.pending().unwrap().batches, 0);
    drop(session);
    assert_eq!(
        fixture
            .repository
            .bounded_revision(structural_revision)
            .unwrap()
            .root,
        fixture.repository.bounded_revision(reference).unwrap().root
    );
    fixture
        .repository
        .create_branch("revalidated", Some(promoted_revision))
        .unwrap();
    let stable = fixture.witness();
    let mut session = NativeEditSession::open(
        &fixture.repository,
        "revalidated".into(),
        structural_revision,
        SessionLimits::default(),
    )
    .unwrap();
    // Explicit complete opening restores an observed precise depth and makes
    // this same valid positive-shift target provable without hidden fallback.
    let comparison = session
        .prepare_comparison(
            promoted_revision,
            NativeState::Saved,
            ComparisonLimits::default(),
        )
        .unwrap();
    assert!(comparison.work().core.max_positive_skipped_depth_shift > 0);
    session.adopt_comparison(&comparison).unwrap();
    assert_eq!(session.baseline().revision, promoted_revision);
    drop(session);
    assert_eq!(
        fixture.repository.head("main").unwrap(),
        Some(structural_revision)
    );
    assert_eq!(
        fixture.repository.head("revalidated").unwrap(),
        Some(promoted_revision)
    );
    assert_eq!(fixture.witness(), stable);
}

#[test]
fn historical_model_receipt_survives_adoption_and_newer_writes_without_cursor_rewind() {
    let comparison_limits = ComparisonLimits {
        max_staged_bytes: 1 << 20,
        ..ComparisonLimits::default()
    };
    let mut fixture = Fixture::new(base());
    let mut middle = fixture.snapshot.clone();
    middle
        .records
        .insert(RecordKey::Meta("marker".into()), vec![2]);
    let middle_revision =
        fixture.import("main", fixture.initial, 2, "Retained model batch", &middle);
    let mut target = middle.clone();
    target
        .records
        .insert(RecordKey::Meta("marker".into()), vec![3]);
    let target_revision = fixture.import("main", middle_revision, 3, "Later target", &target);
    let stable = fixture.witness();
    let project = fixture.repository.project();
    let mut session = NativeEditSession::open(
        &fixture.repository,
        "main".into(),
        fixture.initial,
        SessionLimits::default(),
    )
    .unwrap();
    let model = session
        .prepare(batch(
            project,
            fixture.initial,
            2,
            "Retained model batch",
            vec![model_change(
                &fixture.snapshot,
                RecordKey::Meta("marker".into()),
                Some(vec![2]),
            )],
        ))
        .unwrap();
    let original = session.commit(&model).unwrap();
    assert!(original.receipt.replayed);
    assert_eq!(original.receipt.revision, middle_revision);
    assert_eq!(session.baseline().revision, fixture.initial);
    let comparison = session
        .prepare_comparison(target_revision, NativeState::Saved, comparison_limits)
        .unwrap();
    session.adopt_comparison(&comparison).unwrap();
    assert_eq!(session.baseline().revision, target_revision);
    assert_eq!(
        fs::read(fixture.path.join(".bimv-storage/witness.json")).unwrap(),
        stable
    );
    let newer = session
        .prepare(batch(
            project,
            target_revision,
            4,
            "Fresh value after adoption",
            vec![model_change(
                &target,
                RecordKey::Meta("marker".into()),
                Some(vec![4]),
            )],
        ))
        .unwrap();
    let newest = session.commit(&newer).unwrap();
    assert!(!newest.receipt.replayed);
    let after_write = fs::read(fixture.path.join(".bimv-storage/witness.json")).unwrap();
    let retry = session.commit(&model).unwrap();
    assert!(retry.receipt.replayed);
    assert_eq!(retry.receipt.revision, middle_revision);
    assert_eq!(session.baseline().revision, newest.receipt.revision);
    assert!(session.adopt_comparison(&comparison).is_err());
    assert_eq!(session.baseline().revision, newest.receipt.revision);
    drop(
        session
            .prepare_comparison(
                newest.receipt.revision,
                NativeState::Saved,
                comparison_limits,
            )
            .unwrap(),
    );
    drop(session);
    assert_eq!(
        fixture.repository.head("main").unwrap(),
        Some(newest.receipt.revision)
    );
    assert_eq!(fixture.witness(), after_write);
    target
        .records
        .insert(RecordKey::Meta("marker".into()), vec![4]);
    assert_eq!(
        load_snapshot(
            &fixture.repository,
            newest.receipt.revision,
            AdapterLimits::default()
        )
        .unwrap(),
        target
    );
}

#[test]
fn model_batches_and_comparisons_share_exact_count_and_byte_reservations() {
    let mut fixture = Fixture::new(base());
    let mut target = fixture.snapshot.clone();
    target
        .records
        .insert(RecordKey::Meta("marker".into()), vec![2]);
    let target_revision = fixture.import("main", fixture.initial, 2, "Ledger target", &target);
    let project = fixture.repository.project();
    let comparison_limits = ComparisonLimits {
        max_staged_bytes: 16 << 10,
        ..Default::default()
    };
    let make_batch = || {
        batch(
            project,
            fixture.initial,
            20,
            "Outstanding model intent",
            vec![model_change(
                &fixture.snapshot,
                RecordKey::Meta("marker".into()),
                Some(vec![3]),
            )],
        )
    };
    let session = NativeEditSession::open(
        &fixture.repository,
        "main".into(),
        fixture.initial,
        SessionLimits::default(),
    )
    .unwrap();
    let model = session.prepare(make_batch()).unwrap();
    let model_bytes = session.pending().unwrap().bytes;
    drop(model);
    let comparison = session
        .prepare_comparison(target_revision, NativeState::Saved, comparison_limits)
        .unwrap();
    let comparison_bytes = session.pending().unwrap().bytes;
    drop(comparison);
    drop(session);
    let total = model_bytes.checked_add(comparison_bytes).unwrap();
    let exact = SessionLimits {
        max_pending_batches: 2,
        max_pending_bytes: total,
        ..Default::default()
    };
    let session =
        NativeEditSession::open(&fixture.repository, "main".into(), fixture.initial, exact)
            .unwrap();
    let model = session.prepare(make_batch()).unwrap();
    let comparison = session
        .prepare_comparison(target_revision, NativeState::Saved, comparison_limits)
        .unwrap();
    assert_eq!(session.pending().unwrap().batches, 2);
    assert_eq!(session.pending().unwrap().bytes, total);
    drop(model);
    drop(comparison);
    assert_eq!(session.pending().unwrap().bytes, 0);
    drop(session);
    let short = SessionLimits {
        max_pending_bytes: total - 1,
        ..exact
    };
    let session =
        NativeEditSession::open(&fixture.repository, "main".into(), fixture.initial, short)
            .unwrap();
    let model = session.prepare(make_batch()).unwrap();
    assert!(
        session
            .prepare_comparison(target_revision, NativeState::Saved, comparison_limits)
            .is_err()
    );
    assert_eq!(session.pending().unwrap().bytes, model_bytes);
    drop(model);
    let comparison = session
        .prepare_comparison(target_revision, NativeState::Saved, comparison_limits)
        .unwrap();
    assert!(session.prepare(make_batch()).is_err());
    assert_eq!(session.pending().unwrap().bytes, comparison_bytes);
    drop(comparison);
    drop(session);
    let count = SessionLimits {
        max_pending_batches: 1,
        ..exact
    };
    let session =
        NativeEditSession::open(&fixture.repository, "main".into(), fixture.initial, count)
            .unwrap();
    let model = session.prepare(make_batch()).unwrap();
    assert!(
        session
            .prepare_comparison(target_revision, NativeState::Saved, comparison_limits)
            .is_err()
    );
    drop(model);
    let comparison = session
        .prepare_comparison(target_revision, NativeState::Saved, comparison_limits)
        .unwrap();
    assert!(session.prepare(make_batch()).is_err());
    drop(comparison);
    assert_eq!(session.pending().unwrap().batches, 0);
    assert_eq!(session.pending().unwrap().bytes, 0);
    assert_eq!(session.baseline().revision, fixture.initial);
}

#[test]
fn corrupt_independent_witness_after_preparation_blocks_adoption_and_preserves_cursor() {
    let mut fixture = Fixture::new(base());
    let mut target = fixture.snapshot.clone();
    target
        .records
        .insert(RecordKey::Meta("marker".into()), vec![2]);
    let target_revision = fixture.import("main", fixture.initial, 2, "Late health target", &target);
    let stable = fixture.witness();
    let witness_path = fixture.path.join(".bimv-storage/witness.json");
    let mut session = NativeEditSession::open(
        &fixture.repository,
        "main".into(),
        fixture.initial,
        SessionLimits::default(),
    )
    .unwrap();
    let prepared = session
        .prepare_comparison(
            target_revision,
            NativeState::Saved,
            ComparisonLimits::default(),
        )
        .unwrap();
    let before = session.baseline();
    fs::write(&witness_path, b"corrupt independent witness").unwrap();
    assert!(session.adopt_comparison(&prepared).is_err());
    assert_eq!(session.baseline(), before);
    assert!(
        session
            .prepare_comparison(
                target_revision,
                NativeState::Saved,
                ComparisonLimits::default()
            )
            .is_err()
    );
    drop(prepared);
    assert_eq!(session.pending().unwrap().batches, 0);
    drop(session);
    // Restore only this disposable fixture's exact prior witness so a NEW
    // physical handle can check the read-only operation did not change heads.
    fs::write(&witness_path, &stable).unwrap();
    fixture = fixture.reopen();
    assert_eq!(
        fixture.repository.head("main").unwrap(),
        Some(target_revision)
    );
    assert_eq!(fixture.witness(), stable);
}

fn core_target(fixture: &Fixture, change: Change) -> ContentId {
    fixture
        .repository
        .commit(&CommitRequest {
            branch: "main".into(),
            transaction: tx(2),
            expected_head: Some(fixture.initial),
            message: "Untrusted generic core target".into(),
            changes: vec![change],
        })
        .unwrap()
        .revision
}
fn expect_native_rejection(fixture: &mut Fixture, target: ContentId) {
    let stable = fixture.witness();
    let session = NativeEditSession::open(
        &fixture.repository,
        "main".into(),
        fixture.initial,
        SessionLimits::default(),
    )
    .unwrap();
    for state in [NativeState::Saved, NativeState::Recovered] {
        assert!(
            session
                .prepare_comparison(target, state, ComparisonLimits::default())
                .is_err()
        );
        assert_eq!(session.baseline().revision, fixture.initial);
        assert_eq!(session.pending().unwrap().batches, 0);
    }
    // Unsupported target input does not relabel a valid old baseline or claim
    // that generic opaque core content has become a valid native model.
    drop(
        session
            .prepare_comparison(
                fixture.initial,
                NativeState::Saved,
                ComparisonLimits::default(),
            )
            .unwrap(),
    );
    drop(session);
    assert_eq!(fixture.repository.head("main").unwrap(), Some(target));
    assert_eq!(fixture.witness(), stable);
}
#[test]
fn foreign_truncated_misbound_and_wrong_embedded_identity_targets_never_mint_tokens() {
    for case in 0..5 {
        let mut fixture = Fixture::new(base());
        let new = RecordKey::Meta("new raw slot".into());
        let change = match case {
            0 => Change {
                element: ElementId::from_bytes([0xee; 16]),
                expected: None,
                value: Some(b"foreign raw payload".to_vec()),
            },
            1 => {
                let mut value = b"gbbr\x01".to_vec();
                value.extend(20u32.to_be_bytes());
                value.extend([0, b'x']);
                Change {
                    element: projection(&new, &[]).0,
                    expected: None,
                    value: Some(value),
                }
            }
            2 => Change {
                element: projection(&new, &[]).0,
                expected: None,
                value: Some(projection(&RecordKey::Meta("different raw key".into()), &[1]).1),
            },
            3 => {
                let key = RecordKey::Element(7);
                Change {
                    element: projection(&key, &[]).0,
                    expected: Some(Repository::blob_id(
                        &projection(&key, &fixture.snapshot.records[&key]).1,
                    )),
                    value: Some(projection(&key, &element(8, 9)).1),
                }
            }
            4 => {
                let value = fixture
                    .repository
                    .value_bounded(fixture.initial, manifest_id(), 1024)
                    .unwrap()
                    .unwrap();
                Change {
                    element: manifest_id(),
                    expected: Some(Repository::blob_id(&value)),
                    value: Some(b"changed manifest".to_vec()),
                }
            }
            _ => unreachable!(),
        };
        let target = core_target(&fixture, change);
        expect_native_rejection(&mut fixture, target);
    }
}
#[test]
fn duplicate_saved_placements_are_refused_even_when_journal_masks_them_in_recovered_state() {
    for journal in [Vec::new(), element(7, 42)] {
        let mut snapshot = base();
        snapshot.records.insert(RecordKey::Journal(7), journal);
        let mut fixture = Fixture::new(snapshot);
        let key = RecordKey::Type(7);
        let target = core_target(
            &fixture,
            Change {
                element: projection(&key, &[]).0,
                expected: None,
                value: Some(projection(&key, &element(7, 99)).1),
            },
        );
        expect_native_rejection(&mut fixture, target);
    }
}

fn marker_request(head: ContentId, previous: u8, replacement: u8, number: u128) -> CommitRequest {
    let key = RecordKey::Meta("marker".into());
    let (element, value) = projection(&key, &[replacement]);
    CommitRequest {
        branch: "main".into(),
        transaction: tx(number),
        expected_head: Some(head),
        message: "Shared native publication".into(),
        changes: vec![Change {
            element,
            expected: Some(Repository::blob_id(&projection(&key, &[previous]).1)),
            value: Some(value),
        }],
    }
}

#[test]
fn live_publication_after_comparison_preparation_rejects_stale_adoption_without_retiring_base() {
    let comparison_limits = ComparisonLimits {
        max_staged_bytes: 1 << 20,
        ..ComparisonLimits::default()
    };
    let mut fixture = Fixture::new(base());
    let mut middle = fixture.snapshot.clone();
    middle
        .records
        .insert(RecordKey::Meta("marker".into()), vec![2]);
    let middle_revision = fixture.import(
        "main",
        fixture.initial,
        2,
        "Prepared comparison target",
        &middle,
    );
    let mut session = NativeEditSession::open(
        &fixture.repository,
        "main".into(),
        fixture.initial,
        SessionLimits::default(),
    )
    .unwrap();
    let prepared = session
        .prepare_comparison(middle_revision, NativeState::Saved, comparison_limits)
        .unwrap();
    // This writer uses the SAME live repository while the session retains its
    // original baseline. No close/reopen or fabricated stale head is involved.
    let later = fixture
        .repository
        .commit(&marker_request(middle_revision, 2, 3, 3))
        .unwrap();
    let stable = fixture.witness();
    assert!(session.adopt_comparison(&prepared).is_err());
    assert_eq!(session.baseline().revision, fixture.initial);
    assert_eq!(
        fixture.repository.head("main").unwrap(),
        Some(later.revision)
    );
    assert_eq!(fixture.witness(), stable);
    let current = session
        .prepare_comparison(later.revision, NativeState::Recovered, comparison_limits)
        .unwrap();
    session.adopt_comparison(&current).unwrap();
    assert_eq!(session.baseline().revision, later.revision);
    assert_eq!(fixture.witness(), stable);
    assert!(session.adopt_comparison(&prepared).is_err());
    assert_eq!(session.baseline().revision, later.revision);
}

#[test]
fn two_live_sessions_share_repository_but_require_explicit_catch_up_after_head_conflict() {
    let fixture = Fixture::new(base());
    let project = fixture.repository.project();
    let mut first = NativeEditSession::open(
        &fixture.repository,
        "main".into(),
        fixture.initial,
        SessionLimits::default(),
    )
    .unwrap();
    let mut second = NativeEditSession::open(
        &fixture.repository,
        "main".into(),
        fixture.initial,
        SessionLimits::default(),
    )
    .unwrap();
    let key = RecordKey::Meta("marker".into());
    let initial_write = first
        .prepare(batch(
            project,
            fixture.initial,
            2,
            "First live writer",
            vec![model_change(&fixture.snapshot, key.clone(), Some(vec![2]))],
        ))
        .unwrap();
    let conflicting = second
        .prepare(batch(
            project,
            fixture.initial,
            3,
            "Second stale writer",
            vec![model_change(&fixture.snapshot, key.clone(), Some(vec![3]))],
        ))
        .unwrap();
    let first_receipt = first.commit(&initial_write).unwrap();
    assert!(!first_receipt.receipt.replayed);
    let after_first = fixture.witness();
    assert!(second.commit(&conflicting).is_err());
    assert_eq!(second.baseline().revision, fixture.initial);
    assert_eq!(fixture.witness(), after_first);
    let catch_up = second
        .prepare_comparison(
            first_receipt.receipt.revision,
            NativeState::Saved,
            ComparisonLimits::default(),
        )
        .unwrap();
    second.adopt_comparison(&catch_up).unwrap();
    let mut middle = fixture.snapshot.clone();
    middle.records.insert(key.clone(), vec![2]);
    let next = second
        .prepare(batch(
            project,
            first_receipt.receipt.revision,
            4,
            "Second writer after adoption",
            vec![model_change(&middle, key, Some(vec![4]))],
        ))
        .unwrap();
    let final_receipt = second.commit(&next).unwrap();
    assert!(!final_receipt.receipt.replayed);
    let after_second = fixture.witness();
    let latest = first
        .prepare_comparison(
            final_receipt.receipt.revision,
            NativeState::Saved,
            ComparisonLimits::default(),
        )
        .unwrap();
    first.adopt_comparison(&latest).unwrap();
    let replay = first.commit(&initial_write).unwrap();
    assert!(replay.receipt.replayed);
    assert_eq!(replay.receipt.revision, first_receipt.receipt.revision);
    assert_eq!(first.baseline().revision, final_receipt.receipt.revision);
    assert_eq!(second.baseline().revision, final_receipt.receipt.revision);
    assert_eq!(
        fixture.repository.head("main").unwrap(),
        Some(final_receipt.receipt.revision)
    );
    assert_eq!(fixture.witness(), after_second);
    let mut expected = middle;
    expected
        .records
        .insert(RecordKey::Meta("marker".into()), vec![4]);
    assert_eq!(
        load_snapshot(
            &fixture.repository,
            final_receipt.receipt.revision,
            AdapterLimits::default()
        )
        .unwrap(),
        expected
    );
}

#[test]
fn live_profile_upgrade_retires_preparation_adoption_and_prepared_model_writes() {
    // Each operation encounters the upgrade as its FIRST subsequent call, so a
    // prior failed call cannot accidentally be the reason another one rejects.
    for operation in 0..5 {
        let fixture = Fixture::new(base());
        let project = fixture.repository.project();
        let mut session = NativeEditSession::open(
            &fixture.repository,
            "main".into(),
            fixture.initial,
            SessionLimits::default(),
        )
        .unwrap();
        let make = || {
            batch(
                project,
                fixture.initial,
                10,
                "Prepared before profile upgrade",
                vec![model_change(
                    &fixture.snapshot,
                    RecordKey::Meta("marker".into()),
                    Some(vec![2]),
                )],
            )
        };
        let model = session.prepare(make()).unwrap();
        let comparison = session
            .prepare_comparison(
                fixture.initial,
                NativeState::Saved,
                ComparisonLimits::default(),
            )
            .unwrap();
        let before = session.baseline();
        fixture.repository.enable_authority_journal().unwrap();
        let stable = fixture.witness();
        let transactions = fixture
            .repository
            .verify(MaintenanceLimits::default())
            .unwrap()
            .transactions;
        assert_eq!(transactions, 1);
        let rejected = match operation {
            0 => session.prepare(make()).is_err(),
            1 => session
                .prepare_comparison(
                    fixture.initial,
                    NativeState::Recovered,
                    ComparisonLimits::default(),
                )
                .is_err(),
            2 => session.adopt_comparison(&comparison).is_err(),
            3 => session.commit(&model).is_err(),
            4 => session
                .read_record(&RecordKey::Meta("marker".into()), 1024)
                .is_err(),
            _ => unreachable!(),
        };
        assert!(
            rejected,
            "operation {operation} accepted an upgraded profile"
        );
        assert_eq!(session.baseline(), before);
        assert_eq!(
            fixture.repository.head("main").unwrap(),
            Some(fixture.initial)
        );
        assert_eq!(
            fixture
                .repository
                .verify(MaintenanceLimits::default())
                .unwrap()
                .transactions,
            transactions
        );
        assert_eq!(fixture.witness(), stable);
        assert!(
            session
                .prepare_comparison(
                    fixture.initial,
                    NativeState::Saved,
                    ComparisonLimits::default()
                )
                .is_err()
        );
        drop(model);
        drop(comparison);
        assert_eq!(session.pending().unwrap().batches, 0);
    }
}

#[test]
fn strict_core_local_draft_gate_precedes_both_mutation_and_retained_receipt_replay() {
    let fixture = Fixture::new(base());
    let original = marker_request(fixture.initial, 1, 2, 2);
    let saved = fixture
        .repository
        .commit_in_local_draft_profile(&original)
        .unwrap();
    assert!(!saved.replayed);
    fixture.repository.enable_authority_journal().unwrap();
    let stable = fixture.witness();
    let transactions = fixture
        .repository
        .verify(MaintenanceLimits::default())
        .unwrap()
        .transactions;
    assert_eq!(transactions, 2);
    assert!(
        fixture
            .repository
            .commit_in_local_draft_profile(&original)
            .is_err()
    );
    let fresh = marker_request(saved.revision, 2, 3, 3);
    assert!(
        fixture
            .repository
            .commit_in_local_draft_profile(&fresh)
            .is_err()
    );
    assert_eq!(
        fixture.repository.head("main").unwrap(),
        Some(saved.revision)
    );
    assert_eq!(
        fixture
            .repository
            .verify(MaintenanceLimits::default())
            .unwrap()
            .transactions,
        transactions
    );
    assert_eq!(fixture.witness(), stable);
    // The generic writer preserves its historical draft-receipt contract; the
    // stronger local-session entry point is the one explicitly profile-gated.
    let historical = fixture.repository.commit(&original).unwrap();
    assert!(historical.replayed);
    assert_eq!(historical.revision, saved.revision);
    assert_eq!(fixture.witness(), stable);
}

#[test]
fn opening_native_sessions_never_widens_existing_configured_write_caps() {
    for limited in [
        Limits {
            max_changes: 1,
            ..Limits::default()
        },
        Limits {
            max_value_bytes: 1,
            ..Limits::default()
        },
        Limits {
            max_commit_bytes: 1,
            ..Limits::default()
        },
        Limits {
            max_message_bytes: 3,
            ..Limits::default()
        },
    ] {
        let mut fixture = Fixture::new(base());
        fixture.repository.set_limits(limited).unwrap();
        let stable = fixture.witness();
        let session = NativeEditSession::open(
            &fixture.repository,
            "main".into(),
            fixture.initial,
            SessionLimits::default(),
        )
        .unwrap();
        let configured = fixture.repository.draft_limits();
        assert_eq!(configured.max_changes, limited.max_changes);
        assert_eq!(configured.max_value_bytes, limited.max_value_bytes);
        assert_eq!(configured.max_commit_bytes, limited.max_commit_bytes);
        assert_eq!(configured.max_message_bytes, limited.max_message_bytes);
        // Historical baseline values/messages may exceed today's write caps.
        // Opening remains a read-only validation, while this new valid native
        // batch must respect the original cap intersected with session framing.
        let changes = vec![
            model_change(
                &fixture.snapshot,
                RecordKey::Meta("marker".into()),
                Some(vec![2]),
            ),
            model_change(
                &fixture.snapshot,
                RecordKey::Family(10),
                Some(vec![0xc1, 254]),
            ),
        ];
        assert!(
            session
                .prepare(batch(
                    fixture.repository.project(),
                    fixture.initial,
                    20,
                    "Configured write limit",
                    changes
                ))
                .is_err()
        );
        assert_eq!(session.pending().unwrap().batches, 0);
        assert_eq!(session.pending().unwrap().bytes, 0);
        assert_eq!(session.baseline().revision, fixture.initial);
        drop(session);
        let after = fixture.repository.draft_limits();
        assert_eq!(after.max_changes, limited.max_changes);
        assert_eq!(after.max_value_bytes, limited.max_value_bytes);
        assert_eq!(after.max_commit_bytes, limited.max_commit_bytes);
        assert_eq!(after.max_message_bytes, limited.max_message_bytes);
        assert_eq!(
            fixture.repository.head("main").unwrap(),
            Some(fixture.initial)
        );
        assert_eq!(fixture.witness(), stable);
    }
}

#[test]
fn concurrent_scoped_sessions_have_one_fresh_ack_and_one_explicit_catch_up() {
    let fixture = Fixture::new(base());
    let barrier = std::sync::Barrier::new(2);
    let results = std::thread::scope(|scope| {
        let run = |marker: u8| {
            // Release both participants even if one setup assertion fails,
            // so a regression reports its panic instead of stranding a waiter.
            let setup = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let session = NativeEditSession::open(
                    &fixture.repository,
                    "main".into(),
                    fixture.initial,
                    SessionLimits::default(),
                )
                .unwrap();
                let prepared = session
                    .prepare(batch(
                        fixture.repository.project(),
                        fixture.initial,
                        u128::from(marker),
                        "Concurrent private session writer",
                        vec![model_change(
                            &fixture.snapshot,
                            RecordKey::Meta("marker".into()),
                            Some(vec![marker]),
                        )],
                    ))
                    .unwrap();
                (session, prepared)
            }));
            // Both independently validated requests exist before either native
            // writer starts. This qualifies concurrency safety, not throughput.
            barrier.wait();
            let (mut session, prepared) =
                setup.unwrap_or_else(|panic| std::panic::resume_unwind(panic));
            let fresh = match session.commit(&prepared) {
                Ok(receipt) => {
                    assert!(!receipt.receipt.replayed);
                    assert_eq!(session.baseline().revision, receipt.receipt.revision);
                    true
                }
                Err(bimv_bimopen::Error::Core(bimv_core::Error::HeadChanged)) => {
                    assert_eq!(session.baseline().revision, fixture.initial);
                    let winner = fixture.repository.head("main").unwrap().unwrap();
                    let comparison = session
                        .prepare_comparison(
                            winner,
                            NativeState::Saved,
                            ComparisonLimits {
                                max_staged_bytes: 1 << 20,
                                ..ComparisonLimits::default()
                            },
                        )
                        .unwrap();
                    session.adopt_comparison(&comparison).unwrap();
                    assert_eq!(session.baseline().revision, winner);
                    false
                }
                Err(error) => panic!("unexpected concurrent writer outcome: {error}"),
            };
            (
                fresh,
                session.baseline().revision,
                marker,
                fixture.witness(),
            )
        };
        let first = scope.spawn(move || run(2));
        let second = scope.spawn(move || run(3));
        [first.join().unwrap(), second.join().unwrap()]
    });
    assert_eq!(results.iter().filter(|result| result.0).count(), 1);
    let winner = results.iter().find(|result| result.0).unwrap();
    for result in &results {
        assert_eq!(result.1, winner.1);
        assert_eq!(result.3, fixture.witness());
    }
    assert_eq!(fixture.repository.head("main").unwrap(), Some(winner.1));
    let mut expected = fixture.snapshot.clone();
    expected
        .records
        .insert(RecordKey::Meta("marker".into()), vec![winner.2]);
    assert_eq!(
        load_snapshot(&fixture.repository, winner.1, AdapterLimits::default()).unwrap(),
        expected
    );
    assert_eq!(
        load_snapshot(
            &fixture.repository,
            fixture.initial,
            AdapterLimits::default()
        )
        .unwrap(),
        fixture.snapshot
    );
    let stable = fixture.witness();
    let report = fixture
        .repository
        .verify(MaintenanceLimits::default())
        .unwrap();
    assert_eq!(report.transactions, 2);
    assert_eq!(report.revisions, 2);
    assert_eq!(fixture.repository.head("main").unwrap(), Some(winner.1));
    assert_eq!(fixture.witness(), stable);
}

#[test]
fn live_dag_capability_upgrade_retires_every_old_session_path_without_changing_its_base() {
    // The public base role stays LocalDraft. Each path must independently notice
    // the changed capability on its FIRST call, not inherit another rejection.
    for operation in 0..5 {
        let fixture = Fixture::new(base());
        let project = fixture.repository.project();
        let mut session = NativeEditSession::open(
            &fixture.repository,
            "main".into(),
            fixture.initial,
            SessionLimits::default(),
        )
        .unwrap();
        let make = || {
            batch(
                project,
                fixture.initial,
                210,
                "Prepared before DAG capability change",
                vec![model_change(
                    &fixture.snapshot,
                    RecordKey::Meta("marker".into()),
                    Some(vec![2]),
                )],
            )
        };
        let model = session.prepare(make()).unwrap();
        let comparison = session
            .prepare_comparison(
                fixture.initial,
                NativeState::Saved,
                ComparisonLimits::default(),
            )
            .unwrap();
        let baseline = session.baseline();
        fixture
            .repository
            .upgrade_merge_dag(MaintenanceLimits::default())
            .unwrap();
        assert_eq!(
            fixture.repository.profile().unwrap(),
            bimv_core::RepositoryProfile::LocalDraft
        );
        assert!(fixture.repository.supports_merge_dag().unwrap());
        let stable = fixture.witness();
        let rejected = match operation {
            0 => session.prepare(make()).is_err(),
            1 => session
                .prepare_comparison(
                    fixture.initial,
                    NativeState::Recovered,
                    ComparisonLimits::default(),
                )
                .is_err(),
            2 => session.adopt_comparison(&comparison).is_err(),
            3 => session.commit(&model).is_err(),
            4 => session
                .read_record(&RecordKey::Meta("marker".into()), 1024)
                .is_err(),
            _ => unreachable!(),
        };
        assert!(
            rejected,
            "operation {operation} ignored the DAG capability change"
        );
        assert_eq!(session.baseline(), baseline);
        assert_eq!(
            fixture.repository.head("main").unwrap(),
            Some(fixture.initial)
        );
        assert_eq!(
            fixture
                .repository
                .verify(MaintenanceLimits::default())
                .unwrap()
                .transactions,
            1
        );
        assert_eq!(fixture.witness(), stable);
        assert!(
            session
                .read_record(&RecordKey::Meta("marker".into()), 1024)
                .is_err()
        );
        drop(model);
        drop(comparison);
        assert_eq!(session.pending().unwrap().batches, 0);
        assert_eq!(session.pending().unwrap().bytes, 0);

        // Retirement is not a blanket ban on native sessions in DAG repositories.
        // A new complete opening captures the new capability and can write.
        let mut fresh = NativeEditSession::open(
            &fixture.repository,
            "main".into(),
            fixture.initial,
            SessionLimits::default(),
        )
        .unwrap();
        let prepared = fresh
            .prepare(batch(
                project,
                fixture.initial,
                211,
                "Freshly validated DAG session",
                vec![model_change(
                    &fixture.snapshot,
                    RecordKey::Meta("marker".into()),
                    Some(vec![2]),
                )],
            ))
            .unwrap();
        let result = fresh.commit(&prepared).unwrap();
        assert!(!result.receipt.replayed);
        assert_eq!(fresh.baseline().revision, result.receipt.revision);
        let mut expected = fixture.snapshot.clone();
        expected
            .records
            .insert(RecordKey::Meta("marker".into()), vec![2]);
        assert_eq!(
            load_snapshot(
                &fixture.repository,
                result.receipt.revision,
                AdapterLimits::default()
            )
            .unwrap(),
            expected
        );
        fixture
            .repository
            .verify(MaintenanceLimits::default())
            .unwrap();
    }
}
