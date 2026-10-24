// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Public catch-up, complete-delta, and retained-retry oracles for indexed adoption.
#![cfg(all(feature = "native", not(target_family = "wasm")))]

use gitb_bimopen::{
    AdapterLimits, Error, NativeSnapshot, RecordKey,
    reference_index::ReferenceIndex,
    references,
    references::{ReferenceEdge, ReferenceSource},
    repository::{
        load_snapshot,
        session::{
            NativeBatch, NativeRecordChange,
            indexed::{IndexedComparisonLimits, IndexedNativeSession, IndexedSessionLimits},
        },
    },
};
use gitb_core::{
    Change, CommitRequest, ContentId, ElementId, MaintenanceLimits, ProjectId, Repository,
    TransactionId,
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, fs, path::PathBuf};

const PROJECT: ProjectId = ProjectId::from_bytes([175; 16]);
const HIGH: u64 = u64::MAX - 7;
fn tx(n: u128) -> TransactionId {
    TransactionId::from_bytes(n.to_be_bytes())
}
fn pack(out: &mut Vec<u8>, value: &Value) {
    match value {
        Value::Null => out.push(0xc0),
        Value::Bool(v) => out.push(if *v { 0xc3 } else { 0xc2 }),
        Value::Number(v) => {
            out.push(0xcf);
            out.extend(v.as_u64().unwrap().to_be_bytes());
        }
        Value::String(v) => {
            out.push(0xdb);
            out.extend(u32::try_from(v.len()).unwrap().to_be_bytes());
            out.extend(v.as_bytes());
        }
        Value::Array(v) => {
            out.push(0xdd);
            out.extend(u32::try_from(v.len()).unwrap().to_be_bytes());
            for value in v {
                pack(out, value);
            }
        }
        Value::Object(v) => {
            out.push(0xdf);
            out.extend(u32::try_from(v.len()).unwrap().to_be_bytes());
            for (key, value) in v {
                pack(out, &json!(key));
                pack(out, value);
            }
        }
    }
}
fn raw(value: Value) -> Vec<u8> {
    let mut out = Vec::new();
    pack(&mut out, &value);
    out
}
fn element(id: u64, kind: &str, mut fields: Value) -> Vec<u8> {
    fields["id"] = json!(id);
    fields["element"] = json!(kind);
    let mut out = vec![1];
    pack(&mut out, &fields);
    out
}
fn opening(id: u64, host: Value) -> Vec<u8> {
    element(
        id,
        "Opening",
        json!({"opening_type":3,"host":host,"ordinary_integer":900}),
    )
}
fn snapshot() -> NativeSnapshot {
    NativeSnapshot { records: [
        (RecordKey::Meta("format".into()),b"bimopen".to_vec()),
        (RecordKey::Meta("version".into()),2u32.to_le_bytes().to_vec()),
        (RecordKey::Meta("header".into()),raw(json!({"format":"bimopen","version":1,"pinned":[7,7,u64::MAX],"unknown_setting":false}))),
        (RecordKey::Meta("opaque-long-metadata-key".into()),vec![255,0xc1,0]),
        (RecordKey::Element(1),element(1,"Level",json!({}))),
        (RecordKey::View(4),element(4,"Level",json!({}))),
        (RecordKey::Type(2),element(2,"WallType",json!({}))),
        (RecordKey::Type(3),element(3,"OpeningType",json!({}))),
        (RecordKey::Element(7),element(7,"Wall",json!({"wall_type":2,"base_level":1,"top":{"Level":{"level":4,"offset":0}}}))),
        (RecordKey::Element(8),opening(8,json!(7))),
        (RecordKey::Element(HIGH),element(HIGH,"FutureFixtureKind",json!({"ordinary_integer":901}))),
        (RecordKey::Blob(vec![255,0]),vec![0xc1;512]),
        (RecordKey::Family(91),vec![255,0xc1,0]),
    ].into() }
}
fn key_bytes(key: &RecordKey) -> Vec<u8> {
    let (tag, bytes) = match key {
        RecordKey::Meta(v) => (0, v.as_bytes().to_vec()),
        RecordKey::Element(v) => (1, v.to_be_bytes().to_vec()),
        RecordKey::Type(v) => (2, v.to_be_bytes().to_vec()),
        RecordKey::View(v) => (3, v.to_be_bytes().to_vec()),
        RecordKey::Blob(v) => (4, v.clone()),
        RecordKey::Family(v) => (5, v.to_be_bytes().to_vec()),
        RecordKey::Journal(v) => (6, v.to_be_bytes().to_vec()),
    };
    let mut out = vec![tag];
    out.extend(bytes);
    out
}
fn short(bytes: &[u8]) -> ElementId {
    let hash = ContentId::hash(bytes);
    ElementId::from_bytes(hash.as_bytes()[..16].try_into().unwrap())
}
fn manifest_id() -> ElementId {
    short(b"gitb/bimopen-manifest-id/v1\0")
}
fn projection(key: &RecordKey, value: &[u8]) -> (ElementId, Vec<u8>) {
    let key = key_bytes(key);
    let mut identity = b"gitb/bimopen-record-id/v1\0".to_vec();
    identity.extend(&key);
    let mut envelope = b"gbbr\x01".to_vec();
    envelope.extend(u32::try_from(key.len()).unwrap().to_be_bytes());
    envelope.extend(key);
    envelope.extend(value);
    (short(&identity), envelope)
}
fn rows(snapshot: &NativeSnapshot) -> BTreeMap<ElementId, Vec<u8>> {
    let mut rows: BTreeMap<_, _> = snapshot
        .records
        .iter()
        .map(|(key, value)| projection(key, value))
        .collect();
    let mut manifest =
        b"gitb/bimopen-native-records/v1\0native=2\0identity=local-u64-v1\0".to_vec();
    manifest.extend(PROJECT.as_bytes());
    assert!(rows.insert(manifest_id(), manifest).is_none());
    rows
}
struct Fixture {
    repo: Repository,
    path: PathBuf,
    revision: ContentId,
    _directory: tempfile::TempDir,
}
impl Fixture {
    fn new(snapshot: &NativeSnapshot) -> Self {
        Self::from_rows(rows(snapshot))
    }
    fn from_rows(rows: BTreeMap<ElementId, Vec<u8>>) -> Self {
        let parent = std::env::var_os("TMPDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.local/tmp"));
        fs::create_dir_all(&parent).unwrap();
        let mut builder = tempfile::Builder::new();
        builder.prefix("native-index-adoption-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(fs::Permissions::from_mode(0o700));
        }
        let directory = builder.tempdir_in(parent).unwrap();
        let path = directory.path().join("repository");
        let repo = Repository::create(&path, PROJECT).unwrap();
        let revision = repo
            .commit(&CommitRequest {
                branch: "main".into(),
                transaction: tx(1),
                expected_head: None,
                changes: rows
                    .into_iter()
                    .map(|(element, value)| Change {
                        element,
                        expected: None,
                        value: Some(value),
                    })
                    .collect(),
                message: "Independent indexed opening fixture".into(),
            })
            .unwrap()
            .revision;
        Self {
            repo,
            path,
            revision,
            _directory: directory,
        }
    }
    fn evidence(&self) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
        let mut backup = Vec::new();
        self.repo
            .write_backup(&mut backup, MaintenanceLimits::default())
            .unwrap();
        (
            fs::read(self.path.join("repository.redb")).unwrap(),
            fs::read(self.path.join(".gitb-storage/witness.json")).unwrap(),
            backup,
        )
    }
    fn commit_snapshot(
        &self,
        before: &NativeSnapshot,
        after: &NativeSnapshot,
        parent: ContentId,
        transaction: u128,
    ) -> ContentId {
        let old = rows(before);
        let new = rows(after);
        let mut keys: std::collections::BTreeSet<_> = old.keys().copied().collect();
        keys.extend(new.keys().copied());
        let changes = keys
            .into_iter()
            .filter(|key| old.get(key) != new.get(key))
            .map(|element| Change {
                element,
                expected: old.get(&element).map(|v| Repository::blob_id(v)),
                value: new.get(&element).cloned(),
            })
            .collect();
        self.repo
            .commit(&CommitRequest {
                branch: "main".into(),
                transaction: tx(transaction),
                expected_head: Some(parent),
                changes,
                message: "Independent target snapshot".into(),
            })
            .unwrap()
            .revision
    }
}
fn sorted(edges: &mut [ReferenceEdge]) {
    edges.sort_by(|a, b| {
        (a.target, &a.source, a.path, a.expected_kinds).cmp(&(
            b.target,
            &b.source,
            b.path,
            b.expected_kinds,
        ))
    });
}
fn assert_graph(index: &ReferenceIndex, snapshot: &NativeSnapshot, revision: ContentId) {
    let audit =
        references::audit_snapshot(snapshot, references::ReferenceLimits::default()).unwrap();
    let summary = index.summary();
    let expected = audit.summary();
    assert_eq!(
        summary.source,
        ReferenceSource::Revision {
            project: PROJECT,
            revision
        }
    );
    assert_eq!(
        (summary.records, summary.elements, summary.edges),
        (expected.records, expected.elements, expected.edges)
    );
    assert_eq!(
        (
            summary.missing_targets,
            summary.unexpected_target_kinds,
            summary.unsupported_records,
            summary.unsupported_observations
        ),
        (
            expected.missing_targets,
            expected.unexpected_target_kinds,
            expected.unsupported_records,
            expected.unsupported_observations
        )
    );
    assert!(!summary.complete_reference_coverage && !summary.semantically_validated);
    let mut nodes = Vec::new();
    index
        .visit_nodes(&mut |node| {
            nodes.push(node.clone());
            Ok(())
        })
        .unwrap();
    assert_eq!(nodes, audit.nodes().cloned().collect::<Vec<_>>());
    let mut edges = Vec::new();
    index
        .visit_edges(&mut |edge| {
            edges.push(edge.clone());
            Ok(())
        })
        .unwrap();
    let mut expected = audit.edges().to_vec();
    sorted(&mut edges);
    sorted(&mut expected);
    assert_eq!(edges, expected);
    for target in [1, 2, 3, 4, 7, 8, 900, 901, HIGH, u64::MAX] {
        let query = index.dependents(target, usize::MAX, 64 << 10).unwrap();
        assert_eq!(query.source, summary.source);
        assert_eq!(query.total, audit.dependents(target).len());
        let mut samples = query.samples;
        sorted(&mut samples);
        let mut expected = audit.dependents(target).to_vec();
        sorted(&mut expected);
        assert_eq!(samples, expected);
    }
}

fn small_limits() -> IndexedSessionLimits {
    let mut limits = IndexedSessionLimits::default();
    limits.index.max_update_bytes = 1 << 20;
    limits
}
fn comparison() -> IndexedComparisonLimits {
    let mut limits = IndexedComparisonLimits::default();
    limits.comparison.max_staged_bytes = 1 << 20;
    limits
}
fn open(f: &Fixture, limits: IndexedSessionLimits) -> IndexedNativeSession<'_> {
    IndexedNativeSession::open(&f.repo, "main".into(), f.revision, limits).unwrap()
}
fn batch(
    session: &IndexedNativeSession<'_>,
    transaction: u128,
    key: RecordKey,
    replacement: Option<Vec<u8>>,
) -> NativeBatch {
    let expected_record = session
        .read_record(&key, 1 << 20)
        .unwrap()
        .map(|v| v.expected_record);
    NativeBatch {
        projection: 1,
        native_version: 2,
        project: PROJECT,
        branch: "main".into(),
        expected_head: session.baseline().revision,
        transaction: tx(transaction),
        message: "Indexed catch-up fixture".into(),
        changes: vec![NativeRecordChange {
            key,
            expected_record,
            replacement,
        }],
    }
}
fn assert_state(
    session: &IndexedNativeSession<'_>,
    expected: &NativeSnapshot,
    revision: ContentId,
) {
    assert_eq!(session.baseline().revision, revision);
    assert_graph(session.index().unwrap(), expected, revision);
    for (key, value) in &expected.records {
        let preview = session.read_record(key, 1 << 20).unwrap().unwrap();
        assert_eq!(&preview.value, value);
        assert_eq!(
            preview.expected_record,
            Repository::blob_id(&projection(key, value).1)
        );
    }
}
fn assert_head_changed<T>(result: Result<T, Error>) {
    assert!(matches!(
        result,
        Err(Error::Core(gitb_core::Error::HeadChanged))
    ));
}
fn graph_summary(session: &IndexedNativeSession<'_>) -> Value {
    serde_json::to_value(session.index().unwrap().summary()).unwrap()
}

#[test]
fn independent_sessions_loser_explicitly_adopts_winner_without_model_write() {
    let initial = snapshot();
    let f = Fixture::new(&initial);
    let mut winner = open(&f, small_limits());
    let mut loser = open(&f, small_limits());
    let a = winner
        .prepare(batch(
            &winner,
            10,
            RecordKey::Element(8),
            Some(opening(8, json!(4))),
        ))
        .unwrap();
    let b = loser
        .prepare(batch(
            &loser,
            11,
            RecordKey::Element(8),
            Some(opening(8, json!(1))),
        ))
        .unwrap();
    let acknowledged = winner.commit(&a).unwrap().receipt;
    assert_head_changed(loser.commit(&b));
    assert_state(&loser, &initial, f.revision);
    let mut target = initial.clone();
    target
        .records
        .insert(RecordKey::Element(8), opening(8, json!(4)));
    let evidence = f.evidence();
    let prepared = loser
        .prepare_comparison(acknowledged.revision, comparison())
        .unwrap();
    assert_eq!(prepared.raw_events().len(), 1);
    assert_eq!(prepared.index_work().parsed_records, 1);
    let report = loser.adopt_comparison(&prepared).unwrap();
    assert!(report.changed_cursor);
    assert_eq!(report.observed_branch_head, acknowledged.revision);
    assert_state(&winner, &target, acknowledged.revision);
    assert_state(&loser, &target, acknowledged.revision);
    assert_eq!(
        load_snapshot(&f.repo, acknowledged.revision, AdapterLimits::default()).unwrap(),
        target
    );
    assert_head_changed(loser.commit(&b));
    assert_eq!(f.evidence(), evidence);
}

#[test]
fn zero_display_samples_still_replay_every_clean_namespace_and_placement_event() {
    let before = snapshot();
    let f = Fixture::new(&before);
    let mut after = before.clone();
    after.records.insert(
        RecordKey::Meta("header".into()),
        raw(json!({"format":"bimopen","version":1,"pinned":[8,8]})),
    );
    after.records.insert(
        RecordKey::Meta("opaque-long-metadata-key".into()),
        vec![0, 255, 0xc1],
    );
    let level = after.records.remove(&RecordKey::Element(1)).unwrap();
    after.records.insert(RecordKey::Type(1), level);
    after
        .records
        .insert(RecordKey::View(4), element(4, "DraftingView", json!({})));
    after
        .records
        .insert(RecordKey::Element(8), opening(8, json!(HIGH)));
    after.records.insert(RecordKey::Blob(vec![255, 0]), vec![]);
    after.records.remove(&RecordKey::Family(91));
    after
        .records
        .insert(RecordKey::Family(92), vec![255, 0, 0xc1]);
    let target = f.commit_snapshot(&before, &after, f.revision, 12);
    let mut session = open(&f, small_limits());
    let mut limits = comparison();
    limits.comparison.max_samples = 0;
    let evidence = f.evidence();
    let prepared = session.prepare_comparison(target, limits).unwrap();
    assert!(prepared.report().records.is_empty() && prepared.report().elements.is_empty());
    let oracle = gitb_bimopen::diff(
        &before,
        &after,
        gitb_bimopen::NativeState::Saved,
        AdapterLimits::default(),
        0,
    )
    .unwrap();
    assert_eq!(
        serde_json::to_value(prepared.report()).unwrap(),
        serde_json::to_value(oracle).unwrap()
    );
    let mut replay = before.clone();
    for event in prepared.raw_events() {
        assert_eq!(
            replay.records.get(&event.key).map(Vec::as_slice),
            event.before.as_ref().map(|v| v.raw())
        );
        if let Some(value) = &event.before {
            assert_eq!(
                value.commitment(),
                Repository::blob_id(&projection(&event.key, value.raw()).1)
            );
        }
        if let Some(value) = &event.after {
            assert_eq!(
                value.commitment(),
                Repository::blob_id(&projection(&event.key, value.raw()).1)
            );
            replay
                .records
                .insert(event.key.clone(), value.raw().to_vec());
        } else {
            assert!(replay.records.remove(&event.key).is_some());
        }
    }
    assert_eq!(prepared.raw_events().len(), 9);
    assert_eq!(replay, after);
    session.adopt_comparison(&prepared).unwrap();
    assert_state(&session, &after, target);
    assert_eq!(
        session
            .read_record(&RecordKey::Blob(vec![255, 0]), 0)
            .unwrap()
            .unwrap()
            .value,
        Vec::<u8>::new()
    );
    assert!(
        session
            .read_record(&RecordKey::Family(91), 10)
            .unwrap()
            .is_none()
    );
    assert_eq!(f.evidence(), evidence);
}

#[test]
fn equal_revision_and_equal_root_new_revision_each_consume_exactly_once() {
    let initial = snapshot();
    let f = Fixture::new(&initial);
    let mut session = open(&f, small_limits());
    let evidence = f.evidence();
    let same = session
        .prepare_comparison(f.revision, comparison())
        .unwrap();
    assert!(same.raw_events().is_empty());
    assert!(!session.adopt_comparison(&same).unwrap().changed_cursor);
    assert!(session.adopt_comparison(&same).is_err());
    assert_eq!(f.evidence(), evidence);
    let key = RecordKey::Element(8);
    let (id, value) = projection(&key, &initial.records[&key]);
    let receipt = f
        .repo
        .commit(&CommitRequest {
            branch: "main".into(),
            transaction: tx(13),
            expected_head: Some(f.revision),
            changes: vec![Change {
                element: id,
                expected: Some(Repository::blob_id(&value)),
                value: Some(value),
            }],
            message: "Actual equal-value revision".into(),
        })
        .unwrap();
    assert_ne!(receipt.revision, f.revision);
    assert_eq!(
        f.repo.bounded_revision(f.revision).unwrap().root,
        f.repo.bounded_revision(receipt.revision).unwrap().root
    );
    let prepared = session
        .prepare_comparison(receipt.revision, comparison())
        .unwrap();
    assert!(prepared.raw_events().is_empty());
    assert!(session.adopt_comparison(&prepared).unwrap().changed_cursor);
    assert!(session.adopt_comparison(&prepared).is_err());
    assert_state(&session, &initial, receipt.revision);
}

#[test]
fn head_advance_and_foreign_owner_refuse_without_consuming_the_origin_token() {
    let initial = snapshot();
    let f = Fixture::new(&initial);
    let foreign = Fixture::new(&initial);
    assert_eq!(f.revision, foreign.revision);
    let mut owner = open(&f, small_limits());
    let mut other = open(&f, small_limits());
    let mut sibling = open(&foreign, small_limits());
    let same = owner.prepare_comparison(f.revision, comparison()).unwrap();
    assert!(other.adopt_comparison(&same).is_err());
    assert!(sibling.adopt_comparison(&same).is_err());
    owner.adopt_comparison(&same).unwrap();
    drop(same);
    let mut a = initial.clone();
    a.records.insert(RecordKey::Blob(vec![255, 0]), vec![1]);
    let head_a = f.commit_snapshot(&initial, &a, f.revision, 14);
    let stale = owner.prepare_comparison(head_a, comparison()).unwrap();
    let mut b = a.clone();
    b.records.insert(RecordKey::Family(91), vec![2]);
    let head_b = f.commit_snapshot(&a, &b, head_a, 15);
    let evidence = f.evidence();
    assert_head_changed(owner.adopt_comparison(&stale));
    assert_state(&owner, &initial, f.revision);
    let current = owner.prepare_comparison(head_b, comparison()).unwrap();
    owner.adopt_comparison(&current).unwrap();
    assert_state(&owner, &b, head_b);
    assert_eq!(f.evidence(), evidence);
}

#[test]
fn dirty_and_invalid_generic_targets_never_publish_partial_index_or_leases() {
    for malformed in 0..6 {
        let initial = snapshot();
        let f = Fixture::new(&initial);
        let session = open(&f, small_limits());
        let mut after = initial.clone();
        match malformed {
            0 => {
                after.records.insert(RecordKey::Journal(8), vec![]);
            }
            1 => {
                after
                    .records
                    .insert(RecordKey::Meta("journal_header".into()), raw(json!({})));
            }
            2 => {
                after.records.remove(&RecordKey::Meta("header".into()));
            }
            3 => {
                after.records.insert(
                    RecordKey::Meta("version".into()),
                    99u32.to_le_bytes().to_vec(),
                );
            }
            4 => {
                after
                    .records
                    .insert(RecordKey::Type(8), opening(8, json!(7)));
            }
            5 => {
                after
                    .records
                    .insert(RecordKey::Element(8), opening(8, json!("not an ID")));
            }
            _ => unreachable!(),
        }
        let target = f.commit_snapshot(&initial, &after, f.revision, 16);
        let evidence = f.evidence();
        let summary = graph_summary(&session);
        let pending = session.pending().unwrap();
        assert!(
            session.prepare_comparison(target, comparison()).is_err(),
            "malformed case {malformed}"
        );
        assert_eq!(session.pending().unwrap(), pending);
        assert_eq!(graph_summary(&session), summary);
        assert_state(&session, &initial, f.revision);
        assert_eq!(f.evidence(), evidence);
    }
}

#[test]
fn default_single_comparison_fits_but_held_default_batch_exerts_real_pressure() {
    let initial = snapshot();
    let f = Fixture::new(&initial);
    let mut session = open(&f, IndexedSessionLimits::default());
    let same = session
        .prepare_comparison(f.revision, IndexedComparisonLimits::default())
        .unwrap();
    assert_eq!(session.pending().unwrap().batches, 2);
    session.adopt_comparison(&same).unwrap();
    drop(same);
    assert_eq!(session.pending().unwrap().batches, 0);
    let held = session
        .prepare(batch(
            &session,
            17,
            RecordKey::Blob(vec![255, 0]),
            Some(vec![9]),
        ))
        .unwrap();
    let acknowledged = session.commit(&held).unwrap();
    let usage = session.pending().unwrap();
    let evidence = f.evidence();
    assert!(
        session
            .prepare_comparison(
                acknowledged.receipt.revision,
                IndexedComparisonLimits::default()
            )
            .is_err()
    );
    assert_eq!(session.pending().unwrap(), usage);
    assert!(session.commit(&held).unwrap().receipt.replayed);
    assert_eq!(f.evidence(), evidence);
    drop(held);
    let released = session
        .prepare_comparison(
            acknowledged.receipt.revision,
            IndexedComparisonLimits::default(),
        )
        .unwrap();
    session.adopt_comparison(&released).unwrap();
}

#[test]
fn later_adoption_keeps_historical_success_and_refuses_old_uncommitted_work() {
    let initial = snapshot();
    let f = Fixture::new(&initial);
    let mut session = open(&f, small_limits());
    let held = session
        .prepare(batch(
            &session,
            18,
            RecordKey::Blob(vec![255, 0]),
            Some(vec![10]),
        ))
        .unwrap();
    let stale = session
        .prepare(batch(&session, 19, RecordKey::Family(91), Some(vec![11])))
        .unwrap();
    let first = session.commit(&held).unwrap().receipt;
    let mut after = initial.clone();
    after
        .records
        .insert(RecordKey::Blob(vec![255, 0]), vec![10]);
    let mut final_state = after.clone();
    final_state
        .records
        .insert(RecordKey::Element(8), opening(8, json!(4)));
    let target = f.commit_snapshot(&after, &final_state, first.revision, 20);
    let prepared = session.prepare_comparison(target, comparison()).unwrap();
    session.adopt_comparison(&prepared).unwrap();
    let evidence = f.evidence();
    let summary = graph_summary(&session);
    let replay = session.commit(&held).unwrap();
    assert!(replay.receipt.replayed);
    assert_eq!(replay.receipt.revision, first.revision);
    assert_eq!(replay.session_revision, target);
    assert_head_changed(session.commit(&stale));
    assert_eq!(graph_summary(&session), summary);
    assert_eq!(f.evidence(), evidence);
    assert_state(&session, &final_state, target);
}

#[test]
fn affected_incoming_edge_cap_and_native_caps_refuse_without_partial_tokens() {
    let initial = snapshot();
    let f = Fixture::new(&initial);
    let mut after = initial.clone();
    after
        .records
        .insert(RecordKey::Element(7), element(7, "Level", json!({})));
    let target = f.commit_snapshot(&initial, &after, f.revision, 21);
    let ordinary = open(&f, small_limits());
    let observed = ordinary.prepare_comparison(target, comparison()).unwrap();
    let needed = observed.index_work().edge_visits;
    assert!(needed > 0);
    drop(observed);
    let mut exact_limits = small_limits();
    exact_limits.index.max_affected_edges = needed;
    let exact = open(&f, exact_limits);
    assert_eq!(
        exact
            .prepare_comparison(target, comparison())
            .unwrap()
            .index_work()
            .edge_visits,
        needed
    );
    let mut too_small = exact_limits;
    too_small.index.max_affected_edges = needed - 1;
    let bounded = open(&f, too_small);
    let evidence = f.evidence();
    let pending = bounded.pending().unwrap();
    assert!(bounded.prepare_comparison(target, comparison()).is_err());
    assert_eq!(bounded.pending().unwrap(), pending);
    assert_state(&bounded, &initial, f.revision);
    let mut zero = comparison();
    zero.comparison.max_point_reads = 0;
    assert!(ordinary.prepare_comparison(target, zero).is_err());
    assert_eq!(ordinary.pending().unwrap().batches, 0);
    assert_eq!(f.evidence(), evidence);
}

#[test]
fn late_witness_failure_and_profile_change_block_adoption_before_cursor_replace() {
    for profile_change in [false, true] {
        let initial = snapshot();
        let f = Fixture::new(&initial);
        let mut session = open(&f, small_limits());
        let mut after = initial.clone();
        after.records.insert(RecordKey::Family(91), vec![12]);
        let target = f.commit_snapshot(&initial, &after, f.revision, 22);
        let prepared = session.prepare_comparison(target, comparison()).unwrap();
        let baseline = session.baseline();
        if profile_change {
            f.repo
                .upgrade_merge_dag(MaintenanceLimits::default())
                .unwrap();
        } else {
            fs::write(
                f.path.join(".gitb-storage/witness.json"),
                b"not a storage witness",
            )
            .unwrap();
        }
        let database = fs::read(f.path.join("repository.redb")).unwrap();
        let witness = fs::read(f.path.join(".gitb-storage/witness.json")).unwrap();
        assert!(session.adopt_comparison(&prepared).is_err());
        assert_eq!(session.baseline(), baseline);
        assert!(session.index().is_err());
        if profile_change {
            assert_eq!(f.repo.head("main").unwrap(), Some(target));
        }
        assert_eq!(fs::read(f.path.join("repository.redb")).unwrap(), database);
        assert_eq!(
            fs::read(f.path.join(".gitb-storage/witness.json")).unwrap(),
            witness
        );
    }
}

#[test]
fn explicit_same_format_ref_rewind_preserves_old_successful_batch_retry_without_rewind() {
    use gitb_core::{
        RebaseOperationId,
        rebase_data::{self, RebaseDecision, RebaseMode, RebasePlan},
        ref_event::{RefGuard, RefOnto, RefState, RefUpdateRequest},
    };
    let initial = snapshot();
    let f = Fixture::new(&initial);
    f.repo
        .upgrade_merge_dag(MaintenanceLimits::default())
        .unwrap();
    f.repo
        .upgrade_ref_events(MaintenanceLimits::default())
        .unwrap();
    f.repo.create_branch("upstream", Some(f.revision)).unwrap();
    // Capture RefDraft before the successful batch: the rewind never changes format.
    let mut session = open(&f, small_limits());
    let held = session
        .prepare(batch(
            &session,
            30,
            RecordKey::Blob(vec![255, 0]),
            Some(vec![13]),
        ))
        .unwrap();
    let acknowledged = session.commit(&held).unwrap().receipt;
    let operation = RebaseOperationId::from_bytes([176; 16]);
    let sources = vec![acknowledged.revision];
    let plan = RebasePlan {
        project: PROJECT,
        operation,
        adapter_profile: 1,
        native_codec: 2,
        projection: 1,
        replay_mode: RebaseMode::LinearSource,
        source: "main".into(),
        original_tip: acknowledged.revision,
        boundary: f.revision,
        onto: RefOnto::ObservedHead {
            branch: "upstream".into(),
            revision: f.revision,
        },
        candidate: "candidate".into(),
        archive: "archive".into(),
        workspace: "workspace".into(),
        selected_range_commitment: rebase_data::range_commitment(
            PROJECT, operation, f.revision, &sources,
        )
        .unwrap(),
        sources,
    };
    let start = f
        .repo
        .prepare_rebase_start(&plan, MaintenanceLimits::default())
        .unwrap();
    let genesis = f.repo.start_rebase(&start, tx(31)).unwrap().revision;
    let active = f
        .repo
        .prepare_rebase_workspace(genesis, genesis, MaintenanceLimits::default())
        .unwrap();
    // This generic explicit skip is not a native semantic replay certificate.
    let decision = RebaseDecision {
        context: active
            .step_context(ContentId::hash(b"Explicitly retain original base"))
            .unwrap(),
        decision_profile: 1,
        payload: b"Discard selected opaque resource edit by explicit local choice".to_vec(),
    };
    let decided = f
        .repo
        .record_rebase_decision(&active, &decision, tx(32))
        .unwrap()
        .revision;
    let active = f
        .repo
        .prepare_rebase_workspace(genesis, decided, MaintenanceLimits::default())
        .unwrap();
    let ready = f.repo.skip_rebase_step(&active, tx(33)).unwrap().revision;
    let prepared = f
        .repo
        .prepare_rebase_workspace(genesis, ready, MaintenanceLimits::default())
        .unwrap();
    let mut guards = vec![
        RefGuard {
            branch: "archive".into(),
            state: RefState::Present(acknowledged.revision),
        },
        RefGuard {
            branch: "candidate".into(),
            state: RefState::Present(f.revision),
        },
        RefGuard {
            branch: "upstream".into(),
            state: RefState::Present(f.revision),
        },
        RefGuard {
            branch: "workspace".into(),
            state: RefState::Present(ready),
        },
    ];
    guards.sort_unstable_by(|a, b| a.branch.cmp(&b.branch));
    let request = RefUpdateRequest {
        project: PROJECT,
        transaction: tx(34),
        operation,
        source: "main".into(),
        expected_source: RefState::Present(acknowledged.revision),
        replacement_source: RefState::Present(f.revision),
        plan_checkpoint: genesis,
        mapping_checkpoint: ready,
        ownership_checkpoint: genesis,
        selected_range_commitment: plan.selected_range_commitment,
        archive: "archive".into(),
        archive_head: acknowledged.revision,
        onto: plan.onto,
        candidate: "candidate".into(),
        workspace: "workspace".into(),
        completion_transaction: tx(35),
        completion_message: "Explicit guarded source rewind".into(),
        read_guards: guards,
    };
    f.repo.publish_rebase(&prepared, &request).unwrap();
    assert_eq!(f.repo.head("main").unwrap(), Some(f.revision));
    assert_eq!(f.repo.head("archive").unwrap(), Some(acknowledged.revision));
    let catchup = session
        .prepare_comparison(f.revision, comparison())
        .unwrap();
    session.adopt_comparison(&catchup).unwrap();
    assert_state(&session, &initial, f.revision);
    let evidence = f.evidence();
    let summary = graph_summary(&session);
    let retry = session.commit(&held).unwrap();
    assert!(retry.receipt.replayed);
    assert_eq!(retry.receipt.revision, acknowledged.revision);
    assert_eq!(retry.session_revision, f.revision);
    assert_eq!(session.baseline().revision, f.revision);
    assert_eq!(graph_summary(&session), summary);
    assert_eq!(f.repo.head("main").unwrap(), Some(f.revision));
    assert_eq!(f.evidence(), evidence);
    assert_eq!(
        load_snapshot(&f.repo, acknowledged.revision, AdapterLimits::default())
            .unwrap()
            .records[&RecordKey::Blob(vec![255, 0])],
        vec![13]
    );
}
