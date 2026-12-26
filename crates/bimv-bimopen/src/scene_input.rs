// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Read-only scene input from the BIMopen command plugin queries.

use crate::{Error, Result};
use bimv_core::{
    ElementId,
    adapter::{
        OperationContext,
        scene::{Bounds3, IdentityCoverage, SceneLimits},
    },
};
use serde::{
    Deserialize,
    de::{DeserializeOwned, SeqAccess, Visitor},
};
use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
    fmt,
    io::{self, BufReader, Read},
};
#[cfg(all(feature = "native", not(target_family = "wasm")))]
mod inbox;
mod partition;
mod wire;

/// Element metadata supplied by BIMopen's `elements` query.
#[derive(Debug, Deserialize)]
pub struct HostElement {
    pub id: u64,
    pub uid: ElementId,
    pub category: String,
    #[serde(rename = "type")]
    pub type_id: Option<u64>,
    pub level: Option<u64>,
    pub name: String,
}

/// One material part supplied by BIMopen's `parts` query.
#[derive(Debug, Deserialize)]
pub struct HostPart {
    pub id: u64,
    pub category: String,
    pub material: String,
    pub color: [f32; 4],
    /// Packed XYZ coordinates in model metres, three vertices per triangle.
    pub tris: Vec<f32>,
}

/// One checked pair of query results from the same host invocation.
/// The caller supplies the retained revision.
pub struct HostSceneInput {
    elements: BTreeMap<u64, HostElement>,
    parts: Vec<HostPart>,
    bounds: Option<Bounds3>,
    element_bounds: BTreeMap<u64, Bounds3>,
    permanent_ids: bool,
    capture_scope: Option<String>,
}

impl HostSceneInput {
    /// Decode and join the two bounded BIMopen query responses. This preserves
    /// part order, material and coordinates. It does not interpret IFC or
    /// BIMopen geometry or claim that a UID is permanent across revisions.
    pub fn from_plugin_queries(
        elements_json: &[u8],
        parts_json: &[u8],
        limits: SceneLimits,
        cx: &mut OperationContext<'_>,
    ) -> Result<Self> {
        let bytes = elements_json
            .len()
            .checked_add(parts_json.len())
            .ok_or(Error::Limit("scene query input bytes"))?;
        if bytes > limits.max_scene_bytes {
            return Err(Error::Limit("scene query input bytes"));
        }
        cx.charge_input(bytes)?;
        Self::decode_queries(
            serde_json::Deserializer::from_slice(elements_json),
            serde_json::Deserializer::from_slice(parts_json),
            limits,
            cx,
        )
    }

    /// Read one versioned capture exported by the BIMopen command plugin.
    /// The caller still supplies the retained revision and the host identity mapping.
    pub fn from_plugin_capture(
        mut capture: impl Read,
        limits: SceneLimits,
        cx: &mut OperationContext<'_>,
    ) -> Result<Self> {
        let mut header = [0; 24];
        cx.check()?;
        capture
            .read_exact(&mut header)
            .map_err(|_| Error::Invalid("incomplete BIMopen scene query capture header"))?;
        let scope_bytes = match &header[..8] {
            b"BIMVQ\0\x01\0" => None,
            b"BIMVQ\0\x02\0" => {
                if limits.max_scene_bytes.min(cx.remaining_input_bytes()) < 26 {
                    return Err(Error::Limit("scene query capture bytes"));
                }
                let mut length = [0; 2];
                capture.read_exact(&mut length).map_err(|_| {
                    Error::Invalid("incomplete BIMopen scene query capture scope length")
                })?;
                let length = usize::from(u16::from_be_bytes(length));
                if !(1..=200).contains(&length) {
                    return Err(Error::Invalid(
                        "invalid BIMopen scene query capture scope length",
                    ));
                }
                Some(length)
            }
            _ => return Err(Error::Invalid("unsupported BIMopen scene query capture")),
        };
        let element_bytes = u64::from_be_bytes(header[8..16].try_into().unwrap());
        let part_bytes = u64::from_be_bytes(header[16..24].try_into().unwrap());
        let scope_overhead = scope_bytes.map_or(0, |length| length + 2);
        let total = element_bytes
            .checked_add(part_bytes)
            .and_then(|size| size.checked_add((header.len() + scope_overhead) as u64))
            .ok_or(Error::Limit("scene query capture bytes"))?;
        if total > limits.max_scene_bytes.min(cx.remaining_input_bytes()) as u64 {
            return Err(Error::Limit("scene query capture bytes"));
        }
        cx.charge_input(total as usize)?;
        let scope = if let Some(length) = scope_bytes {
            let mut bytes = vec![0; length];
            capture
                .read_exact(&mut bytes)
                .map_err(|_| Error::Invalid("incomplete BIMopen scene query capture scope"))?;
            let scope = String::from_utf8(bytes)
                .map_err(|_| Error::Invalid("BIMopen scene query capture scope is not UTF-8"))?;
            if scope.trim().is_empty() || scope.chars().any(char::is_control) {
                return Err(Error::Invalid("invalid BIMopen scene query capture scope"));
            }
            Some(scope)
        } else {
            None
        };
        let mut elements = capture.by_ref().take(element_bytes);
        let elements_by_id = Self::decode_elements(
            serde_json::Deserializer::from_reader(BufReader::new(&mut elements)),
            cx,
        )?;
        if elements.limit() != 0 {
            return Err(Error::Invalid(
                "incomplete BIMopen scene query capture elements",
            ));
        }
        let mut parts = capture.by_ref().take(part_bytes);
        let mut scene = Self::decode_parts(
            elements_by_id,
            serde_json::Deserializer::from_reader(BufReader::new(&mut parts)),
            limits,
            cx,
        )?;
        if parts.limit() != 0 {
            return Err(Error::Invalid(
                "incomplete BIMopen scene query capture parts",
            ));
        }
        let mut trailing = [0];
        cx.check()?;
        if capture
            .read(&mut trailing)
            .map_err(|_| Error::Invalid("cannot finish BIMopen scene query capture"))?
            != 0
        {
            return Err(Error::Invalid(
                "trailing data in BIMopen scene query capture",
            ));
        }
        scene.capture_scope = scope;
        Ok(scene)
    }

    /// View name recorded by the capture producer, when present.
    pub fn capture_scope(&self) -> Option<&str> {
        self.capture_scope.as_deref()
    }

    /// Decode host query arrays from streams without holding the JSON bodies.
    /// Both readers share one input allowance, including trailing whitespace.
    /// The checked geometry and metadata remain in memory for partitioning.
    pub fn from_plugin_readers(
        elements_json: impl Read,
        parts_json: impl Read,
        limits: SceneLimits,
        cx: &mut OperationContext<'_>,
    ) -> Result<Self> {
        cx.check()?;
        let limit = limits.max_scene_bytes.min(cx.remaining_input_bytes());
        let remaining = Cell::new(limit);
        let overflow = Cell::new(false);
        let result = Self::decode_queries(
            serde_json::Deserializer::from_reader(BufReader::new(QueryReader {
                source: elements_json,
                remaining: &remaining,
                overflow: &overflow,
            })),
            serde_json::Deserializer::from_reader(BufReader::new(QueryReader {
                source: parts_json,
                remaining: &remaining,
                overflow: &overflow,
            })),
            limits,
            cx,
        );
        cx.charge_input(limit - remaining.get())?;
        if overflow.get() {
            return Err(Error::Limit("scene query input bytes"));
        }
        result
    }

    fn decode_queries<'de>(
        elements: serde_json::Deserializer<impl serde_json::de::Read<'de>>,
        parts: serde_json::Deserializer<impl serde_json::de::Read<'de>>,
        limits: SceneLimits,
        cx: &mut OperationContext<'_>,
    ) -> Result<Self> {
        Self::decode_parts(Self::decode_elements(elements, cx)?, parts, limits, cx)
    }

    fn decode_elements<'de>(
        mut elements: serde_json::Deserializer<impl serde_json::de::Read<'de>>,
        cx: &mut OperationContext<'_>,
    ) -> Result<BTreeMap<u64, HostElement>> {
        let mut elements_by_id = BTreeMap::new();
        let mut uids = BTreeSet::new();
        let malformed = "invalid BIMopen elements query";
        read_rows(&mut elements, malformed, |element: HostElement| {
            if elements_by_id.len() >= cx.limits().max_records {
                return Err(Error::Limit("scene query row count"));
            }
            cx.charge_work(1)?;
            if element.uid.as_bytes() == &[0; 16]
                || !uids.insert(element.uid)
                || elements_by_id.insert(element.id, element).is_some()
            {
                return Err(Error::Invalid(
                    "duplicate or missing BIMopen element identity",
                ));
            }
            Ok(())
        })?;
        elements.end().map_err(|_| Error::Invalid(malformed))?;
        Ok(elements_by_id)
    }

    fn decode_parts<'de>(
        elements_by_id: BTreeMap<u64, HostElement>,
        mut parts: serde_json::Deserializer<impl serde_json::de::Read<'de>>,
        limits: SceneLimits,
        cx: &mut OperationContext<'_>,
    ) -> Result<Self> {
        let mut bounds = None;
        let mut element_bounds = BTreeMap::new();
        let mut vertices = 0usize;
        let mut host_parts = Vec::new();
        let malformed = "invalid BIMopen parts query";
        read_rows(&mut parts, malformed, |part: HostPart| {
            if host_parts.len() >= limits.max_objects {
                return Err(Error::Limit("scene query row count"));
            }
            let count = part.tris.len() / 3;
            if !elements_by_id.contains_key(&part.id) {
                return Err(Error::Invalid("BIMopen scene part has no element identity"));
            }
            if part.tris.is_empty()
                || !part.tris.len().is_multiple_of(9)
                || !part.color.iter().all(|value| (0.0..=1.0).contains(value))
            {
                return Err(Error::Invalid("invalid BIMopen triangle part"));
            }
            vertices = vertices
                .checked_add(count)
                .ok_or(Error::Limit("scene vertex count"))?;
            if count > limits.max_vertices_per_object
                || count > limits.max_indices_per_object
                || vertices > limits.max_total_vertices
                || vertices > limits.max_total_indices
            {
                return Err(Error::Limit("scene vertex or index count"));
            }
            cx.charge_work(count)?;
            let mut part_bounds = None;
            for &vertex in part.tris.as_chunks::<3>().0 {
                let point = vertex.map(f64::from);
                if !point.iter().all(|value| value.is_finite()) {
                    return Err(Error::Invalid("non-finite BIMopen scene coordinate"));
                }
                include_bounds(
                    &mut part_bounds,
                    Bounds3 {
                        min: point,
                        max: point,
                    },
                );
            }
            if let Some(part_bounds) = part_bounds {
                include_bounds(&mut bounds, part_bounds);
                element_bounds
                    .entry(part.id)
                    .and_modify(|b| extend_bounds(b, part_bounds))
                    .or_insert(part_bounds);
            }
            host_parts.push(part);
            Ok(())
        })?;
        parts.end().map_err(|_| Error::Invalid(malformed))?;
        Ok(Self {
            elements: elements_by_id,
            parts: host_parts,
            bounds,
            element_bounds,
            permanent_ids: false,
            capture_scope: None,
        })
    }

    /// Bind the host's permanent element identities to the exact query result.
    /// The caller attests that the mapping comes from the same document state
    /// and distinguishes independent births across replicas. The adapter only
    /// verifies completeness and uniqueness within the supplied result.
    pub fn with_permanent_element_ids(
        mut self,
        ids: &BTreeMap<u64, ElementId>,
        cx: &mut OperationContext<'_>,
    ) -> Result<Self> {
        if ids.len() != self.elements.len() {
            return Err(Error::Invalid(
                "permanent scene identity mapping is incomplete",
            ));
        }
        let mut seen = BTreeSet::new();
        for (local, element) in &mut self.elements {
            cx.charge_work(1)?;
            let id = ids.get(local).ok_or(Error::Invalid(
                "permanent scene identity mapping is incomplete",
            ))?;
            if id.as_bytes() == &[0; 16] || !seen.insert(*id) {
                return Err(Error::Invalid(
                    "missing or duplicate permanent scene identity",
                ));
            }
            element.uid = *id;
        }
        self.permanent_ids = true;
        Ok(self)
    }

    fn check_identity_coverage(&self, coverage: IdentityCoverage) -> bimv_core::Result<()> {
        if !self.permanent_ids
            && matches!(
                coverage,
                IdentityCoverage::Permanent | IdentityCoverage::LineageScoped
            )
        {
            return Err(bimv_core::Error::Invalid(
                "scene identity coverage requires a host identity mapping".into(),
            ));
        }
        Ok(())
    }

    pub fn bounds(&self) -> Option<Bounds3> {
        self.bounds
    }

    pub fn parts(&self) -> impl ExactSizeIterator<Item = (&HostElement, &HostPart)> {
        self.parts
            .iter()
            .map(|part| (&self.elements[&part.id], part))
    }
}

struct QueryReader<'a, R> {
    source: R,
    remaining: &'a Cell<usize>,
    overflow: &'a Cell<bool>,
}

impl<R: Read> Read for QueryReader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let remaining = self.remaining.get();
        if remaining == 0 && !buf.is_empty() {
            if self.source.read(&mut [0])? == 0 {
                return Ok(0);
            }
            self.overflow.set(true);
            return Err(io::Error::other("scene input allowance exhausted"));
        }
        let length = buf.len().min(remaining);
        let size = self.source.read(&mut buf[..length])?;
        self.remaining.set(remaining - size);
        Ok(size)
    }
}

fn read_rows<'de, T: DeserializeOwned>(
    deserializer: impl serde::Deserializer<'de>,
    malformed: &'static str,
    mut take: impl FnMut(T) -> Result<()>,
) -> Result<()> {
    struct Rows<T, F>(F, std::marker::PhantomData<T>);
    impl<'de, T, F> Visitor<'de> for Rows<T, F>
    where
        F: FnMut(T) -> std::result::Result<(), &'static str>,
        T: DeserializeOwned,
    {
        type Value = ();

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("an array of BIMopen query rows")
        }

        fn visit_seq<A: SeqAccess<'de>>(
            mut self,
            mut rows: A,
        ) -> std::result::Result<(), A::Error> {
            while let Some(row) = rows.next_element::<T>()? {
                (self.0)(row).map_err(serde::de::Error::custom)?;
            }
            Ok(())
        }
    }

    let mut failure = None;
    let decoded = deserializer.deserialize_seq(Rows(
        |row| match take(row) {
            Ok(()) => Ok(()),
            Err(error) => {
                failure = Some(error);
                Err("invalid BIMopen scene row")
            }
        },
        std::marker::PhantomData,
    ));
    failure.map_or_else(|| decoded.map_err(|_| Error::Invalid(malformed)), Err)
}

fn include_bounds(bounds: &mut Option<Bounds3>, other: Bounds3) {
    extend_bounds(bounds.get_or_insert(other), other);
}

fn extend_bounds(bounds: &mut Bounds3, other: Bounds3) {
    for axis in 0..3 {
        bounds.min[axis] = bounds.min[axis].min(other.min[axis]);
        bounds.max[axis] = bounds.max[axis].max(other.max[axis]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bimv_core::adapter::{Clock, NeverCancelled, OperationLimits};
    use std::time::Duration;

    struct ClockFixture;
    impl Clock for ClockFixture {
        fn now(&self) -> Duration {
            Duration::ZERO
        }
    }

    const ELEMENTS: &[u8] = br#"[{"id":7,"uid":"01010101010101010101010101010101","category":"Walls","type":3,"level":null,"name":"Wall"}]"#;
    const PARTS: &[u8] = br#"[
        {"id":7,"category":"Walls","material":"Brick","color":[1,0,0,1],"tris":[0,0,0,1,0,0,0,1,0]},
        {"id":7,"category":"Walls","material":"Glass","color":[0,0,1,0.5],"tris":[0,0,2,1,0,2,0,1,2]}
    ]"#;

    #[test]
    fn plugin_capture_checks_framing_and_preserves_geometry() {
        let limits = SceneLimits::default();
        let mut capture = b"BIMVQ\0\x01\0".to_vec();
        capture.extend_from_slice(&(ELEMENTS.len() as u64).to_be_bytes());
        capture.extend_from_slice(&(PARTS.len() as u64).to_be_bytes());
        capture.extend_from_slice(ELEMENTS);
        capture.extend_from_slice(PARTS);
        let decode = |bytes: &[u8], limits| {
            let mut cx =
                OperationContext::new(OperationLimits::default(), &ClockFixture, &NeverCancelled)
                    .unwrap();
            HostSceneInput::from_plugin_capture(bytes, limits, &mut cx)
        };
        let scene = decode(&capture, limits).unwrap();
        assert_eq!(scene.capture_scope(), None);
        let mut named = capture.clone();
        named[6] = 2;
        named.splice(24..24, [0, 3, b'3', b' ', b'D']);
        let named_scene = decode(&named, limits).unwrap();
        assert_eq!(named_scene.capture_scope(), Some("3 D"));
        assert_eq!(named_scene.parts().len(), 2);
        let mut invalid_scope = named.clone();
        invalid_scope[26] = 0xff;
        assert!(decode(&invalid_scope, limits).is_err());
        assert!(decode(&named[..27], limits).is_err());
        assert!(
            decode(
                &named,
                SceneLimits {
                    max_scene_bytes: named.len() - 1,
                    ..limits
                }
            )
            .is_err()
        );
        assert_eq!(scene.parts().len(), 2);
        assert_eq!(scene.bounds().unwrap().max, [1.0, 1.0, 2.0]);
        assert!(decode(&capture[..capture.len() - 1], limits).is_err());
        let mut missing_padding = capture.clone();
        missing_padding[16..24].copy_from_slice(&(PARTS.len() as u64 + 1).to_be_bytes());
        assert!(decode(&missing_padding, limits).is_err());
        assert!(
            decode(
                &capture,
                SceneLimits {
                    max_scene_bytes: capture.len() - 1,
                    ..limits
                }
            )
            .is_err()
        );
        capture.push(0);
        assert!(decode(&capture, limits).is_err());
        capture[0] = 0;
        assert!(decode(&capture, limits).is_err());
    }

    #[test]
    fn joins_host_uid_and_preserves_every_material_part() {
        let mut cx =
            OperationContext::new(OperationLimits::default(), &ClockFixture, &NeverCancelled)
                .unwrap();
        let scene =
            HostSceneInput::from_plugin_queries(ELEMENTS, PARTS, SceneLimits::default(), &mut cx)
                .unwrap();
        let parts: Vec<_> = scene.parts().collect();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0].0.uid, ElementId::from_bytes([1; 16]));
        assert_eq!(parts[0].1.material, "Brick");
        assert_eq!(parts[1].0.uid, parts[0].0.uid);
        assert_eq!(parts[1].1.color, [0.0, 0.0, 1.0, 0.5]);
        assert_eq!(scene.bounds().unwrap().max, [1.0, 1.0, 2.0]);
    }

    #[test]
    fn encodes_multipart_geometry_and_presentation_in_neutral_wire() {
        use bimv_core::{
            ContentId, ProjectId,
            adapter::scene::{
                GeometryCoverage, IdentityCoverage, SCENE_PROTOCOL_VERSION, SceneCoverageDetails,
                SceneDescriptor, wire::verify_scene,
            },
        };
        let mut cx =
            OperationContext::new(OperationLimits::default(), &ClockFixture, &NeverCancelled)
                .unwrap();
        let limits = SceneLimits::default();
        let scene = HostSceneInput::from_plugin_queries(ELEMENTS, PARTS, limits, &mut cx).unwrap();
        let descriptor = SceneDescriptor {
            protocol_version: SCENE_PROTOCOL_VERSION,
            project: ProjectId::from_bytes([1; 16]),
            revision: ContentId::hash(b"retained revision"),
            adapter_declaration: ContentId::hash(b"adapter declaration"),
            scene_id: ContentId::hash(b"scene"),
            generator_id: "bimopen".into(),
            generator_version: "2027".into(),
            coordinate_system: "model".into(),
            units: "m".into(),
            geometry_scope: "Fixture 3D view".into(),
            bounds: Bounds3 {
                min: [0.0; 3],
                max: [0.0; 3],
            },
            object_count: 0,
            identity_coverage: IdentityCoverage::RepresentationOnly,
            geometry_coverage: GeometryCoverage::Complete,
        };
        let mut permanent = descriptor.clone();
        permanent.identity_coverage = IdentityCoverage::Permanent;
        let mut permanent_bytes = Vec::new();
        assert!(
            scene
                .write_wire_scene(
                    permanent.clone(),
                    SceneCoverageDetails::default(),
                    &mut permanent_bytes,
                    limits,
                    &mut cx,
                )
                .is_err()
        );
        assert!(permanent_bytes.is_empty());
        assert!(
            scene
                .write_wire_tiles(
                    permanent.clone(),
                    SceneCoverageDetails::default(),
                    limits,
                    |_, _| panic!("unbound identities must not emit a tile"),
                    &mut cx,
                )
                .is_err()
        );
        let build = |cx: &mut OperationContext<'_>| {
            HostSceneInput::from_plugin_queries(ELEMENTS, PARTS, limits, cx).unwrap()
        };
        assert!(
            build(&mut cx)
                .with_permanent_element_ids(&BTreeMap::new(), &mut cx)
                .is_err()
        );
        assert!(
            build(&mut cx)
                .with_permanent_element_ids(
                    &BTreeMap::from([(7, ElementId::from_bytes([0; 16]))]),
                    &mut cx,
                )
                .is_err()
        );
        let id = ElementId::from_bytes([9; 16]);
        let bound = build(&mut cx)
            .with_permanent_element_ids(&BTreeMap::from([(7, id)]), &mut cx)
            .unwrap();
        assert!(bound.parts().all(|(element, _)| element.uid == id));
        let (bound_descriptor, _) = bound
            .write_wire_scene(
                permanent,
                SceneCoverageDetails::default(),
                &mut permanent_bytes,
                limits,
                &mut cx,
            )
            .unwrap();
        assert_eq!(
            bound_descriptor.identity_coverage,
            IdentityCoverage::Permanent
        );
        let decimal_mesh = br#"[{"id":7,"category":"Walls","material":"Brick",
            "color":[1,0,0,1],"tris":[1.123456,0,0,2,0,0,1.123456,1,0]}]"#;
        let decimal_scene =
            HostSceneInput::from_plugin_queries(ELEMENTS, decimal_mesh, limits, &mut cx).unwrap();
        let mut decimal_wire = Vec::new();
        let (original, _) = decimal_scene
            .write_wire_scene(
                descriptor.clone(),
                SceneCoverageDetails::default(),
                &mut decimal_wire,
                limits,
                &mut cx,
            )
            .unwrap();
        let (verified, _) = verify_scene(&decimal_wire, limits, &mut cx).unwrap();
        assert_eq!(original.bounds.min[0], f64::from(1.123456_f32));
        assert_eq!(
            original.bounds.min[0].to_bits(),
            verified.bounds.min[0].to_bits()
        );

        let mut bytes = Vec::new();
        let (actual, report) = scene
            .write_wire_scene(
                descriptor.clone(),
                SceneCoverageDetails::default(),
                &mut bytes,
                limits,
                &mut cx,
            )
            .unwrap();
        assert_eq!(
            actual.identity_coverage,
            IdentityCoverage::RepresentationOnly
        );
        assert_eq!(&bytes[..6], b"GBSC\x00\x03");
        let element_key = br#""element_key":"01010101010101010101010101010101""#;
        assert_eq!(
            bytes
                .windows(element_key.len())
                .filter(|window| *window == element_key)
                .count(),
            2
        );
        assert_eq!(actual.coordinate_system, "right-handed-y-up");
        assert_eq!(actual.bounds.min, [0.0, 0.0, -1.0]);
        assert_eq!(actual.bounds.max, [1.0, 2.0, 0.0]);
        assert_eq!(report.scene.objects, 2);
        assert_eq!(report.scene.vertices, 6);
        assert_eq!(report.scene.indices, 6);
        assert_eq!(
            verify_scene(&bytes, limits, &mut cx).unwrap(),
            (actual, report)
        );
        for text in [
            b"Brick".as_slice(),
            b"Glass".as_slice(),
            b"01010101010101010101010101010101".as_slice(),
        ] {
            assert!(bytes.windows(text.len()).any(|window| window == text));
        }

        for (min, max, expected) in [
            ([0.0, 0.0, 0.0], [1.0, 1.0, 0.5], 2),
            ([5.0, 5.0, 5.0], [6.0, 6.0, 6.0], 0),
        ] {
            let mut chunk = Vec::new();
            let (regional, report) = scene
                .write_wire_region(
                    descriptor.clone(),
                    SceneCoverageDetails::default(),
                    Bounds3 { min, max },
                    &mut chunk,
                    limits,
                    &mut cx,
                )
                .unwrap();
            assert_eq!(regional.geometry_coverage, GeometryCoverage::Partial);
            assert_eq!(regional.object_count, expected);
            assert_eq!(report.scene.objects, expected);
            assert_eq!(
                verify_scene(&chunk, limits, &mut cx).unwrap(),
                (regional, report)
            );
        }
        let mut elements: Vec<serde_json::Value> = serde_json::from_slice(ELEMENTS).unwrap();
        elements.push(serde_json::json!({
            "id": 8, "uid":"02020202020202020202020202020202",
            "category":"Walls", "name":"Separate wall"
        }));
        let mut parts: Vec<serde_json::Value> = serde_json::from_slice(PARTS).unwrap();
        parts.push(serde_json::json!({
            "id":8, "category":"Walls", "material":"Brick",
            "color":[1,0,0,1], "tris":[3,0,0,4,0,0,3,1,0]
        }));
        parts.swap(1, 2);
        let divided = HostSceneInput::from_plugin_queries(
            &serde_json::to_vec(&elements).unwrap(),
            &serde_json::to_vec(&parts).unwrap(),
            limits,
            &mut cx,
        )
        .unwrap();
        let tile_limits = SceneLimits {
            max_objects: 2,
            ..limits
        };
        let mut render_tiles = || {
            let mut chunks = Vec::new();
            assert_eq!(
                divided
                    .write_wire_tiles(
                        descriptor.clone(),
                        SceneCoverageDetails::default(),
                        tile_limits,
                        |chunk, report| {
                            chunks.push((chunk, report));
                            Ok(())
                        },
                        &mut cx,
                    )
                    .unwrap(),
                2
            );
            chunks
        };
        let chunks = render_tiles();
        assert_eq!(chunks, render_tiles());
        for (index, ((chunk, report), expected)) in chunks.iter().zip([2, 1]).enumerate() {
            assert_eq!(report.scene.objects, expected);
            assert_eq!(
                verify_scene(chunk, tile_limits, &mut cx).unwrap().1,
                *report
            );
            let uid = if index == 0 {
                br#""element_key":"01010101010101010101010101010101""#
            } else {
                br#""element_key":"02020202020202020202020202020202""#
            };
            assert_eq!(
                chunk
                    .windows(uid.len())
                    .filter(|window| *window == uid)
                    .count(),
                expected
            );
        }

        let staging_before = cx.work().staging_bytes;
        assert!(
            divided
                .write_wire_tiles(
                    descriptor.clone(),
                    SceneCoverageDetails::default(),
                    tile_limits,
                    |_, _| Err(bimv_core::Error::Invalid("producer interrupted".into())),
                    &mut cx,
                )
                .is_err()
        );
        assert_eq!(cx.work().staging_bytes, staging_before);

        #[cfg(all(feature = "native", not(target_family = "wasm")))]
        {
            let inbox = tempfile::tempdir().unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(inbox.path(), std::fs::Permissions::from_mode(0o700))
                    .unwrap();
            }
            let region = Bounds3 {
                min: [0.; 3],
                max: [1.; 3],
            };
            let mut stage = || {
                scene.stage_wire_region(
                    descriptor.clone(),
                    SceneCoverageDetails::default(),
                    region,
                    inbox.path(),
                    limits,
                    &mut cx,
                )
            };
            let (digest, staged) = stage().unwrap();
            assert_eq!(staged.scene.objects, 2);
            let path = inbox.path().join(format!("{digest}.gbsc"));
            assert_eq!(ContentId::hash(&std::fs::read(&path).unwrap()), digest);
            assert_eq!(stage().unwrap(), (digest, staged));
            std::fs::write(&path, b"wrong bytes").unwrap();
            assert!(stage().is_err());
            assert_eq!(std::fs::read(&path).unwrap(), b"wrong bytes");
            assert_eq!(std::fs::read_dir(inbox.path()).unwrap().count(), 1);
        }
    }

    #[test]
    fn streamed_queries_match_slice_input_and_enforce_shared_limits() {
        let limits = SceneLimits {
            max_scene_bytes: ELEMENTS.len() + PARTS.len(),
            ..SceneLimits::default()
        };
        let mut cx =
            OperationContext::new(OperationLimits::default(), &ClockFixture, &NeverCancelled)
                .unwrap();
        let buffered =
            HostSceneInput::from_plugin_queries(ELEMENTS, PARTS, limits, &mut cx).unwrap();
        let streamed =
            HostSceneInput::from_plugin_readers(ELEMENTS, PARTS, limits, &mut cx).unwrap();
        assert_eq!(streamed.bounds(), buffered.bounds());
        assert_eq!(streamed.parts().len(), buffered.parts().len());
        for ((element, part), (other, other_part)) in streamed.parts().zip(buffered.parts()) {
            assert_eq!(element.uid, other.uid);
            assert_eq!(part.tris, other_part.tris);
            assert_eq!(part.material, other_part.material);
        }
        let trailing = [PARTS, b" "].concat();
        assert!(matches!(
            HostSceneInput::from_plugin_readers(ELEMENTS, trailing.as_slice(), limits, &mut cx),
            Err(Error::Limit("scene query input bytes"))
        ));
        let trailing = [PARTS, b"[]"].concat();
        assert!(matches!(
            HostSceneInput::from_plugin_readers(
                ELEMENTS,
                trailing.as_slice(),
                SceneLimits::default(),
                &mut cx,
            ),
            Err(Error::Invalid(_))
        ));
        assert!(matches!(
            HostSceneInput::from_plugin_readers(
                ELEMENTS,
                PARTS,
                SceneLimits {
                    max_objects: 1,
                    ..limits
                },
                &mut cx,
            ),
            Err(Error::Limit("scene query row count"))
        ));
    }

    #[test]
    fn refuses_unmapped_parts_and_aggregate_geometry_over_limit() {
        let mut cx =
            OperationContext::new(OperationLimits::default(), &ClockFixture, &NeverCancelled)
                .unwrap();
        assert!(matches!(
            HostSceneInput::from_plugin_queries(b"[]", PARTS, SceneLimits::default(), &mut cx),
            Err(Error::Invalid(_))
        ));
        let limits = SceneLimits {
            max_total_vertices: 5,
            ..SceneLimits::default()
        };
        assert!(matches!(
            HostSceneInput::from_plugin_queries(ELEMENTS, PARTS, limits, &mut cx),
            Err(Error::Limit(_))
        ));
    }
}
