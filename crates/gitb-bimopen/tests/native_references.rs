// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Independent native reference fixtures, not geometry or full-model certificates.
use gitb_bimopen::{
    AdapterLimits, NativeSnapshot, RecordKey,
    references::{ReferenceAudit, ReferenceLimits, audit_snapshot},
};
use serde_json::{Value, json};

// Independent MessagePack framing avoids depending on the production reader or
// importing the external editor/model crates into this qualification fixture.
fn string(bytes: &mut Vec<u8>, value: &str) {
    bytes.push(0xdb);
    bytes.extend(u32::try_from(value.len()).unwrap().to_be_bytes());
    bytes.extend(value.as_bytes());
}
fn pack_into(bytes: &mut Vec<u8>, value: &Value) {
    match value {
        Value::Null => bytes.push(0xc0),
        Value::Bool(value) => bytes.push(if *value { 0xc3 } else { 0xc2 }),
        Value::Number(value) => {
            if let Some(value) = value.as_u64() {
                bytes.push(0xcf);
                bytes.extend(value.to_be_bytes());
            } else if let Some(value) = value.as_i64() {
                bytes.push(0xd3);
                bytes.extend(value.to_be_bytes());
            } else {
                bytes.push(0xcb);
                bytes.extend(value.as_f64().unwrap().to_be_bytes());
            }
        }
        Value::String(value) => string(bytes, value),
        Value::Array(values) => {
            bytes.push(0xdd);
            bytes.extend(u32::try_from(values.len()).unwrap().to_be_bytes());
            for value in values {
                pack_into(bytes, value);
            }
        }
        Value::Object(values) => {
            bytes.push(0xdf);
            bytes.extend(u32::try_from(values.len()).unwrap().to_be_bytes());
            for (key, value) in values {
                string(bytes, key);
                pack_into(bytes, value);
            }
        }
    }
}
fn pack(value: Value) -> Vec<u8> {
    let mut bytes = Vec::new();
    pack_into(&mut bytes, &value);
    bytes
}
fn element(id: u64, kind: &str, fields: Value) -> Vec<u8> {
    let mut fields = fields.as_object().unwrap().clone();
    fields.insert("id".into(), json!(id));
    fields.insert("element".into(), json!(kind));
    let mut bytes = vec![1];
    pack_into(&mut bytes, &Value::Object(fields));
    bytes
}
fn header() -> Vec<u8> {
    pack(json!({"format":"bimopen","version":1,"next_id":100,
        "hidden":[[null,5]],"pinned":[5],"draw_order":[[1,[5,6]]]}))
}
fn fixture() -> NativeSnapshot {
    NativeSnapshot {
        records: [
            (RecordKey::Meta("format".into()), b"bimopen".to_vec()),
            (
                RecordKey::Meta("version".into()),
                2u32.to_le_bytes().to_vec(),
            ),
            (RecordKey::Meta("header".into()), header()),
            (
                RecordKey::Element(1),
                element(1, "Level", json!({"elevation":0.0})),
            ),
            (
                RecordKey::Element(3),
                element(3, "Level", json!({"elevation":3.0})),
            ),
            (
                RecordKey::Type(2),
                element(2, "WallType", json!({"layers":[]})),
            ),
            (
                RecordKey::Type(4),
                element(4, "OpeningType", json!({"width":0.9,"height":2.1})),
            ),
            (
                RecordKey::Element(5),
                element(
                    5,
                    "Wall",
                    json!({"wall_type":2,"base_level":1,
            "top":{"Level":{"level":3,"offset":0.0}},"base_offset":0.0,
            "mark":"999","ordinary_integer":999,"unrelated":{"host":777}}),
                ),
            ),
            (
                RecordKey::Element(6),
                element(
                    6,
                    "Opening",
                    json!({"opening_type":4,"host":5,"position":1.0,"sill":0.9}),
                ),
            ),
        ]
        .into(),
    }
}
fn edges(report: &ReferenceAudit) -> Vec<(RecordKey, &'static str, u64, Vec<&'static str>)> {
    report
        .edges()
        .iter()
        .map(|edge| {
            (
                edge.source.clone(),
                edge.path,
                edge.target,
                edge.expected_kinds.to_vec(),
            )
        })
        .collect()
}
fn issues(report: &ReferenceAudit) -> Vec<(RecordKey, &'static str, u64, Option<String>)> {
    report
        .issues()
        .iter()
        .map(|issue| {
            (
                issue.edge.source.clone(),
                issue.edge.path,
                issue.edge.target,
                issue.actual_kind.clone(),
            )
        })
        .collect()
}
fn edge(report: &ReferenceAudit, source: RecordKey, path: &str, target: u64) {
    assert_eq!(
        report
            .edges()
            .iter()
            .filter(|edge| edge.source == source && edge.path == path && edge.target == target)
            .count(),
        1
    );
}
fn incomplete(report: &ReferenceAudit) {
    assert!(!report.summary().complete_reference_coverage);
    assert!(!report.summary().semantically_validated);
}
#[test]
fn exact_wall_opening_and_inner_header_one_rules_have_direct_reverse_dependents() {
    let snapshot = fixture();
    snapshot.validate(AdapterLimits::default()).unwrap();
    let report = audit_snapshot(&snapshot, ReferenceLimits::default()).unwrap();
    assert_eq!(report.summary().elements, 6);
    assert_eq!(report.summary().edges, 10);
    assert_eq!(report.nodes().count(), 6);
    assert_eq!(report.summary().missing_targets, 0);
    assert_eq!(report.summary().unexpected_target_kinds, 0);
    edge(&report, RecordKey::Element(5), "wall_type", 2);
    edge(&report, RecordKey::Element(5), "base_level", 1);
    edge(&report, RecordKey::Element(5), "top.Level.level", 3);
    edge(&report, RecordKey::Element(6), "opening_type", 4);
    edge(&report, RecordKey::Element(6), "host", 5);
    edge(&report, RecordKey::Meta("header".into()), "hidden[][1]", 5);
    edge(&report, RecordKey::Meta("header".into()), "pinned[]", 5);
    edge(
        &report,
        RecordKey::Meta("header".into()),
        "draw_order[][0]",
        1,
    );
    edge(
        &report,
        RecordKey::Meta("header".into()),
        "draw_order[][1][]",
        5,
    );
    edge(
        &report,
        RecordKey::Meta("header".into()),
        "draw_order[][1][]",
        6,
    );
    assert_eq!(report.dependents(5).len(), 4);
    assert!(report.dependents(999).is_empty());
    assert!(report.dependents(777).is_empty());
    incomplete(&report);
}
#[test]
fn missing_host_and_wrong_target_kind_are_separate_counted_issues() {
    let mut snapshot = fixture();
    snapshot.records.insert(
        RecordKey::Element(6),
        element(6, "Opening", json!({"opening_type":1,"host":999})),
    );
    let report = audit_snapshot(&snapshot, ReferenceLimits::default()).unwrap();
    assert_eq!(report.summary().missing_targets, 1);
    assert_eq!(report.summary().unexpected_target_kinds, 1);
    assert!(issues(&report).contains(&(RecordKey::Element(6), "host", 999, None)));
    assert!(issues(&report).contains(&(
        RecordKey::Element(6),
        "opening_type",
        1,
        Some("Level".into())
    )));
    assert_eq!(report.dependents(999).len(), 1);
    incomplete(&report);
    let counts_only = audit_snapshot(
        &snapshot,
        ReferenceLimits {
            max_diagnostics: 0,
            ..ReferenceLimits::default()
        },
    )
    .unwrap();
    assert!(counts_only.issues().is_empty());
    assert!(counts_only.summary().issue_samples_truncated);
    assert!(counts_only.unsupported().is_empty());
    assert!(counts_only.summary().unsupported_samples_truncated);
    assert_eq!(counts_only.summary().missing_targets, 1);
    assert_eq!(counts_only.summary().unexpected_target_kinds, 1);
    assert_eq!(edges(&counts_only), edges(&report));
}
#[test]
fn unknown_kind_and_opaque_records_never_guess_numeric_references_or_completeness() {
    let mut snapshot = fixture();
    snapshot.records.insert(
        RecordKey::Element(8),
        element(
            8,
            "FutureElement",
            json!({"host":999,"level":777,"target":5}),
        ),
    );
    snapshot.records.insert(
        RecordKey::Meta("opaque-extension".into()),
        vec![0xc1, 255, 0],
    );
    snapshot
        .records
        .insert(RecordKey::Blob(vec![255, 0, 128]), vec![0xc1, 255]);
    snapshot
        .records
        .insert(RecordKey::Family(10), vec![255, 0xc1]);
    let report = audit_snapshot(&snapshot, ReferenceLimits::default()).unwrap();
    assert!(report.summary().unsupported_records > 0);
    assert!(!report.unsupported().is_empty());
    assert!(
        !report
            .edges()
            .iter()
            .any(|edge| edge.source == RecordKey::Element(8))
    );
    assert!(report.dependents(999).is_empty());
    assert!(report.dependents(777).is_empty());
    assert_eq!(report.summary().missing_targets, 0);
    incomplete(&report);
}
#[test]
fn high_u64_reference_ids_are_exact_and_height_is_not_an_element_reference() {
    let high = u64::MAX - 3;
    let mut snapshot = fixture();
    snapshot.records.insert(
        RecordKey::Element(high),
        element(high, "Level", json!({"elevation":1.0})),
    );
    snapshot.records.insert(
        RecordKey::Element(5),
        element(
            5,
            "Wall",
            json!({"wall_type":2,"base_level":high,"top":{"Height":3.0},"ordinary_integer":high}),
        ),
    );
    let report = audit_snapshot(&snapshot, ReferenceLimits::default()).unwrap();
    edge(&report, RecordKey::Element(5), "base_level", high);
    assert!(
        !report
            .edges()
            .iter()
            .any(|edge| edge.source == RecordKey::Element(5) && edge.path.starts_with("top."))
    );
    assert_eq!(report.dependents(high).len(), 1);
    assert_eq!(report.summary().missing_targets, 0);
    incomplete(&report);
}
#[test]
fn malformed_or_missing_known_reference_fields_are_errors_not_empty_successes() {
    for fields in [
        json!({"opening_type":4}),
        json!({"opening_type":4,"host":"5"}),
        json!({"opening_type":4,"host":-1}),
        json!({"opening_type":4,"host":null}),
    ] {
        let mut snapshot = fixture();
        snapshot
            .records
            .insert(RecordKey::Element(6), element(6, "Opening", fields));
        snapshot.validate(AdapterLimits::default()).unwrap();
        assert!(audit_snapshot(&snapshot, ReferenceLimits::default()).is_err());
    }
    let mut snapshot = fixture();
    // A duplicate requested field is ambiguous even when its two values agree.
    let mut bytes = vec![1, 0xdf];
    bytes.extend(5u32.to_be_bytes());
    for (key, value) in [
        ("id", json!(6)),
        ("element", json!("Opening")),
        ("opening_type", json!(4)),
        ("host", json!(5)),
        ("host", json!(5)),
    ] {
        string(&mut bytes, key);
        pack_into(&mut bytes, &value);
    }
    snapshot.records.insert(RecordKey::Element(6), bytes);
    snapshot.validate(AdapterLimits::default()).unwrap();
    assert!(audit_snapshot(&snapshot, ReferenceLimits::default()).is_err());
}
#[test]
fn header_outer_native_two_and_inner_document_one_are_distinct_profiles() {
    for header in [
        json!({"x":1}),
        json!({"format":"bimopen","version":2,"pinned":[999]}),
    ] {
        let mut snapshot = fixture();
        snapshot
            .records
            .insert(RecordKey::Meta("header".into()), pack(header));
        let report = audit_snapshot(&snapshot, ReferenceLimits::default()).unwrap();
        assert!(report.summary().unsupported_observations > 0);
        assert!(
            !report
                .edges()
                .iter()
                .any(|edge| edge.source == RecordKey::Meta("header".into()))
        );
        incomplete(&report);
    }
    let mut snapshot = fixture();
    snapshot.records.insert(
        RecordKey::Meta("version".into()),
        3u32.to_le_bytes().to_vec(),
    );
    assert!(matches!(
        audit_snapshot(&snapshot, ReferenceLimits::default()),
        Err(gitb_bimopen::Error::UnsupportedVersion(3))
    ));
}
#[test]
fn aggregate_element_edge_and_parser_quotas_are_checked_without_partial_reports() {
    let snapshot = fixture();
    let report = audit_snapshot(&snapshot, ReferenceLimits::default()).unwrap();
    let observed = report.summary();
    // Every exact cap covers all records and navigation scans together. A
    // per-record budget reset would incorrectly accept the one-below cases.
    let exact = ReferenceLimits {
        max_elements: observed.elements,
        max_edges: observed.edges,
        max_staged_bytes: observed.staging_bytes_charged,
        parser: gitb_bimopen::references::ReferenceParseLimits {
            max_nodes: observed.parser_work.nodes,
            max_bytes: observed.parser_work.bytes,
            max_depth: observed.parser_work.max_depth,
            max_work: observed.parser_work.work,
        },
        ..ReferenceLimits::default()
    };
    let exact_report = audit_snapshot(&snapshot, exact).unwrap();
    assert_eq!(edges(&exact_report), edges(&report));
    assert_eq!(
        exact_report.summary().parser_work.nodes,
        observed.parser_work.nodes
    );
    assert_eq!(
        exact_report.summary().parser_work.bytes,
        observed.parser_work.bytes
    );
    assert_eq!(
        exact_report.summary().parser_work.work,
        observed.parser_work.work
    );
    assert_eq!(
        exact_report.summary().parser_work.max_depth,
        observed.parser_work.max_depth
    );
    assert_eq!(
        exact_report.summary().staging_bytes_charged,
        observed.staging_bytes_charged
    );
    for dimension in 0..7 {
        let mut limits = exact;
        match dimension {
            0 => limits.max_elements -= 1,
            1 => limits.max_edges -= 1,
            2 => limits.max_staged_bytes -= 1,
            3 => limits.parser.max_nodes -= 1,
            4 => limits.parser.max_bytes -= 1,
            5 => limits.parser.max_work -= 1,
            _ => limits.parser.max_depth -= 1,
        }
        assert!(
            audit_snapshot(&snapshot, limits).is_err(),
            "cap {dimension}"
        );
    }
    assert!(
        audit_snapshot(
            &snapshot,
            ReferenceLimits {
                max_kind_bytes: 3,
                ..ReferenceLimits::default()
            }
        )
        .is_err()
    );
    // Caller-owned archived bytes are unchanged after every failed audit.
    assert_eq!(snapshot, fixture());
}
#[test]
fn saved_reference_audit_refuses_working_journal_and_header_even_when_unrelated() {
    for key in [
        RecordKey::Journal(5),
        RecordKey::Meta("journal_header".into()),
    ] {
        let mut snapshot = fixture();
        let value = if matches!(key, RecordKey::Journal(_)) {
            Vec::new()
        } else {
            pack(json!({}))
        };
        snapshot.records.insert(key, value);
        snapshot.validate(AdapterLimits::default()).unwrap();
        assert!(audit_snapshot(&snapshot, ReferenceLimits::default()).is_err());
    }
}

#[cfg(all(feature = "native", not(target_family = "wasm")))]
mod native_cases {
    use super::*;
    use gitb_bimopen::{
        native,
        repository::{self, ImportRequest},
    };
    use gitb_core::{ContentId, ProjectId, Repository, TransactionId};
    use std::{fs, path::PathBuf};
    struct Fixture {
        repository: Repository,
        path: PathBuf,
        revision: ContentId,
        source: PathBuf,
        // Close the database before removing disposable files on Windows.
        _directory: tempfile::TempDir,
    }
    impl Fixture {
        fn new(snapshot: &NativeSnapshot) -> Self {
            let parent = std::env::var_os("TMPDIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| {
                    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.local/tmp")
                });
            fs::create_dir_all(&parent).unwrap();
            let mut builder = tempfile::Builder::new();
            builder.prefix("native-reference-audit-");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                builder.permissions(fs::Permissions::from_mode(0o700));
            }
            let directory = builder.tempdir_in(parent).unwrap();
            let source = directory.path().join("exported-copy.bimopen");
            native::write_new(snapshot, &source, AdapterLimits::default()).unwrap();
            let read = native::read_exported_copy(&source, AdapterLimits::default()).unwrap();
            assert_eq!(&read, snapshot);
            let path = directory.path().join("repository");
            let mut repository =
                Repository::create(&path, ProjectId::from_bytes([132; 16])).unwrap();
            let revision = repository::import_snapshot(
                &mut repository,
                &read,
                &ImportRequest {
                    branch: "main".into(),
                    transaction: TransactionId::from_bytes([133; 16]),
                    expected_head: None,
                    message: "Independent reference inspection fixture".into(),
                },
                AdapterLimits::default(),
            )
            .unwrap()
            .revision
            .unwrap();
            Self {
                repository,
                path,
                revision,
                source,
                _directory: directory,
            }
        }
        fn unchanged(&self) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
            let mut backup = Vec::new();
            self.repository
                .write_backup(&mut backup, gitb_core::MaintenanceLimits::default())
                .unwrap();
            (
                backup,
                fs::read(self.path.join(".gitb-storage/witness.json")).unwrap(),
                fs::read(&self.source).unwrap(),
            )
        }
    }
    #[test]
    fn full_snapshot_and_pinned_repository_reference_results_match_without_any_source_write() {
        let mut snapshot = fixture();
        snapshot.records.insert(
            RecordKey::Element(6),
            element(6, "Opening", json!({"opening_type":1,"host":999})),
        );
        let f = Fixture::new(&snapshot);
        let before = f.unchanged();
        let full = audit_snapshot(&snapshot, ReferenceLimits::default()).unwrap();
        let stored =
            repository::audit_references(&f.repository, f.revision, ReferenceLimits::default())
                .unwrap();
        assert_eq!(edges(&stored), edges(&full));
        assert_eq!(issues(&stored), issues(&full));
        assert_eq!(
            stored.summary().missing_targets,
            full.summary().missing_targets
        );
        assert_eq!(
            stored.summary().unexpected_target_kinds,
            full.summary().unexpected_target_kinds
        );
        assert_eq!(stored.dependents(999).len(), full.dependents(999).len());
        incomplete(&stored);
        assert_eq!(f.unchanged(), before);
        assert_eq!(f.repository.head("main").unwrap(), Some(f.revision));
    }
    #[test]
    fn malformed_generic_projection_and_lower_quotas_have_no_repository_or_source_effect() {
        let f = Fixture::new(&fixture());
        let before = f.unchanged();
        assert!(
            repository::audit_references(
                &f.repository,
                f.revision,
                ReferenceLimits {
                    max_edges: 0,
                    ..ReferenceLimits::default()
                }
            )
            .is_err()
        );
        assert_eq!(f.unchanged(), before);
        let changed = f
            .repository
            .commit(&gitb_core::CommitRequest {
                branch: "main".into(),
                transaction: TransactionId::from_bytes([134; 16]),
                expected_head: Some(f.revision),
                changes: vec![gitb_core::Change {
                    element: gitb_core::ElementId::from_bytes([135; 16]),
                    expected: None,
                    value: Some(b"foreign generic row".to_vec()),
                }],
                message: "Deliberate unqualified projection".into(),
            })
            .unwrap();
        let after = f.unchanged();
        assert!(
            repository::audit_references(
                &f.repository,
                changed.revision,
                ReferenceLimits::default()
            )
            .is_err()
        );
        assert_eq!(f.unchanged(), after);
        assert_eq!(fs::read(&f.source).unwrap(), before.2);
    }
}
