// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Typed retained acknowledgments are read-only exact-transition evidence, not editor consumption.
#![cfg(all(feature = "native", not(target_family = "wasm")))]

use bimv_bimopen::{
    AdapterLimits, Error, NativeSnapshot, RecordKey,
    reference_index::ReferenceIndex,
    references,
    references::{ReferenceEdge, ReferenceSource},
    repository::{
        load_snapshot,
        session::{
            NativeBatch, NativeEditSession, NativeRecordChange, SessionLimits,
            indexed::{IndexedComparisonLimits, IndexedNativeSession, IndexedSessionLimits},
        },
    },
};
use bimv_core::{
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
    short(b"bimv/bimopen-manifest-id/v1\0")
}
fn projection(key: &RecordKey, value: &[u8]) -> (ElementId, Vec<u8>) {
    let key = key_bytes(key);
    let mut identity = b"bimv/bimopen-record-id/v1\0".to_vec();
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
        b"bimv/bimopen-native-records/v1\0native=2\0identity=local-u64-v1\0".to_vec();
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
        builder.prefix("native-receipt-lookup-");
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
            fs::read(self.path.join(".bimv-storage/witness.json")).unwrap(),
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
    let mut l = IndexedSessionLimits::default();
    l.index.max_update_bytes = 1 << 20;
    l
}
fn comparison() -> IndexedComparisonLimits {
    let mut l = IndexedComparisonLimits::default();
    l.comparison.max_staged_bytes = 1 << 20;
    l
}
fn native(f: &Fixture) -> NativeEditSession<'_> {
    NativeEditSession::open(&f.repo, "main".into(), f.revision, SessionLimits::default()).unwrap()
}
fn indexed(f: &Fixture) -> IndexedNativeSession<'_> {
    IndexedNativeSession::open(&f.repo, "main".into(), f.revision, small_limits()).unwrap()
}
fn request(
    before: &NativeSnapshot,
    after: &NativeSnapshot,
    revision: ContentId,
    n: u128,
) -> NativeBatch {
    let mut keys: std::collections::BTreeSet<_> = before.records.keys().cloned().collect();
    keys.extend(after.records.keys().cloned());
    NativeBatch {
        projection: 1,
        native_version: 2,
        project: PROJECT,
        branch: "main".into(),
        expected_head: revision,
        transaction: tx(n),
        message: "Exact retained native save request".into(),
        changes: keys
            .into_iter()
            .filter(|k| before.records.get(k) != after.records.get(k))
            .map(|key| NativeRecordChange {
                expected_record: before
                    .records
                    .get(&key)
                    .map(|v| Repository::blob_id(&projection(&key, v).1)),
                replacement: after.records.get(&key).cloned(),
                key,
            })
            .collect(),
    }
}
fn mixed(before: &NativeSnapshot) -> NativeSnapshot {
    let mut after = before.clone();
    after.records.insert(
        RecordKey::Meta("opaque-long-metadata-key".into()),
        vec![0, 255, 0xc1],
    );
    after.records.insert(RecordKey::Blob(vec![255, 0]), vec![]);
    after.records.remove(&RecordKey::Family(91));
    let level = after.records.remove(&RecordKey::Element(1)).unwrap();
    after.records.insert(RecordKey::Type(1), level);
    after
        .records
        .insert(RecordKey::Element(8), opening(8, json!(4)));
    after
}
fn reused<T>(result: Result<T, Error>) {
    assert!(matches!(
        result,
        Err(Error::Core(bimv_core::Error::TransactionReused))
    ));
}
fn summary(s: &IndexedNativeSession<'_>) -> Value {
    serde_json::to_value(s.index().unwrap().summary()).unwrap()
}

#[test]
fn absent_native_and_indexed_receipts_are_read_only_and_do_not_consume_prepared_work() {
    let initial = snapshot();
    let target = mixed(&initial);
    let f = Fixture::new(&initial);
    let n = native(&f);
    let mut i = indexed(&f);
    let np = n
        .prepare(request(&initial, &target, f.revision, 10))
        .unwrap();
    let ip = i
        .prepare(request(&initial, &target, f.revision, 11))
        .unwrap();
    let evidence = f.evidence();
    let usage_n = n.pending().unwrap();
    let usage_i = i.pending().unwrap();
    let graph = summary(&i);
    for _ in 0..3 {
        assert!(n.retained_receipt(&np).unwrap().is_none());
        assert!(i.retained_receipt(&ip).unwrap().is_none());
    }
    assert_eq!(n.baseline().revision, f.revision);
    assert_eq!(i.baseline().revision, f.revision);
    assert_eq!(summary(&i), graph);
    assert_eq!(n.pending().unwrap(), usage_n);
    assert_eq!(i.pending().unwrap(), usage_i);
    assert_eq!(f.evidence(), evidence);
    assert_eq!(f.repo.head("main").unwrap(), Some(f.revision));
    let ack = i.commit(&ip).unwrap();
    assert!(!ack.receipt.replayed);
    assert_eq!(
        load_snapshot(&f.repo, ack.receipt.revision, AdapterLimits::default()).unwrap(),
        target
    );
    drop(np);
    drop(ip);
    assert_eq!(n.pending().unwrap().batches, 0);
    assert_eq!(i.pending().unwrap().batches, 0);
}

#[test]
fn lost_ack_lookup_checks_exact_mixed_transition_without_advancing_native_cursor() {
    let initial = snapshot();
    let target = mixed(&initial);
    let f = Fixture::new(&initial);
    let stale = native(&f);
    let mut writer = native(&f);
    let original = stale
        .prepare(request(&initial, &target, f.revision, 12))
        .unwrap();
    let actual = writer
        .prepare(request(&initial, &target, f.revision, 12))
        .unwrap();
    // The writer succeeds; the stale consumer receives no acknowledgment from it.
    let acknowledged = writer.commit(&actual).unwrap().receipt;
    let evidence = f.evidence();
    let usage = stale.pending().unwrap();
    let found = stale.retained_receipt(&original).unwrap().unwrap();
    assert!(found.receipt.replayed);
    assert_eq!(found.receipt.revision, acknowledged.revision);
    assert_eq!(found.session_revision, f.revision);
    assert_eq!(stale.baseline().revision, f.revision);
    assert_eq!(found.changed_records, 6);
    assert_eq!(found.declared_records, 6);
    assert_eq!(stale.pending().unwrap(), usage);
    assert_eq!(f.evidence(), evidence);
    assert_eq!(
        load_snapshot(&f.repo, found.receipt.revision, AdapterLimits::default()).unwrap(),
        target
    );
    assert_eq!(
        load_snapshot(&f.repo, f.revision, AdapterLimits::default()).unwrap(),
        initial
    );
}

#[test]
fn indexed_lost_ack_and_consumed_patch_lookup_never_install_historical_roots() {
    let initial = snapshot();
    // Existing-key replacements preserve exact source-depth evidence. The
    // separate mixed native test covers structural placement and deletion.
    let mut target = initial.clone();
    target.records.insert(RecordKey::Blob(vec![255, 0]), vec![]);
    target
        .records
        .insert(RecordKey::Element(8), opening(8, json!(4)));
    target.records.insert(
        RecordKey::Meta("opaque-long-metadata-key".into()),
        vec![0, 255, 0xc1],
    );
    let f = Fixture::new(&initial);
    let stale = indexed(&f);
    let mut writer = indexed(&f);
    let original = stale
        .prepare(request(&initial, &target, f.revision, 13))
        .unwrap();
    let actual = writer
        .prepare(request(&initial, &target, f.revision, 13))
        .unwrap();
    let ack = writer.commit(&actual).unwrap().receipt;
    let mut later = target.clone();
    later.records.insert(RecordKey::Family(91), vec![2]);
    let final_revision = f.commit_snapshot(&target, &later, ack.revision, 14);
    let catchup = writer
        .prepare_comparison(final_revision, comparison())
        .unwrap();
    writer.adopt_comparison(&catchup).unwrap();
    let evidence = f.evidence();
    let usage = stale.pending().unwrap();
    let writer_usage = writer.pending().unwrap();
    let graph = summary(&writer);
    let a = stale.retained_receipt(&original).unwrap().unwrap();
    assert_eq!(a.session_revision, f.revision);
    assert_graph(stale.index().unwrap(), &initial, f.revision);
    let b = writer.retained_receipt(&actual).unwrap().unwrap();
    assert_eq!(b.receipt.revision, ack.revision);
    assert_eq!(b.session_revision, final_revision);
    assert_eq!(summary(&writer), graph);
    assert_graph(writer.index().unwrap(), &later, final_revision);
    assert_eq!(stale.pending().unwrap(), usage);
    assert_eq!(writer.pending().unwrap(), writer_usage);
    assert_eq!(f.evidence(), evidence);
}

#[test]
fn same_transaction_with_changed_payload_or_context_is_not_a_retained_success() {
    let initial = snapshot();
    let target = mixed(&initial);
    let f = Fixture::new(&initial);
    let stale = native(&f);
    let indexed = indexed(&f);
    let mut writer = native(&f);
    let exact = writer
        .prepare(request(&initial, &target, f.revision, 15))
        .unwrap();
    writer.commit(&exact).unwrap();
    let evidence = f.evidence();
    for variant in 0..3 {
        let mut altered = target.clone();
        if variant == 0 {
            altered
                .records
                .insert(RecordKey::Blob(vec![255, 0]), vec![1]);
        }
        let mut r = request(&initial, &altered, f.revision, 15);
        if variant == 1 {
            r.message.push('!');
        }
        if variant == 2 {
            r = request(&initial, &target, f.revision, 15);
            r.changes
                .iter_mut()
                .find(|c| c.key == RecordKey::Meta("opaque-long-metadata-key".into()))
                .unwrap()
                .replacement = Some(vec![19]);
        }
        let a = stale.prepare(r).unwrap();
        reused(stale.retained_receipt(&a));
        let mut r = request(&initial, &altered, f.revision, 15);
        if variant == 1 {
            r.message.push('!');
        }
        if variant == 2 {
            r.changes
                .iter_mut()
                .find(|c| c.key == RecordKey::Meta("opaque-long-metadata-key".into()))
                .unwrap()
                .replacement = Some(vec![19]);
        }
        let b = indexed.prepare(r).unwrap();
        reused(indexed.retained_receipt(&b));
    }
    assert_eq!(f.evidence(), evidence);
    assert_eq!(stale.pending().unwrap().batches, 0);
    assert_eq!(indexed.pending().unwrap().batches, 0);
}

#[test]
fn foreign_session_tokens_refuse_even_for_identical_public_project_and_revision() {
    let initial = snapshot();
    let target = mixed(&initial);
    let f = Fixture::new(&initial);
    let sibling = Fixture::new(&initial);
    assert_eq!(f.revision, sibling.revision);
    let own = native(&f);
    let other = native(&f);
    let physical = native(&sibling);
    let a = own
        .prepare(request(&initial, &target, f.revision, 16))
        .unwrap();
    let indexed_owner = indexed(&f);
    let indexed_other = indexed(&f);
    let indexed_physical = indexed(&sibling);
    let b = indexed_owner
        .prepare(request(&initial, &target, f.revision, 17))
        .unwrap();
    let evidence = f.evidence();
    let physical_evidence = sibling.evidence();
    assert!(other.retained_receipt(&a).is_err());
    assert!(physical.retained_receipt(&a).is_err());
    assert!(indexed_other.retained_receipt(&b).is_err());
    assert!(indexed_physical.retained_receipt(&b).is_err());
    assert!(own.retained_receipt(&a).unwrap().is_none());
    assert!(indexed_owner.retained_receipt(&b).unwrap().is_none());
    assert_eq!(f.evidence(), evidence);
    assert_eq!(sibling.evidence(), physical_evidence);
}

#[test]
fn reopening_original_base_reconstructs_exact_save_request_without_importing_opaque_proof() {
    let initial = snapshot();
    let target = mixed(&initial);
    let Fixture {
        repo,
        path,
        revision,
        _directory,
    } = Fixture::new(&initial);
    let mut writer =
        NativeEditSession::open(&repo, "main".into(), revision, SessionLimits::default()).unwrap();
    let p = writer
        .prepare(request(&initial, &target, revision, 18))
        .unwrap();
    let ack = writer.commit(&p).unwrap().receipt;
    drop(p);
    drop(writer);
    drop(repo);
    let reopened = Repository::open(&path).unwrap();
    let native =
        NativeEditSession::open(&reopened, "main".into(), revision, SessionLimits::default())
            .unwrap();
    let indexed =
        IndexedNativeSession::open(&reopened, "main".into(), revision, small_limits()).unwrap();
    let n = native
        .prepare(request(&initial, &target, revision, 18))
        .unwrap();
    let i = indexed
        .prepare(request(&initial, &target, revision, 18))
        .unwrap();
    let database = fs::read(path.join("repository.redb")).unwrap();
    let witness = fs::read(path.join(".bimv-storage/witness.json")).unwrap();
    assert_eq!(
        native
            .retained_receipt(&n)
            .unwrap()
            .unwrap()
            .receipt
            .revision,
        ack.revision
    );
    assert_eq!(
        indexed
            .retained_receipt(&i)
            .unwrap()
            .unwrap()
            .receipt
            .revision,
        ack.revision
    );
    let mut changed = target.clone();
    changed
        .records
        .insert(RecordKey::Blob(vec![255, 0]), vec![1]);
    let wrong = native
        .prepare(request(&initial, &changed, revision, 18))
        .unwrap();
    reused(native.retained_receipt(&wrong));
    assert_eq!(native.baseline().revision, revision);
    assert_graph(indexed.index().unwrap(), &initial, revision);
    assert_eq!(fs::read(path.join("repository.redb")).unwrap(), database);
    assert_eq!(
        fs::read(path.join(".bimv-storage/witness.json")).unwrap(),
        witness
    );
    assert_eq!(reopened.head("main").unwrap(), Some(ack.revision));
    drop(wrong);
    drop(n);
    drop(i);
    drop(native);
    drop(indexed);
    drop(reopened);
    drop(_directory);
}

#[test]
fn ordinary_dirty_archive_receipt_lookup_preserves_existing_native_contract() {
    let mut initial = snapshot();
    initial.records.insert(RecordKey::Journal(8), vec![]);
    initial
        .records
        .insert(RecordKey::Meta("journal_header".into()), raw(json!({})));
    let mut target = initial.clone();
    target.records.insert(RecordKey::Family(91), vec![7]);
    let f = Fixture::new(&initial);
    let stale = native(&f);
    let mut writer = native(&f);
    let a = stale
        .prepare(request(&initial, &target, f.revision, 19))
        .unwrap();
    assert!(stale.retained_receipt(&a).unwrap().is_none());
    let b = writer
        .prepare(request(&initial, &target, f.revision, 19))
        .unwrap();
    let ack = writer.commit(&b).unwrap().receipt;
    let before = f.evidence();
    assert_eq!(
        stale
            .retained_receipt(&a)
            .unwrap()
            .unwrap()
            .receipt
            .revision,
        ack.revision
    );
    assert_eq!(stale.baseline().revision, f.revision);
    assert_eq!(f.evidence(), before);
    assert_eq!(
        load_snapshot(&f.repo, ack.revision, AdapterLimits::default()).unwrap(),
        target
    );
}

#[test]
fn profile_or_witness_change_refuses_both_hit_and_miss_without_query_writes() {
    for retained in [false, true] {
        for profile in [false, true] {
            let initial = snapshot();
            let target = mixed(&initial);
            let f = Fixture::new(&initial);
            let n = native(&f);
            let i = indexed(&f);
            let mut writer = native(&f);
            let a = n
                .prepare(request(&initial, &target, f.revision, 20))
                .unwrap();
            let b = i
                .prepare(request(&initial, &target, f.revision, 20))
                .unwrap();
            if retained {
                let p = writer
                    .prepare(request(&initial, &target, f.revision, 20))
                    .unwrap();
                writer.commit(&p).unwrap();
            }
            let baseline = n.baseline();
            let indexed_baseline = i.baseline();
            if profile {
                f.repo
                    .upgrade_merge_dag(MaintenanceLimits::default())
                    .unwrap();
            } else {
                fs::write(
                    f.path.join(".bimv-storage/witness.json"),
                    b"invalid independent witness",
                )
                .unwrap();
            }
            let database = fs::read(f.path.join("repository.redb")).unwrap();
            let witness = fs::read(f.path.join(".bimv-storage/witness.json")).unwrap();
            assert!(n.retained_receipt(&a).is_err());
            assert!(i.retained_receipt(&b).is_err());
            assert_eq!(n.baseline(), baseline);
            assert_eq!(i.baseline(), indexed_baseline);
            assert!(i.index().is_err());
            assert_eq!(fs::read(f.path.join("repository.redb")).unwrap(), database);
            assert_eq!(
                fs::read(f.path.join(".bimv-storage/witness.json")).unwrap(),
                witness
            );
        }
    }
}

fn rewind(f: &Fixture, original: ContentId) {
    use bimv_core::{
        RebaseOperationId,
        rebase_data::{self, RebaseDecision, RebaseMode, RebasePlan},
        ref_event::{RefGuard, RefOnto, RefState, RefUpdateRequest},
    };
    let operation = RebaseOperationId::from_bytes([176; 16]);
    let sources = vec![original];
    let plan = RebasePlan {
        project: PROJECT,
        operation,
        adapter_profile: 1,
        native_codec: 2,
        projection: 1,
        replay_mode: RebaseMode::LinearSource,
        source: "main".into(),
        original_tip: original,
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
            state: RefState::Present(original),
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
        expected_source: RefState::Present(original),
        replacement_source: RefState::Present(f.revision),
        plan_checkpoint: genesis,
        mapping_checkpoint: ready,
        ownership_checkpoint: genesis,
        selected_range_commitment: plan.selected_range_commitment,
        archive: "archive".into(),
        archive_head: original,
        onto: plan.onto,
        candidate: "candidate".into(),
        workspace: "workspace".into(),
        completion_transaction: tx(35),
        completion_message: "Explicit guarded source rewind".into(),
        read_guards: guards,
    };
    f.repo.publish_rebase(&prepared, &request).unwrap();
}

#[test]
fn explicit_refdraft_rewind_and_consumed_patch_preserve_readonly_historical_acknowledgments() {
    let initial = snapshot();
    let target = mixed(&initial);
    let f = Fixture::new(&initial);
    f.repo
        .upgrade_merge_dag(MaintenanceLimits::default())
        .unwrap();
    f.repo
        .upgrade_ref_events(MaintenanceLimits::default())
        .unwrap();
    f.repo.create_branch("upstream", Some(f.revision)).unwrap();
    let n = native(&f);
    let mut i = indexed(&f);
    let native_token = n
        .prepare(request(&initial, &target, f.revision, 30))
        .unwrap();
    let indexed_token = i
        .prepare(request(&initial, &target, f.revision, 30))
        .unwrap();
    let event_collision = i
        .prepare(request(&initial, &target, f.revision, 34))
        .unwrap();
    let acknowledged = i.commit(&indexed_token).unwrap().receipt;
    rewind(&f, acknowledged.revision);
    let p = i.prepare_comparison(f.revision, comparison()).unwrap();
    i.adopt_comparison(&p).unwrap();
    assert_eq!(i.baseline().revision, f.revision);
    assert_graph(i.index().unwrap(), &initial, f.revision);
    let evidence = f.evidence();
    let nu = n.pending().unwrap();
    let iu = i.pending().unwrap();
    let graph = summary(&i);
    let nr = n.retained_receipt(&native_token).unwrap().unwrap();
    let ir = i.retained_receipt(&indexed_token).unwrap().unwrap();
    assert!(nr.receipt.replayed && ir.receipt.replayed);
    assert_eq!(nr.receipt.revision, acknowledged.revision);
    assert_eq!(ir.receipt.revision, acknowledged.revision);
    assert_eq!(nr.session_revision, f.revision);
    assert_eq!(ir.session_revision, f.revision);
    reused(i.retained_receipt(&event_collision));
    assert_eq!(i.baseline().revision, f.revision);
    assert_eq!(n.baseline().revision, f.revision);
    assert_eq!(summary(&i), graph);
    assert_eq!(n.pending().unwrap(), nu);
    assert_eq!(i.pending().unwrap(), iu);
    assert_eq!(f.repo.head("main").unwrap(), Some(f.revision));
    assert_eq!(f.repo.head("archive").unwrap(), Some(acknowledged.revision));
    assert_eq!(f.evidence(), evidence);
}
