// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Independently authored recognized-reference rules for native codec 2.
//!
//! Paths describe schema locations: `[]` visits every array member and `[n]`
//! selects a tuple slot. Occurrences remain separate even when paths coincide.
//! This catalog is deliberately incomplete. It does not model geometry,
//! automatic detachment, constraints, name-based resources or global effects.
use super::Observation;
use crate::{
    Error, RecordKey, Result,
    msgpack_view::{Budget, Kind, Value},
};

const ANY: &[&str] = &[];
const VIEWS: &[&str] = &[
    "Level",
    "PlanView",
    "SectionView",
    "DetailView",
    "DraftingView",
    "AreaPlan",
    "View3D",
    "Sheet",
    "Schedule",
    "ViewTemplate",
];
// Text notes and dimensions store their owner in `level`: physical levels
// for plans, or the drafting/section view (including a section detail view).
const ANNOTATION_OWNERS: &[&str] = &["Level", "DraftingView", "SectionView", "DetailView"];
// Legend components currently accept these native model type families.
const TYPES: &[&str] = &[
    "WallType",
    "OpeningType",
    "FloorType",
    "RoofType",
    "ComponentType",
];
#[derive(Clone, Copy)]
enum Step {
    Required(&'static str),
    Optional(&'static str),
    Defaulted(&'static str),
    Each,
    Index(usize),
    NullableIndex(usize),
}
use Step::{
    Defaulted as D, Each as E, Index as I, NullableIndex as N, Optional as O, Required as R,
};
#[derive(Clone, Copy)]
struct Rule {
    path: &'static str,
    steps: &'static [Step],
    expected: &'static [&'static str],
}
macro_rules! rule {
    ($path:literal, $expected:expr, $($step:expr),+ $(,)?) => { Rule { path: $path, steps: &[$($step),+], expected: $expected } };
}
fn edge(
    value: Value<'_>,
    path: &'static str,
    expected: &'static [&'static str],
    budget: &mut Budget,
    observe: &mut impl FnMut(Observation) -> Result<()>,
) -> Result<()> {
    observe(Observation::Edge {
        path,
        target: value.unsigned(budget)?,
        expected,
    })
}
fn walk(
    value: Value<'_>,
    rule: Rule,
    steps: &[Step],
    budget: &mut Budget,
    observe: &mut impl FnMut(Observation) -> Result<()>,
) -> Result<()> {
    let Some((step, rest)) = steps.split_first() else {
        return edge(value, rule.path, rule.expected, budget, observe);
    };
    match step {
        R(name) => {
            let child = value
                .field(name, budget)?
                .ok_or(Error::Invalid("missing required native reference field"))?;
            walk(child, rule, rest, budget, observe)
        }
        O(name) => {
            if let Some(child) = value.field(name, budget)?
                && !child.is_nil()
            {
                walk(child, rule, rest, budget, observe)?;
            }
            Ok(())
        }
        D(name) => {
            if let Some(child) = value.field(name, budget)? {
                walk(child, rule, rest, budget, observe)?;
            }
            Ok(())
        }
        E => {
            let mut array = value.array(budget)?;
            while let Some(child) = array.next(budget)? {
                walk(child, rule, rest, budget, observe)?;
            }
            Ok(())
        }
        I(index) | N(index) => {
            let child = value
                .index(*index, budget)?
                .ok_or(Error::Invalid("missing native reference tuple slot"))?;
            if matches!(step, N(_)) && child.is_nil() {
                return Ok(());
            }
            walk(child, rule, rest, budget, observe)
        }
    }
}
fn apply(
    value: Value<'_>,
    rules: &[Rule],
    budget: &mut Budget,
    observe: &mut impl FnMut(Observation) -> Result<()>,
) -> Result<()> {
    for rule in rules {
        walk(value, *rule, rule.steps, budget, observe)?;
    }
    Ok(())
}
fn unsupported(
    path: &'static str,
    reason: &'static str,
    observe: &mut impl FnMut(Observation) -> Result<()>,
) -> Result<()> {
    observe(Observation::Unsupported { path, reason })
}
/// Externally tagged serde enum: a string unit variant or exactly one map entry.
fn variant<'a>(value: Value<'a>, budget: &mut Budget) -> Result<(&'a str, Option<Value<'a>>)> {
    if value.kind() == Kind::String {
        return Ok((value.string(budget)?, None));
    }
    let mut map = value.map(budget)?;
    let (key, body) = map
        .next(budget)?
        .ok_or(Error::Invalid("empty native reference enum"))?;
    let name = key.string(budget)?;
    if map.next(budget)?.is_some() {
        return Err(Error::Invalid("ambiguous native reference enum"));
    }
    Ok((name, Some(body)))
}
fn body(value: Option<Value<'_>>) -> Result<Value<'_>> {
    value.ok_or(Error::Invalid("missing native reference enum payload"))
}
fn wall_top(
    value: Value<'_>,
    budget: &mut Budget,
    observe: &mut impl FnMut(Observation) -> Result<()>,
) -> Result<()> {
    let top = value
        .field("top", budget)?
        .ok_or(Error::Invalid("missing required wall top"))?;
    let (name, payload) = variant(top, budget)?;
    match name {
        "Height" => {
            body(payload)?;
            Ok(())
        }
        "Level" => apply(
            body(payload)?,
            &[rule!("top.Level.level", &["Level"], R("level"))],
            budget,
            observe,
        ),
        "Roof" => apply(
            body(payload)?,
            &[rule!("top.Roof.roof", &["Roof"], R("roof"))],
            budget,
            observe,
        ),
        "Floor" => apply(
            body(payload)?,
            &[rule!("top.Floor.floor", &["Floor"], R("floor"))],
            budget,
            observe,
        ),
        "Plane" => apply(
            body(payload)?,
            &[rule!("top.Plane.plane", &["RefPlane"], R("plane"))],
            budget,
            observe,
        ),
        _ => unsupported("top", "unsupported wall-top reference variant", observe),
    }
}
fn dimension_refs(
    value: Value<'_>,
    budget: &mut Budget,
    observe: &mut impl FnMut(Observation) -> Result<()>,
) -> Result<()> {
    let refs = value
        .field("refs", budget)?
        .ok_or(Error::Invalid("missing dimension references"))?;
    let mut refs = refs.array(budget)?;
    while let Some(reference) = refs.next(budget)? {
        let (name, payload) = variant(reference, budget)?;
        let (path, field, expected): (&'static str, &'static str, &'static [&'static str]) =
            match name {
                "wall" => ("refs[].wall.wall", "wall", &["Wall"]),
                "wall_end" => ("refs[].wall_end.wall", "wall", &["Wall"]),
                "grid" => ("refs[].grid.grid", "grid", &["Grid"]),
                "opening" => ("refs[].opening.opening", "opening", &["Opening"]),
                "detail" => ("refs[].detail.line", "line", &["DetailLine"]),
                "level" => ("refs[].level.level", "level", &["Level"]),
                "legend" => ("refs[].legend.component", "component", &["LegendComponent"]),
                "edge" => ("refs[].edge.element", "element", ANY),
                "center" => ("refs[].center.element", "element", ANY),
                "top" => ("refs[].top.element", "element", ANY),
                "point" => {
                    body(payload)?;
                    continue;
                }
                _ => {
                    unsupported("refs[]", "unsupported dimension-reference variant", observe)?;
                    continue;
                }
            };
        let object = body(payload)?;
        let target = object
            .field(field, budget)?
            .ok_or(Error::Invalid("missing dimension reference target"))?;
        edge(target, path, expected, budget, observe)?;
    }
    Ok(())
}
fn view_props(
    value: Value<'_>,
    prefix: bool,
    budget: &mut Budget,
    observe: &mut impl FnMut(Observation) -> Result<()>,
) -> Result<()> {
    // `prefix` selects the element's nested `view` versus the header's `view3d`.
    let field = if prefix { "view" } else { "view3d" };
    let Some(props) = value.field(field, budget)? else {
        return Ok(());
    };
    if props.is_nil() {
        return Err(Error::Invalid("nil native view properties"));
    }
    for (name, path) in [
        (
            "top_level",
            if prefix {
                "view.top_level.Level"
            } else {
                "view3d.top_level.Level"
            },
        ),
        (
            "bottom_level",
            if prefix {
                "view.bottom_level.Level"
            } else {
                "view3d.bottom_level.Level"
            },
        ),
        (
            "depth_level",
            if prefix {
                "view.depth_level.Level"
            } else {
                "view3d.depth_level.Level"
            },
        ),
    ] {
        if let Some(range) = props.field(name, budget)? {
            let (variant, payload) = variant(range, budget)?;
            match variant {
                "Associated" | "Above" | "Below" | "Unlimited" if payload.is_none() => {}
                "Level" => edge(body(payload)?, path, &["Level"], budget, observe)?,
                _ => unsupported(path, "unsupported view-range reference variant", observe)?,
            }
        }
    }
    if let Some(target) = props.field("color_scheme", budget)?
        && !target.is_nil()
    {
        edge(
            target,
            if prefix {
                "view.color_scheme"
            } else {
                "view3d.color_scheme"
            },
            &["ColorScheme"],
            budget,
            observe,
        )?;
    }
    if let Some(sun) = props.field("sun", budget)?
        && let Some(level) = sun.field("ground_level", budget)?
        && !level.is_nil()
    {
        edge(
            level,
            if prefix {
                "view.sun.ground_level"
            } else {
                "view3d.sun.ground_level"
            },
            &["Level"],
            budget,
            observe,
        )?;
    }
    if let Some(plane) = props.field("work_plane", budget)?
        && !plane.is_nil()
    {
        let (name, payload) = variant(plane, budget)?;
        let (path, expected): (&'static str, &'static [&'static str]) = match name {
            "Level" => (
                if prefix {
                    "view.work_plane.Level"
                } else {
                    "view3d.work_plane.Level"
                },
                &["Level"],
            ),
            "Grid" => (
                if prefix {
                    "view.work_plane.Grid"
                } else {
                    "view3d.work_plane.Grid"
                },
                &["Grid"],
            ),
            "RefPlane" => (
                if prefix {
                    "view.work_plane.RefPlane"
                } else {
                    "view3d.work_plane.RefPlane"
                },
                &["RefPlane"],
            ),
            "WallFace" => {
                let target = body(payload)?
                    .field("wall", budget)?
                    .ok_or(Error::Invalid("missing work-plane wall"))?;
                edge(
                    target,
                    if prefix {
                        "view.work_plane.WallFace.wall"
                    } else {
                        "view3d.work_plane.WallFace.wall"
                    },
                    &["Wall"],
                    budget,
                    observe,
                )?;
                return Ok(());
            }
            _ => {
                return unsupported(
                    if prefix {
                        "view.work_plane"
                    } else {
                        "view3d.work_plane"
                    },
                    "unsupported work-plane variant",
                    observe,
                );
            }
        };
        edge(body(payload)?, path, expected, budget, observe)?;
    }
    Ok(())
}
fn catalog(kind: &str) -> Option<&'static [Rule]> {
    Some(match kind {
        "Wall" => &[
            rule!("wall_type", &["WallType"], R("wall_type")),
            rule!("base_level", &["Level"], R("base_level")),
            rule!("base_attach", &["Floor"], O("base_attach")),
            rule!("sub_of.wall", &["Wall"], O("sub_of"), R("wall")),
            rule!(
                "curtain.mullions[].mullion_type",
                &["MullionType"],
                D("curtain"),
                D("mullions"),
                E,
                O("mullion_type")
            ),
            rule!(
                "curtain.panels[].panel_type",
                &["CurtainPanelType"],
                D("curtain"),
                D("panels"),
                E,
                O("panel_type")
            ),
        ],
        "Opening" => &[
            rule!("opening_type", &["OpeningType"], R("opening_type")),
            rule!("host", &["Wall"], R("host")),
        ],
        "WallType" => &[
            rule!("coarse_pattern", &["FillPattern"], O("coarse_pattern")),
            rule!(
                "curtain.panel",
                &["CurtainPanelType"],
                O("curtain"),
                O("panel")
            ),
            rule!(
                "curtain.v_mullions.interior",
                &["MullionType"],
                O("curtain"),
                D("v_mullions"),
                O("interior")
            ),
            rule!(
                "curtain.v_mullions.border1",
                &["MullionType"],
                O("curtain"),
                D("v_mullions"),
                O("border1")
            ),
            rule!(
                "curtain.v_mullions.border2",
                &["MullionType"],
                O("curtain"),
                D("v_mullions"),
                O("border2")
            ),
            rule!(
                "curtain.h_mullions.interior",
                &["MullionType"],
                O("curtain"),
                D("h_mullions"),
                O("interior")
            ),
            rule!(
                "curtain.h_mullions.border1",
                &["MullionType"],
                O("curtain"),
                D("h_mullions"),
                O("border1")
            ),
            rule!(
                "curtain.h_mullions.border2",
                &["MullionType"],
                O("curtain"),
                D("h_mullions"),
                O("border2")
            ),
            rule!(
                "stack.subs[].wall_type",
                &["WallType"],
                O("stack"),
                R("subs"),
                E,
                R("wall_type")
            ),
        ],
        "FloorType" | "RoofType" => &[rule!(
            "coarse_pattern",
            &["FillPattern"],
            O("coarse_pattern")
        )],
        "Floor" => &[
            rule!("floor_type", &["FloorType"], R("floor_type")),
            rule!("level", &["Level"], R("level")),
        ],
        "Roof" => &[
            rule!("roof_type", &["RoofType"], R("roof_type")),
            rule!("level", &["Level"], R("level")),
        ],
        "Room" => &[
            rule!("level", &["Level"], R("level")),
            rule!("upper_limit", &["Level"], O("upper_limit")),
        ],
        "RoomSeparation" | "SectionView" | "PlanView" | "ImportedShape" => {
            &[rule!("level", &["Level"], R("level"))]
        }
        "SketchLine" => &[
            rule!("view", VIEWS, R("view")),
            rule!("wall[0]", &["Wall"], O("wall"), I(0)),
        ],
        "Dimension" => &[
            rule!("level", ANNOTATION_OWNERS, R("level")),
            rule!("view", VIEWS, O("view")),
            rule!("dim_type", &["DimensionType"], O("dim_type")),
            rule!("relative_base", &["Level"], O("relative_base")),
            rule!("host", &["Floor", "Roof"], O("host")),
        ],
        "TextNote" => &[
            rule!("level", ANNOTATION_OWNERS, R("level")),
            rule!("view", VIEWS, O("view")),
            rule!("text_type", &["TextType"], O("text_type")),
        ],
        "Tag" => &[
            rule!("host", ANY, R("host")),
            rule!("view", VIEWS, O("view")),
            rule!("tag_type", &["TagType"], O("tag_type")),
        ],
        "DetailView" => &[rule!("parent", VIEWS, R("parent"))],
        "RefCallout" => &[
            rule!("view", VIEWS, R("view")),
            rule!("target", VIEWS, R("target")),
        ],
        "Sheet" => &[
            rule!(
                "title_block_type",
                &["TitleBlockType"],
                O("title_block_type")
            ),
            rule!("guide_grid", &["GuideGrid"], O("guide_grid")),
            rule!("revisions[]", &["Revision"], D("revisions"), E),
        ],
        "Viewport" => &[
            rule!("sheet", &["Sheet"], R("sheet")),
            rule!("view", VIEWS, R("view")),
            rule!("viewport_type", &["ViewportType"], O("viewport_type")),
        ],
        "Component" => &[
            rule!("component_type", &["ComponentType"], R("component_type")),
            rule!("level", &["Level"], R("level")),
            rule!("host", &["Floor"], O("host")),
        ],
        "DetailLine" => &[
            rule!("view", VIEWS, R("view")),
            rule!("line_style", &["LineStyle"], R("line_style")),
        ],
        "FilledRegionType" => &[rule!("pattern", &["FillPattern"], R("pattern"))],
        "FilledRegion" => &[
            rule!("view", VIEWS, R("view")),
            rule!("region_type", &["FilledRegionType"], R("region_type")),
            rule!("line_style", &["LineStyle"], O("line_style")),
        ],
        "Stair" => &[
            rule!("stair_type", &["StairType"], R("stair_type")),
            rule!("base_level", &["Level"], R("base_level")),
            rule!("top_level", &["Level"], R("top_level")),
            rule!("multistory_top", &["Level"], O("multistory_top")),
        ],
        "Railing" => &[
            rule!("railing_type", &["RailingType"], R("railing_type")),
            rule!("level", &["Level"], R("level")),
            rule!("host", &["Stair"], O("host")),
        ],
        "AreaPlan" | "AreaBoundary" | "Area" => &[
            rule!("scheme", &["AreaScheme"], R("scheme")),
            rule!("level", &["Level"], R("level")),
        ],
        "ColorScheme" => &[rule!("areas", &["AreaScheme"], O("areas"))],
        "ColorFillLegend" | "Insulation" => &[rule!("view", VIEWS, R("view"))],
        "DetailComponent" => &[
            rule!("view", VIEWS, R("view")),
            rule!(
                "component_type",
                &["DetailComponentType"],
                R("component_type")
            ),
        ],
        "LegendComponent" => &[
            rule!("view", VIEWS, R("view")),
            rule!("component_type", TYPES, R("component_type")),
        ],
        "RepeatingDetailType" => &[rule!("component", &["DetailComponentType"], R("component"))],
        "RepeatingDetail" => &[
            rule!("view", VIEWS, R("view")),
            rule!("repeat_type", &["RepeatingDetailType"], R("repeat_type")),
        ],
        "Symbol" => &[
            rule!("view", VIEWS, R("view")),
            rule!("symbol_type", &["SymbolType"], R("symbol_type")),
        ],
        "Material" => &[
            rule!("surface_pattern", &["FillPattern"], O("surface_pattern")),
            rule!("cut_pattern", &["FillPattern"], O("cut_pattern")),
        ],
        "ViewTemplate" => &[
            rule!("filters[][0]", &["ViewFilter"], D("filters"), E, I(0)),
            rule!(
                "overrides[][1].surface.pattern",
                &["FillPattern"],
                D("overrides"),
                E,
                I(1),
                O("surface"),
                O("pattern")
            ),
            rule!(
                "overrides[][1].cut_pattern.pattern",
                &["FillPattern"],
                D("overrides"),
                E,
                I(1),
                O("cut_pattern"),
                O("pattern")
            ),
            rule!(
                "filters[][1].surface.pattern",
                &["FillPattern"],
                D("filters"),
                E,
                I(1),
                O("surface"),
                O("pattern")
            ),
            rule!(
                "filters[][1].cut_pattern.pattern",
                &["FillPattern"],
                D("filters"),
                E,
                I(1),
                O("cut_pattern"),
                O("pattern")
            ),
        ],
        "Schedule" => &[
            rule!("grid_style", &["LineStyle"], O("grid_style")),
            rule!("outline_style", &["LineStyle"], O("outline_style")),
            rule!("title_style", &["LineStyle"], O("title_style")),
            rule!("headers_style", &["LineStyle"], O("headers_style")),
            rule!(
                "placements[].viewport",
                &["Viewport"],
                D("placements"),
                E,
                R("viewport")
            ),
            rule!("key.assigned[][0]", ANY, O("key"), D("assigned"), E, I(0)),
        ],
        "RevisionCloud" => &[
            rule!("view", VIEWS, R("view")),
            rule!("revision", &["Revision"], R("revision")),
        ],
        "Level"
        | "Grid"
        | "RefPlane"
        | "OpeningType"
        | "ComponentType"
        | "LineStyle"
        | "ViewFilter"
        | "StairType"
        | "RailingType"
        | "AreaScheme"
        | "DetailComponentType"
        | "DraftingView"
        | "CurtainPanelType"
        | "MullionType"
        | "View3D"
        | "FillPattern"
        | "ProjectParam"
        | "TextType"
        | "DimensionType"
        | "TagType"
        | "SymbolType"
        | "TitleBlockType"
        | "ViewportType"
        | "GuideGrid"
        | "Revision" => &[],
        _ => return None,
    })
}
fn header(
    value: Value<'_>,
    budget: &mut Budget,
    observe: &mut impl FnMut(Observation) -> Result<()>,
) -> Result<()> {
    let known_format = match value.field("format", budget)? {
        Some(format) if format.kind() == Kind::String && format.string(budget)? == "bimopen" => {
            true
        }
        _ => {
            unsupported(
                "format",
                "missing or unsupported document-header format",
                observe,
            )?;
            false
        }
    };
    let known_version = match value.field("version", budget)? {
        Some(version) if version.kind() == Kind::Integer && version.unsigned(budget)? == 1 => true,
        _ => {
            unsupported(
                "version",
                "missing or unsupported inner document-header version (expected 1)",
                observe,
            )?;
            false
        }
    };
    // A newer or undeclared header may reuse field names with different meaning.
    // Preserve its bytes but do not infer schema-1 edges from those integers.
    if !known_format || !known_version {
        return Ok(());
    }
    apply(
        value,
        &[
            rule!("hidden[][0]", VIEWS, D("hidden"), E, N(0)),
            rule!("hidden[][1]", ANY, D("hidden"), E, I(1)),
            rule!("overrides[][0]", VIEWS, D("overrides"), E, N(0)),
            rule!(
                "overrides[][2].surface.pattern",
                &["FillPattern"],
                D("overrides"),
                E,
                I(2),
                O("surface"),
                O("pattern")
            ),
            rule!(
                "overrides[][2].cut_pattern.pattern",
                &["FillPattern"],
                D("overrides"),
                E,
                I(2),
                O("cut_pattern"),
                O("pattern")
            ),
            rule!(
                "view_filter_overrides[][0]",
                VIEWS,
                D("view_filter_overrides"),
                E,
                N(0)
            ),
            rule!(
                "view_filter_overrides[][1]",
                &["ViewFilter"],
                D("view_filter_overrides"),
                E,
                I(1)
            ),
            rule!(
                "view_filter_overrides[][2].surface.pattern",
                &["FillPattern"],
                D("view_filter_overrides"),
                E,
                I(2),
                O("surface"),
                O("pattern")
            ),
            rule!(
                "view_filter_overrides[][2].cut_pattern.pattern",
                &["FillPattern"],
                D("view_filter_overrides"),
                E,
                I(2),
                O("cut_pattern"),
                O("pattern")
            ),
            rule!("instance_values[][0]", ANY, D("instance_values"), E, I(0)),
            rule!("draw_order[][0]", VIEWS, D("draw_order"), E, I(0)),
            rule!("draw_order[][1][]", ANY, D("draw_order"), E, I(1), E),
            rule!(
                "element_overrides[][0]",
                VIEWS,
                D("element_overrides"),
                E,
                N(0)
            ),
            rule!(
                "element_overrides[][1]",
                ANY,
                D("element_overrides"),
                E,
                I(1)
            ),
            rule!(
                "element_overrides[][2].surface.pattern",
                &["FillPattern"],
                D("element_overrides"),
                E,
                I(2),
                O("surface"),
                O("pattern")
            ),
            rule!(
                "element_overrides[][2].cut_pattern.pattern",
                &["FillPattern"],
                D("element_overrides"),
                E,
                I(2),
                O("cut_pattern"),
                O("pattern")
            ),
            rule!("pinned[]", ANY, D("pinned"), E),
            rule!(
                "documentation.view_sets[][1][]",
                VIEWS,
                D("documentation"),
                D("view_sets"),
                E,
                I(1),
                E
            ),
        ],
        budget,
        observe,
    )?;
    view_props(value, false, budget, observe)?;
    unsupported(
        "*",
        "document-wide settings, symbolic resources and implicit dependencies are not fully inspected",
        observe,
    )
}

pub(super) fn inspect<'a>(
    key: &RecordKey,
    value: Value<'a>,
    budget: &mut Budget,
    observe: &mut impl FnMut(Observation) -> Result<()>,
) -> Result<Option<&'a str>> {
    match key {
        RecordKey::Meta(name) if name == "header" || name == "journal_header" => {
            header(value, budget, observe)?;
            Ok(None)
        }
        RecordKey::Element(_) | RecordKey::Type(_) | RecordKey::View(_) | RecordKey::Journal(_) => {
            let Some(tag) = value.field("element", budget)? else {
                unsupported(
                    "element",
                    "element kind is absent; recognized references unavailable",
                    observe,
                )?;
                return Ok(None);
            };
            let kind = tag.string(budget)?;
            let Some(rules) = catalog(kind) else {
                unsupported("element", "unsupported native element kind", observe)?;
                return Ok(Some(kind));
            };
            apply(value, rules, budget, observe)?;
            if kind == "Wall" {
                wall_top(value, budget, observe)?;
            }
            if kind == "Dimension" {
                dimension_refs(value, budget, observe)?;
            }
            if matches!(
                kind,
                "Level"
                    | "SectionView"
                    | "DetailView"
                    | "PlanView"
                    | "AreaPlan"
                    | "DraftingView"
                    | "View3D"
            ) {
                view_props(value, true, budget, observe)?;
            }
            if kind == "ViewTemplate" {
                // Templates use `props`, not `view`, and can embed a complete Schedule.
                unsupported(
                    "props",
                    "nested template view/settings coverage is incomplete",
                    observe,
                )?;
                if value
                    .field("schedule", budget)?
                    .is_some_and(|v| !v.is_nil())
                {
                    unsupported(
                        "schedule",
                        "embedded template schedule coverage is incomplete",
                        observe,
                    )?;
                }
            }
            if matches!(
                kind,
                "WallType"
                    | "FloorType"
                    | "RoofType"
                    | "ComponentType"
                    | "CurtainPanelType"
                    | "MullionType"
                    | "Material"
            ) {
                unsupported(
                    "*",
                    "name-based material/resource coupling is not fully inspected",
                    observe,
                )?;
            }
            if matches!(kind, "LineStyle" | "ViewportType" | "ViewTemplate") {
                unsupported(
                    "pattern",
                    "line-pattern numbers are not element identities",
                    observe,
                )?;
            }
            unsupported(
                "*",
                "recognized references do not cover every field or implicit dependency",
                observe,
            )?;
            Ok(Some(kind))
        }
        _ => {
            unsupported(
                "*",
                "opaque resource or metadata has no qualified reference schema",
                observe,
            )?;
            Ok(None)
        }
    }
}
