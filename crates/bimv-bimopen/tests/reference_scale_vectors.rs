// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Small independent graph vectors for the contiguous typed-reference scale fixture.
use bimv_bimopen::{
    NativeSnapshot, RecordKey,
    references::{ReferenceEdge, ReferenceLimits, ReferenceNode, ReferenceSource, audit_snapshot},
};
use bimv_core::ContentId;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::mem::size_of;

fn pack(out: &mut Vec<u8>, value: &Value) {
    match value {
        Value::Null => out.push(0xc0),
        Value::Bool(v) => out.push(if *v { 0xc3 } else { 0xc2 }),
        Value::Number(v) => {
            if let Some(v) = v.as_u64() {
                out.push(0xcf);
                out.extend(v.to_be_bytes());
            } else if let Some(v) = v.as_i64() {
                out.push(0xd3);
                out.extend(v.to_be_bytes());
            } else {
                out.push(0xcb);
                out.extend(v.as_f64().unwrap().to_be_bytes());
            }
        }
        Value::String(v) => {
            out.push(0xdb);
            out.extend(u32::try_from(v.len()).unwrap().to_be_bytes());
            out.extend(v.as_bytes());
        }
        Value::Array(v) => {
            out.push(0xdd);
            out.extend(u32::try_from(v.len()).unwrap().to_be_bytes());
            for item in v {
                pack(out, item);
            }
        }
        Value::Object(v) => {
            out.push(0xdf);
            out.extend(u32::try_from(v.len()).unwrap().to_be_bytes());
            for (k, v) in v {
                pack(out, &Value::String(k.clone()));
                pack(out, v);
            }
        }
    }
}
fn raw(value: Value) -> Vec<u8> {
    let mut out = Vec::new();
    pack(&mut out, &value);
    out
}
fn fixture() -> NativeSnapshot {
    let mut snapshot = NativeSnapshot {
        records: [
            (RecordKey::Meta("format".into()), b"bimopen".to_vec()),
            (
                RecordKey::Meta("version".into()),
                2u32.to_le_bytes().to_vec(),
            ),
            (
                RecordKey::Meta("header".into()),
                raw(json!({"format":"bimopen","version":1,
            "info":{"name":"Reference vector"},"next_id":13,"elements":[],"pinned":[5,5,12]})),
            ),
            (RecordKey::Blob(vec![0, 255]), vec![0, 255, 1]),
        ]
        .into(),
    };
    for id in 1..=12u64 {
        let (kind, mut fields) = match id {
            1 => ("Level", json!({"name":"Base","elevation":0.0})),
            2 => ("Level", json!({"name":"Upper","elevation":3.0})),
            3 => ("WallType", json!({"name":"Wall","layers":[]})),
            4 => (
                "OpeningType",
                json!({"name":"Window","kind":"Window","width":1.0,"height":1.0,"sill":0.8}),
            ),
            5..=8 => (
                "Wall",
                json!({"wall_type":3,"base_level":1,"base_offset":0.0,
                "top":{"Level":{"level":2,"offset":0.0}},
                "line":{"a":{"x":id as f64,"y":0.0},"b":{"x":id as f64,"y":1.0}}}),
            ),
            _ => (
                "Opening",
                json!({"opening_type":4,"host":id-4,"position":0.5,"sill":0.8}),
            ),
        };
        fields["id"] = json!(id);
        fields["element"] = json!(kind);
        let mut bytes = vec![1];
        pack(&mut bytes, &fields);
        snapshot.records.insert(
            if id == 3 || id == 4 {
                RecordKey::Type(id)
            } else {
                RecordKey::Element(id)
            },
            bytes,
        );
    }
    snapshot
}
type Edge = (u64, RecordKey, &'static str, Vec<&'static str>);
fn expected_edges() -> Vec<Edge> {
    // This stream is already in target/source/path order. It derives from the
    // fixture's numeric allocation, not the production catalog or its reports.
    let mut edges = Vec::new();
    for (target, path, kind, range) in [
        (1, "base_level", "Level", 5..9),
        (2, "top.Level.level", "Level", 5..9),
        (3, "wall_type", "WallType", 5..9),
        (4, "opening_type", "OpeningType", 9..13),
    ] {
        for source in range {
            edges.push((target, RecordKey::Element(source), path, vec![kind]));
        }
    }
    for target in 5..=8 {
        if target == 5 {
            for _ in 0..2 {
                edges.push((5, RecordKey::Meta("header".into()), "pinned[]", vec![]));
            }
        }
        edges.push((target, RecordKey::Element(target + 4), "host", vec!["Wall"]));
    }
    edges.push((12, RecordKey::Meta("header".into()), "pinned[]", vec![]));
    edges
}
fn tuple(edge: &ReferenceEdge) -> Edge {
    (
        edge.target,
        edge.source.clone(),
        edge.path,
        edge.expected_kinds.to_vec(),
    )
}
fn framed(hash: &mut Sha256, bytes: &[u8]) {
    hash.update((bytes.len() as u64).to_be_bytes());
    hash.update(bytes);
}
fn key(hash: &mut Sha256, key: &RecordKey) {
    match key {
        RecordKey::Meta(s) => {
            hash.update([0]);
            framed(hash, s.as_bytes());
        }
        RecordKey::Element(id) => {
            hash.update([1]);
            framed(hash, &id.to_be_bytes());
        }
        RecordKey::Type(id) => {
            hash.update([2]);
            framed(hash, &id.to_be_bytes());
        }
        RecordKey::Blob(bytes) => {
            hash.update([4]);
            framed(hash, bytes);
        }
        _ => panic!("not part of this vector"),
    }
}
fn edges_hash(edges: &[Edge]) -> ContentId {
    let mut hash = Sha256::new();
    hash.update(b"bimv/test/reference-scale-edges/v1\0");
    hash.update((edges.len() as u64).to_be_bytes());
    for (target, source, path, kinds) in edges {
        hash.update(target.to_be_bytes());
        key(&mut hash, source);
        framed(&mut hash, path.as_bytes());
        hash.update((kinds.len() as u64).to_be_bytes());
        for kind in kinds {
            framed(&mut hash, kind.as_bytes());
        }
    }
    ContentId::from_bytes(hash.finalize().into())
}

#[test]
fn contiguous_twelve_node_fixture_matches_fixed_full_graph_and_every_reverse_slice() {
    let snapshot = fixture();
    let report = audit_snapshot(
        &snapshot,
        ReferenceLimits {
            max_diagnostics: 0,
            ..ReferenceLimits::default()
        },
    )
    .unwrap();
    let expected = expected_edges();
    assert_eq!(expected.len(), 23);
    assert_eq!(
        edges_hash(&expected).to_string(),
        "c5780b31fcb21927c38ad43677b69c365ea0c8e672ae1e8aa68fe64c5276138a"
    );
    let actual: Vec<_> = report.edges().iter().map(tuple).collect();
    assert_eq!(actual, expected);
    assert_eq!(edges_hash(&actual), edges_hash(&expected));
    for id in 1..=13 {
        let expected: Vec<_> = expected
            .iter()
            .filter(|edge| edge.0 == id)
            .cloned()
            .collect();
        assert_eq!(
            report.dependents(id).iter().map(tuple).collect::<Vec<_>>(),
            expected
        );
    }
    let mut node_hash = Sha256::new();
    node_hash.update(b"bimv/test/reference-scale-nodes/v1\0");
    node_hash.update(12u64.to_be_bytes());
    for (id, node) in (1..=12u64).zip(report.nodes()) {
        let kind = match id {
            1 | 2 => "Level",
            3 => "WallType",
            4 => "OpeningType",
            5..=8 => "Wall",
            _ => "Opening",
        };
        let expected_key = if id == 3 || id == 4 {
            RecordKey::Type(id)
        } else {
            RecordKey::Element(id)
        };
        assert_eq!(node.id, id);
        assert_eq!(node.key, expected_key);
        assert_eq!(node.kind.as_deref(), Some(kind));
        node_hash.update(id.to_be_bytes());
        key(&mut node_hash, &expected_key);
        framed(&mut node_hash, kind.as_bytes());
    }
    assert_eq!(
        ContentId::from_bytes(node_hash.finalize().into()).to_string(),
        "9aa4c8f1e980edcbe4ceb62eb27e0c959aa28adaa52eae702c566948b21c21c7"
    );
    let summary = report.summary();
    assert_eq!(
        (summary.records, summary.elements, summary.edges),
        (16, 12, 23)
    );
    assert_eq!(
        (summary.missing_targets, summary.unexpected_target_kinds),
        (0, 0)
    );
    assert_eq!(
        (
            summary.unsupported_records,
            summary.unsupported_observations
        ),
        (14, 15)
    );
    assert!(summary.unsupported_samples_truncated);
    assert!(report.unsupported().is_empty());
    assert!(!summary.complete_reference_coverage);
    assert!(!summary.semantically_validated);
    assert_eq!(
        summary.staging_bytes_charged,
        12 * size_of::<(u64, ReferenceNode)>()
            + (29 + 11 * 4)
            + 23 * size_of::<ReferenceEdge>()
            + 18
    );
    // Independent framing binds every exact native key/value, not graph counts.
    let mut hash = Sha256::new();
    hash.update(b"bimv/bimopen-merge-snapshot/v1\0");
    hash.update(16u64.to_be_bytes());
    for (native_key, value) in &snapshot.records {
        key(&mut hash, native_key);
        framed(&mut hash, value);
    }
    let expected_snapshot = ContentId::from_bytes(hash.finalize().into());
    assert_eq!(
        summary.source,
        ReferenceSource::Snapshot {
            commitment: expected_snapshot
        }
    );
}
