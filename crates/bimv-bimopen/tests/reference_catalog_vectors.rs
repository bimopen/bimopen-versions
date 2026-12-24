// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Independent named-MessagePack reference vectors, not whole-model certificates.
use bimv_bimopen::{
    NativeSnapshot, RecordKey,
    references::{ReferenceAudit, ReferenceLimits, audit_snapshot},
};
use serde_json::{Value, json};

// The fixtures frame raw MessagePack directly. No native model serializer,
// production rule lookup or production MessagePack decoder is an oracle.
fn pack_into(out: &mut Vec<u8>, value: &Value) {
    match value {
        Value::Null => out.push(0xc0),
        Value::Bool(value) => out.push(if *value { 0xc3 } else { 0xc2 }),
        Value::Number(value) => {
            if let Some(value) = value.as_u64() {
                out.push(0xcf);
                out.extend(value.to_be_bytes());
            } else if let Some(value) = value.as_i64() {
                out.push(0xd3);
                out.extend(value.to_be_bytes());
            } else {
                out.push(0xcb);
                out.extend(value.as_f64().unwrap().to_be_bytes());
            }
        }
        Value::String(value) => {
            out.push(0xdb);
            out.extend(u32::try_from(value.len()).unwrap().to_be_bytes());
            out.extend(value.as_bytes());
        }
        Value::Array(values) => {
            out.push(0xdd);
            out.extend(u32::try_from(values.len()).unwrap().to_be_bytes());
            for value in values {
                pack_into(out, value);
            }
        }
        Value::Object(values) => {
            out.push(0xdf);
            out.extend(u32::try_from(values.len()).unwrap().to_be_bytes());
            for (key, value) in values {
                pack_into(out, &Value::String(key.clone()));
                pack_into(out, value);
            }
        }
    }
}
fn pack(value: Value) -> Vec<u8> {
    let mut out = Vec::new();
    pack_into(&mut out, &value);
    out
}
fn element(kind: &str, mut fields: Value) -> Vec<u8> {
    fields["id"] = json!(100);
    fields["element"] = json!(kind);
    let mut bytes = vec![1];
    pack_into(&mut bytes, &fields);
    bytes
}
fn snapshot() -> NativeSnapshot {
    NativeSnapshot {
        records: [
            (RecordKey::Meta("format".into()), b"bimopen".to_vec()),
            (
                RecordKey::Meta("version".into()),
                2u32.to_le_bytes().to_vec(),
            ),
            (
                RecordKey::Meta("header".into()),
                pack(json!({"format":"bimopen","version":1})),
            ),
        ]
        .into(),
    }
}
fn audit_element(kind: &str, fields: Value) -> bimv_bimopen::Result<ReferenceAudit> {
    let mut snapshot = snapshot();
    snapshot
        .records
        .insert(RecordKey::Element(100), element(kind, fields));
    audit_snapshot(&snapshot, ReferenceLimits::default())
}
type Edge = (&'static str, u64, Vec<&'static str>);
fn expected(path: &'static str, target: u64, kinds: &[&'static str]) -> Edge {
    (path, target, kinds.to_vec())
}
fn assert_edges(report: &ReferenceAudit, source: RecordKey, mut expected: Vec<Edge>) {
    let mut actual: Vec<_> = report
        .edges()
        .iter()
        .filter(|edge| edge.source == source)
        .map(|edge| (edge.path, edge.target, edge.expected_kinds.to_vec()))
        .collect();
    actual.sort();
    expected.sort();
    assert_eq!(actual, expected);
    assert!(!report.summary().complete_reference_coverage);
    assert!(!report.summary().semantically_validated);
}
fn contains(report: &ReferenceAudit, path: &str, target: u64, expected_kind: &str) {
    let matching: Vec<_> = report
        .edges()
        .iter()
        .filter(|e| e.path == path && e.target == target)
        .collect();
    assert_eq!(matching.len(), 1, "{path}");
    assert!(matching[0].expected_kinds.contains(&expected_kind));
}

#[test]
fn wall_attachments_and_each_native_top_variant_use_exact_targets() {
    for (top, path, kind) in [
        (json!({"Roof":{"roof":7}}), "top.Roof.roof", "Roof"),
        (json!({"Floor":{"floor":7}}), "top.Floor.floor", "Floor"),
        (json!({"Plane":{"plane":7}}), "top.Plane.plane", "RefPlane"),
        (
            json!({"Level":{"level":7,"offset":0.25}}),
            "top.Level.level",
            "Level",
        ),
    ] {
        let report = audit_element(
            "Wall",
            json!({"wall_type":1,"base_level":2,"top":top,
            "base_attach":3,"sub_of":{"wall":4,"index":123},"unrelated":{"wall":999}}),
        )
        .unwrap();
        assert_edges(
            &report,
            RecordKey::Element(100),
            vec![
                expected("wall_type", 1, &["WallType"]),
                expected("base_level", 2, &["Level"]),
                expected("base_attach", 3, &["Floor"]),
                expected("sub_of.wall", 4, &["Wall"]),
                expected(path, 7, &[kind]),
            ],
        );
    }
    let report = audit_element(
        "Wall",
        json!({"wall_type":1,"base_level":2,"top":{"Height":7.0},"base_attach":null,"sub_of":null}),
    )
    .unwrap();
    assert_edges(
        &report,
        RecordKey::Element(100),
        vec![
            expected("wall_type", 1, &["WallType"]),
            expected("base_level", 2, &["Level"]),
        ],
    );
}

#[test]
fn every_associative_dimension_reference_variant_is_distinguished_from_numbers() {
    let report = audit_element("Dimension", json!({"level":1,"view":2,"dim_type":3,"relative_base":4,"host":5,
        "refs":[{"wall":{"wall":20,"side":-2}},{"grid":{"grid":21}},{"wall_end":{"wall":22,"end":1}},
            {"point":{"p":{"x":999.0,"y":888.0}}},{"opening":{"opening":23,"edge":-1}},
            {"detail":{"line":24,"end":null}},{"level":{"level":25}},{"legend":{"component":26,"edge":999}},
            {"edge":{"element":27,"edge":999}},{"center":{"element":28}},{"top":{"element":u64::MAX}}],
        "locks":[123.0,null],"text":{"above":"999"}})).unwrap();
    // Expected-kind membership for generic view handles is intentionally separate
    // from application-specific view eligibility or geometry validation.
    contains(&report, "view", 2, "Level");
    let actual: Vec<_> = report
        .edges()
        .iter()
        .filter(|e| e.source == RecordKey::Element(100) && e.path != "view")
        .map(|e| (e.path, e.target, e.expected_kinds.to_vec()))
        .collect();
    let mut expected_edges = vec![
        expected(
            "level",
            1,
            &["Level", "DraftingView", "SectionView", "DetailView"],
        ),
        expected("dim_type", 3, &["DimensionType"]),
        expected("relative_base", 4, &["Level"]),
        expected("host", 5, &["Floor", "Roof"]),
        expected("refs[].wall.wall", 20, &["Wall"]),
        expected("refs[].grid.grid", 21, &["Grid"]),
        expected("refs[].wall_end.wall", 22, &["Wall"]),
        expected("refs[].opening.opening", 23, &["Opening"]),
        expected("refs[].detail.line", 24, &["DetailLine"]),
        expected("refs[].level.level", 25, &["Level"]),
        expected("refs[].legend.component", 26, &["LegendComponent"]),
        expected("refs[].edge.element", 27, &[]),
        expected("refs[].center.element", 28, &[]),
        expected("refs[].top.element", u64::MAX, &[]),
    ];
    let mut actual = actual;
    actual.sort();
    expected_edges.sort();
    assert_eq!(actual, expected_edges);
    assert_eq!(report.edges().len(), 15);
    assert!(report.dependents(999).is_empty());
}

#[test]
fn nested_view_range_and_work_plane_variants_are_typed_and_default_units_are_not_ids() {
    for (plane, path, target_kind) in [
        (json!({"Level":5}), "view.work_plane.Level", "Level"),
        (json!({"Grid":5}), "view.work_plane.Grid", "Grid"),
        (
            json!({"RefPlane":5}),
            "view.work_plane.RefPlane",
            "RefPlane",
        ),
        (
            json!({"WallFace":{"wall":5,"exterior":true}}),
            "view.work_plane.WallFace.wall",
            "Wall",
        ),
    ] {
        let report = audit_element(
            "Level",
            json!({"name":"A","elevation":123.0,"view":{
            "top_level":{"Level":1},"bottom_level":"Associated","depth_level":{"Level":2},
            "color_scheme":3,"sun":{"ground_level":4},"work_plane":plane,"scale":999}}),
        )
        .unwrap();
        assert_edges(
            &report,
            RecordKey::Element(100),
            vec![
                expected("view.top_level.Level", 1, &["Level"]),
                expected("view.depth_level.Level", 2, &["Level"]),
                expected("view.color_scheme", 3, &["ColorScheme"]),
                expected("view.sun.ground_level", 4, &["Level"]),
                expected(path, 5, &[target_kind]),
            ],
        );
    }
    for unit in ["Associated", "Above", "Below", "Unlimited"] {
        let report = audit_element("Level",json!({"view":{"top_level":unit,"bottom_level":unit,"depth_level":unit,"color_scheme":null,"work_plane":null}})).unwrap();
        assert!(report.edges().is_empty());
    }
}

#[test]
fn curtain_layout_and_stacked_type_arrays_keep_occurrences_and_exact_namespaces() {
    let report = audit_element(
        "WallType",
        json!({"name":"A","layers":[],"coarse_pattern":1,
        "curtain":{"panel":2,"v_mullions":{"interior":3,"border1":null,"border2":4},
            "h_mullions":{"interior":7,"border1":null,"border2":8}},
        "stack":{"subs":[{"wall_type":5,"height":3.0},{"wall_type":6,"height":null}]}}),
    )
    .unwrap();
    assert_edges(
        &report,
        RecordKey::Element(100),
        vec![
            expected("coarse_pattern", 1, &["FillPattern"]),
            expected("curtain.panel", 2, &["CurtainPanelType"]),
            expected("curtain.v_mullions.interior", 3, &["MullionType"]),
            expected("curtain.v_mullions.border2", 4, &["MullionType"]),
            expected("curtain.h_mullions.interior", 7, &["MullionType"]),
            expected("curtain.h_mullions.border2", 8, &["MullionType"]),
            expected("stack.subs[].wall_type", 5, &["WallType"]),
            expected("stack.subs[].wall_type", 6, &["WallType"]),
        ],
    );
    let report = audit_element(
        "Wall",
        json!({"wall_type":1,"base_level":2,"top":{"Height":3.0},
        "curtain":{"mullions":[{"mullion_type":3},{"mullion_type":null},{"mullion_type":3}],
            "panels":[{"panel_type":4},{"panel_type":null}]}}),
    )
    .unwrap();
    assert_edges(
        &report,
        RecordKey::Element(100),
        vec![
            expected("wall_type", 1, &["WallType"]),
            expected("base_level", 2, &["Level"]),
            expected("curtain.mullions[].mullion_type", 3, &["MullionType"]),
            expected("curtain.mullions[].mullion_type", 3, &["MullionType"]),
            expected("curtain.panels[].panel_type", 4, &["CurtainPanelType"]),
        ],
    );
    assert_eq!(report.dependents(3).len(), 2);
}

#[test]
fn inner_header_one_tuple_routes_preserve_nullable_views_and_duplicate_occurrences() {
    let mut snapshot = snapshot();
    snapshot.records.insert(
        RecordKey::Meta("header".into()),
        pack(json!({"format":"bimopen","version":1,
        "next_id":999,"hidden":[[null,1],[2,3]],"pinned":[1,1],"draw_order":[[2,[3,4]]],
        "documentation":{"view_sets":[["A",[2,3]]]},
        "overrides":[[null,"Wall",{"surface":{"pattern":5}}]],
        "view_filter_overrides":[[2,6,{"cut_pattern":{"pattern":7}}]],
        "instance_values":[[3,"note","999"]],"element_overrides":[[null,4,{}]],
        "view3d":{"top_level":{"Level":8},"sun":{"ground_level":9},"work_plane":{"Grid":10}}})),
    );
    let report = audit_snapshot(&snapshot, ReferenceLimits::default()).unwrap();
    let source = RecordKey::Meta("header".into());
    for (route, id, kind) in [
        ("hidden[][0]", 2, "Level"),
        ("draw_order[][0]", 2, "Level"),
        ("documentation.view_sets[][1][]", 2, "Level"),
        ("documentation.view_sets[][1][]", 3, "Level"),
        ("view_filter_overrides[][0]", 2, "Level"),
    ] {
        contains(&report, route, id, kind);
    }
    let mut expected_untyped = vec![
        ("hidden[][1]", 1),
        ("hidden[][1]", 3),
        ("pinned[]", 1),
        ("pinned[]", 1),
        ("draw_order[][1][]", 3),
        ("draw_order[][1][]", 4),
        ("instance_values[][0]", 3),
        ("element_overrides[][1]", 4),
    ];
    let mut actual_untyped: Vec<_> = report
        .edges()
        .iter()
        .filter(|e| e.source == source && e.expected_kinds.is_empty())
        .map(|e| (e.path, e.target))
        .collect();
    expected_untyped.sort();
    actual_untyped.sort();
    assert_eq!(actual_untyped, expected_untyped);
    for (route, id, kind) in [
        ("overrides[][2].surface.pattern", 5, "FillPattern"),
        ("view_filter_overrides[][1]", 6, "ViewFilter"),
        (
            "view_filter_overrides[][2].cut_pattern.pattern",
            7,
            "FillPattern",
        ),
        ("view3d.top_level.Level", 8, "Level"),
        ("view3d.sun.ground_level", 9, "Level"),
        ("view3d.work_plane.Grid", 10, "Grid"),
    ] {
        contains(&report, route, id, kind);
    }
    assert_eq!(report.edges().len(), 19);
    assert_eq!(report.dependents(1).len(), 3);
    assert!(report.dependents(999).is_empty());
    assert!(!report.summary().complete_reference_coverage);
}

#[test]
fn absent_defaults_nullable_options_and_malformed_known_containers_remain_distinct() {
    for fields in [
        json!({"wall_type":1,"base_level":2,"top":{"Height":3.0}}),
        json!({"wall_type":1,"base_level":2,"top":{"Height":3.0},"sub_of":null,"base_attach":null,"curtain":{"mullions":[{"mullion_type":null}]}}),
    ] {
        assert_eq!(audit_element("Wall", fields).unwrap().edges().len(), 2);
    }
    for fields in [
        json!({"wall_type":1,"base_level":2,"top":{"Height":3.0},"curtain":null}),
        json!({"wall_type":1,"base_level":2,"top":{"Height":3.0},"curtain":{"mullions":null}}),
        json!({"wall_type":1,"base_level":2,"top":{"Height":3.0},"curtain":{"panels":{}}}),
    ] {
        assert!(audit_element("Wall", fields).is_err());
    }
    assert!(
        audit_element(
            "WallType",
            json!({"curtain":null,"stack":null,"coarse_pattern":null})
        )
        .unwrap()
        .edges()
        .is_empty()
    );
    assert!(audit_element("Dimension", json!({"level":1,"refs":null})).is_err());
    assert!(audit_element("Opening", json!({"opening_type":1,"host":null})).is_err());
    assert!(audit_element("TextNote", json!({"level":1,"view":null,"text_type":null})).is_ok());
    for (field, bad) in [
        ("hidden", Value::Null),
        ("pinned", Value::Null),
        ("documentation", Value::Null),
        ("draw_order", json!([[null, [1]]])),
        ("hidden", json!([[1]])),
    ] {
        let mut header = json!({"format":"bimopen","version":1});
        header[field] = bad;
        let mut snapshot = snapshot();
        snapshot
            .records
            .insert(RecordKey::Meta("header".into()), pack(header));
        assert!(
            audit_snapshot(&snapshot, ReferenceLimits::default()).is_err(),
            "{field}"
        );
    }
}

#[test]
fn future_reference_enums_and_header_profiles_never_guess_similarly_named_integers() {
    let report = audit_element(
        "Wall",
        json!({"wall_type":1,"base_level":2,"top":{"FutureRoof":{"roof":999}}}),
    )
    .unwrap();
    assert_eq!(report.edges().len(), 2);
    assert!(report.dependents(999).is_empty());
    assert!(report.unsupported().iter().any(|issue| issue.path == "top"));
    let report = audit_element(
        "Dimension",
        json!({"level":1,"refs":[{"future":{"element":999}}]}),
    )
    .unwrap();
    assert_eq!(report.edges().len(), 1);
    assert!(
        report
            .unsupported()
            .iter()
            .any(|issue| issue.path == "refs[]")
    );
    let report = audit_element(
        "Level",
        json!({"view":{"top_level":{"Future":999},"work_plane":{"Future":{"wall":999}}}}),
    )
    .unwrap();
    assert!(report.edges().is_empty());
    assert!(
        report
            .unsupported()
            .iter()
            .any(|issue| issue.path == "view.top_level.Level")
    );
    assert!(
        report
            .unsupported()
            .iter()
            .any(|issue| issue.path == "view.work_plane")
    );
    for header in [
        json!({"format":"bimopen","version":2,"pinned":[999]}),
        json!({"format":"other","version":1,"pinned":[999]}),
        json!({"pinned":[999]}),
    ] {
        let mut snapshot = snapshot();
        snapshot
            .records
            .insert(RecordKey::Meta("header".into()), pack(header));
        let report = audit_snapshot(&snapshot, ReferenceLimits::default()).unwrap();
        assert!(report.edges().is_empty());
        assert!(!report.unsupported().is_empty());
    }
}

#[test]
fn annotation_level_is_a_typed_view_owner_without_weakening_physical_level_edges() {
    // The native annotation constructor uses physical Level for plans, or the
    // drafting/section owner (a section detail can itself be that owner).
    let owners = ["Level", "DraftingView", "SectionView", "DetailView"];
    for annotation in ["TextNote", "Dimension"] {
        for owner in 1..=5u64 {
            let mut snapshot = snapshot();
            for (id, kind, fields) in [
                (1, "Level", json!({})),
                (2, "DraftingView", json!({})),
                (3, "SectionView", json!({"level":1})),
                (4, "DetailView", json!({"parent":3})),
                (
                    5,
                    "Wall",
                    json!({"wall_type":6,"base_level":1,"top":{"Height":3.0}}),
                ),
                (6, "WallType", json!({"layers":[]})),
            ] {
                let mut bytes = vec![1];
                let mut fields = fields;
                fields["id"] = json!(id);
                fields["element"] = json!(kind);
                pack_into(&mut bytes, &fields);
                snapshot.records.insert(RecordKey::Element(id), bytes);
            }
            snapshot.records.insert(
                RecordKey::Element(100),
                element(annotation, json!({"level":owner,"view":null,"refs":[]})),
            );
            let report = audit_snapshot(&snapshot, ReferenceLimits::default()).unwrap();
            let level = report
                .edges()
                .iter()
                .find(|e| e.source == RecordKey::Element(100) && e.path == "level")
                .unwrap();
            assert_eq!(level.target, owner);
            assert_eq!(level.expected_kinds, owners);
            assert_eq!(report.summary().missing_targets, 0);
            if owner <= 4 {
                assert_eq!(report.summary().unexpected_target_kinds, 0);
            } else {
                assert_eq!(report.summary().unexpected_target_kinds, 1);
                assert_eq!(report.issues()[0].actual_kind.as_deref(), Some("Wall"));
                assert_eq!(report.issues()[0].edge.source, RecordKey::Element(100));
            }
            // The wall's base still requires a real Level; this is not Any.
            let physical = report
                .edges()
                .iter()
                .find(|e| e.source == RecordKey::Element(5) && e.path == "base_level")
                .unwrap();
            assert_eq!(physical.expected_kinds, ["Level"]);
        }
    }
}
