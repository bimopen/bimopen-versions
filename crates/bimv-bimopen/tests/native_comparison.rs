// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Complete native comparison, bounded work and explicit cursor-adoption regressions.
#![cfg(all(feature = "native", not(target_family = "wasm")))]
#[path = "support/native_comparison_fixtures.rs"]
mod fixtures;
use bimv_bimopen::{
    AdapterLimits, NativeSnapshot, NativeState, RecordKey, diff,
    repository::{
        ImportRequest, import_snapshot,
        session::{NativeEditSession, SessionLimits, comparison::ComparisonLimits},
    },
};
use bimv_core::{
    Change, CommitRequest, ContentId, ElementId, ProjectId, Repository, TransactionId,
};
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};

struct Retained {
    // Close the native handle before temporary-directory cleanup.
    repository: Repository,
    _directory: tempfile::TempDir,
    path: PathBuf,
    before: ContentId,
    target: ContentId,
}
fn retained(before: &NativeSnapshot, after: &NativeSnapshot) -> Retained {
    let mut builder = tempfile::Builder::new();
    builder.prefix("native-comparison-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    let directory = builder.tempdir().unwrap();
    let path = directory.path().join("repository");
    let mut repository = Repository::create(&path, ProjectId::from_bytes([88; 16])).unwrap();
    let a = import_snapshot(
        &mut repository,
        before,
        &ImportRequest {
            branch: "main".into(),
            transaction: TransactionId::from_bytes([1; 16]),
            expected_head: None,
            message: "Comparison baseline".into(),
        },
        AdapterLimits::default(),
    )
    .unwrap()
    .revision
    .unwrap();
    let imported = import_snapshot(
        &mut repository,
        after,
        &ImportRequest {
            branch: "main".into(),
            transaction: TransactionId::from_bytes([2; 16]),
            expected_head: Some(a),
            message: "Comparison target".into(),
        },
        AdapterLimits::default(),
    )
    .unwrap();
    let b = if imported.unchanged {
        assert!(imported.revision.is_none_or(|revision| revision == a));
        assert!(imported.receipt.is_none());
        assert_eq!(repository.head("main").unwrap(), Some(a));
        a
    } else {
        imported
            .revision
            .expect("changed import retains a target revision")
    };
    Retained {
        repository,
        _directory: directory,
        path,
        before: a,
        target: b,
    }
}
fn witness(path: &Path) -> ContentId {
    ContentId::hash(&fs::read(path.join(".bimv-storage/witness.json")).unwrap())
}
// Independently spell the documented projection-v1 envelope; do not call a
// producer/private encoder to validate its own reported preimage commitment.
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
fn envelope(key: &RecordKey, value: &[u8]) -> Vec<u8> {
    let key = key_bytes(key);
    let mut bytes = b"gbbr\x01".to_vec();
    bytes.extend(u32::try_from(key.len()).unwrap().to_be_bytes());
    bytes.extend(key);
    bytes.extend(value);
    bytes
}
fn commitment(key: &RecordKey, value: &[u8]) -> ContentId {
    Repository::blob_id(&envelope(key, value))
}
fn projected_id(key: &RecordKey) -> ElementId {
    let mut bytes = b"bimv/bimopen-record-id/v1\0".to_vec();
    bytes.extend(key_bytes(key));
    let hash = ContentId::hash(&bytes);
    ElementId::from_bytes(hash.as_bytes()[..16].try_into().unwrap())
}
/// A valid opaque core transition with intentionally invalid native contents.
/// The adapter manifest remains untouched; the producer must check the delta.
fn generic_target(
    fixture: &mut Retained,
    key: &RecordKey,
    prior: &[u8],
    next: Option<&[u8]>,
) -> ContentId {
    fixture
        .repository
        .commit(&CommitRequest {
            branch: "main".into(),
            transaction: TransactionId::from_bytes([30; 16]),
            expected_head: Some(fixture.target),
            changes: vec![Change {
                element: projected_id(key),
                expected: Some(commitment(key, prior)),
                value: next.map(|value| envelope(key, value)),
            }],
            message: "Opaque transition for native validation".into(),
        })
        .unwrap()
        .revision
}

fn compare_pair(pair: (NativeSnapshot, NativeSnapshot), state: NativeState, samples: usize) {
    let (before, after) = pair;
    let oracle = diff(&before, &after, state, AdapterLimits::default(), samples).unwrap();
    let retained = retained(&before, &after);
    let stable = witness(&retained.path);
    let mut session = NativeEditSession::open(
        &retained.repository,
        "main".into(),
        retained.before,
        SessionLimits::default(),
    )
    .unwrap();
    let prepared = session
        .prepare_comparison(
            retained.target,
            state,
            ComparisonLimits {
                max_samples: samples,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(
        serde_json::to_value(prepared.report()).unwrap(),
        serde_json::to_value(oracle).unwrap()
    );
    assert_eq!(
        prepared.raw_events().len(),
        prepared.report().changed_records
    );
    assert_eq!(prepared.target().revision, retained.target);
    assert_eq!(prepared.target().records, after.records.len());
    let mut replay = before.clone();
    let mut keys = BTreeSet::new();
    for event in prepared.raw_events() {
        assert!(
            keys.insert(event.key.clone()),
            "one complete event per namespaced key"
        );
        assert_eq!(
            event.before.as_ref().map(|v| v.raw()),
            before.records.get(&event.key).map(Vec::as_slice)
        );
        for value in [event.before.as_ref(), event.after.as_ref()]
            .into_iter()
            .flatten()
        {
            assert_eq!(value.commitment(), commitment(&event.key, value.raw()));
        }
        match &event.after {
            Some(value) => {
                replay
                    .records
                    .insert(event.key.clone(), value.raw().to_vec());
            }
            None => {
                replay.records.remove(&event.key);
            }
        }
    }
    assert_eq!(
        replay, after,
        "complete owned raw events reconstruct target independently of samples"
    );
    let report = session.adopt_comparison(&prepared).unwrap();
    assert_eq!(report.base_revision, retained.before);
    assert_eq!(report.target_revision, retained.target);
    assert_eq!(report.observed_branch_head, retained.target);
    assert_eq!(report.changed_cursor, retained.before != retained.target);
    assert_eq!(session.baseline().revision, retained.target);
    if retained.before != retained.target {
        assert!(
            session.adopt_comparison(&prepared).is_err(),
            "old base token is not idempotent adoption authority"
        );
    }
    drop(prepared);
    assert_eq!(session.pending().unwrap().batches, 0);
    drop(session);
    assert_eq!(
        retained.repository.head("main").unwrap(),
        Some(retained.target)
    );
    assert_eq!(witness(&retained.path), stable);
}
#[test]
fn complete_producer_matches_full_diff_for_saved_and_recovered_opaque_cases() {
    for state in [NativeState::Saved, NativeState::Recovered] {
        for pair in [
            fixtures::placement_move(),
            fixtures::tombstone_removed(),
            fixtures::saved_edit_under_overlay(),
            fixtures::opaque_changes(),
            fixtures::journal_only_add(),
            fixtures::unicode_high_id(),
        ] {
            compare_pair(pair, state, 100);
        }
    }
}
#[test]
fn zero_and_one_display_sample_limits_do_not_truncate_owned_raw_events() {
    for samples in [0, 1] {
        compare_pair(fixtures::opaque_changes(), NativeState::Recovered, samples);
        compare_pair(fixtures::unicode_high_id(), NativeState::Saved, samples);
    }
}
#[test]
fn equal_revision_comparison_is_an_explicit_readonly_noop() {
    let before = fixtures::base();
    compare_pair((before.clone(), before), NativeState::Saved, 0);
}
#[test]
fn same_public_ids_on_another_physical_session_do_not_authorize_adoption() {
    let pair = fixtures::placement_move();
    let a = retained(&pair.0, &pair.1);
    let b = retained(&pair.0, &pair.1);
    assert_eq!((a.before, a.target), (b.before, b.target));
    let stable_a = witness(&a.path);
    let stable_b = witness(&b.path);
    let sa = NativeEditSession::open(
        &a.repository,
        "main".into(),
        a.before,
        SessionLimits::default(),
    )
    .unwrap();
    let mut sb = NativeEditSession::open(
        &b.repository,
        "main".into(),
        b.before,
        SessionLimits::default(),
    )
    .unwrap();
    let prepared = sa
        .prepare_comparison(a.target, NativeState::Saved, ComparisonLimits::default())
        .unwrap();
    assert!(sb.adopt_comparison(&prepared).is_err());
    assert_eq!(sb.baseline().revision, b.before);
    assert_eq!(sb.pending().unwrap().batches, 0);
    assert_eq!(witness(&a.path), stable_a);
    assert_eq!(witness(&b.path), stable_b);
}
#[test]
fn historical_target_cannot_be_adopted_when_selected_branch_has_advanced() {
    let pair = fixtures::placement_move();
    let mut fixture = retained(&pair.0, &pair.1);
    let mut third = pair.1;
    third
        .records
        .insert(RecordKey::Type(7), fixtures::element(7, 2, "Later"));
    let latest = import_snapshot(
        &mut fixture.repository,
        &third,
        &ImportRequest {
            branch: "main".into(),
            transaction: TransactionId::from_bytes([3; 16]),
            expected_head: Some(fixture.target),
            message: "Later branch state".into(),
        },
        AdapterLimits::default(),
    )
    .unwrap()
    .revision
    .unwrap();
    let stable = witness(&fixture.path);
    let mut session = NativeEditSession::open(
        &fixture.repository,
        "main".into(),
        fixture.before,
        SessionLimits::default(),
    )
    .unwrap();
    let prepared = session
        .prepare_comparison(
            fixture.target,
            NativeState::Saved,
            ComparisonLimits::default(),
        )
        .unwrap();
    assert!(session.adopt_comparison(&prepared).is_err());
    assert_eq!(session.baseline().revision, fixture.before);
    drop(prepared);
    assert_eq!(session.pending().unwrap().batches, 0);
    drop(session);
    assert_eq!(fixture.repository.head("main").unwrap(), Some(latest));
    assert_eq!(witness(&fixture.path), stable);
}
#[test]
fn dropping_prepared_comparison_releases_shared_count_and_bytes_without_adoption() {
    let pair = fixtures::placement_move();
    let fixture = retained(&pair.0, &pair.1);
    let session = NativeEditSession::open(
        &fixture.repository,
        "main".into(),
        fixture.before,
        SessionLimits {
            max_pending_batches: 1,
            ..Default::default()
        },
    )
    .unwrap();
    let limits = ComparisonLimits {
        max_staged_bytes: 16 << 10,
        ..Default::default()
    };
    let prepared = session
        .prepare_comparison(fixture.target, NativeState::Saved, limits)
        .unwrap();
    assert_eq!(session.pending().unwrap().batches, 1);
    assert!(session.pending().unwrap().bytes > 0);
    assert!(
        session
            .prepare_comparison(fixture.target, NativeState::Saved, limits)
            .is_err()
    );
    drop(prepared);
    assert_eq!(session.pending().unwrap().batches, 0);
    assert_eq!(session.pending().unwrap().bytes, 0);
    assert_eq!(session.baseline().revision, fixture.before);
    drop(
        session
            .prepare_comparison(fixture.target, NativeState::Saved, limits)
            .unwrap(),
    );
    assert_eq!(session.pending().unwrap().batches, 0);
}
#[test]
fn exact_observed_work_caps_succeed_and_each_one_below_refuses_without_cursor_or_lease_leak() {
    let mut after = fixtures::base();
    after
        .records
        .insert(RecordKey::Element(7), fixtures::element(7, 2, "Edited"));
    let fixture = retained(&fixtures::base(), &after);
    let stable = witness(&fixture.path);
    let session = NativeEditSession::open(
        &fixture.repository,
        "main".into(),
        fixture.before,
        SessionLimits::default(),
    )
    .unwrap();
    let prepared = session
        .prepare_comparison(
            fixture.target,
            NativeState::Recovered,
            ComparisonLimits::default(),
        )
        .unwrap();
    let work = prepared.work();
    drop(prepared);
    let exact = ComparisonLimits {
        core: bimv_core::tree::ChangeLimits {
            max_node_reads: work.core.nodes_read,
            max_read_bytes: work.core.node_bytes,
            max_changes: work.core.changes,
            max_pending_work: work.core.peak_pending_work,
            max_work: work.core.work,
        },
        max_point_reads: work.point_reads,
        max_envelope_bytes: work.envelope_bytes,
        max_staged_bytes: work.staging_bytes_charged,
        max_touched_ids: work.touched_ids,
        max_samples: 100,
    };
    drop(
        session
            .prepare_comparison(fixture.target, NativeState::Recovered, exact)
            .unwrap(),
    );
    for field in 0..9 {
        let mut limits = exact;
        match field {
            0 => limits.core.max_node_reads -= 1,
            1 => limits.core.max_read_bytes -= 1,
            2 => limits.core.max_changes -= 1,
            3 => limits.core.max_pending_work -= 1,
            4 => limits.core.max_work -= 1,
            5 => limits.max_point_reads -= 1,
            6 => limits.max_envelope_bytes -= 1,
            7 => limits.max_staged_bytes -= 1,
            8 => limits.max_touched_ids -= 1,
            _ => unreachable!(),
        }
        assert!(
            session
                .prepare_comparison(fixture.target, NativeState::Recovered, limits)
                .is_err(),
            "one-below field {field}"
        );
        assert_eq!(session.baseline().revision, fixture.before);
        assert_eq!(session.pending().unwrap().batches, 0);
        assert_eq!(session.pending().unwrap().bytes, 0);
    }
    assert_eq!(witness(&fixture.path), stable);
    drop(
        session
            .prepare_comparison(fixture.target, NativeState::Recovered, exact)
            .unwrap(),
    );
}

#[test]
fn mandatory_metadata_deletions_are_rejected_without_a_cursor_or_lease_change() {
    for name in ["format", "version", "header"] {
        for state in [NativeState::Saved, NativeState::Recovered] {
            let before = fixtures::base();
            let key = RecordKey::Meta(name.into());
            let mut fixture = retained(&before, &before);
            let target = generic_target(&mut fixture, &key, &before.records[&key], None);
            let stable = witness(&fixture.path);
            let session = NativeEditSession::open(
                &fixture.repository,
                "main".into(),
                fixture.before,
                SessionLimits::default(),
            )
            .unwrap();
            assert!(
                matches!(
                    session.prepare_comparison(target, state, ComparisonLimits::default()),
                    Err(bimv_bimopen::Error::Invalid(
                        "delete mandatory native metadata"
                    ))
                ),
                "mandatory {name} in {state:?}"
            );
            assert_eq!(session.baseline().revision, fixture.before);
            assert_eq!(session.pending().unwrap().batches, 0);
            assert_eq!(session.pending().unwrap().bytes, 0);
            assert!(
                session
                    .read_record(&RecordKey::Element(7), 1024)
                    .unwrap()
                    .is_some()
            );
            drop(session);
            assert_eq!(fixture.repository.head("main").unwrap(), Some(target));
            assert_eq!(witness(&fixture.path), stable);
        }
    }
}
#[test]
fn target_codec_change_is_not_an_implicit_native_migration() {
    let before = fixtures::base();
    let key = RecordKey::Meta("version".into());
    let mut fixture = retained(&before, &before);
    let target = generic_target(
        &mut fixture,
        &key,
        &before.records[&key],
        Some(&3u32.to_le_bytes()),
    );
    let stable = witness(&fixture.path);
    let session = NativeEditSession::open(
        &fixture.repository,
        "main".into(),
        fixture.before,
        SessionLimits::default(),
    )
    .unwrap();
    for state in [NativeState::Saved, NativeState::Recovered] {
        assert!(matches!(
            session.prepare_comparison(target, state, ComparisonLimits::default()),
            Err(bimv_bimopen::Error::Invalid(
                "incremental native codec change"
            ))
        ));
        assert_eq!(session.baseline().revision, fixture.before);
        assert_eq!(session.pending().unwrap().batches, 0);
        assert_eq!(session.pending().unwrap().bytes, 0);
    }
    drop(session);
    assert_eq!(fixture.repository.head("main").unwrap(), Some(target));
    assert_eq!(witness(&fixture.path), stable);
}
#[test]
fn missing_storage_witness_blocks_preparation_on_a_warmed_session() {
    let pair = fixtures::placement_move();
    let fixture = retained(&pair.0, &pair.1);
    let session = NativeEditSession::open(
        &fixture.repository,
        "main".into(),
        fixture.before,
        SessionLimits::default(),
    )
    .unwrap();
    drop(
        session
            .prepare_comparison(
                fixture.target,
                NativeState::Saved,
                ComparisonLimits::default(),
            )
            .unwrap(),
    );
    let path = fixture.path.join(".bimv-storage/witness.json");
    fs::remove_file(&path).unwrap();
    assert!(
        session
            .prepare_comparison(
                fixture.target,
                NativeState::Saved,
                ComparisonLimits::default()
            )
            .is_err()
    );
    assert_eq!(session.baseline().revision, fixture.before);
    assert!(session.read_record(&RecordKey::Element(7), 1024).is_err());
    assert!(
        !path.exists(),
        "a failed comparison must not recreate the witness"
    );
}
#[test]
fn missing_storage_witness_blocks_adoption_of_an_already_prepared_result() {
    let pair = fixtures::placement_move();
    let fixture = retained(&pair.0, &pair.1);
    let mut session = NativeEditSession::open(
        &fixture.repository,
        "main".into(),
        fixture.before,
        SessionLimits::default(),
    )
    .unwrap();
    let prepared = session
        .prepare_comparison(
            fixture.target,
            NativeState::Saved,
            ComparisonLimits::default(),
        )
        .unwrap();
    let path = fixture.path.join(".bimv-storage/witness.json");
    fs::remove_file(&path).unwrap();
    assert!(session.adopt_comparison(&prepared).is_err());
    assert_eq!(session.baseline().revision, fixture.before);
    assert!(session.read_record(&RecordKey::Element(7), 1024).is_err());
    assert!(
        !path.exists(),
        "adoption must not repair or downgrade storage protection"
    );
}
#[test]
fn unchanged_large_opaque_blob_is_omitted_from_delta_payload_budgets() {
    let mut before = fixtures::base();
    let blob = RecordKey::Blob(vec![255, 0, 128, 1]);
    before.records.insert(blob.clone(), vec![0xc1; 1 << 20]);
    let mut after = before.clone();
    after
        .records
        .insert(RecordKey::Element(7), fixtures::element(7, 1, "Changed"));
    let oracle = diff(
        &before,
        &after,
        NativeState::Recovered,
        AdapterLimits::default(),
        100,
    )
    .unwrap();
    let fixture = retained(&before, &after);
    let stable = witness(&fixture.path);
    // Opening intentionally validates the complete baseline, including the blob.
    // Only the subsequent comparison is subject to these small payload budgets.
    let mut session = NativeEditSession::open(
        &fixture.repository,
        "main".into(),
        fixture.before,
        SessionLimits::default(),
    )
    .unwrap();
    let prepared = session
        .prepare_comparison(
            fixture.target,
            NativeState::Recovered,
            ComparisonLimits {
                max_point_reads: 64,
                max_envelope_bytes: 16 << 10,
                max_staged_bytes: 16 << 10,
                max_touched_ids: 1,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(
        serde_json::to_value(prepared.report()).unwrap(),
        serde_json::to_value(oracle).unwrap()
    );
    assert_eq!(prepared.raw_events().len(), 1);
    assert_eq!(prepared.raw_events()[0].key, RecordKey::Element(7));
    assert!(prepared.raw_events().iter().all(|event| event.key != blob));
    assert!(prepared.work().envelope_bytes <= 16 << 10);
    assert!(prepared.work().staging_bytes_charged <= 16 << 10);
    assert_eq!(prepared.work().touched_ids, 1);
    assert!(session.adopt_comparison(&prepared).unwrap().changed_cursor);
    drop(prepared);
    assert_eq!(session.pending().unwrap().batches, 0);
    assert_eq!(session.pending().unwrap().bytes, 0);
    drop(session);
    assert_eq!(
        fixture.repository.head("main").unwrap(),
        Some(fixture.target)
    );
    assert_eq!(witness(&fixture.path), stable);
}
