// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Deterministic element ownership for bounded spatial output.

use super::{
    HostSceneInput, include_bounds,
    wire::{details, write_parts},
};
use bimv_core::{
    Error, Result,
    adapter::{
        OperationContext,
        scene::{
            Bounds3, GeometryCoverage, SceneCoverageDetails, SceneDescriptor, SceneLimits,
            wire::SceneWireReport,
        },
    },
};
use std::collections::BTreeMap;

const MAX_BLOCKS: usize = 1024;

#[derive(Default)]
struct Size {
    parts: usize,
    vertices: usize,
    bytes: usize,
}

impl Size {
    fn add(&mut self, other: &Self) {
        self.parts = self.parts.saturating_add(other.parts);
        self.vertices = self.vertices.saturating_add(other.vertices);
        self.bytes = self.bytes.saturating_add(other.bytes);
    }

    fn fits(&self, limits: SceneLimits, overhead: usize) -> bool {
        self.parts <= limits.max_objects
            && self.vertices <= limits.max_total_vertices.min(limits.max_total_indices)
            && self.bytes <= limits.max_scene_bytes.saturating_sub(overhead)
    }
}

struct Entry {
    id: u64,
    bounds: Bounds3,
    parts: Vec<usize>,
    size: Size,
}

impl HostSceneInput {
    /// Emit independently readable v3 blocks of spatially nearby elements.
    /// Each element belongs to exactly one block, including all its parts.
    /// The caller must publish the resulting set only after this call succeeds.
    pub fn write_wire_tiles(
        &self,
        mut descriptor: SceneDescriptor,
        mut coverage: SceneCoverageDetails,
        mut limits: SceneLimits,
        mut emit: impl FnMut(Vec<u8>, SceneWireReport) -> Result<()>,
        cx: &mut OperationContext<'_>,
    ) -> Result<usize> {
        limits.max_objects = limits.max_objects.min(10_000);
        limits.max_scene_bytes = limits.max_scene_bytes.min(2 * 1024 * 1024);
        descriptor.geometry_coverage = GeometryCoverage::Partial;
        descriptor.coordinate_system = "right-handed-y-up".into();
        coverage
            .omissions
            .push("Elements assigned to other spatial blocks are omitted.".into());
        let descriptor_bytes = json_len(&descriptor)?;
        // Reserve room for changed bounds, the part count and fixed framing.
        let overhead = descriptor_bytes
            .saturating_add(json_len(&coverage)?)
            .saturating_add(512);
        let mut entries = BTreeMap::new();
        for (index, (element, part)) in self.parts().enumerate() {
            cx.charge_work(1)?;
            let entry = entries.entry(part.id).or_insert_with(|| Entry {
                id: part.id,
                bounds: self.element_bounds[&part.id],
                parts: Vec::new(),
                size: Size::default(),
            });
            let desc = details(element, part);
            let vertices = part.tris.len() / 3;
            entry.size.add(&Size {
                parts: 1,
                vertices,
                // Two frame headers, mesh metadata and the fixed-length part key.
                bytes: 50 + desc.name.len() + json_len(&desc)? + vertices * 16,
            });
            entry.parts.push(index);
        }
        let mut entries: Vec<_> = entries.into_values().collect();
        let mut tiles = Vec::new();
        if !entries.is_empty() {
            split(&mut entries, limits, overhead, &mut tiles, cx)?;
        }
        for (entries, bounds) in &tiles {
            let parts = entries.iter().flat_map(|entry| {
                entry
                    .parts
                    .iter()
                    .map(|&index| (&self.elements[&entry.id], &self.parts[index]))
            });
            let mut bytes = Vec::new();
            let (_, report) = write_parts(
                descriptor.clone(),
                coverage.clone(),
                *bounds,
                parts,
                &mut bytes,
                limits,
                cx,
            )?;
            emit(bytes, report)?;
        }
        Ok(tiles.len())
    }
}

fn json_len(value: &impl serde::Serialize) -> Result<usize> {
    serde_json::to_vec(value)
        .map(|bytes| bytes.len())
        .map_err(|error| Error::Invalid(format!("could not measure scene tile: {error}")))
}

fn split<'a>(
    entries: &'a mut [Entry],
    limits: SceneLimits,
    overhead: usize,
    tiles: &mut Vec<(&'a [Entry], Option<Bounds3>)>,
    cx: &mut OperationContext<'_>,
) -> Result<()> {
    cx.charge_work(entries.len())?;
    let mut total = Size::default();
    let mut bounds = None;
    let mut centers = None;
    for entry in &*entries {
        total.add(&entry.size);
        include_bounds(&mut bounds, entry.bounds);
        let center = std::array::from_fn(|axis| midpoint(entry, axis));
        include_bounds(
            &mut centers,
            Bounds3 {
                min: center,
                max: center,
            },
        );
    }
    if total.fits(limits, overhead) {
        if tiles.len() == MAX_BLOCKS {
            return Err(Error::Limit("scene tile count"));
        }
        tiles.push((entries, bounds));
        return Ok(());
    }
    if entries.len() == 1 {
        return Err(Error::Limit(
            "a BIMopen element does not fit in one scene tile",
        ));
    }
    let centers = centers.expect("nonempty partition");
    let axis = (0..3)
        .max_by(|&a, &b| {
            (centers.max[a] - centers.min[a]).total_cmp(&(centers.max[b] - centers.min[b]))
        })
        .expect("three spatial axes");
    let middle = entries.len() / 2;
    entries.select_nth_unstable_by(middle, |a, b| {
        midpoint(a, axis)
            .total_cmp(&midpoint(b, axis))
            .then_with(|| a.id.cmp(&b.id))
    });
    let (left, right) = entries.split_at_mut(middle);
    split(left, limits, overhead, tiles, cx)?;
    split(right, limits, overhead, tiles, cx)
}

fn midpoint(entry: &Entry, axis: usize) -> f64 {
    entry.bounds.min[axis] / 2.0 + entry.bounds.max[axis] / 2.0
}
