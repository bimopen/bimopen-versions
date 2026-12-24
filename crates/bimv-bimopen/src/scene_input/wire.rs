// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use super::{HostElement, HostPart, HostSceneInput, include_bounds};
use bimv_core::{
    ContentId, Error, ProjectId, Result,
    adapter::{
        OperationContext,
        scene::{
            Bounds3, GeometryCoverage, SceneCoverageDetails, SceneDescriptor, SceneLimits,
            SceneMaterial, SceneObjectDetails, SceneObjectRef, ScenePresentation, SceneProperty,
            SceneProvider, SceneSink,
            wire::{SceneWireReport, write_scene_with_presentation},
        },
    },
};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
};

struct EncodedPart<'a> {
    mesh: &'a HostPart,
    details: SceneObjectDetails,
}

struct WireScene<'a> {
    descriptor: SceneDescriptor,
    coverage: SceneCoverageDetails,
    meshes: BTreeMap<Vec<u8>, EncodedPart<'a>>,
}

impl HostSceneInput {
    /// Write scene wire version 3 from checked host geometry. Mesh ordinals
    /// identify parts within this scene. Cross-revision identities require
    /// a host mapping attached with `with_permanent_element_ids`.
    /// The caller supplies the exact retained revision and view scope and must
    /// discard partial output on failure.
    pub fn write_wire_scene(
        &self,
        descriptor: SceneDescriptor,
        coverage: SceneCoverageDetails,
        writer: impl Write,
        limits: SceneLimits,
        cx: &mut OperationContext<'_>,
    ) -> Result<(SceneDescriptor, SceneWireReport)> {
        self.write_scoped(descriptor, coverage, None, writer, limits, cx)
    }

    /// Write every part of each element whose bounds intersect a closed region
    /// in host model metres (Z up). Bounds describe the emitted geometry.
    /// Regions may overlap and their shared meshes retain the same keys.
    pub fn write_wire_region(
        &self,
        descriptor: SceneDescriptor,
        coverage: SceneCoverageDetails,
        region: Bounds3,
        writer: impl Write,
        limits: SceneLimits,
        cx: &mut OperationContext<'_>,
    ) -> Result<(SceneDescriptor, SceneWireReport)> {
        region.validate()?;
        self.write_scoped(descriptor, coverage, Some(region), writer, limits, cx)
    }

    fn write_scoped(
        &self,
        mut descriptor: SceneDescriptor,
        mut coverage: SceneCoverageDetails,
        region: Option<Bounds3>,
        writer: impl Write,
        limits: SceneLimits,
        cx: &mut OperationContext<'_>,
    ) -> Result<(SceneDescriptor, SceneWireReport)> {
        self.check_identity_coverage(descriptor.identity_coverage)?;
        let mut selected = BTreeSet::new();
        let mut bounds = self.bounds;
        if let Some(region) = region {
            cx.charge_work(self.parts.len())?;
            bounds = None;
            descriptor.geometry_coverage = GeometryCoverage::Partial;
            coverage
                .omissions
                .push("Elements outside the requested spatial region are omitted.".into());
            for (&id, &element) in &self.element_bounds {
                cx.charge_work(1)?;
                if (0..3).all(|axis| {
                    element.min[axis] <= region.max[axis] && region.min[axis] <= element.max[axis]
                }) {
                    selected.insert(id);
                    include_bounds(&mut bounds, element);
                }
            }
        }
        let parts = self
            .parts()
            .filter(|(_, part)| region.is_none() || selected.contains(&part.id));
        write_parts(
            descriptor,
            coverage,
            bounds.or(region),
            parts,
            writer,
            limits,
            cx,
        )
    }
}

pub(super) fn write_parts<'a>(
    mut descriptor: SceneDescriptor,
    coverage: SceneCoverageDetails,
    bounds: Option<Bounds3>,
    parts: impl Iterator<Item = (&'a HostElement, &'a HostPart)>,
    writer: impl Write,
    limits: SceneLimits,
    cx: &mut OperationContext<'_>,
) -> Result<(SceneDescriptor, SceneWireReport)> {
    descriptor.coordinate_system = "right-handed-y-up".into();
    if let Some(bounds) = bounds {
        descriptor.bounds.min = [bounds.min[0], bounds.min[2], -bounds.max[1]];
        descriptor.bounds.max = [bounds.max[0], bounds.max[2], -bounds.min[1]];
    }
    let mut seen = BTreeMap::<_, u32>::new();
    let mut meshes = BTreeMap::new();
    for (element, part) in parts {
        cx.charge_work(1)?;
        if meshes.len() >= limits.max_objects {
            return Err(Error::Limit("scene object count"));
        }
        let ordinal = seen.entry(part.id).or_default();
        let mut key = Vec::with_capacity(20);
        key.extend_from_slice(element.uid.as_bytes());
        key.extend_from_slice(&ordinal.to_be_bytes());
        *ordinal = ordinal
            .checked_add(1)
            .ok_or(Error::Limit("scene part count"))?;
        meshes.insert(
            key,
            EncodedPart {
                mesh: part,
                details: details(element, part),
            },
        );
    }
    descriptor.object_count = meshes.len();
    let (project, revision) = (descriptor.project, descriptor.revision);
    let source = WireScene {
        descriptor,
        coverage,
        meshes,
    };
    write_scene_with_presentation(&source, project, revision, writer, limits, &source, cx)
}

pub(super) fn details(element: &HostElement, part: &HostPart) -> SceneObjectDetails {
    let name = if element.name.trim().is_empty() {
        format!("Element {}", element.id)
    } else {
        element.name.clone()
    };
    let category = if !element.category.trim().is_empty() {
        element.category.clone()
    } else if !part.category.trim().is_empty() {
        part.category.clone()
    } else {
        "Uncategorized".into()
    };
    let mut properties = vec![SceneProperty {
        name: "Element UID".into(),
        value: element.uid.to_string(),
    }];
    for (name, id) in [("Type ID", element.type_id), ("Level ID", element.level)] {
        if let Some(id) = id {
            properties.push(SceneProperty {
                name: name.into(),
                value: id.to_string(),
            });
        }
    }
    SceneObjectDetails {
        element_key: Some(element.uid.to_string()),
        category,
        name,
        type_name: None,
        properties,
        material: (!part.material.trim().is_empty()).then(|| SceneMaterial {
            name: Some(part.material.clone()),
            roughness: 1.0,
            metallic: 0.0,
        }),
    }
}

fn display_color(linear: [f32; 4]) -> [u8; 4] {
    let mut result = [0; 4];
    for (destination, channel) in result.iter_mut().take(3).zip(linear) {
        let srgb = if channel <= 0.003_130_8 {
            12.92 * channel
        } else {
            1.055 * channel.powf(1.0 / 2.4) - 0.055
        };
        *destination = (srgb * 255.0).round() as u8;
    }
    result[3] = (linear[3] * 255.0).round() as u8;
    result
}

impl SceneProvider for WireScene<'_> {
    fn describe_scene(
        &self,
        project: ProjectId,
        revision: ContentId,
        _: &mut OperationContext<'_>,
    ) -> Result<SceneDescriptor> {
        if (project, revision) != (self.descriptor.project, self.descriptor.revision) {
            return Err(Error::Invalid(
                "BIMopen scene requested for another revision".into(),
            ));
        }
        Ok(self.descriptor.clone())
    }

    fn stream_scene(
        &self,
        _: &SceneDescriptor,
        sink: &mut dyn SceneSink,
        cx: &mut OperationContext<'_>,
    ) -> Result<()> {
        for (key, part) in &self.meshes {
            let vertices = part.mesh.tris.as_chunks::<3>().0;
            let count =
                u32::try_from(vertices.len()).map_err(|_| Error::Limit("scene part indices"))?;
            let temporary = vertices
                .len()
                .checked_mul(std::mem::size_of::<u32>() + std::mem::size_of::<[f32; 3]>())
                .ok_or(Error::Limit("scene part index bytes"))?;
            cx.reserve_staging(temporary)?;
            let result = (|| {
                let mut indices = Vec::new();
                indices
                    .try_reserve_exact(vertices.len())
                    .map_err(|_| Error::Limit("scene part indices allocation"))?;
                indices.extend(0..count);
                let mut display_vertices = Vec::new();
                display_vertices
                    .try_reserve_exact(vertices.len())
                    .map_err(|_| Error::Limit("scene part display vertices allocation"))?;
                display_vertices.extend(vertices.iter().map(|&[x, y, z]| [x, z, -y]));
                sink.object(
                    SceneObjectRef {
                        object_key: key,
                        label: &part.details.name,
                        color_rgba: display_color(part.mesh.color),
                        vertices: &display_vertices,
                        indices: &indices,
                    },
                    cx,
                )
            })();
            cx.release_staging(temporary)?;
            result?;
        }
        Ok(())
    }
}

impl ScenePresentation for WireScene<'_> {
    fn groups_meshes_by_element(&self) -> bool {
        true
    }

    fn coverage(&self) -> &SceneCoverageDetails {
        &self.coverage
    }

    fn object_details(&self, object_key: &[u8]) -> Result<&SceneObjectDetails> {
        self.meshes
            .get(object_key)
            .map(|part| &part.details)
            .ok_or_else(|| Error::Invalid("missing BIMopen scene part presentation".into()))
    }
}
