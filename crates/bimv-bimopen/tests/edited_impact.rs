// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Full-scan recognized incoming consequences remain incomplete diagnostics.
use bimv_bimopen::{
    NativeSnapshot, RecordKey,
    impact::{self, ImpactLimits},
    references::{self, ReferenceIssueKind, ReferenceLimits},
};
use serde_json::{Value, json};
fn pack(bytes: &mut Vec<u8>, value: &Value) {
    match value {
        Value::Null => bytes.push(0xc0),
        Value::Bool(v) => bytes.push(if *v { 0xc3 } else { 0xc2 }),
        Value::Number(v) => {
            if let Some(v) = v.as_u64() {
                bytes.push(0xcf);
                bytes.extend(v.to_be_bytes());
            } else if let Some(v) = v.as_i64() {
                bytes.push(0xd3);
                bytes.extend(v.to_be_bytes());
            } else {
                bytes.push(0xcb);
                bytes.extend(v.as_f64().unwrap().to_be_bytes());
            }
        }
        Value::String(v) => {
            bytes.push(0xdb);
            bytes.extend(u32::try_from(v.len()).unwrap().to_be_bytes());
            bytes.extend(v.as_bytes());
        }
        Value::Array(values) => {
            bytes.push(0xdd);
            bytes.extend(u32::try_from(values.len()).unwrap().to_be_bytes());
            for v in values {
                pack(bytes, v);
            }
        }
        Value::Object(values) => {
            bytes.push(0xdf);
            bytes.extend(u32::try_from(values.len()).unwrap().to_be_bytes());
            for (k, v) in values {
                pack(bytes, &Value::String(k.clone()));
                pack(bytes, v);
            }
        }
    }
}
fn raw(value: Value) -> Vec<u8> {
    let mut bytes = Vec::new();
    pack(&mut bytes, &value);
    bytes
}
fn element(id: u64, kind: &str, mut fields: Value) -> Vec<u8> {
    fields["id"] = json!(id);
    fields["element"] = json!(kind);
    let mut bytes = vec![1];
    pack(&mut bytes, &fields);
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
                raw(json!({"format":"bimopen","version":1,"next_id":999,"pinned":[5,5]})),
            ),
            (
                RecordKey::Element(1),
                element(1, "Level", json!({"elevation":0,"ordinary_integer":999})),
            ),
            (
                RecordKey::Element(2),
                element(2, "Level", json!({"elevation":3})),
            ),
            (
                RecordKey::Type(3),
                element(3, "WallType", json!({"layers":[]})),
            ),
            (RecordKey::Type(4), element(4, "OpeningType", json!({}))),
            (
                RecordKey::Element(5),
                element(
                    5,
                    "Wall",
                    json!({"wall_type":3,"base_level":1,"top":{"Level":{"level":2,"offset":0}}}),
                ),
            ),
            (
                RecordKey::Element(6),
                element(6, "Opening", json!({"opening_type":4,"host":5})),
            ),
            (
                RecordKey::Element(7),
                element(7, "FutureElement", json!({"host":5,"target":999})),
            ),
            (RecordKey::Blob(vec![255, 0]), vec![0xc1, 255]),
        ]
        .into(),
    }
}
#[test]
fn deleting_a_host_reports_unchanged_incoming_occurrences_and_missing_targets() {
    let before = fixture();
    let mut candidate = before.clone();
    candidate.records.remove(&RecordKey::Element(5));
    let unchanged = (before.clone(), candidate.clone());
    let report = impact::inspect(&before, &candidate, &[5], ImpactLimits::default()).unwrap();
    assert_eq!(report.before.missing_targets, 0);
    assert_eq!(report.candidate.missing_targets, 3);
    assert_eq!(report.targets.len(), 1);
    let target = &report.targets[0];
    assert_eq!(target.id, 5);
    assert_eq!((target.before_count, target.candidate_count), (3, 3));
    assert_eq!(target.before, target.candidate);
    assert_eq!(report.candidate_issues.len(), 3);
    assert!(
        report
            .candidate_issues
            .iter()
            .all(|i| i.kind == ReferenceIssueKind::MissingTarget && i.edge.target == 5)
    );
    assert!(
        target
            .before
            .iter()
            .any(|e| e.source == RecordKey::Element(6) && e.path == "host")
    );
    assert!(!report.complete_reference_coverage && !report.semantically_validated);
    assert_eq!((before, candidate), unchanged);
}
#[test]
fn changed_target_kind_is_distinguished_from_geometry_or_unknown_integer_effects() {
    let before = fixture();
    let mut candidate = before.clone();
    candidate.records.insert(
        RecordKey::Element(5),
        element(5, "Level", json!({"elevation":99,"ordinary_integer":999})),
    );
    let report = impact::inspect(&before, &candidate, &[5, 999], ImpactLimits::default()).unwrap();
    assert_eq!(report.candidate.missing_targets, 0);
    assert_eq!(report.candidate.unexpected_target_kinds, 1);
    assert_eq!(
        report.candidate_issues[0].kind,
        ReferenceIssueKind::UnexpectedTargetKind
    );
    assert_eq!(
        report.candidate_issues[0].actual_kind.as_deref(),
        Some("Level")
    );
    assert_eq!(report.targets[1].before_count, 0);
    assert_eq!(report.targets[1].candidate_count, 0);
    assert!(
        !report.targets[0]
            .candidate
            .iter()
            .any(|e| e.source == RecordKey::Element(7))
    );
    assert!(report.before.unsupported_records > 0);
    assert!(report.candidate.unsupported_records > 0);
    assert!(
        !report.before.complete_reference_coverage && !report.candidate.complete_reference_coverage
    );
    assert!(!report.complete_reference_coverage && !report.semantically_validated);
}
#[test]
fn both_endpoint_parser_passes_share_exact_nodes_bytes_and_work_allowances() {
    let before = fixture();
    let mut candidate = before.clone();
    candidate.records.remove(&RecordKey::Element(5));
    let left = references::audit_snapshot(&before, ReferenceLimits::default()).unwrap();
    let right = references::audit_snapshot(&candidate, ReferenceLimits::default()).unwrap();
    let l = left.summary().parser_work;
    let r = right.summary().parser_work;
    let mut limits = ImpactLimits::default();
    limits.references.parser.max_nodes = l.nodes + r.nodes;
    limits.references.parser.max_bytes = l.bytes + r.bytes;
    limits.references.parser.max_work = l.work + r.work;
    limits.references.parser.max_depth = l.max_depth.max(r.max_depth);
    let report = impact::inspect(&before, &candidate, &[5], limits).unwrap();
    assert_eq!(report.parser_work.nodes, l.nodes + r.nodes);
    assert_eq!(report.parser_work.bytes, l.bytes + r.bytes);
    assert_eq!(report.parser_work.work, l.work + r.work);
    assert_eq!(report.parser_work.max_depth, l.max_depth.max(r.max_depth));
    for dimension in 0..3 {
        let mut below = limits;
        match dimension {
            0 => below.references.parser.max_nodes -= 1,
            1 => below.references.parser.max_bytes -= 1,
            _ => below.references.parser.max_work -= 1,
        };
        assert!(references::audit_snapshot(&before, below.references).is_ok());
        assert!(references::audit_snapshot(&candidate, below.references).is_ok());
        assert!(impact::inspect(&before, &candidate, &[5], below).is_err());
    }
}
#[test]
fn zero_samples_preserve_exact_occurrence_and_issue_totals() {
    let before = fixture();
    let mut candidate = before.clone();
    candidate.records.remove(&RecordKey::Element(5));
    let report = impact::inspect(
        &before,
        &candidate,
        &[5],
        ImpactLimits {
            max_samples: 0,
            ..ImpactLimits::default()
        },
    )
    .unwrap();
    assert_eq!(
        (
            report.targets[0].before_count,
            report.targets[0].candidate_count
        ),
        (3, 3)
    );
    assert!(report.targets[0].before.is_empty() && report.targets[0].candidate.is_empty());
    assert!(report.targets[0].before_truncated && report.targets[0].candidate_truncated);
    assert_eq!(report.candidate.missing_targets, 3);
    assert!(report.candidate_issues.is_empty() && report.candidate_issues_truncated);
    assert!(!report.before_issues_truncated);
}
#[test]
fn output_and_target_caps_are_exact_and_targets_never_silently_sort_or_deduplicate() {
    let before = fixture();
    let mut candidate = before.clone();
    candidate.records.remove(&RecordKey::Element(5));
    let report = impact::inspect(&before, &candidate, &[5], ImpactLimits::default()).unwrap();
    let exact = report
        .output_bytes_charged
        .max(serde_json::to_vec(&report).unwrap().len());
    let limits = ImpactLimits {
        max_output_bytes: exact,
        max_targets: 1,
        ..ImpactLimits::default()
    };
    assert!(impact::inspect(&before, &candidate, &[5], limits).is_ok());
    assert!(
        impact::inspect(
            &before,
            &candidate,
            &[5],
            ImpactLimits {
                max_output_bytes: exact - 1,
                ..limits
            }
        )
        .is_err()
    );
    assert!(
        impact::inspect(
            &before,
            &candidate,
            &[5],
            ImpactLimits {
                max_targets: 0,
                ..limits
            }
        )
        .is_err()
    );
    for targets in [&[5, 5][..], &[6, 5][..]] {
        assert!(impact::inspect(&before, &candidate, targets, ImpactLimits::default()).is_err());
    }
    let absent =
        impact::inspect(&before, &candidate, &[u64::MAX], ImpactLimits::default()).unwrap();
    assert_eq!(absent.targets[0].id, u64::MAX);
    assert_eq!(absent.targets[0].candidate_count, 0);
    assert!(
        serde_json::to_string(&absent)
            .unwrap()
            .contains(&u64::MAX.to_string())
    );
}
#[test]
fn malformed_or_dirty_candidates_refuse_without_a_successful_partial_report() {
    let before = fixture();
    for (key, value) in [
        (RecordKey::Journal(5), Vec::new()),
        (RecordKey::Meta("journal_header".into()), raw(json!({}))),
        (
            RecordKey::Meta("version".into()),
            3u32.to_le_bytes().to_vec(),
        ),
    ] {
        let mut candidate = before.clone();
        candidate.records.insert(key, value);
        let original = candidate.clone();
        assert!(impact::inspect(&before, &candidate, &[5], ImpactLimits::default()).is_err());
        assert_eq!(candidate, original);
    }
    assert_eq!(before, fixture());
}
