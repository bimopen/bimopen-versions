// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Deterministic element ownership for bounded spatial output.

use super::{
    HostElement, HostSceneInput, include_bounds,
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
use std::mem::size_of;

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

struct Entry<'a> {
    element: &'a HostElement,
    bounds: &'a Bounds3,
    start: usize,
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
        emit: impl FnMut(Vec<u8>, SceneWireReport) -> Result<()>,
        cx: &mut OperationContext<'_>,
    ) -> Result<usize> {
        self.check_identity_coverage(descriptor.identity_coverage)?;
        limits.max_objects = limits.max_objects.min(10_000);
        limits.max_scene_bytes = limits.max_scene_bytes.min(2 * 1024 * 1024);
        descriptor.geometry_coverage = GeometryCoverage::Partial;
        descriptor.coordinate_system = "right-handed-y-up".into();
        coverage
            .omissions
            .push("Elements assigned to other spatial blocks are omitted.".into());
        let elements = self.element_bounds.len();
        let staging = self
            .parts
            .len()
            .checked_mul(size_of::<usize>())
            .and_then(|bytes| bytes.checked_add(elements.checked_mul(size_of::<Entry<'_>>())?))
            .and_then(|bytes| {
                bytes.checked_add(elements.min(MAX_BLOCKS) * size_of::<Tile<'_, '_>>())
            })
            .ok_or(Error::Limit("scene partition staging bytes"))?;
        cx.reserve_staging(staging)?;
        let result = self.emit_tiles(descriptor, coverage, limits, emit, cx);
        cx.release_staging(staging)?;
        result
    }

    fn emit_tiles(
        &self,
        descriptor: SceneDescriptor,
        coverage: SceneCoverageDetails,
        limits: SceneLimits,
        mut emit: impl FnMut(Vec<u8>, SceneWireReport) -> Result<()>,
        cx: &mut OperationContext<'_>,
    ) -> Result<usize> {
        let descriptor_bytes = json_len(&descriptor)?;
        // Reserve room for changed bounds, the part count and fixed framing.
        let overhead = descriptor_bytes
            .saturating_add(json_len(&coverage)?)
            .saturating_add(512);
        let mut order = Vec::new();
        order
            .try_reserve_exact(self.parts.len())
            .map_err(|_| Error::Limit("scene part order allocation"))?;
        order.extend(0..self.parts.len());
        cx.charge_work(
            order
                .len()
                .saturating_mul(order.len().checked_ilog2().unwrap_or(0) as usize + 1),
        )?;
        order.sort_unstable_by_key(|&index| (self.parts[index].id, index));

        let mut entries = Vec::new();
        entries
            .try_reserve_exact(self.element_bounds.len())
            .map_err(|_| Error::Limit("scene element partition allocation"))?;
        let mut start = 0;
        for indices in order.chunk_by(|&a, &b| self.parts[a].id == self.parts[b].id) {
            let id = self.parts[indices[0]].id;
            let element = &self.elements[&id];
            let mut size = Size::default();
            for &index in indices {
                cx.charge_work(1)?;
                let desc = details(element, &self.parts[index]);
                let vertices = self.parts[index].tris.len() / 3;
                size.add(&Size {
                    parts: 1,
                    vertices,
                    // Two frame headers, mesh metadata and the fixed-length part key.
                    bytes: 50 + desc.name.len() + json_len(&desc)? + vertices * 16,
                });
            }
            entries.push(Entry {
                element,
                bounds: &self.element_bounds[&id],
                start,
                size,
            });
            start += indices.len();
        }

        let mut tiles = Vec::new();
        tiles
            .try_reserve_exact(entries.len().min(MAX_BLOCKS))
            .map_err(|_| Error::Limit("scene tile partition allocation"))?;
        if !entries.is_empty() {
            split(&mut entries, limits, overhead, &mut tiles, cx)?;
        }
        for (entries, bounds) in &tiles {
            let parts = entries.iter().flat_map(|entry| {
                order[entry.start..entry.start + entry.size.parts]
                    .iter()
                    .map(|&index| (entry.element, &self.parts[index]))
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

type Tile<'a, 'scene> = (&'a [Entry<'scene>], Option<Bounds3>);

fn split<'a, 'scene>(
    entries: &'a mut [Entry<'scene>],
    limits: SceneLimits,
    overhead: usize,
    tiles: &mut Vec<Tile<'a, 'scene>>,
    cx: &mut OperationContext<'_>,
) -> Result<()> {
    cx.charge_work(entries.len())?;
    let mut total = Size::default();
    let mut bounds = None;
    let mut centers = None;
    for entry in &*entries {
        total.add(&entry.size);
        include_bounds(&mut bounds, *entry.bounds);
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
            .then_with(|| a.element.id.cmp(&b.element.id))
    });
    let (left, right) = entries.split_at_mut(middle);
    split(left, limits, overhead, tiles, cx)?;
    split(right, limits, overhead, tiles, cx)
}

fn midpoint(entry: &Entry<'_>, axis: usize) -> f64 {
    entry.bounds.min[axis] / 2.0 + entry.bounds.max[axis] / 2.0
}
