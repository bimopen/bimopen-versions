// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Independent native byte fixtures and differential persistent-root checks.
use super::*;
use crate::AdapterLimits;
use crate::references::{ReferenceAudit, audit_snapshot};
use serde_json::{Value, json};

fn pack(out: &mut Vec<u8>, value: &Value) {
    match value {
        Value::Null => out.push(0xc0),
        Value::Bool(value) => out.push(if *value { 0xc3 } else { 0xc2 }),
        Value::Number(value) => {
            out.push(0xcf);
            out.extend(value.as_u64().unwrap().to_be_bytes());
        }
        Value::String(value) => {
            out.push(0xdb);
            out.extend((value.len() as u32).to_be_bytes());
            out.extend(value.as_bytes());
        }
        Value::Array(values) => {
            out.push(0xdd);
            out.extend((values.len() as u32).to_be_bytes());
            for value in values {
                pack(out, value);
            }
        }
        Value::Object(values) => {
            out.push(0xdf);
            out.extend((values.len() as u32).to_be_bytes());
            for (key, value) in values {
                pack(out, &json!(key));
                pack(out, value);
            }
        }
    }
}
fn raw(value: Value) -> Vec<u8> {
    let mut bytes = Vec::new();
    pack(&mut bytes, &value);
    bytes
}
fn element(id: u64, kind: &str, extra: Value) -> Vec<u8> {
    let mut value = extra.as_object().unwrap().clone();
    value.insert("id".into(), json!(id));
    value.insert("element".into(), json!(kind));
    let mut bytes = vec![1];
    pack(&mut bytes, &Value::Object(value));
    bytes
}
fn fixture() -> NativeSnapshot {
    NativeSnapshot {
        records: [
            (RecordKey::Meta("format".into()), b"bimopen".to_vec()),
            (
                RecordKey::Meta("version".into()),
                2u32.to_le_bytes().to_vec(),
            ),
            (
                RecordKey::Meta("header".into()),
                raw(json!({"format":"bimopen","version":1,"pinned":[4,4,5,u64::MAX]})),
            ),
            (RecordKey::Element(1), element(1, "Level", json!({}))),
            (
                RecordKey::Type(2),
                element(2, "WallType", json!({"layers":[]})),
            ),
            (RecordKey::Type(3), element(3, "OpeningType", json!({}))),
            (
                RecordKey::Element(4),
                element(
                    4,
                    "Wall",
                    json!({"wall_type":2,"base_level":1,"top":{"Level":{"level":1}}}),
                ),
            ),
            (
                RecordKey::Element(5),
                element(5, "Opening", json!({"opening_type":3,"host":4})),
            ),
            (RecordKey::Blob(vec![255, 0]), vec![0xc1, 255]),
        ]
        .into(),
    }
}
fn configured() -> IndexLimits {
    IndexLimits {
        references: ReferenceLimits {
            max_diagnostics: 0,
            ..ReferenceLimits::default()
        },
        ..IndexLimits::default()
    }
}
fn ordered(index: &ReferenceIndex) -> (Vec<ReferenceNode>, Vec<ReferenceEdge>) {
    let mut nodes = Vec::new();
    index
        .visit_nodes(&mut |n| {
            nodes.push(n.clone());
            Ok(())
        })
        .unwrap();
    let mut edges = Vec::new();
    index
        .visit_edges(&mut |e| {
            edges.push(e.clone());
            Ok(())
        })
        .unwrap();
    edges.sort_by(|a, b| {
        (a.target, &a.source, a.path, a.expected_kinds).cmp(&(
            b.target,
            &b.source,
            b.path,
            b.expected_kinds,
        ))
    });
    (nodes, edges)
}
fn check(index: &ReferenceIndex, snapshot: &NativeSnapshot) {
    let expected: ReferenceAudit = audit_snapshot(
        snapshot,
        ReferenceLimits {
            max_diagnostics: 0,
            ..ReferenceLimits::default()
        },
    )
    .unwrap();
    let (nodes, edges) = ordered(index);
    assert_eq!(nodes, expected.nodes().cloned().collect::<Vec<_>>());
    assert_eq!(edges, expected.edges());
    let a = index.summary();
    let b = expected.summary();
    assert_eq!(
        (
            a.records,
            a.elements,
            a.edges,
            a.missing_targets,
            a.unexpected_target_kinds,
            a.unsupported_records,
            a.unsupported_observations
        ),
        (
            b.records,
            b.elements,
            b.edges,
            b.missing_targets,
            b.unexpected_target_kinds,
            b.unsupported_records,
            b.unsupported_observations
        )
    );
    assert!(!a.complete_reference_coverage && !a.semantically_validated);
    for target in [0, 1, 2, 3, 4, 5, 6, u64::MAX] {
        let report = index.dependents(target, usize::MAX, 1 << 20).unwrap();
        let mut actual = report.samples;
        actual.sort_by(|a, b| {
            (&a.source, a.path, a.expected_kinds).cmp(&(&b.source, b.path, b.expected_kinds))
        });
        assert_eq!(actual, expected.dependents(target));
        assert_eq!(report.total, actual.len());
        assert!(!report.truncated);
    }
}
fn borrowed(changes: &[(RecordKey, Option<Vec<u8>>)]) -> Vec<IndexChange<'_>> {
    changes
        .iter()
        .map(|(key, value)| IndexChange {
            key,
            replacement: value.as_deref(),
        })
        .collect()
}
fn apply(
    snapshot: &mut NativeSnapshot,
    index: &mut ReferenceIndex,
    changes: Vec<(RecordKey, Option<Vec<u8>>)>,
) {
    let old = ordered(index);
    let prepared = index.prepare(&borrowed(&changes)).unwrap();
    assert_eq!(prepared.work().bytes_charged, prepared.staged_bytes());
    assert_eq!(ordered(index), old);
    for (key, value) in changes {
        if let Some(value) = value {
            snapshot.records.insert(key, value);
        } else {
            snapshot.records.remove(&key);
        }
    }
    index.adopt(
        prepared,
        ReferenceSource::Snapshot {
            commitment: crate::merge::snapshot_id(snapshot, AdapterLimits::default()).unwrap(),
        },
    );
    check(index, snapshot);
}
#[test]
fn persistent_changes_match_full_audit_and_reclassify_unchanged_incoming_sources() {
    let mut snapshot = fixture();
    let mut index = ReferenceIndex::from_snapshot(&snapshot, configured()).unwrap();
    check(&index, &snapshot);
    assert_eq!(index.summary.edges, 9);
    assert_eq!(index.summary.missing_targets, 1);
    assert_eq!(
        index
            .dependents(4, 0, size_of::<IndexDependents>())
            .unwrap()
            .total,
        3
    );
    apply(
        &mut snapshot,
        &mut index,
        vec![(
            RecordKey::Element(1),
            Some(element(1, "FutureKind", json!({}))),
        )],
    );
    assert_eq!(index.summary.unexpected_target_kinds, 2);
    apply(
        &mut snapshot,
        &mut index,
        vec![(RecordKey::Element(1), Some(element(1, "Level", json!({}))))],
    );
    assert_eq!(index.summary.unexpected_target_kinds, 0);
    apply(
        &mut snapshot,
        &mut index,
        vec![(RecordKey::Element(4), None)],
    );
    assert_eq!(index.summary.missing_targets, 4); // two header occurrences, host and high-u64 pin.
    apply(
        &mut snapshot,
        &mut index,
        vec![(
            RecordKey::Type(4),
            Some(element(
                4,
                "Wall",
                json!({"wall_type":2,"base_level":1,"top":{"Level":{"level":1}}}),
            )),
        )],
    );
    apply(
        &mut snapshot,
        &mut index,
        vec![(
            RecordKey::Element(u64::MAX),
            Some(element(u64::MAX, "Level", json!({}))),
        )],
    );
    assert_eq!(index.summary.missing_targets, 0);
    assert_eq!(index.dependents(u64::MAX, 1, 1 << 20).unwrap().total, 1);
    apply(
        &mut snapshot,
        &mut index,
        vec![(
            RecordKey::Meta("header".into()),
            Some(raw(json!({"format":"bimopen","version":2,"pinned":[777]}))),
        )],
    );
    assert_eq!(index.dependents(u64::MAX, 1, 1 << 20).unwrap().total, 0);
    apply(
        &mut snapshot,
        &mut index,
        vec![
            (RecordKey::Blob(vec![255, 0]), None),
            (RecordKey::Meta("extension".into()), Some(vec![0, 255])),
        ],
    );
}
#[test]
fn unchanged_kind_placement_move_avoids_high_fanout_reclassification() {
    let snapshot = fixture();
    let mut index = ReferenceIndex::from_snapshot(&snapshot, configured()).unwrap();
    let changes = vec![
        (RecordKey::Type(2), None),
        (
            RecordKey::View(2),
            Some(snapshot.records[&RecordKey::Type(2)].clone()),
        ),
    ];
    index.limits.max_affected_edges = 0;
    let patch = index.prepare(&borrowed(&changes)).unwrap();
    assert_eq!(patch.work().edge_visits, 0);
    let mut snapshot = snapshot;
    apply(&mut snapshot, &mut index, changes);
}
#[test]
fn exact_update_storage_parser_and_edge_caps_refuse_without_changing_old_roots() {
    let snapshot = fixture();
    let base = ReferenceIndex::from_snapshot(&snapshot, configured()).unwrap();
    let original = ordered(&base);
    let changes = vec![(
        RecordKey::Element(1),
        Some(element(1, "FutureKind", json!({}))),
    )];
    let changes = borrowed(&changes);
    let patch = base.prepare(&changes).unwrap();
    let work = patch.work();
    assert!(work.edge_visits > 0);
    assert!(work.copied_nodes > 0);
    let mut exact = base.shared_copy();
    exact.limits.max_update_bytes = work.bytes_charged;
    assert!(exact.prepare(&changes).is_ok());
    exact.limits.max_update_bytes -= 1;
    assert!(exact.prepare(&changes).is_err());
    assert_eq!(ordered(&exact), original);
    let mut edges = base.shared_copy();
    edges.limits.max_affected_edges = work.edge_visits;
    assert!(edges.prepare(&changes).is_ok());
    edges.limits.max_affected_edges -= 1;
    assert!(edges.prepare(&changes).is_err());
    assert_eq!(ordered(&edges), original);
    let required = patch.next.summary.index_bytes_charged;
    let mut storage = base.shared_copy();
    storage.limits.max_index_bytes = required;
    assert!(storage.prepare(&changes).is_ok());
    storage.limits.max_index_bytes -= 1;
    assert!(storage.prepare(&changes).is_err());
    assert_eq!(ordered(&storage), original);
    let parser = work.parser_work;
    for cap in 0..4 {
        let mut limited = base.shared_copy();
        limited.limits.references.parser = crate::references::ReferenceParseLimits {
            max_nodes: parser.nodes,
            max_bytes: parser.bytes,
            max_work: parser.work,
            max_depth: parser.max_depth,
        };
        assert!(limited.prepare(&changes).is_ok());
        match cap {
            0 => limited.limits.references.parser.max_nodes -= 1,
            1 => limited.limits.references.parser.max_bytes -= 1,
            2 => limited.limits.references.parser.max_work -= 1,
            _ => limited.limits.references.parser.max_depth -= 1,
        }
        assert!(limited.prepare(&changes).is_err());
        assert_eq!(ordered(&limited), original);
    }
}
#[test]
fn duplicate_malformed_and_unsupported_caps_leave_old_roots_and_zero_samples_keep_counts() {
    let snapshot = fixture();
    let base = ReferenceIndex::from_snapshot(&snapshot, configured()).unwrap();
    let original = ordered(&base);
    let duplicate = vec![(RecordKey::Element(1), None), (RecordKey::Element(1), None)];
    assert!(base.prepare(&borrowed(&duplicate)).is_err());
    let malformed = vec![(RecordKey::Element(1), Some(vec![1, 0xc1]))];
    assert!(base.prepare(&borrowed(&malformed)).is_err());
    let new_opaque = vec![(RecordKey::Family(77), Some(vec![0xff]))];
    let p = base.prepare(&borrowed(&new_opaque)).unwrap();
    let mut cap = base.shared_copy();
    cap.limits.max_unsupported_observations = p.next.summary.unsupported_observations;
    assert!(cap.prepare(&borrowed(&new_opaque)).is_ok());
    cap.limits.max_unsupported_observations -= 1;
    assert!(cap.prepare(&borrowed(&new_opaque)).is_err());
    assert_eq!(ordered(&cap), original);
    let report = base.dependents(4, 0, size_of::<IndexDependents>()).unwrap();
    assert_eq!(report.total, 3);
    assert!(report.truncated && report.samples.is_empty());
    assert!(
        base.dependents(4, 0, size_of::<IndexDependents>() - 1)
            .is_err()
    );
    assert_eq!(ordered(&base), original);
    let mut bounded = configured();
    bounded.max_build_bytes = 0;
    assert!(ReferenceIndex::from_snapshot(&snapshot, bounded).is_err());
    assert!(!report.complete_reference_coverage && !report.semantically_validated);
}

#[test]
fn unsupported_retirement_and_replacement_share_an_exact_observation_allowance() {
    let snapshot = fixture();
    let base = ReferenceIndex::from_snapshot(&snapshot, configured()).unwrap();
    let original = ordered(&base);
    let initial_observations = base.summary().unsupported_observations;
    // The retired opaque resource has one unsupported observation and no
    // outgoing edges. Rewriting supported metadata adds no new observation.
    let changes = vec![
        (RecordKey::Blob(vec![255, 0]), None),
        (RecordKey::Meta("format".into()), Some(b"bimopen".to_vec())),
    ];
    let mut exact = base.shared_copy();
    exact.limits.max_affected_edges = 0;
    exact.limits.max_affected_observations = 1;
    let prepared = exact.prepare(&borrowed(&changes)).unwrap();
    assert_eq!(prepared.work().edge_visits, 0);
    assert_eq!(prepared.work().unsupported_visits, 1);
    assert_eq!(
        prepared.next.summary().unsupported_observations,
        initial_observations - 1
    );
    exact.limits.max_affected_observations = 0;
    assert!(matches!(
        exact.prepare(&borrowed(&changes)),
        Err(Error::Limit(_))
    ));
    assert_eq!(ordered(&exact), original);
    assert_eq!(
        exact.summary().unsupported_observations,
        initial_observations
    );
    // A replacement of the same opaque key charges both the old and new
    // observations, rather than treating its unchanged count as zero work.
    let replace = vec![(RecordKey::Blob(vec![255, 0]), Some(vec![]))];
    let mut exact = base.shared_copy();
    exact.limits.max_affected_edges = 0;
    exact.limits.max_affected_observations = 2;
    let prepared = exact.prepare(&borrowed(&replace)).unwrap();
    assert_eq!(prepared.work().unsupported_visits, 2);
    assert_eq!(prepared.work().edge_visits, 0);
    assert_eq!(
        prepared.next.summary().unsupported_observations,
        initial_observations
    );
    exact.limits.max_affected_observations = 1;
    assert!(matches!(
        exact.prepare(&borrowed(&replace)),
        Err(Error::Limit(_))
    ));
    assert_eq!(ordered(&exact), original);
    assert_eq!(
        exact.summary().unsupported_observations,
        initial_observations
    );
}
