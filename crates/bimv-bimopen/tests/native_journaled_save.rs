// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Protected native model/outcome pairs preserve exact bytes without editor-consumption claims.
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
            journal::{JournalLimits, JournalPlan},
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
        builder.prefix("native-journaled-save-");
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

fn plan(branch: &str, stage: u128, completion: u128) -> JournalPlan {
    JournalPlan {
        branch: branch.into(),
        intent_transaction: tx(stage),
        completion_transaction: tx(completion),
        consumer: [181; 16],
        generation: 7,
    }
}
fn lane(f: &Fixture, name: &str) {
    f.repo.create_branch(name, None).unwrap();
}
fn occupy(f: &Fixture, number: u128) -> ContentId {
    f.repo.create_branch("unrelated", None).unwrap();
    f.repo
        .commit(&CommitRequest {
            branch: "unrelated".into(),
            transaction: tx(number),
            expected_head: None,
            changes: vec![Change {
                element: ElementId::from_bytes([182; 16]),
                expected: None,
                value: Some(vec![1]),
            }],
            message: "Prior independent transaction".into(),
        })
        .unwrap()
        .revision
}

#[test]
fn indexed_fresh_pair_retains_intent_first_and_atomically_adopts_complete_mixed_state() {
    let initial = snapshot();
    let target = mixed(&initial);
    let f = Fixture::new(&initial);
    lane(&f, "save/lane");
    let mut session = indexed(&f);
    let p = session
        .prepare(request(&initial, &target, f.revision, 10))
        .unwrap();
    let journal = session
        .prepare_journal(
            &p,
            &request(&initial, &target, f.revision, 10),
            plan("save/lane", 11, 12),
            JournalLimits::default(),
        )
        .unwrap();
    let before = f.evidence();
    assert_eq!(f.repo.head("save/lane").unwrap(), None);
    assert_eq!(f.repo.head("main").unwrap(), Some(f.revision));
    assert!(session.retained_receipt(&p).unwrap().is_none());
    assert_eq!(f.evidence(), before);
    let intent = session.admit_journal(&p, &journal).unwrap();
    let pending = session.pending().unwrap();
    let admitted = f.repo.head("save/lane").unwrap().unwrap();
    assert_ne!(admitted, f.revision);
    assert_eq!(f.repo.head("main").unwrap(), Some(f.revision));
    assert!(session.retained_receipt(&p).unwrap().is_none());
    assert!(
        session
            .retained_journal_receipt(&p, &journal, &intent)
            .unwrap()
            .is_none()
    );
    let result = session.commit_with_journal(&p, &journal, &intent).unwrap();
    assert!(!result.model.receipt.replayed && !result.journal.replayed);
    assert_eq!(result.intent_revision, admitted);
    assert_eq!(result.consumer, [181; 16]);
    assert_eq!(result.generation, 7);
    assert_eq!(
        f.repo
            .bounded_revision(result.journal.revision)
            .unwrap()
            .parent,
        Some(admitted)
    );
    assert_eq!(
        f.repo.head("main").unwrap(),
        Some(result.model.receipt.revision)
    );
    assert_eq!(
        f.repo.head("save/lane").unwrap(),
        Some(result.journal.revision)
    );
    assert_eq!(session.baseline().revision, result.model.receipt.revision);
    assert_graph(
        session.index().unwrap(),
        &target,
        result.model.receipt.revision,
    );
    assert_eq!(
        load_snapshot(
            &f.repo,
            result.model.receipt.revision,
            AdapterLimits::default()
        )
        .unwrap(),
        target
    );
    assert_eq!(
        load_snapshot(&f.repo, f.revision, AdapterLimits::default()).unwrap(),
        initial
    );
    assert_eq!(session.pending().unwrap(), pending);
    let evidence = f.evidence();
    let found = session
        .retained_journal_receipt(&p, &journal, &intent)
        .unwrap()
        .unwrap();
    assert_eq!(found.model.receipt.revision, result.model.receipt.revision);
    assert_eq!(found.journal.revision, result.journal.revision);
    assert!(found.model.receipt.replayed && found.journal.replayed);
    assert_eq!(f.evidence(), evidence);
    drop(intent);
    drop(journal);
    drop(p);
    assert_eq!(session.pending().unwrap().batches, 0);
}

#[test]
fn previously_used_completion_or_model_transaction_preserves_intent_and_neither_pair_half() {
    for occupied_completion in [false, true] {
        let initial = snapshot();
        let target = mixed(&initial);
        let f = Fixture::new(&initial);
        lane(&f, "save/lane");
        let preserved = occupy(&f, if occupied_completion { 22 } else { 20 });
        let mut session = indexed(&f);
        let p = session
            .prepare(request(&initial, &target, f.revision, 20))
            .unwrap();
        let j = session
            .prepare_journal(
                &p,
                &request(&initial, &target, f.revision, 20),
                plan("save/lane", 21, 22),
                JournalLimits::default(),
            )
            .unwrap();
        let intent = session.admit_journal(&p, &j).unwrap();
        let admitted = f.repo.head("save/lane").unwrap();
        let evidence = f.evidence();
        let usage = session.pending().unwrap();
        let graph = summary(&session);
        assert!(session.commit_with_journal(&p, &j, &intent).is_err());
        assert_eq!(session.baseline().revision, f.revision);
        assert_eq!(summary(&session), graph);
        assert_eq!(session.pending().unwrap(), usage);
        assert_eq!(f.repo.head("main").unwrap(), Some(f.revision));
        assert_eq!(f.repo.head("save/lane").unwrap(), admitted);
        assert_eq!(f.repo.head("unrelated").unwrap(), Some(preserved));
        assert_eq!(f.evidence(), evidence);
        if occupied_completion {
            assert!(session.retained_receipt(&p).unwrap().is_none());
        } else {
            reused(session.retained_receipt(&p));
        }
    }
}

#[test]
fn stale_model_or_journal_head_aborts_the_pair_before_any_missing_counterpart() {
    for model_stale in [false, true] {
        let initial = snapshot();
        let target = mixed(&initial);
        let f = Fixture::new(&initial);
        lane(&f, "save/lane");
        let mut session = native(&f);
        let p = session
            .prepare(request(&initial, &target, f.revision, 30))
            .unwrap();
        let j = session
            .prepare_journal(
                &p,
                &request(&initial, &target, f.revision, 30),
                plan("save/lane", 31, 32),
                JournalLimits::default(),
            )
            .unwrap();
        let intent = session.admit_journal(&p, &j).unwrap();
        let branch = if model_stale { "main" } else { "save/lane" };
        let parent = f.repo.head(branch).unwrap();
        f.repo
            .commit(&CommitRequest {
                branch: branch.into(),
                transaction: tx(33),
                expected_head: parent,
                changes: vec![Change {
                    element: ElementId::from_bytes([183; 16]),
                    expected: None,
                    value: Some(vec![2]),
                }],
                message: "Concurrent branch advancement".into(),
            })
            .unwrap();
        let evidence = f.evidence();
        let usage = session.pending().unwrap();
        assert!(session.commit_with_journal(&p, &j, &intent).is_err());
        assert!(session.retained_receipt(&p).unwrap().is_none());
        assert_eq!(session.baseline().revision, f.revision);
        assert_eq!(session.pending().unwrap(), usage);
        assert_eq!(f.evidence(), evidence);
    }
}

#[test]
fn exact_two_owner_lost_ack_and_consumed_patch_retries_preserve_later_cursors() {
    let initial = snapshot();
    let mut target = initial.clone();
    target.records.insert(RecordKey::Blob(vec![255, 0]), vec![]);
    target
        .records
        .insert(RecordKey::Element(8), opening(8, json!(4)));
    let f = Fixture::new(&initial);
    lane(&f, "save/lane");
    let mut stale = indexed(&f);
    let mut writer = indexed(&f);
    let a = stale
        .prepare(request(&initial, &target, f.revision, 40))
        .unwrap();
    let b = writer
        .prepare(request(&initial, &target, f.revision, 40))
        .unwrap();
    let ja = stale
        .prepare_journal(
            &a,
            &request(&initial, &target, f.revision, 40),
            plan("save/lane", 41, 42),
            JournalLimits::default(),
        )
        .unwrap();
    let jb = writer
        .prepare_journal(
            &b,
            &request(&initial, &target, f.revision, 40),
            plan("save/lane", 41, 42),
            JournalLimits::default(),
        )
        .unwrap();
    let ia = stale.admit_journal(&a, &ja).unwrap();
    let ib = writer.admit_journal(&b, &jb).unwrap();
    let actual = writer.commit_with_journal(&b, &jb, &ib).unwrap();
    let mut later = target.clone();
    later.records.insert(RecordKey::Family(91), vec![3]);
    let final_model = f.commit_snapshot(&target, &later, actual.model.receipt.revision, 43);
    let c = writer
        .prepare_comparison(final_model, comparison())
        .unwrap();
    writer.adopt_comparison(&c).unwrap();
    let lane_head = f.repo.head("save/lane").unwrap();
    f.repo
        .commit(&CommitRequest {
            branch: "save/lane".into(),
            transaction: tx(44),
            expected_head: lane_head,
            changes: vec![Change {
                element: ElementId::from_bytes([184; 16]),
                expected: None,
                value: Some(vec![4]),
            }],
            message: "Later retained lane history".into(),
        })
        .unwrap();
    let evidence = f.evidence();
    let graph = summary(&writer);
    let stale_usage = stale.pending().unwrap();
    let lost = stale
        .retained_journal_receipt(&a, &ja, &ia)
        .unwrap()
        .unwrap();
    assert_eq!(lost.model.receipt.revision, actual.model.receipt.revision);
    assert_eq!(lost.journal.revision, actual.journal.revision);
    assert_eq!(lost.model.session_revision, f.revision);
    assert_graph(stale.index().unwrap(), &initial, f.revision);
    let recovered = stale.commit_with_journal(&a, &ja, &ia).unwrap();
    assert!(recovered.model.receipt.replayed && recovered.journal.replayed);
    assert_eq!(recovered.model.session_revision, f.revision);
    assert_graph(stale.index().unwrap(), &initial, f.revision);
    let replay = writer.commit_with_journal(&b, &jb, &ib).unwrap();
    assert!(replay.model.receipt.replayed && replay.journal.replayed);
    assert_eq!(replay.model.session_revision, final_model);
    assert_eq!(summary(&writer), graph);
    assert_graph(writer.index().unwrap(), &later, final_model);
    assert_eq!(stale.pending().unwrap(), stale_usage);
    assert_eq!(f.evidence(), evidence);
}

#[test]
fn private_template_intent_and_prepared_associations_cannot_be_substituted() {
    let initial = snapshot();
    let target = mixed(&initial);
    let f = Fixture::new(&initial);
    lane(&f, "save/lane");
    let mut a = native(&f);
    let b = native(&f);
    let pa = a
        .prepare(request(&initial, &target, f.revision, 50))
        .unwrap();
    let pb = b
        .prepare(request(&initial, &target, f.revision, 50))
        .unwrap();
    let ja = a
        .prepare_journal(
            &pa,
            &request(&initial, &target, f.revision, 50),
            plan("save/lane", 51, 52),
            JournalLimits::default(),
        )
        .unwrap();
    let jb = b
        .prepare_journal(
            &pb,
            &request(&initial, &target, f.revision, 50),
            plan("save/lane", 51, 52),
            JournalLimits::default(),
        )
        .unwrap();
    let ia = a.admit_journal(&pa, &ja).unwrap();
    let ib = b.admit_journal(&pb, &jb).unwrap();
    let sibling = Fixture::new(&initial);
    assert_eq!(sibling.revision, f.revision);
    lane(&sibling, "save/lane");
    let mut physical = native(&sibling);
    let own_physical = physical
        .prepare(request(&initial, &target, sibling.revision, 50))
        .unwrap();
    let evidence = f.evidence();
    let physical_evidence = sibling.evidence();
    assert!(a.commit_with_journal(&pb, &ja, &ia).is_err());
    assert!(a.commit_with_journal(&pa, &jb, &ib).is_err());
    assert!(a.commit_with_journal(&pa, &ja, &ib).is_err());
    assert!(b.retained_journal_receipt(&pa, &ja, &ia).is_err());
    assert!(
        physical
            .prepare_journal(
                &pa,
                &request(&initial, &target, sibling.revision, 50),
                plan("save/lane", 51, 52),
                JournalLimits::default()
            )
            .is_err()
    );
    assert!(physical.admit_journal(&pa, &ja).is_err());
    assert!(physical.retained_journal_receipt(&pa, &ja, &ia).is_err());
    assert!(physical.commit_with_journal(&pa, &ja, &ia).is_err());
    assert!(
        physical
            .commit_with_journal(&own_physical, &ja, &ia)
            .is_err()
    );
    assert_eq!(physical.baseline().revision, sibling.revision);
    assert_eq!(sibling.evidence(), physical_evidence);
    assert_eq!(a.baseline().revision, f.revision);
    assert_eq!(f.evidence(), evidence);
}

#[test]
fn borrowed_batch_binding_checks_all_request_fields_without_admitting_a_different_intent() {
    let initial = snapshot();
    let target = mixed(&initial);
    let f = Fixture::new(&initial);
    lane(&f, "save/lane");
    let session = native(&f);
    let p = session
        .prepare(request(&initial, &target, f.revision, 60))
        .unwrap();
    let evidence = f.evidence();
    let usage = session.pending().unwrap();
    for variant in 0..5 {
        let mut changed = request(&initial, &target, f.revision, 60);
        match variant {
            0 => changed.message.push('!'),
            1 => changed.transaction = tx(61),
            2 => {
                changed
                    .changes
                    .iter_mut()
                    .find(|v| v.key == RecordKey::Blob(vec![255, 0]))
                    .unwrap()
                    .replacement = Some(vec![1])
            }
            3 => changed.changes[0].key = RecordKey::Meta("substituted".into()),
            4 => changed.changes[0].expected_record = None,
            _ => unreachable!(),
        }
        assert!(
            session
                .prepare_journal(
                    &p,
                    &changed,
                    plan("save/lane", 62, 63),
                    JournalLimits::default()
                )
                .is_err()
        );
        assert_eq!(session.pending().unwrap(), usage);
        assert_eq!(f.evidence(), evidence);
    }
}

#[test]
fn model_only_retention_is_not_repaired_by_publishing_an_outcome() {
    let initial = snapshot();
    let target = mixed(&initial);
    let f = Fixture::new(&initial);
    lane(&f, "save/lane");
    let mut session = native(&f);
    let p = session
        .prepare(request(&initial, &target, f.revision, 70))
        .unwrap();
    let j = session
        .prepare_journal(
            &p,
            &request(&initial, &target, f.revision, 70),
            plan("save/lane", 71, 72),
            JournalLimits::default(),
        )
        .unwrap();
    let intent = session.admit_journal(&p, &j).unwrap();
    let acknowledged = session.commit(&p).unwrap().receipt;
    let evidence = f.evidence();
    let usage = session.pending().unwrap();
    let lane_head = f.repo.head("save/lane").unwrap();
    assert!(session.retained_journal_receipt(&p, &j, &intent).is_err());
    assert!(session.commit_with_journal(&p, &j, &intent).is_err());
    assert_eq!(session.baseline().revision, acknowledged.revision);
    assert_eq!(f.repo.head("save/lane").unwrap(), lane_head);
    assert_eq!(session.pending().unwrap(), usage);
    assert_eq!(f.evidence(), evidence);
}

#[test]
fn journal_lane_is_explicit_single_use_and_transaction_roles_are_distinct() {
    for nonempty in [false, true] {
        let initial = snapshot();
        let target = mixed(&initial);
        let f = Fixture::new(&initial);
        if nonempty {
            lane(&f, "save/lane");
            f.repo
                .commit(&CommitRequest {
                    branch: "save/lane".into(),
                    transaction: tx(80),
                    expected_head: None,
                    changes: vec![Change {
                        element: ElementId::from_bytes([185; 16]),
                        expected: None,
                        value: Some(vec![1]),
                    }],
                    message: "Unowned prior lane".into(),
                })
                .unwrap();
        }
        let session = native(&f);
        let p = session
            .prepare(request(&initial, &target, f.revision, 81))
            .unwrap();
        let evidence = f.evidence();
        let usage = session.pending().unwrap();
        if let Ok(j) = session.prepare_journal(
            &p,
            &request(&initial, &target, f.revision, 81),
            plan("save/lane", 82, 83),
            JournalLimits::default(),
        ) {
            assert!(session.admit_journal(&p, &j).is_err());
        }
        assert_eq!(f.evidence(), evidence);
        assert_eq!(session.pending().unwrap(), usage);
        assert!(session.retained_receipt(&p).unwrap().is_none());
    }
    let initial = snapshot();
    let target = mixed(&initial);
    let f = Fixture::new(&initial);
    lane(&f, "save/lane");
    let session = native(&f);
    let p = session
        .prepare(request(&initial, &target, f.revision, 84))
        .unwrap();
    let evidence = f.evidence();
    for mut invalid in [
        plan("main", 85, 86),
        plan("save/lane", 84, 86),
        plan("save/lane", 85, 84),
        plan("save/lane", 85, 85),
    ] {
        invalid.generation = 8;
        assert!(
            session
                .prepare_journal(
                    &p,
                    &request(&initial, &target, f.revision, 84),
                    invalid,
                    JournalLimits::default()
                )
                .is_err()
        );
        assert_eq!(f.evidence(), evidence);
    }
}

#[test]
fn exact_envelope_and_shared_pending_bounds_fail_before_admission_without_leaks() {
    let initial = snapshot();
    let target = mixed(&initial);
    let f = Fixture::new(&initial);
    lane(&f, "save/lane");
    let session = native(&f);
    let p = session
        .prepare(request(&initial, &target, f.revision, 90))
        .unwrap();
    let usage = session.pending().unwrap();
    let evidence = f.evidence();
    let observed = session
        .prepare_journal(
            &p,
            &request(&initial, &target, f.revision, 90),
            plan("save/lane", 91, 92),
            JournalLimits::default(),
        )
        .unwrap();
    // The cap must also admit the completed profile, which appends one CID.
    let exact = observed.envelope().len().checked_add(32).unwrap();
    assert!(exact > 0);
    drop(observed);
    assert_eq!(session.pending().unwrap(), usage);
    let mut limits = JournalLimits {
        max_envelope_bytes: exact,
        ..JournalLimits::default()
    };
    let admitted = session
        .prepare_journal(
            &p,
            &request(&initial, &target, f.revision, 90),
            plan("save/lane", 91, 92),
            limits,
        )
        .unwrap();
    drop(admitted);
    limits.max_envelope_bytes = exact - 1;
    assert!(
        session
            .prepare_journal(
                &p,
                &request(&initial, &target, f.revision, 90),
                plan("save/lane", 91, 92),
                limits
            )
            .is_err()
    );
    let limits = JournalLimits {
        max_staging_bytes: 0,
        ..JournalLimits::default()
    };
    assert!(
        session
            .prepare_journal(
                &p,
                &request(&initial, &target, f.revision, 90),
                plan("save/lane", 91, 92),
                limits
            )
            .is_err()
    );
    assert_eq!(session.pending().unwrap(), usage);
    assert_eq!(f.evidence(), evidence);
    let limits = SessionLimits {
        max_pending_batches: 1,
        ..SessionLimits::default()
    };
    let bounded = NativeEditSession::open(&f.repo, "main".into(), f.revision, limits).unwrap();
    let held = bounded
        .prepare(request(&initial, &target, f.revision, 93))
        .unwrap();
    let usage = bounded.pending().unwrap();
    assert!(
        bounded
            .prepare_journal(
                &held,
                &request(&initial, &target, f.revision, 93),
                plan("save/lane", 94, 95),
                JournalLimits::default()
            )
            .is_err()
    );
    assert_eq!(bounded.pending().unwrap(), usage);
    assert_eq!(f.evidence(), evidence);
    drop(held);
    assert_eq!(bounded.pending().unwrap().batches, 0);
}

#[test]
fn aggregate_model_plus_completion_change_cap_is_checked_without_widening_core_limits() {
    for exact in [false, true] {
        let initial = snapshot();
        let target = mixed(&initial);
        let mut f = Fixture::new(&initial);
        lane(&f, "save/lane");
        let mut limits = f.repo.draft_limits();
        limits.max_changes = if exact { 7 } else { 6 };
        f.repo.set_limits(limits).unwrap();
        let mut session = native(&f);
        let p = session
            .prepare(request(&initial, &target, f.revision, 100))
            .unwrap();
        let evidence = f.evidence();
        let usage = session.pending().unwrap();
        let result = session.prepare_journal(
            &p,
            &request(&initial, &target, f.revision, 100),
            plan("save/lane", 101, 102),
            JournalLimits::default(),
        );
        if exact {
            let j = result.unwrap();
            let intent = session.admit_journal(&p, &j).unwrap();
            let receipt = session.commit_with_journal(&p, &j, &intent).unwrap();
            assert_eq!(
                load_snapshot(
                    &f.repo,
                    receipt.model.receipt.revision,
                    AdapterLimits::default()
                )
                .unwrap(),
                target
            );
        } else {
            assert!(result.is_err());
            assert_eq!(session.pending().unwrap(), usage);
            assert_eq!(f.evidence(), evidence);
            assert_eq!(f.repo.head("save/lane").unwrap(), None);
        }
        assert_eq!(f.repo.draft_limits().max_changes, limits.max_changes);
    }
}

#[test]
fn changed_complete_capability_or_missing_witness_blocks_journal_paths_without_publication() {
    for profile in [false, true] {
        let initial = snapshot();
        let target = mixed(&initial);
        let f = Fixture::new(&initial);
        lane(&f, "save/lane");
        let mut session = indexed(&f);
        let p = session
            .prepare(request(&initial, &target, f.revision, 110))
            .unwrap();
        let j = session
            .prepare_journal(
                &p,
                &request(&initial, &target, f.revision, 110),
                plan("save/lane", 111, 112),
                JournalLimits::default(),
            )
            .unwrap();
        let intent = session.admit_journal(&p, &j).unwrap();
        let baseline = session.baseline();
        if profile {
            f.repo
                .upgrade_merge_dag(MaintenanceLimits::default())
                .unwrap();
        } else {
            fs::write(
                f.path.join(".bimv-storage/witness.json"),
                b"invalid witness",
            )
            .unwrap();
        }
        let database = fs::read(f.path.join("repository.redb")).unwrap();
        let witness = fs::read(f.path.join(".bimv-storage/witness.json")).unwrap();
        assert!(session.retained_journal_receipt(&p, &j, &intent).is_err());
        assert!(session.commit_with_journal(&p, &j, &intent).is_err());
        assert_eq!(session.baseline(), baseline);
        assert!(session.index().is_err());
        assert_eq!(fs::read(f.path.join("repository.redb")).unwrap(), database);
        assert_eq!(
            fs::read(f.path.join(".bimv-storage/witness.json")).unwrap(),
            witness
        );
    }
}

#[test]
fn actual_close_reopen_exact_repreparation_and_historical_admission_verifies_both_receipts() {
    let initial = snapshot();
    let target = mixed(&initial);
    let f = Fixture::new(&initial);
    lane(&f, "save/lane");
    let Fixture {
        repo,
        path,
        revision,
        _directory,
    } = f;
    let mut session =
        IndexedNativeSession::open(&repo, "main".into(), revision, small_limits()).unwrap();
    let p = session
        .prepare(request(&initial, &target, revision, 120))
        .unwrap();
    let j = session
        .prepare_journal(
            &p,
            &request(&initial, &target, revision, 120),
            plan("save/lane", 121, 122),
            JournalLimits::default(),
        )
        .unwrap();
    let intent = session.admit_journal(&p, &j).unwrap();
    let result = session.commit_with_journal(&p, &j, &intent).unwrap();
    let saved = result.model.receipt.revision;
    let completed = result.journal.revision;
    let admitted = result.intent_revision;
    let canonical = j.envelope().to_vec();
    drop(intent);
    drop(j);
    drop(p);
    drop(session);
    drop(repo);
    let repo = Repository::open(&path).unwrap();
    let reopened =
        IndexedNativeSession::open(&repo, "main".into(), revision, small_limits()).unwrap();
    let p = reopened
        .prepare(request(&initial, &target, revision, 120))
        .unwrap();
    let database = fs::read(path.join("repository.redb")).unwrap();
    let witness = fs::read(path.join(".bimv-storage/witness.json")).unwrap();
    let j = reopened
        .prepare_journal(
            &p,
            &request(&initial, &target, revision, 120),
            plan("save/lane", 121, 122),
            JournalLimits::default(),
        )
        .unwrap();
    assert_eq!(j.envelope(), canonical.as_slice());
    let intent = reopened.admit_journal(&p, &j).unwrap();
    assert_eq!(intent.intent_revision(), admitted);
    let verified = reopened
        .retained_journal_receipt(&p, &j, &intent)
        .unwrap()
        .unwrap();
    assert_eq!(verified.model.receipt.revision, saved);
    assert_eq!(verified.journal.revision, completed);
    assert!(verified.model.receipt.replayed && verified.journal.replayed);
    assert_eq!(verified.model.session_revision, revision);
    assert_graph(reopened.index().unwrap(), &initial, revision);
    assert_eq!(repo.head("main").unwrap(), Some(saved));
    assert_eq!(repo.head("save/lane").unwrap(), Some(completed));
    assert_eq!(fs::read(path.join("repository.redb")).unwrap(), database);
    assert_eq!(
        fs::read(path.join(".bimv-storage/witness.json")).unwrap(),
        witness
    );
    drop(intent);
    drop(j);
    drop(p);
    drop(reopened);
    drop(repo);
    drop(_directory);
}

#[test]
fn ordinary_dirty_journal_save_preserves_exact_archive_without_saved_materialization() {
    let mut initial = snapshot();
    let saved = initial.records[&RecordKey::Element(8)].clone();
    let overlay = opening(8, json!(4));
    assert_ne!(saved, overlay);
    initial
        .records
        .insert(RecordKey::Journal(8), overlay.clone());
    initial.records.insert(
        RecordKey::Meta("journal_header".into()),
        raw(json!({"format":"bimopen","version":1,"pending_setting":true})),
    );
    let mut target = initial.clone();
    target.records.insert(RecordKey::Blob(vec![255, 0]), vec![]);
    target
        .records
        .insert(RecordKey::Family(91), vec![0, 255, 0xc1]);
    let f = Fixture::new(&initial);
    lane(&f, "save/dirty");
    let evidence = f.evidence();
    assert!(
        IndexedNativeSession::open(&f.repo, "main".into(), f.revision, small_limits()).is_err()
    );
    assert_eq!(f.evidence(), evidence);
    let mut session = native(&f);
    let prepared = session
        .prepare(request(&initial, &target, f.revision, 130))
        .unwrap();
    let journal = session
        .prepare_journal(
            &prepared,
            &request(&initial, &target, f.revision, 130),
            plan("save/dirty", 131, 132),
            JournalLimits::default(),
        )
        .unwrap();
    let intent = session.admit_journal(&prepared, &journal).unwrap();
    let result = session
        .commit_with_journal(&prepared, &journal, &intent)
        .unwrap();
    assert!(!result.model.receipt.replayed && !result.journal.replayed);
    let retained = load_snapshot(
        &f.repo,
        result.model.receipt.revision,
        AdapterLimits::default(),
    )
    .unwrap();
    assert_eq!(retained, target);
    assert_eq!(retained.records[&RecordKey::Element(8)], saved);
    assert_eq!(retained.records[&RecordKey::Journal(8)], overlay);
    assert!(
        retained
            .records
            .contains_key(&RecordKey::Meta("journal_header".into()))
    );
    let evidence = f.evidence();
    let baseline = session.baseline();
    let pending = session.pending().unwrap();
    let replay = session
        .commit_with_journal(&prepared, &journal, &intent)
        .unwrap();
    assert!(replay.model.receipt.replayed && replay.journal.replayed);
    assert_eq!(replay.model.receipt.revision, result.model.receipt.revision);
    assert_eq!(replay.journal.revision, result.journal.revision);
    assert_eq!(session.baseline(), baseline);
    assert_eq!(session.pending().unwrap(), pending);
    assert!(
        IndexedNativeSession::open(
            &f.repo,
            "main".into(),
            result.model.receipt.revision,
            small_limits()
        )
        .is_err()
    );
    assert_eq!(f.evidence(), evidence);
    assert_eq!(
        load_snapshot(&f.repo, f.revision, AdapterLimits::default()).unwrap(),
        initial
    );
}

#[test]
fn missing_journal_intent_is_a_readonly_observation_without_a_provisional_lease_leak() {
    let initial = snapshot();
    let target = mixed(&initial);
    let f = Fixture::new(&initial);
    lane(&f, "lookup/empty");
    let n = native(&f);
    let i = indexed(&f);
    let np = n
        .prepare(request(&initial, &target, f.revision, 200))
        .unwrap();
    let ip = i
        .prepare(request(&initial, &target, f.revision, 200))
        .unwrap();
    let nj = n
        .prepare_journal(
            &np,
            &request(&initial, &target, f.revision, 200),
            plan("lookup/empty", 201, 202),
            JournalLimits::default(),
        )
        .unwrap();
    let ij = i
        .prepare_journal(
            &ip,
            &request(&initial, &target, f.revision, 200),
            plan("lookup/empty", 201, 202),
            JournalLimits::default(),
        )
        .unwrap();
    let evidence = f.evidence();
    let nu = n.pending().unwrap();
    let iu = i.pending().unwrap();
    let graph = summary(&i);
    for _ in 0..3 {
        assert!(n.retained_journal_intent(&np, &nj).unwrap().is_none());
        assert!(i.retained_journal_intent(&ip, &ij).unwrap().is_none());
        assert_eq!(n.pending().unwrap(), nu);
        assert_eq!(i.pending().unwrap(), iu);
    }
    assert!(n.retained_receipt(&np).unwrap().is_none());
    assert!(i.retained_receipt(&ip).unwrap().is_none());
    assert_eq!(n.baseline().revision, f.revision);
    assert_eq!(i.baseline().revision, f.revision);
    assert_eq!(summary(&i), graph);
    assert_eq!(f.repo.head("lookup/empty").unwrap(), None);
    assert_eq!(f.repo.head("main").unwrap(), Some(f.revision));
    assert_eq!(f.evidence(), evidence);
}

#[test]
fn queried_native_and_indexed_intents_are_opaque_leased_proofs_accepted_by_the_same_owner() {
    let initial = snapshot();
    let target = mixed(&initial);
    let f = Fixture::new(&initial);
    lane(&f, "lookup/admitted");
    let mut n = native(&f);
    let mut i = indexed(&f);
    let np = n
        .prepare(request(&initial, &target, f.revision, 210))
        .unwrap();
    let ip = i
        .prepare(request(&initial, &target, f.revision, 210))
        .unwrap();
    let nj = n
        .prepare_journal(
            &np,
            &request(&initial, &target, f.revision, 210),
            plan("lookup/admitted", 211, 212),
            JournalLimits::default(),
        )
        .unwrap();
    let ij = i
        .prepare_journal(
            &ip,
            &request(&initial, &target, f.revision, 210),
            plan("lookup/admitted", 211, 212),
            JournalLimits::default(),
        )
        .unwrap();
    let admitted = n.admit_journal(&np, &nj).unwrap();
    let original_intent = admitted.intent_revision();
    drop(admitted);
    let nu = n.pending().unwrap();
    let iu = i.pending().unwrap();
    let evidence = f.evidence();
    let nt = n.retained_journal_intent(&np, &nj).unwrap().unwrap();
    let it = i.retained_journal_intent(&ip, &ij).unwrap().unwrap();
    assert_eq!(nt.intent_revision(), original_intent);
    assert_eq!(it.intent_revision(), original_intent);
    assert_eq!(nt.consumer(), [181; 16]);
    assert_eq!(it.generation(), 7);
    let token_bytes =
        std::mem::size_of::<bimv_bimopen::repository::session::journal::VerifiedJournalIntent>();
    assert_eq!(n.pending().unwrap().batches, nu.batches + 1);
    assert_eq!(n.pending().unwrap().bytes, nu.bytes + token_bytes);
    assert_eq!(i.pending().unwrap().batches, iu.batches + 1);
    assert_eq!(i.pending().unwrap().bytes, iu.bytes + token_bytes);
    assert_eq!(f.evidence(), evidence);
    let result = i.commit_with_journal(&ip, &ij, &it).unwrap();
    assert!(!result.model.receipt.replayed && !result.journal.replayed);
    assert_graph(i.index().unwrap(), &target, result.model.receipt.revision);
    let evidence = f.evidence();
    let historical = n.commit_with_journal(&np, &nj, &nt).unwrap();
    assert!(historical.model.receipt.replayed && historical.journal.replayed);
    assert_eq!(
        historical.model.receipt.revision,
        result.model.receipt.revision
    );
    assert_eq!(historical.model.session_revision, f.revision);
    assert_eq!(n.baseline().revision, f.revision);
    assert_eq!(f.evidence(), evidence);
    drop(nt);
    drop(it);
    assert_eq!(n.pending().unwrap(), nu);
    assert_eq!(i.pending().unwrap(), iu);
}

#[test]
fn stage_lookup_survives_completed_later_heads_and_consumed_index_patch_without_rewind() {
    let initial = snapshot();
    // Preserve exact depth evidence for the subsequent explicit comparison.
    let mut target = initial.clone();
    target.records.insert(RecordKey::Blob(vec![255, 0]), vec![]);
    let f = Fixture::new(&initial);
    lane(&f, "lookup/history");
    let mut s = indexed(&f);
    let p = s
        .prepare(request(&initial, &target, f.revision, 220))
        .unwrap();
    let j = s
        .prepare_journal(
            &p,
            &request(&initial, &target, f.revision, 220),
            plan("lookup/history", 221, 222),
            JournalLimits::default(),
        )
        .unwrap();
    let admitted = s.admit_journal(&p, &j).unwrap();
    let intent_revision = admitted.intent_revision();
    let completed = s.commit_with_journal(&p, &j, &admitted).unwrap();
    drop(admitted);
    let mut later = target.clone();
    later.records.insert(RecordKey::Family(91), vec![5]);
    let latest = f.commit_snapshot(&target, &later, completed.model.receipt.revision, 223);
    let comparison = s.prepare_comparison(latest, comparison()).unwrap();
    s.adopt_comparison(&comparison).unwrap();
    f.repo
        .commit(&CommitRequest {
            branch: "lookup/history".into(),
            transaction: tx(224),
            expected_head: Some(completed.journal.revision),
            changes: vec![Change {
                element: ElementId::from_bytes([186; 16]),
                expected: None,
                value: Some(vec![6]),
            }],
            message: "Later journal-lane record".into(),
        })
        .unwrap();
    let evidence = f.evidence();
    let usage = s.pending().unwrap();
    let baseline = s.baseline();
    let graph = summary(&s);
    let queried = s.retained_journal_intent(&p, &j).unwrap().unwrap();
    assert_eq!(queried.intent_revision(), intent_revision);
    assert_eq!(s.baseline(), baseline);
    assert_eq!(summary(&s), graph);
    assert_graph(s.index().unwrap(), &later, latest);
    let retained = s
        .retained_journal_receipt(&p, &j, &queried)
        .unwrap()
        .unwrap();
    assert_eq!(
        retained.model.receipt.revision,
        completed.model.receipt.revision
    );
    assert_eq!(retained.model.session_revision, latest);
    assert_eq!(f.evidence(), evidence);
    drop(queried);
    assert_eq!(s.pending().unwrap(), usage);
}

#[test]
fn stage_lookup_requires_exact_plan_and_complete_batch_binding_not_a_matching_prefix() {
    let initial = snapshot();
    let target = mixed(&initial);
    let f = Fixture::new(&initial);
    lane(&f, "lookup/context");
    lane(&f, "lookup/other");
    let s = native(&f);
    let p = s
        .prepare(request(&initial, &target, f.revision, 230))
        .unwrap();
    let j = s
        .prepare_journal(
            &p,
            &request(&initial, &target, f.revision, 230),
            plan("lookup/context", 231, 232),
            JournalLimits::default(),
        )
        .unwrap();
    drop(s.admit_journal(&p, &j).unwrap());
    let evidence = f.evidence();
    let usage = s.pending().unwrap();
    for consumer_change in [false, true] {
        let mut changed = plan("lookup/context", 231, 232);
        if consumer_change {
            changed.consumer[0] ^= 1;
        } else {
            changed.generation += 1;
        }
        let alternate = s
            .prepare_journal(
                &p,
                &request(&initial, &target, f.revision, 230),
                changed,
                JournalLimits::default(),
            )
            .unwrap();
        let held = s.pending().unwrap();
        reused(s.retained_journal_intent(&p, &alternate));
        assert_eq!(s.pending().unwrap(), held);
        drop(alternate);
        assert_eq!(s.pending().unwrap(), usage);
    }
    let other = s
        .prepare_journal(
            &p,
            &request(&initial, &target, f.revision, 230),
            plan("lookup/other", 233, 234),
            JournalLimits::default(),
        )
        .unwrap();
    assert!(s.retained_journal_intent(&p, &other).unwrap().is_none());
    drop(other);
    for remove_row in [false, true] {
        let mut altered = request(&initial, &target, f.revision, 230);
        if remove_row {
            altered.changes.pop();
        } else {
            altered
                .changes
                .iter_mut()
                .find(|c| c.key == RecordKey::Blob(vec![255, 0]))
                .unwrap()
                .replacement = None;
        }
        assert!(
            s.prepare_journal(
                &p,
                &altered,
                plan("lookup/context", 231, 232),
                JournalLimits::default()
            )
            .is_err()
        );
        assert_eq!(s.pending().unwrap(), usage);
    }
    let mut foreign_project = request(&initial, &target, f.revision, 230);
    foreign_project.project = ProjectId::from_bytes([188; 16]);
    assert!(
        s.prepare_journal(
            &p,
            &foreign_project,
            plan("lookup/context", 231, 232),
            JournalLimits::default()
        )
        .is_err()
    );
    assert_eq!(s.pending().unwrap(), usage);
    assert_eq!(f.evidence(), evidence);
    let exact = s.retained_journal_intent(&p, &j).unwrap().unwrap();
    drop(exact);
    assert_eq!(s.pending().unwrap(), usage);
}

#[test]
fn foreign_session_and_physical_tokens_cannot_query_retained_intents_with_identical_ids() {
    let initial = snapshot();
    let target = mixed(&initial);
    let f = Fixture::new(&initial);
    let sibling = Fixture::new(&initial);
    assert_eq!(f.revision, sibling.revision);
    lane(&f, "lookup/owner");
    lane(&sibling, "lookup/owner");
    let owner = native(&f);
    let other = native(&f);
    let physical = native(&sibling);
    let p = owner
        .prepare(request(&initial, &target, f.revision, 240))
        .unwrap();
    let j = owner
        .prepare_journal(
            &p,
            &request(&initial, &target, f.revision, 240),
            plan("lookup/owner", 241, 242),
            JournalLimits::default(),
        )
        .unwrap();
    drop(owner.admit_journal(&p, &j).unwrap());
    let indexed_owner = indexed(&f);
    let indexed_other = indexed(&f);
    let ip = indexed_owner
        .prepare(request(&initial, &target, f.revision, 240))
        .unwrap();
    let ij = indexed_owner
        .prepare_journal(
            &ip,
            &request(&initial, &target, f.revision, 240),
            plan("lookup/owner", 241, 242),
            JournalLimits::default(),
        )
        .unwrap();
    let evidence = f.evidence();
    let sibling_evidence = sibling.evidence();
    assert!(other.retained_journal_intent(&p, &j).is_err());
    assert!(physical.retained_journal_intent(&p, &j).is_err());
    assert!(indexed_other.retained_journal_intent(&ip, &ij).is_err());
    let own_other = other
        .prepare(request(&initial, &target, f.revision, 240))
        .unwrap();
    assert!(other.retained_journal_intent(&own_other, &j).is_err());
    assert_eq!(f.evidence(), evidence);
    assert_eq!(sibling.evidence(), sibling_evidence);
}

#[test]
fn stage_query_checks_full_capability_and_witness_for_hits_and_misses_without_writes() {
    for retained in [false, true] {
        for profile in [false, true] {
            let initial = snapshot();
            let target = mixed(&initial);
            let f = Fixture::new(&initial);
            lane(&f, "lookup/guard");
            let n = native(&f);
            let i = indexed(&f);
            let np = n
                .prepare(request(&initial, &target, f.revision, 250))
                .unwrap();
            let ip = i
                .prepare(request(&initial, &target, f.revision, 250))
                .unwrap();
            let nj = n
                .prepare_journal(
                    &np,
                    &request(&initial, &target, f.revision, 250),
                    plan("lookup/guard", 251, 252),
                    JournalLimits::default(),
                )
                .unwrap();
            let ij = i
                .prepare_journal(
                    &ip,
                    &request(&initial, &target, f.revision, 250),
                    plan("lookup/guard", 251, 252),
                    JournalLimits::default(),
                )
                .unwrap();
            if retained {
                drop(n.admit_journal(&np, &nj).unwrap());
            }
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
            let nb = n.baseline();
            let ib = i.baseline();
            assert!(n.retained_journal_intent(&np, &nj).is_err());
            assert!(i.retained_journal_intent(&ip, &ij).is_err());
            assert_eq!(n.baseline(), nb);
            assert_eq!(i.baseline(), ib);
            assert!(i.index().is_err());
            assert_eq!(fs::read(f.path.join("repository.redb")).unwrap(), database);
            assert_eq!(
                fs::read(f.path.join(".bimv-storage/witness.json")).unwrap(),
                witness
            );
        }
    }
}

#[test]
fn retained_intent_query_obeys_exact_fixed_token_and_shared_pending_limits() {
    let initial = snapshot();
    let target = mixed(&initial);
    let f = Fixture::new(&initial);
    lane(&f, "lookup/budget");
    let calibration = native(&f);
    let p = calibration
        .prepare(request(&initial, &target, f.revision, 260))
        .unwrap();
    let j = calibration
        .prepare_journal(
            &p,
            &request(&initial, &target, f.revision, 260),
            plan("lookup/budget", 261, 262),
            JournalLimits::default(),
        )
        .unwrap();
    drop(calibration.admit_journal(&p, &j).unwrap());
    let base = calibration.pending().unwrap();
    let fixed =
        std::mem::size_of::<bimv_bimopen::repository::session::journal::VerifiedJournalIntent>();
    let exact = base.bytes.checked_add(fixed).unwrap();
    let evidence = f.evidence();
    for case in 0..3 {
        let limits = SessionLimits {
            max_pending_bytes: if case == 0 {
                exact
            } else if case == 1 {
                exact - 1
            } else {
                SessionLimits::default().max_pending_bytes
            },
            max_pending_batches: if case == 2 {
                base.batches
            } else {
                SessionLimits::default().max_pending_batches
            },
            ..SessionLimits::default()
        };
        let s = NativeEditSession::open(&f.repo, "main".into(), f.revision, limits).unwrap();
        let p = s
            .prepare(request(&initial, &target, f.revision, 260))
            .unwrap();
        let j = s
            .prepare_journal(
                &p,
                &request(&initial, &target, f.revision, 260),
                plan("lookup/budget", 261, 262),
                JournalLimits::default(),
            )
            .unwrap();
        let before = s.pending().unwrap();
        assert_eq!(before, base);
        match s.retained_journal_intent(&p, &j) {
            Ok(Some(intent)) => {
                assert_eq!(case, 0);
                assert_eq!(s.pending().unwrap().bytes, exact);
                assert_eq!(s.pending().unwrap().batches, base.batches + 1);
                drop(intent);
            }
            Err(error) => {
                assert!(case == 1 || case == 2);
                assert!(matches!(error, Error::Limit(_)));
            }
            Ok(None) => panic!("known exact stage must not become absent at a quota boundary"),
        }
        assert_eq!(s.pending().unwrap(), before);
        assert_eq!(f.evidence(), evidence);
        drop(j);
        drop(p);
        assert_eq!(s.pending().unwrap().batches, 0);
    }
}

#[test]
fn real_close_reopen_queries_original_intent_without_calling_admission_or_any_writer() {
    let initial = snapshot();
    let target = mixed(&initial);
    let f = Fixture::new(&initial);
    lane(&f, "lookup/reopen");
    let Fixture {
        repo,
        path,
        revision,
        _directory,
    } = f;
    let mut old =
        IndexedNativeSession::open(&repo, "main".into(), revision, small_limits()).unwrap();
    let p = old
        .prepare(request(&initial, &target, revision, 270))
        .unwrap();
    let j = old
        .prepare_journal(
            &p,
            &request(&initial, &target, revision, 270),
            plan("lookup/reopen", 271, 272),
            JournalLimits::default(),
        )
        .unwrap();
    let admitted = old.admit_journal(&p, &j).unwrap();
    let stage = admitted.intent_revision();
    let saved = old.commit_with_journal(&p, &j, &admitted).unwrap();
    let model = saved.model.receipt.revision;
    let outcome = saved.journal.revision;
    let envelope = j.envelope().to_vec();
    drop(admitted);
    drop(j);
    drop(p);
    drop(old);
    drop(repo);
    let repo = Repository::open(&path).unwrap();
    let n =
        NativeEditSession::open(&repo, "main".into(), revision, SessionLimits::default()).unwrap();
    let i = IndexedNativeSession::open(&repo, "main".into(), revision, small_limits()).unwrap();
    let np = n
        .prepare(request(&initial, &target, revision, 270))
        .unwrap();
    let ip = i
        .prepare(request(&initial, &target, revision, 270))
        .unwrap();
    let nj = n
        .prepare_journal(
            &np,
            &request(&initial, &target, revision, 270),
            plan("lookup/reopen", 271, 272),
            JournalLimits::default(),
        )
        .unwrap();
    let ij = i
        .prepare_journal(
            &ip,
            &request(&initial, &target, revision, 270),
            plan("lookup/reopen", 271, 272),
            JournalLimits::default(),
        )
        .unwrap();
    assert_eq!(nj.envelope(), envelope.as_slice());
    assert_eq!(ij.envelope(), envelope.as_slice());
    let database = fs::read(path.join("repository.redb")).unwrap();
    let witness = fs::read(path.join(".bimv-storage/witness.json")).unwrap();
    let mut backup = Vec::new();
    repo.write_backup(&mut backup, MaintenanceLimits::default())
        .unwrap();
    let nu = n.pending().unwrap();
    let iu = i.pending().unwrap();
    // No admit_journal call occurs after reopening, even for the completed lane.
    let ni = n.retained_journal_intent(&np, &nj).unwrap().unwrap();
    let ii = i.retained_journal_intent(&ip, &ij).unwrap().unwrap();
    assert_eq!(ni.intent_revision(), stage);
    assert_eq!(ii.intent_revision(), stage);
    let nr = n.retained_journal_receipt(&np, &nj, &ni).unwrap().unwrap();
    let ir = i.retained_journal_receipt(&ip, &ij, &ii).unwrap().unwrap();
    assert_eq!(
        (nr.model.receipt.revision, nr.journal.revision),
        (model, outcome)
    );
    assert_eq!(
        (ir.model.receipt.revision, ir.journal.revision),
        (model, outcome)
    );
    assert_eq!(nr.model.session_revision, revision);
    assert_eq!(ir.model.session_revision, revision);
    assert_graph(i.index().unwrap(), &initial, revision);
    assert_eq!(repo.head("main").unwrap(), Some(model));
    assert_eq!(repo.head("lookup/reopen").unwrap(), Some(outcome));
    let mut after = Vec::new();
    repo.write_backup(&mut after, MaintenanceLimits::default())
        .unwrap();
    assert_eq!(after, backup);
    assert_eq!(fs::read(path.join("repository.redb")).unwrap(), database);
    assert_eq!(
        fs::read(path.join(".bimv-storage/witness.json")).unwrap(),
        witness
    );
    drop(ni);
    drop(ii);
    assert_eq!(n.pending().unwrap(), nu);
    assert_eq!(i.pending().unwrap(), iu);
    drop(nj);
    drop(ij);
    drop(np);
    drop(ip);
    drop(n);
    drop(i);
    drop(repo);
    drop(_directory);
}
