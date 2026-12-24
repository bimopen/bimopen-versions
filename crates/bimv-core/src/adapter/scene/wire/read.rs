// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Validate a complete detached scene before it is made available to a client.

use super::{
    COMPLETE_PAYLOAD_BYTES, FRAME_COMPLETE, FRAME_COVERAGE_DETAILS, FRAME_DESCRIPTOR,
    FRAME_HEADER_BYTES, FRAME_OBJECT, FRAME_OBJECT_DETAILS, HEADER_BYTES, MAX_DESCRIPTOR_BYTES,
    MAX_PRESENTATION_BYTES, MAX_TOTAL_PRESENTATION_BYTES, OBJECT_METADATA_BYTES,
    SCENE_WIRE_GROUPED_VERSION, SCENE_WIRE_MAGIC, SCENE_WIRE_PRESENTATION_VERSION,
    SCENE_WIRE_VERSION, SceneDescriptor, SceneLimits, SceneObjectRef, SceneSink, SceneWireReport,
};
use crate::adapter::{
    OperationContext,
    scene::{CheckedSceneSink, GeometryCoverage, SceneCoverageDetails, SceneObjectDetails},
};
use crate::{Error, Result};

struct Discard;

impl SceneSink for Discard {
    fn object(&mut self, _: SceneObjectRef<'_>, _: &mut OperationContext<'_>) -> Result<()> {
        Ok(())
    }
}

/// Check framing, limits, geometry, uniqueness and the exact completion
/// counters. The caller must separately match the returned descriptor to
/// its expected project, revision and adapter declaration.
pub fn verify_scene(
    bytes: &[u8],
    limits: SceneLimits,
    cx: &mut OperationContext<'_>,
) -> Result<(SceneDescriptor, SceneWireReport)> {
    if bytes.len() > limits.max_scene_bytes {
        return Err(Error::Limit("scene wire bytes"));
    }
    cx.charge_input(bytes.len())?;
    let mut remaining = bytes;
    let header = take(&mut remaining, HEADER_BYTES)?;
    let version = u16::from_be_bytes(header[4..].try_into().expect("fixed wire version"));
    if header[..4] != SCENE_WIRE_MAGIC
        || !matches!(
            version,
            SCENE_WIRE_VERSION | SCENE_WIRE_PRESENTATION_VERSION | SCENE_WIRE_GROUPED_VERSION
        )
    {
        return Err(invalid("unsupported scene wire header"));
    }
    let (kind, frame) = next_frame(&mut remaining, cx)?;
    if kind != FRAME_DESCRIPTOR {
        return Err(invalid("missing scene descriptor"));
    }
    if frame.len() > MAX_DESCRIPTOR_BYTES {
        return Err(Error::Limit("scene descriptor wire bytes"));
    }
    let descriptor: SceneDescriptor = serde_json::from_slice(frame)
        .map_err(|error| invalid(&format!("scene descriptor decoding: {error}")))?;
    let mut budget = (version != SCENE_WIRE_VERSION).then_some(MAX_TOTAL_PRESENTATION_BYTES);
    if let Some(remaining_bytes) = &mut budget {
        let (kind, frame) = next_frame(&mut remaining, cx)?;
        if kind != FRAME_COVERAGE_DETAILS {
            return Err(invalid("scene coverage details are missing"));
        }
        let details: SceneCoverageDetails = presentation(frame, remaining_bytes, cx)?;
        details.validate()?;
        if descriptor.geometry_coverage != GeometryCoverage::Complete
            && details.omissions.is_empty()
        {
            return Err(invalid("incomplete scene needs a coverage explanation"));
        }
    }
    let mut checked = CheckedSceneSink::from_descriptor(Discard, limits, &descriptor, cx)?;
    let result = read_objects(
        &mut remaining,
        &mut checked,
        limits,
        budget,
        version == SCENE_WIRE_GROUPED_VERSION,
        cx,
    );
    if let Err(error) = result {
        checked.abort(cx)?;
        return Err(error);
    }
    let scene = checked.work();
    checked.finish(cx)?;
    Ok((
        descriptor,
        SceneWireReport {
            scene,
            wire_bytes: bytes.len(),
        },
    ))
}

fn read_objects(
    remaining: &mut &[u8],
    checked: &mut CheckedSceneSink<Discard>,
    limits: SceneLimits,
    mut budget: Option<usize>,
    grouped: bool,
    cx: &mut OperationContext<'_>,
) -> Result<()> {
    loop {
        let (kind, frame) = next_frame(remaining, cx)?;
        match (kind, &mut budget) {
            (FRAME_OBJECT, None) => read_object(frame, checked, limits, cx)?,
            (FRAME_OBJECT_DETAILS, Some(remaining_bytes)) => {
                let details: SceneObjectDetails = presentation(frame, remaining_bytes, cx)?;
                details.validate(grouped)?;
                let (kind, mesh) = next_frame(remaining, cx)?;
                if kind != FRAME_OBJECT {
                    return Err(invalid("scene object details must precede an object"));
                }
                read_object(mesh, checked, limits, cx)?;
            }
            (FRAME_COMPLETE, _) => {
                if frame.len() != COMPLETE_PAYLOAD_BYTES || !remaining.is_empty() {
                    return Err(invalid("invalid final scene frame"));
                }
                let work = checked.work();
                for (bytes, count) in frame.as_chunks::<8>().0.iter().zip([
                    work.objects,
                    work.vertices,
                    work.indices,
                    work.bytes,
                ]) {
                    if u64::from_be_bytes(*bytes) != count as u64 {
                        return Err(invalid("scene completion counters differ"));
                    }
                }
                return Ok(());
            }
            _ => return Err(invalid("unknown or misplaced scene frame")),
        }
    }
}

fn presentation<T: serde::de::DeserializeOwned>(
    bytes: &[u8],
    remaining_bytes: &mut usize,
    cx: &mut OperationContext<'_>,
) -> Result<T> {
    if bytes.len() > MAX_PRESENTATION_BYTES {
        return Err(Error::Limit("scene presentation frame bytes"));
    }
    *remaining_bytes = remaining_bytes
        .checked_sub(bytes.len())
        .ok_or(Error::Limit("total scene presentation bytes"))?;
    cx.charge_work(bytes.len())?;
    serde_json::from_slice(bytes)
        .map_err(|error| invalid(&format!("scene presentation decoding: {error}")))
}

fn read_object(
    mut frame: &[u8],
    checked: &mut CheckedSceneSink<Discard>,
    limits: SceneLimits,
    cx: &mut OperationContext<'_>,
) -> Result<()> {
    let fields = take(&mut frame, OBJECT_METADATA_BYTES)?;
    let [key_len, label_len, vertices, indices] =
        [0, 4, 8, 12].map(|offset| count(&fields[offset..offset + 4]));
    let color = fields[16..20].try_into().expect("fixed color");
    let (key_len, label_len, vertices, indices) = (key_len?, label_len?, vertices?, indices?);
    let work = checked.work();
    if key_len > limits.max_object_key_bytes
        || label_len > limits.max_label_bytes
        || vertices > limits.max_vertices_per_object
        || indices > limits.max_indices_per_object
        || work.objects >= limits.max_objects
        || checked
            .expected_objects
            .is_some_and(|expected| work.objects >= expected)
        || vertices > limits.max_total_vertices.saturating_sub(work.vertices)
        || indices > limits.max_total_indices.saturating_sub(work.indices)
    {
        return Err(Error::Limit("scene object wire fields"));
    }
    let key = take(&mut frame, key_len)?;
    let label = std::str::from_utf8(take(&mut frame, label_len)?)
        .map_err(|_| invalid("invalid scene label encoding"))?;
    let vertex_data = take(
        &mut frame,
        vertices
            .checked_mul(12)
            .ok_or(Error::Limit("scene wire vertex bytes"))?,
    )?;
    let index_data = take(
        &mut frame,
        indices
            .checked_mul(4)
            .ok_or(Error::Limit("scene wire index bytes"))?,
    )?;
    if !frame.is_empty() {
        return Err(invalid("scene object frame has trailing bytes"));
    }

    let scratch = vertex_data
        .len()
        .checked_add(index_data.len())
        .ok_or(Error::Limit("scene wire geometry staging"))?;
    cx.charge_work(vertices.saturating_add(indices))?;
    cx.reserve_staging(scratch)?;
    let result = (|| {
        let mut points = Vec::new();
        points
            .try_reserve_exact(vertices)
            .map_err(|_| Error::Limit("scene vertex allocation"))?;
        for point in vertex_data.as_chunks::<12>().0 {
            points.push([0, 4, 8].map(|offset| {
                f32::from_le_bytes(
                    point[offset..offset + 4]
                        .try_into()
                        .expect("fixed coordinate"),
                )
            }));
        }
        let mut triangles = Vec::new();
        triangles
            .try_reserve_exact(indices)
            .map_err(|_| Error::Limit("scene index allocation"))?;
        triangles.extend(
            index_data
                .as_chunks::<4>()
                .0
                .iter()
                .copied()
                .map(u32::from_le_bytes),
        );
        checked.emit(
            SceneObjectRef {
                object_key: key,
                label,
                color_rgba: color,
                vertices: &points,
                indices: &triangles,
            },
            cx,
        )
    })();
    cx.release_staging(scratch)?;
    result
}

fn count(bytes: &[u8]) -> Result<usize> {
    usize::try_from(u32::from_be_bytes(bytes.try_into().expect("fixed count")))
        .map_err(|_| Error::Limit("scene wire field"))
}

fn next_frame<'a>(
    remaining: &mut &'a [u8],
    cx: &mut OperationContext<'_>,
) -> Result<(u8, &'a [u8])> {
    cx.charge_work(1)?;
    let header = take(remaining, FRAME_HEADER_BYTES)?;
    let size = count(&header[1..])?;
    Ok((header[0], take(remaining, size)?))
}

fn take<'a>(remaining: &mut &'a [u8], size: usize) -> Result<&'a [u8]> {
    let (used, rest) = remaining
        .split_at_checked(size)
        .ok_or_else(|| invalid("truncated scene frame"))?;
    *remaining = rest;
    Ok(used)
}

fn invalid(message: &str) -> Error {
    Error::Invalid(message.into())
}
