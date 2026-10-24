// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
#![cfg(all(feature = "native", not(target_family = "wasm")))]
//! Independent full graph oracles for bounded, atomic session-local reference updates.
use gitb_bimopen::{
    AdapterLimits, NativeSnapshot, RecordKey,
    references::{self, ReferenceAudit, ReferenceLimits},
    repository::session::{NativeBatch, NativeRecordChange},
    repository::{ImportRequest, import_snapshot, load_snapshot},
};
use gitb_core::{ContentId, MaintenanceLimits, ProjectId, Repository, TransactionId};
use serde_json::{Value, json};
use std::{fs, path::PathBuf};
fn tx(n: u128) -> TransactionId {
    TransactionId::from_bytes(n.to_be_bytes())
}
fn pack(bytes: &mut Vec<u8>, value: &Value) {
    match value {
        Value::Null => bytes.push(0xc0),
        Value::Bool(v) => bytes.push(if *v { 0xc3 } else { 0xc2 }),
        Value::Number(v) => {
            bytes.push(0xcf);
            bytes.extend(v.as_u64().unwrap().to_be_bytes());
        }
        Value::String(v) => {
            bytes.push(0xdb);
            bytes.extend(u32::try_from(v.len()).unwrap().to_be_bytes());
            bytes.extend(v.as_bytes());
        }
        Value::Array(v) => {
            bytes.push(0xdd);
            bytes.extend(u32::try_from(v.len()).unwrap().to_be_bytes());
            for x in v {
                pack(bytes, x);
            }
        }
        Value::Object(v) => {
            bytes.push(0xdf);
            bytes.extend(u32::try_from(v.len()).unwrap().to_be_bytes());
            for (k, v) in v {
                pack(bytes, &Value::String(k.clone()));
                pack(bytes, v);
            }
        }
    }
}
fn raw(v: Value) -> Vec<u8> {
    let mut bytes = Vec::new();
    pack(&mut bytes, &v);
    bytes
}
fn element(id: u64, kind: &str, mut fields: Value) -> Vec<u8> {
    fields["id"] = json!(id);
    fields["element"] = json!(kind);
    let mut bytes = vec![1];
    pack(&mut bytes, &fields);
    bytes
}
fn wall(id: u64) -> Vec<u8> {
    element(
        id,
        "Wall",
        json!({"wall_type":2,"base_level":1,"top":{"Height":3},"ordinary_integer":999}),
    )
}
fn opening(id: u64, host: u64) -> Vec<u8> {
    element(
        id,
        "Opening",
        json!({"opening_type":3,"host":host,"ordinary_integer":777}),
    )
}
fn snapshot(extra: usize) -> NativeSnapshot {
    let mut records: std::collections::BTreeMap<_, _> = [
        (RecordKey::Meta("format".into()), b"bimopen".to_vec()),
        (
            RecordKey::Meta("version".into()),
            2u32.to_le_bytes().to_vec(),
        ),
        (
            RecordKey::Meta("header".into()),
            raw(json!({"format":"bimopen","version":1,"pinned":[7,7,9]})),
        ),
        (RecordKey::Meta("unknown-λ".into()), vec![0, 255, 0xc1]),
        (RecordKey::Element(1), element(1, "Level", json!({}))),
        (RecordKey::Type(2), element(2, "WallType", json!({}))),
        (RecordKey::Type(3), element(3, "OpeningType", json!({}))),
        (RecordKey::Element(7), wall(7)),
        (RecordKey::Element(9), wall(9)),
        (RecordKey::Element(8), opening(8, 7)),
        (RecordKey::Blob(vec![255, 0]), vec![0xc1, 255]),
    ]
    .into();
    for n in 0..extra {
        let id = 10 + n as u64;
        records.insert(RecordKey::Element(id), opening(id, 7));
    }
    NativeSnapshot { records }
}
fn key_bytes(key: &RecordKey) -> Vec<u8> {
    let (tag, payload) = match key {
        RecordKey::Meta(s) => (0, s.as_bytes().to_vec()),
        RecordKey::Element(id) => (1, id.to_be_bytes().to_vec()),
        RecordKey::Type(id) => (2, id.to_be_bytes().to_vec()),
        RecordKey::View(id) => (3, id.to_be_bytes().to_vec()),
        RecordKey::Blob(b) => (4, b.clone()),
        RecordKey::Family(id) => (5, id.to_be_bytes().to_vec()),
        RecordKey::Journal(id) => (6, id.to_be_bytes().to_vec()),
    };
    let mut bytes = vec![tag];
    bytes.extend(payload);
    bytes
}
fn preimage(key: &RecordKey, raw: &[u8]) -> ContentId {
    let key = key_bytes(key);
    let mut envelope = b"gbbr\x01".to_vec();
    envelope.extend(u32::try_from(key.len()).unwrap().to_be_bytes());
    envelope.extend(key);
    envelope.extend(raw);
    Repository::blob_id(&envelope)
}
fn change(s: &NativeSnapshot, key: RecordKey, replacement: Option<Vec<u8>>) -> NativeRecordChange {
    NativeRecordChange {
        expected_record: s.records.get(&key).map(|raw| preimage(&key, raw)),
        key,
        replacement,
    }
}
fn copy_changes(changes: &[NativeRecordChange]) -> Vec<NativeRecordChange> {
    changes
        .iter()
        .map(|change| NativeRecordChange {
            key: change.key.clone(),
            expected_record: change.expected_record,
            replacement: change.replacement.clone(),
        })
        .collect()
}
fn batch(
    project: ProjectId,
    head: ContentId,
    n: u128,
    changes: Vec<NativeRecordChange>,
) -> NativeBatch {
    NativeBatch {
        projection: 1,
        native_version: 2,
        project,
        branch: "main".into(),
        expected_head: head,
        transaction: tx(n),
        message: format!("Indexed native update {n}"),
        changes,
    }
}
struct Fixture {
    repo: Repository,
    path: PathBuf,
    initial: ContentId,
    snapshot: NativeSnapshot,
    _directory: tempfile::TempDir,
}
impl Fixture {
    fn new(snapshot: NativeSnapshot) -> Self {
        let parent = std::env::var_os("TMPDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.local/tmp"));
        fs::create_dir_all(&parent).unwrap();
        let mut builder = tempfile::Builder::new();
        builder.prefix("native-reference-index-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(fs::Permissions::from_mode(0o700));
        }
        let directory = builder.tempdir_in(parent).unwrap();
        let path = directory.path().join("repository");
        let mut repo = Repository::create(&path, ProjectId::from_bytes([171; 16])).unwrap();
        let initial = import_snapshot(
            &mut repo,
            &snapshot,
            &ImportRequest {
                branch: "main".into(),
                transaction: tx(1),
                expected_head: None,
                message: "Independent indexed baseline".into(),
            },
            AdapterLimits::default(),
        )
        .unwrap()
        .revision
        .unwrap();
        Self {
            repo,
            path,
            initial,
            snapshot,
            _directory: directory,
        }
    }
    fn unchanged(&self) -> (Vec<u8>, Vec<u8>) {
        let mut bytes = Vec::new();
        self.repo
            .write_backup(&mut bytes, MaintenanceLimits::default())
            .unwrap();
        (
            bytes,
            fs::read(self.path.join(".gitb-storage/witness.json")).unwrap(),
        )
    }
}
fn complete(snapshot: &NativeSnapshot) -> ReferenceAudit {
    references::audit_snapshot(snapshot, ReferenceLimits::default()).unwrap()
}

fn limits() -> gitb_bimopen::repository::session::indexed::IndexedSessionLimits {
    let mut limits = gitb_bimopen::repository::session::indexed::IndexedSessionLimits::default();
    limits.index.max_update_bytes = 1 << 20;
    limits
}
fn open(
    f: &Fixture,
    limits: gitb_bimopen::repository::session::indexed::IndexedSessionLimits,
) -> gitb_bimopen::repository::session::indexed::IndexedNativeSession<'_> {
    gitb_bimopen::repository::session::indexed::IndexedNativeSession::open(
        &f.repo,
        "main".into(),
        f.initial,
        limits,
    )
    .unwrap()
}
fn sort_edges(edges: &mut [gitb_bimopen::references::ReferenceEdge]) {
    edges.sort_by(|a, b| {
        (a.target, &a.source, a.path, a.expected_kinds).cmp(&(
            b.target,
            &b.source,
            b.path,
            b.expected_kinds,
        ))
    });
}
fn assert_index(
    index: &gitb_bimopen::reference_index::ReferenceIndex,
    expected: &NativeSnapshot,
    project: ProjectId,
    revision: ContentId,
) {
    let oracle = complete(expected);
    let actual = index.summary();
    let full = oracle.summary();
    assert_eq!(
        actual.source,
        gitb_bimopen::references::ReferenceSource::Revision { project, revision }
    );
    assert_eq!(
        (actual.records, actual.elements, actual.edges),
        (full.records, full.elements, full.edges)
    );
    assert_eq!(
        (actual.missing_targets, actual.unexpected_target_kinds),
        (full.missing_targets, full.unexpected_target_kinds)
    );
    assert_eq!(
        (actual.unsupported_records, actual.unsupported_observations),
        (full.unsupported_records, full.unsupported_observations)
    );
    assert!(!actual.complete_reference_coverage && !actual.semantically_validated);
    let mut nodes = Vec::new();
    index
        .visit_nodes(&mut |node| {
            nodes.push(node.clone());
            Ok(())
        })
        .unwrap();
    assert_eq!(nodes, oracle.nodes().cloned().collect::<Vec<_>>());
    let mut edges = Vec::new();
    index
        .visit_edges(&mut |edge| {
            edges.push(edge.clone());
            Ok(())
        })
        .unwrap();
    sort_edges(&mut edges);
    let mut full_edges = oracle.edges().to_vec();
    sort_edges(&mut full_edges);
    assert_eq!(edges, full_edges);
    let mut targets: std::collections::BTreeSet<_> = oracle.nodes().map(|node| node.id).collect();
    targets.extend(full_edges.iter().map(|edge| edge.target));
    targets.insert(u64::MAX);
    for target in targets {
        let query = index.dependents(target, 3, 64 << 10).unwrap();
        let expected = oracle.dependents(target);
        assert_eq!(query.total, expected.len());
        assert_eq!(query.samples.len(), expected.len().min(3));
        assert_eq!(query.truncated, expected.len() > 3);
        assert_eq!(query.source, actual.source);
        assert!(!query.complete_reference_coverage && !query.semantically_validated);
        for edge in &query.samples {
            assert!(expected.contains(edge));
        }
        if expected.len() <= 3 {
            let mut actual = query.samples;
            sort_edges(&mut actual);
            let mut expected = expected.to_vec();
            sort_edges(&mut expected);
            assert_eq!(actual, expected);
        }
    }
}
fn apply_expected(snapshot: &mut NativeSnapshot, changes: &[NativeRecordChange]) {
    for change in changes {
        match &change.replacement {
            Some(value) => {
                snapshot.records.insert(change.key.clone(), value.clone());
            }
            None => {
                snapshot.records.remove(&change.key);
            }
        }
    }
}
fn assert_current(
    f: &Fixture,
    session: &gitb_bimopen::repository::session::indexed::IndexedNativeSession<'_>,
    expected: &NativeSnapshot,
) {
    let revision = session.baseline().revision;
    assert_eq!(f.repo.head("main").unwrap(), Some(revision));
    assert_eq!(
        load_snapshot(&f.repo, revision, AdapterLimits::default()).unwrap(),
        *expected
    );
    assert_index(
        session.index().unwrap(),
        expected,
        f.repo.project(),
        revision,
    );
}

#[test]
fn ten_thousand_record_hot_fanout_does_not_expand_an_unchanged_target_neighborhood() {
    let f = Fixture::new(snapshot(10_000));
    let mut caps = limits();
    caps.index.max_affected_edges = 32;
    let mut session = open(&f, caps);
    assert_eq!(session.index().unwrap().summary().edges, 20_009);
    assert_eq!(
        session
            .index()
            .unwrap()
            .dependents(7, 0, 4096)
            .unwrap()
            .total,
        10_003
    );
    let changes = vec![change(
        &f.snapshot,
        RecordKey::Element(8),
        Some(opening(8, 9)),
    )];
    let prepared = session
        .prepare(batch(
            f.repo.project(),
            f.initial,
            10,
            copy_changes(&changes),
        ))
        .unwrap();
    let work = prepared.index_work();
    assert_eq!(work.parsed_records, 1);
    assert!(work.edge_visits <= 8);
    assert!(work.copied_nodes < 512);
    assert!(work.bytes_charged < caps.index.max_update_bytes);
    let result = session.commit(&prepared).unwrap();
    assert!(!result.receipt.replayed);
    let mut expected = f.snapshot.clone();
    apply_expected(&mut expected, &changes);
    assert_eq!(
        session
            .index()
            .unwrap()
            .dependents(7, 0, 4096)
            .unwrap()
            .total,
        10_002
    );
    assert_eq!(
        session
            .index()
            .unwrap()
            .dependents(9, 0, 4096)
            .unwrap()
            .total,
        2
    );
    assert_current(&f, &session, &expected);
    f.repo.verify(MaintenanceLimits::default()).unwrap();
}

#[test]
fn deterministic_mixed_batches_match_complete_raw_and_reference_oracles() {
    let f = Fixture::new(snapshot(100));
    let mut session = open(&f, limits());
    let mut expected = f.snapshot.clone();
    let mut head = f.initial;
    let mut seed = 0xd12a_6734_9190_aa31u64;
    for step in 0..160u128 {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let id = 10 + (seed % 100);
        let mut changes = match step % 8 {
            0 => vec![change(
                &expected,
                RecordKey::Element(id),
                Some(opening(id, if seed & 1 == 0 { 7 } else { 9 })),
            )],
            1 => vec![change(
                &expected,
                RecordKey::Meta("unknown-λ".into()),
                Some(seed.to_be_bytes().to_vec()),
            )],
            2 => vec![change(
                &expected,
                RecordKey::Blob(vec![255, 0]),
                Some(if seed & 1 == 0 {
                    Vec::new()
                } else {
                    seed.to_le_bytes().to_vec()
                }),
            )],
            3 => {
                let old = [
                    RecordKey::Element(8),
                    RecordKey::Type(8),
                    RecordKey::View(8),
                ]
                .into_iter()
                .find(|key| expected.records.contains_key(key))
                .unwrap();
                let new = match old {
                    RecordKey::Element(_) => RecordKey::Type(8),
                    RecordKey::Type(_) => RecordKey::View(8),
                    _ => RecordKey::Element(8),
                };
                vec![
                    change(&expected, old, None),
                    change(&expected, new, Some(opening(8, 7))),
                ]
            }
            4 => vec![change(
                &expected,
                RecordKey::Element(7),
                Some(element(
                    7,
                    if step % 16 == 4 { "Level" } else { "Wall" },
                    if step % 16 == 4 {
                        json!({})
                    } else {
                        json!({"wall_type":2,"base_level":1,"top":{"Height":3}})
                    },
                )),
            )],
            5 => vec![change(
                &expected,
                RecordKey::Meta("header".into()),
                Some(raw(
                    json!({"format":"bimopen","version":1,"pinned":[7,7,9,u64::MAX]}),
                )),
            )],
            6 => vec![change(
                &expected,
                RecordKey::Element(9),
                if expected.records.contains_key(&RecordKey::Element(9)) {
                    None
                } else {
                    Some(wall(9))
                },
            )],
            _ => vec![change(
                &expected,
                RecordKey::Family(u64::MAX),
                Some(seed.to_be_bytes().to_vec()),
            )],
        };
        changes.sort_by(|a, b| a.key.cmp(&b.key));
        let prepared = session
            .prepare(batch(
                f.repo.project(),
                head,
                100 + step,
                copy_changes(&changes),
            ))
            .unwrap();
        let result = session.commit(&prepared).unwrap();
        head = result.receipt.revision;
        apply_expected(&mut expected, &changes);
        assert_current(&f, &session, &expected);
    }
    assert_eq!(
        load_snapshot(&f.repo, f.initial, AdapterLimits::default()).unwrap(),
        f.snapshot
    );
    f.repo.verify(MaintenanceLimits::default()).unwrap();
}

#[test]
fn target_kind_and_deletion_reclassify_unchanged_incoming_references() {
    let f = Fixture::new(snapshot(300));
    let mut session = open(&f, limits());
    let mut expected = f.snapshot.clone();
    let kind = vec![change(
        &expected,
        RecordKey::Element(7),
        Some(element(7, "Level", json!({}))),
    )];
    let prepared = session
        .prepare(batch(f.repo.project(), f.initial, 10, copy_changes(&kind)))
        .unwrap();
    assert!(prepared.index_work().edge_visits >= 606);
    let result = session.commit(&prepared).unwrap();
    apply_expected(&mut expected, &kind);
    assert_eq!(
        session.index().unwrap().summary().unexpected_target_kinds,
        301
    );
    assert_current(&f, &session, &expected);
    let deletion = vec![change(&expected, RecordKey::Element(7), None)];
    let prepared = session
        .prepare(batch(
            f.repo.project(),
            result.receipt.revision,
            11,
            copy_changes(&deletion),
        ))
        .unwrap();
    session.commit(&prepared).unwrap();
    apply_expected(&mut expected, &deletion);
    assert_eq!(session.index().unwrap().summary().missing_targets, 303);
    assert_current(&f, &session, &expected);
}

#[test]
fn affected_edges_and_allocated_update_bytes_enforce_exact_boundaries_without_publication() {
    let f = Fixture::new(snapshot(100));
    let make = || {
        batch(
            f.repo.project(),
            f.initial,
            10,
            vec![change(
                &f.snapshot,
                RecordKey::Element(7),
                Some(element(7, "Level", json!({}))),
            )],
        )
    };
    let measured = {
        let session = open(&f, limits());
        let prepared = session.prepare(make()).unwrap();
        prepared.index_work()
    };
    let stable = f.unchanged();
    for axis in 0..2 {
        let mut exact = limits();
        if axis == 0 {
            exact.index.max_affected_edges = measured.edge_visits;
        } else {
            exact.index.max_update_bytes = measured.bytes_charged;
        }
        let session = open(&f, exact);
        let prepared = session.prepare(make()).unwrap();
        assert_eq!(prepared.index_work().edge_visits, measured.edge_visits);
        assert_eq!(prepared.index_work().bytes_charged, measured.bytes_charged);
        drop(prepared);
        assert_eq!(session.pending().unwrap().batches, 0);
        drop(session);
        let mut below = exact;
        if axis == 0 {
            below.index.max_affected_edges -= 1;
        } else {
            below.index.max_update_bytes -= 1;
        }
        let session = open(&f, below);
        assert!(session.prepare(make()).is_err());
        assert_eq!(session.pending().unwrap().batches, 0);
        assert_index(
            session.index().unwrap(),
            &f.snapshot,
            f.repo.project(),
            f.initial,
        );
        assert_eq!(f.unchanged(), stable);
    }
}

#[test]
fn retained_retries_after_later_edits_do_not_rewind_index_or_historical_raw_state() {
    let f = Fixture::new(snapshot(10));
    let mut session = open(&f, limits());
    let mut expected = f.snapshot.clone();
    let first_changes = vec![change(
        &expected,
        RecordKey::Element(8),
        Some(opening(8, 9)),
    )];
    let first = session
        .prepare(batch(
            f.repo.project(),
            f.initial,
            10,
            copy_changes(&first_changes),
        ))
        .unwrap();
    let a = session.commit(&first).unwrap();
    apply_expected(&mut expected, &first_changes);
    let first_snapshot = expected.clone();
    let second_changes = vec![change(
        &expected,
        RecordKey::Meta("unknown-λ".into()),
        Some(vec![9, 0, 255]),
    )];
    let second = session
        .prepare(batch(
            f.repo.project(),
            a.receipt.revision,
            11,
            copy_changes(&second_changes),
        ))
        .unwrap();
    let b = session.commit(&second).unwrap();
    apply_expected(&mut expected, &second_changes);
    let stable = f.unchanged();
    let replay = session.commit(&first).unwrap();
    assert!(replay.receipt.replayed);
    assert_eq!(replay.receipt.revision, a.receipt.revision);
    assert_eq!(replay.session_revision, b.receipt.revision);
    assert_eq!(f.unchanged(), stable);
    assert_current(&f, &session, &expected);
    assert_eq!(
        load_snapshot(&f.repo, a.receipt.revision, AdapterLimits::default()).unwrap(),
        first_snapshot
    );
}

#[test]
fn stale_and_foreign_preparations_never_publish_roots_or_rewind_a_private_snapshot() {
    let f = Fixture::new(snapshot(5));
    let mut a = open(&f, limits());
    let mut b = open(&f, limits());
    let changes = vec![change(
        &f.snapshot,
        RecordKey::Element(8),
        Some(opening(8, 9)),
    )];
    let winning = a
        .prepare(batch(
            f.repo.project(),
            f.initial,
            10,
            copy_changes(&changes),
        ))
        .unwrap();
    let losing = b
        .prepare(batch(
            f.repo.project(),
            f.initial,
            11,
            vec![change(
                &f.snapshot,
                RecordKey::Element(8),
                Some(opening(8, 777)),
            )],
        ))
        .unwrap();
    let stable = f.unchanged();
    assert!(b.commit(&winning).is_err());
    assert_eq!(f.unchanged(), stable);
    let result = a.commit(&winning).unwrap();
    let stable = f.unchanged();
    assert!(matches!(
        b.commit(&losing),
        Err(gitb_bimopen::Error::Core(gitb_core::Error::HeadChanged))
    ));
    assert_eq!(f.unchanged(), stable);
    assert_eq!(b.baseline().revision, f.initial);
    assert_index(b.index().unwrap(), &f.snapshot, f.repo.project(), f.initial);
    let mut expected = f.snapshot.clone();
    apply_expected(&mut expected, &changes);
    assert_current(&f, &a, &expected);
    let reopened = gitb_bimopen::repository::session::indexed::IndexedNativeSession::open(
        &f.repo,
        "main".into(),
        result.receipt.revision,
        limits(),
    )
    .unwrap();
    assert_current(&f, &reopened, &expected);
}

#[test]
fn shared_pending_reservations_release_both_slots_after_drop_and_failed_prepare() {
    let f = Fixture::new(snapshot(0));
    let mut caps = limits();
    caps.session.max_pending_batches = 4;
    let session = open(&f, caps);
    let make = |n| {
        batch(
            f.repo.project(),
            f.initial,
            n,
            vec![change(
                &f.snapshot,
                RecordKey::Element(8),
                Some(opening(8, 9)),
            )],
        )
    };
    let a = session.prepare(make(10)).unwrap();
    let held = session.pending().unwrap();
    assert_eq!(held.batches, 2);
    assert!(held.bytes >= caps.index.max_update_bytes);
    let b = session.prepare(make(11)).unwrap();
    let full = session.pending().unwrap();
    assert_eq!(full.batches, 4);
    assert!(session.prepare(make(12)).is_err());
    assert_eq!(session.pending().unwrap(), full);
    drop(b);
    assert_eq!(session.pending().unwrap(), held);
    drop(a);
    assert_eq!(session.pending().unwrap().batches, 0);
    assert_eq!(session.pending().unwrap().bytes, 0);
    let stable = f.unchanged();
    let bad = batch(
        f.repo.project(),
        f.initial,
        13,
        vec![change(
            &f.snapshot,
            RecordKey::Element(8),
            Some(vec![1, 0xc1]),
        )],
    );
    assert!(session.prepare(bad).is_err());
    assert_eq!(session.pending().unwrap().batches, 0);
    assert_eq!(f.unchanged(), stable);
}

#[test]
fn dirty_baselines_and_dirty_or_duplicate_placements_fail_before_model_or_index_changes() {
    for key in [
        RecordKey::Journal(8),
        RecordKey::Meta("journal_header".into()),
    ] {
        let f = Fixture::new(snapshot(0));
        let session = open(&f, limits());
        let stable = f.unchanged();
        let prepared = session.prepare(batch(
            f.repo.project(),
            f.initial,
            10,
            vec![change(&f.snapshot, key, Some(Vec::new()))],
        ));
        assert!(prepared.is_err());
        assert_eq!(session.pending().unwrap().batches, 0);
        assert_eq!(f.unchanged(), stable);
        assert_index(
            session.index().unwrap(),
            &f.snapshot,
            f.repo.project(),
            f.initial,
        );
    }
    let f = Fixture::new(snapshot(0));
    let session = open(&f, limits());
    let stable = f.unchanged();
    assert!(
        session
            .prepare(batch(
                f.repo.project(),
                f.initial,
                11,
                vec![change(&f.snapshot, RecordKey::View(8), Some(opening(8, 7)))]
            ))
            .is_err()
    );
    assert_eq!(f.unchanged(), stable);
    let mut dirty = snapshot(0);
    dirty.records.insert(RecordKey::Journal(8), Vec::new());
    let f = Fixture::new(dirty);
    let stable = f.unchanged();
    assert!(
        gitb_bimopen::repository::session::indexed::IndexedNativeSession::open(
            &f.repo,
            "main".into(),
            f.initial,
            limits()
        )
        .is_err()
    );
    assert_eq!(f.unchanged(), stable);
}

#[test]
fn profile_upgrade_retires_index_queries_and_prepared_publication_without_mutation() {
    for operation in 0..3 {
        let f = Fixture::new(snapshot(0));
        let mut session = open(&f, limits());
        let make = || {
            batch(
                f.repo.project(),
                f.initial,
                10,
                vec![change(
                    &f.snapshot,
                    RecordKey::Element(8),
                    Some(opening(8, 9)),
                )],
            )
        };
        let prepared = session.prepare(make()).unwrap();
        f.repo
            .upgrade_merge_dag(MaintenanceLimits::default())
            .unwrap();
        let stable = f.unchanged();
        let refused = match operation {
            0 => session.index().is_err(),
            1 => session.prepare(make()).is_err(),
            _ => session.commit(&prepared).is_err(),
        };
        assert!(refused);
        assert_eq!(session.baseline().revision, f.initial);
        assert_eq!(f.unchanged(), stable);
        let fresh = open(&f, limits());
        assert_index(
            fresh.index().unwrap(),
            &f.snapshot,
            f.repo.project(),
            f.initial,
        );
    }
}

#[test]
fn bounded_queries_keep_duplicate_occurrences_and_complete_counts_without_mutating_the_index() {
    let f = Fixture::new(snapshot(10));
    let session = open(&f, limits());
    let index = session.index().unwrap();
    let stable = f.unchanged();
    let all = index.dependents(7, usize::MAX, 64 << 10).unwrap();
    assert_eq!(all.total, 13);
    assert_eq!(all.samples.len(), 13);
    assert!(!all.truncated);
    let sample = index.dependents(7, 3, 4096).unwrap();
    assert_eq!(sample.samples[0].source, RecordKey::Meta("header".into()));
    assert_eq!(sample.samples[1], sample.samples[0]);
    assert_eq!(sample.samples[2].source, RecordKey::Element(8));
    assert!(sample.truncated);
    assert_eq!(
        serde_json::to_value(&sample).unwrap(),
        serde_json::to_value(index.dependents(7, 3, 4096).unwrap()).unwrap()
    );
    let count = index.dependents(7, 0, 4096).unwrap();
    assert_eq!(count.total, 13);
    assert!(count.samples.is_empty() && count.truncated);
    assert!(index.dependents(7, 1, 0).is_err());
    assert!(
        index
            .visit_edges(&mut |_| Err(gitb_bimopen::Error::Invalid(
                "cancelled diagnostic traversal"
            )))
            .is_err()
    );
    assert_index(index, &f.snapshot, f.repo.project(), f.initial);
    assert_eq!(f.unchanged(), stable);
}

#[test]
fn narrower_index_native_total_cap_remains_aggregate_after_successful_edits() {
    let f = Fixture::new(snapshot(0));
    let total: usize = f
        .snapshot
        .records
        .iter()
        .map(|(key, value)| key_bytes(key).len() - 1 + value.len())
        .sum();
    let mut caps = limits();
    caps.session.adapter.max_total_bytes = total + 10_000;
    caps.index.references.adapter.max_total_bytes = total + 64;
    let mut session = open(&f, caps);
    let mut expected = f.snapshot.clone();
    let first_changes = vec![change(
        &expected,
        RecordKey::Blob(vec![255, 0]),
        Some(vec![8; 34]),
    )];
    let first = session
        .prepare(batch(
            f.repo.project(),
            f.initial,
            10,
            copy_changes(&first_changes),
        ))
        .unwrap();
    let a = session.commit(&first).unwrap();
    apply_expected(&mut expected, &first_changes);
    assert_current(&f, &session, &expected);
    let stable = f.unchanged();
    let before = session.baseline();
    let too_large = vec![change(
        &expected,
        RecordKey::Meta("growth".into()),
        Some(vec![9; 40]),
    )];
    assert!(
        session
            .prepare(batch(f.repo.project(), a.receipt.revision, 11, too_large))
            .is_err()
    );
    assert_eq!(session.baseline(), before);
    assert_eq!(f.unchanged(), stable);
    assert_current(&f, &session, &expected);
    assert_eq!(session.pending().unwrap().batches, 2);
    drop(first);
    assert_eq!(session.pending().unwrap().batches, 0);
}

#[test]
fn missing_independent_witness_blocks_prepared_publication_and_retires_index_access() {
    let f = Fixture::new(snapshot(10));
    let mut session = open(&f, limits());
    let prepared = session
        .prepare(batch(
            f.repo.project(),
            f.initial,
            10,
            vec![change(
                &f.snapshot,
                RecordKey::Element(8),
                Some(opening(8, 9)),
            )],
        ))
        .unwrap();
    let baseline = session.baseline();
    let summary = serde_json::to_value(session.index().unwrap().summary()).unwrap();
    let database_path = f.path.join("repository.redb");
    let before_database = fs::read(&database_path).unwrap();
    let witness_path = f.path.join(".gitb-storage/witness.json");
    let witness = fs::read(&witness_path).unwrap();
    fs::remove_file(&witness_path).unwrap();

    assert!(session.commit(&prepared).is_err());
    assert_eq!(session.baseline(), baseline);
    assert_eq!(
        summary["source"]["revision"],
        serde_json::to_value(baseline.revision).unwrap()
    );
    assert_eq!(fs::read(&database_path).unwrap(), before_database);
    assert!(
        !witness_path.exists(),
        "refusal must not recreate independent evidence"
    );
    assert!(session.index().is_err());
    assert!(session.read_record(&RecordKey::Element(8), 4096).is_err());
    assert_eq!(session.baseline(), baseline);
    assert_eq!(fs::read(&database_path).unwrap(), before_database);

    // Restoring the fixture's exact bytes does not revive this retired facade.
    fs::write(&witness_path, &witness).unwrap();
    assert!(session.index().is_err());
    assert!(session.commit(&prepared).is_err());
    assert_eq!(session.baseline(), baseline);
    assert_eq!(fs::read(&database_path).unwrap(), before_database);
    assert_eq!(fs::read(&witness_path).unwrap(), witness);
}
