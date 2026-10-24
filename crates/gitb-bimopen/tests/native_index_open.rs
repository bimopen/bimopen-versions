// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Public acceptance and read-only failure oracles for indexed native opening.
#![cfg(all(feature = "native", not(target_family = "wasm")))]

use gitb_bimopen::{
    AdapterLimits, Error, NativeSnapshot, RecordKey, native,
    reference_index::ReferenceIndex,
    references,
    references::{ReferenceEdge, ReferenceSource},
    repository::{
        load_snapshot,
        session::{
            NativeBatch, NativeEditSession, NativeRecordChange, SessionLimits,
            indexed::{IndexedNativeSession, IndexedSessionLimits},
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
        builder.prefix("native-index-open-");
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
    fn target(&self, changes: Vec<Change>) -> ContentId {
        self.repo
            .commit(&CommitRequest {
                branch: "main".into(),
                transaction: tx(2),
                expected_head: Some(self.revision),
                changes,
                message: "Generic retained target for native opening".into(),
            })
            .unwrap()
            .revision
    }
}
fn indexed(
    f: &Fixture,
    revision: ContentId,
    limits: IndexedSessionLimits,
) -> Result<IndexedNativeSession<'_>, Error> {
    IndexedNativeSession::open(&f.repo, "main".into(), revision, limits)
}
fn ordinary(
    f: &Fixture,
    revision: ContentId,
    adapter: AdapterLimits,
) -> Result<NativeEditSession<'_>, Error> {
    NativeEditSession::open(
        &f.repo,
        "main".into(),
        revision,
        SessionLimits {
            adapter,
            ..SessionLimits::default()
        },
    )
}
fn error<T>(result: Result<T, Error>) -> Error {
    match result {
        Err(error) => error,
        Ok(_) => panic!("invalid opening unexpectedly exposed an owner"),
    }
}
fn fail_unchanged(f: &Fixture, revision: ContentId, limits: IndexedSessionLimits) -> Error {
    let before = f.evidence();
    let error = error(indexed(f, revision, limits));
    assert_eq!(f.evidence(), before);
    error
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

#[test]
fn opening_preserves_complete_raw_source_and_literal_reference_occurrences() {
    let snapshot = snapshot();
    let f = Fixture::new(&snapshot);
    let source = f.path.parent().unwrap().join("source.bimopen");
    native::write_new(&snapshot, &source, AdapterLimits::default()).unwrap();
    assert_eq!(
        native::read_exported_copy(&source, AdapterLimits::default()).unwrap(),
        snapshot
    );
    let source_before = fs::read(&source).unwrap();
    let before = f.evidence();
    let session = indexed(&f, f.revision, IndexedSessionLimits::default()).unwrap();
    assert_graph(session.index().unwrap(), &snapshot, f.revision);
    assert_eq!(
        load_snapshot(&f.repo, f.revision, AdapterLimits::default()).unwrap(),
        snapshot
    );
    let mut actual = Vec::new();
    session
        .index()
        .unwrap()
        .visit_edges(&mut |edge| {
            actual.push((edge.source.clone(), edge.path, edge.target));
            Ok(())
        })
        .unwrap();
    actual.sort();
    let mut expected = vec![
        (RecordKey::Meta("header".into()), "pinned[]", 7),
        (RecordKey::Meta("header".into()), "pinned[]", 7),
        (RecordKey::Meta("header".into()), "pinned[]", u64::MAX),
        (RecordKey::Element(7), "wall_type", 2),
        (RecordKey::Element(7), "base_level", 1),
        (RecordKey::Element(7), "top.Level.level", 4),
        (RecordKey::Element(8), "opening_type", 3),
        (RecordKey::Element(8), "host", 7),
    ];
    expected.sort();
    assert_eq!(actual, expected);
    assert_eq!(session.index().unwrap().summary().missing_targets, 1);
    assert_eq!(session.index().unwrap().summary().elements, 7);
    assert_eq!(f.evidence(), before);
    assert_eq!(fs::read(source).unwrap(), source_before);
}

#[test]
fn native_valid_malformed_recognized_value_refuses_index_without_retiring_valid_native_history() {
    let mut snapshot = snapshot();
    snapshot.records.insert(
        RecordKey::Element(8),
        opening(8, json!("not-an-element-id")),
    );
    snapshot.validate(AdapterLimits::default()).unwrap();
    let f = Fixture::new(&snapshot);
    drop(ordinary(&f, f.revision, AdapterLimits::default()).unwrap());
    assert_eq!(
        load_snapshot(&f.repo, f.revision, AdapterLimits::default()).unwrap(),
        snapshot
    );
    let error = fail_unchanged(&f, f.revision, IndexedSessionLimits::default());
    assert!(matches!(error, Error::Invalid(_)));
    drop(ordinary(&f, f.revision, AdapterLimits::default()).unwrap());
    f.repo.verify(MaintenanceLimits::default()).unwrap();
}

#[test]
fn native_format_header_manifest_and_placement_failures_outrank_reference_errors() {
    for case in 0..6 {
        let mut snapshot = snapshot();
        snapshot
            .records
            .insert(RecordKey::Element(8), opening(8, json!(false)));
        match case {
            0 => {
                snapshot
                    .records
                    .insert(RecordKey::Meta("format".into()), b"foreign".to_vec());
            }
            1 => {
                snapshot.records.insert(
                    RecordKey::Meta("version".into()),
                    99u32.to_le_bytes().to_vec(),
                );
            }
            2 => {
                snapshot
                    .records
                    .insert(RecordKey::Meta("header".into()), raw(json!([])));
            }
            3 => {
                snapshot
                    .records
                    .insert(RecordKey::Type(7), element(7, "WallType", json!({})));
            }
            _ => {}
        }
        let mut encoded = rows(&snapshot);
        if case == 4 {
            encoded.remove(&manifest_id());
        }
        if case == 5 {
            encoded.insert(manifest_id(), b"foreign manifest".to_vec());
        }
        let f = Fixture::from_rows(encoded);
        let expected = error(ordinary(&f, f.revision, AdapterLimits::default()));
        let found = fail_unchanged(&f, f.revision, IndexedSessionLimits::default());
        assert_eq!(
            found.to_string(),
            expected.to_string(),
            "native precedence case {case}"
        );
    }
}

#[test]
fn future_native_version_wins_before_index_limits_in_both_projected_record_orders() {
    let version = projection(&RecordKey::Meta("version".into()), &[]).0;
    for before_version in [true, false] {
        let id = (100..10_000)
            .find(|id| (projection(&RecordKey::Element(*id), &[]).0 < version) == before_version)
            .unwrap();
        let mut snapshot = snapshot();
        snapshot
            .records
            .insert(RecordKey::Element(id), vec![9, 0xc1]);
        snapshot.records.insert(
            RecordKey::Meta("version".into()),
            99u32.to_le_bytes().to_vec(),
        );
        let f = Fixture::new(&snapshot);
        assert!(matches!(
            error(ordinary(&f, f.revision, AdapterLimits::default())),
            Error::UnsupportedVersion(99)
        ));
        for limit in 0..3 {
            let mut limits = IndexedSessionLimits::default();
            match limit {
                0 => limits.index.max_build_bytes = 0,
                1 => limits.index.references.parser.max_nodes = 0,
                _ => limits.index.max_index_bytes = 0,
            };
            assert!(matches!(
                fail_unchanged(&f, f.revision, limits),
                Error::UnsupportedVersion(99)
            ));
        }
    }
}

#[test]
fn dirty_saved_state_precedes_reference_and_index_failures_but_not_native_archive_validity() {
    for key in [
        RecordKey::Journal(8),
        RecordKey::Meta("journal_header".into()),
    ] {
        let mut snapshot = snapshot();
        snapshot
            .records
            .insert(RecordKey::Element(8), opening(8, json!(false)));
        let value = if matches!(key, RecordKey::Journal(_)) {
            Vec::new()
        } else {
            raw(json!({"pending":true}))
        };
        snapshot.records.insert(key, value);
        let f = Fixture::new(&snapshot);
        drop(ordinary(&f, f.revision, AdapterLimits::default()).unwrap());
        assert_eq!(
            load_snapshot(&f.repo, f.revision, AdapterLimits::default()).unwrap(),
            snapshot
        );
        for no_build in [false, true] {
            let mut limits = IndexedSessionLimits::default();
            if no_build {
                limits.index.max_build_bytes = 0;
            }
            let found = fail_unchanged(&f, f.revision, limits);
            assert!(
                matches!(found,Error::Invalid(message)if message.contains("clean")&&message.contains("saved")),
                "dirty state must not be masked by reference or builder failure"
            );
        }
    }
}

#[test]
fn native_limit_intersection_is_exact_and_failures_leave_no_partial_owner_or_storage_changes() {
    let snapshot = snapshot();
    let f = Fixture::new(&snapshot);
    let count = snapshot.records.len();
    let total: usize = snapshot
        .records
        .iter()
        .map(|(key, value)| key_bytes(key).len() - 1 + value.len())
        .sum();
    let key = snapshot
        .records
        .keys()
        .map(|key| key_bytes(key).len() - 1)
        .max()
        .unwrap();
    let value = snapshot.records.values().map(Vec::len).max().unwrap();
    let exact = AdapterLimits {
        max_records: count,
        max_total_bytes: total,
        max_key_bytes: key,
        max_record_bytes: value,
        ..AdapterLimits::default()
    };
    for narrow_session in [false, true] {
        let mut caps = IndexedSessionLimits::default();
        if narrow_session {
            caps.session.adapter = exact;
        } else {
            caps.index.references.adapter = exact;
        }
        let before = f.evidence();
        let session = indexed(&f, f.revision, caps).unwrap();
        assert_eq!(
            (session.baseline().records, session.baseline().bytes),
            (count, total)
        );
        assert_graph(session.index().unwrap(), &snapshot, f.revision);
        drop(session);
        assert_eq!(f.evidence(), before);
        for axis in 0..4 {
            let mut below = exact;
            match axis {
                0 => below.max_records -= 1,
                1 => below.max_total_bytes -= 1,
                2 => below.max_key_bytes -= 1,
                _ => below.max_record_bytes -= 1,
            };
            let mut caps = IndexedSessionLimits::default();
            if narrow_session {
                caps.session.adapter = below;
            } else {
                caps.index.references.adapter = below;
            }
            assert!(matches!(
                fail_unchanged(&f, f.revision, caps),
                Error::Limit(_) | Error::Core(gitb_core::Error::Limit(_))
            ));
        }
    }
    let mut no_build = IndexedSessionLimits::default();
    no_build.index.max_build_bytes = 0;
    assert!(matches!(
        fail_unchanged(&f, f.revision, no_build),
        Error::Limit(_)
    ));
    drop(indexed(&f, f.revision, IndexedSessionLimits::default()).unwrap());
}

#[test]
fn a_historical_open_binds_old_raw_state_and_index_while_newer_head_remains_guarded() {
    let snapshot = snapshot();
    let f = Fixture::new(&snapshot);
    let key = RecordKey::Element(8);
    let (id, old) = projection(&key, &snapshot.records[&key]);
    let replacement = opening(8, json!(900));
    let (_, value) = projection(&key, &replacement);
    let latest = f.target(vec![Change {
        element: id,
        expected: Some(Repository::blob_id(&old)),
        value: Some(value),
    }]);
    let before = f.evidence();
    let mut historical = indexed(&f, f.revision, IndexedSessionLimits::default()).unwrap();
    assert_eq!(historical.baseline().revision, f.revision);
    assert_graph(historical.index().unwrap(), &snapshot, f.revision);
    assert_eq!(f.repo.head("main").unwrap(), Some(latest));
    let prepared = historical
        .prepare(NativeBatch {
            projection: 1,
            native_version: 2,
            project: PROJECT,
            branch: "main".into(),
            expected_head: f.revision,
            transaction: tx(3),
            message: "Historical index cannot overwrite a newer head".into(),
            changes: vec![NativeRecordChange {
                key,
                expected_record: Some(Repository::blob_id(&old)),
                replacement: Some(opening(8, json!(4))),
            }],
        })
        .unwrap();
    assert!(matches!(
        historical.commit(&prepared),
        Err(Error::Core(gitb_core::Error::HeadChanged))
    ));
    assert_graph(historical.index().unwrap(), &snapshot, f.revision);
    assert_eq!(historical.baseline().revision, f.revision);
    assert_eq!(f.evidence(), before);
}

#[test]
fn late_reference_failure_after_many_valid_records_does_not_escape_or_mutate_a_baseline() {
    let mut snapshot = snapshot();
    for id in 100..356 {
        snapshot.records.insert(
            RecordKey::Element(id),
            element(id, "UnknownFixtureKind", json!({"ordinary_integer":900})),
        );
    }
    let baseline_rows = rows(&snapshot);
    let last = *baseline_rows.keys().max().unwrap();
    let id = (1000..100_000)
        .find(|id| projection(&RecordKey::Element(*id), &[]).0 > last)
        .unwrap();
    let f = Fixture::new(&snapshot);
    let (element, value) = projection(
        &RecordKey::Element(id),
        &opening(id, json!("bad late reference")),
    );
    let target = f.target(vec![Change {
        element,
        expected: None,
        value: Some(value),
    }]);
    let before = f.evidence();
    drop(ordinary(&f, target, AdapterLimits::default()).unwrap());
    assert!(matches!(
        fail_unchanged(&f, target, IndexedSessionLimits::default()),
        Error::Invalid(_)
    ));
    let reopened = indexed(&f, f.revision, IndexedSessionLimits::default()).unwrap();
    assert_graph(reopened.index().unwrap(), &snapshot, f.revision);
    assert_eq!(f.repo.head("main").unwrap(), Some(target));
    assert_eq!(f.evidence(), before);
}
