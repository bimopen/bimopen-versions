// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Bounded, read-only presentation scenes. Scene data is derived output, never
//! persisted model state, merge input, or semantic-validation evidence.

use super::OperationContext;
use crate::{ContentId, Error, ProjectId, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub const SCENE_PROTOCOL_VERSION: u16 = 1;
mod presentation;
pub use presentation::{
    MAX_PRESENTATION_BYTES, MAX_TOTAL_PRESENTATION_BYTES, SceneCoverageDetails, SceneMaterial,
    SceneObjectDetails, ScenePresentation, SceneProperty,
};
pub mod wire;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IdentityCoverage {
    Permanent,
    LineageScoped,
    RepresentationOnly,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GeometryCoverage {
    Complete,
    Partial,
    BoundsOnly,
    Unavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
pub struct Bounds3 {
    pub min: [f64; 3],
    pub max: [f64; 3],
}

impl Bounds3 {
    pub fn validate(self) -> Result<()> {
        for axis in 0..3 {
            if !self.min[axis].is_finite()
                || !self.max[axis].is_finite()
                || self.min[axis] > self.max[axis]
            {
                return Err(Error::Invalid("invalid scene bounds".into()));
            }
        }
        Ok(())
    }
}

/// Identifies the exact source and presentation pipeline for one derived scene.
/// A matching label or generator version does not prove semantic validity.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SceneDescriptor {
    pub protocol_version: u16,
    pub project: ProjectId,
    pub revision: ContentId,
    pub adapter_declaration: ContentId,
    /// Adapter-owned scene/cache identifier; not a verified content hash.
    pub scene_id: ContentId,
    pub generator_id: String,
    pub generator_version: String,
    pub coordinate_system: String,
    pub units: String,
    /// Scope to which `geometry_coverage` applies, such as a whole model or a
    /// named view. `Complete` never means more than this declared scope.
    pub geometry_scope: String,
    pub bounds: Bounds3,
    pub object_count: usize,
    pub identity_coverage: IdentityCoverage,
    pub geometry_coverage: GeometryCoverage,
}

impl SceneDescriptor {
    pub fn validate(&self, limits: SceneLimits, cx: &mut OperationContext<'_>) -> Result<()> {
        cx.check()?;
        if self.protocol_version != SCENE_PROTOCOL_VERSION {
            return Err(Error::Invalid("unsupported scene protocol version".into()));
        }
        for value in [
            &self.generator_id,
            &self.generator_version,
            &self.coordinate_system,
            &self.units,
            &self.geometry_scope,
        ] {
            if value.is_empty() || value.as_bytes().contains(&0) {
                return Err(Error::Invalid("invalid scene descriptor text".into()));
            }
            cx.charge_metadata(value.len())?;
        }
        if self.object_count > limits.max_objects {
            return Err(Error::Limit("scene object count"));
        }
        self.bounds.validate()?;
        cx.charge_work(1)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SceneLimits {
    pub max_objects: usize,
    pub max_vertices_per_object: usize,
    pub max_indices_per_object: usize,
    pub max_total_vertices: usize,
    pub max_total_indices: usize,
    pub max_object_key_bytes: usize,
    pub max_label_bytes: usize,
    pub max_scene_bytes: usize,
}

impl Default for SceneLimits {
    fn default() -> Self {
        Self {
            max_objects: 100_000,
            max_vertices_per_object: 2_000_000,
            max_indices_per_object: 6_000_000,
            max_total_vertices: 10_000_000,
            max_total_indices: 30_000_000,
            max_object_key_bytes: 4096,
            max_label_bytes: 1024,
            max_scene_bytes: 512 * 1024 * 1024,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SceneWork {
    pub objects: usize,
    pub vertices: usize,
    pub indices: usize,
    pub bytes: usize,
}

/// One renderable object. Every callback is one complete mesh for one object;
/// providers split large models across callbacks instead of retaining a full
/// scene in the core. `object_key` is adapter-owned and is not assumed stable.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct SceneObjectRef<'a> {
    pub object_key: &'a [u8],
    pub label: &'a str,
    pub color_rgba: [u8; 4],
    pub vertices: &'a [[f32; 3]],
    pub indices: &'a [u32],
}

/// A sink must keep objects provisional until its enclosing `read_scene`
/// operation succeeds; later provider errors invalidate the partial scene.
pub trait SceneSink {
    fn object(&mut self, object: SceneObjectRef<'_>, cx: &mut OperationContext<'_>) -> Result<()>;
}

/// A format host provides scene metadata for one exact revision and streams
/// one renderable object at a time. Implementations must not substitute a live
/// model for the requested retained revision.
pub trait SceneProvider {
    fn describe_scene(
        &self,
        project: ProjectId,
        revision: ContentId,
        cx: &mut OperationContext<'_>,
    ) -> Result<SceneDescriptor>;

    fn stream_scene(
        &self,
        descriptor: &SceneDescriptor,
        sink: &mut dyn SceneSink,
        cx: &mut OperationContext<'_>,
    ) -> Result<()>;
}

/// Obtain a scene only when its descriptor names the exact requested project
/// and revision. The returned sink is available only after a complete bounded
/// stream; sink implementations must discard provisional output on failure.
/// The scene remains presentation data, not a model validation result.
pub fn read_scene<P: SceneProvider, S: SceneSink>(
    provider: &P,
    project: ProjectId,
    revision: ContentId,
    limits: SceneLimits,
    sink: S,
    cx: &mut OperationContext<'_>,
) -> Result<(SceneDescriptor, S)> {
    let scope = cx.scope();
    let descriptor_result = provider.describe_scene(project, revision, cx);
    if !cx.same_scope(&scope) {
        return Err(Error::Invalid(
            "scene descriptor callback replaced its context".into(),
        ));
    }
    let descriptor = descriptor_result?;
    if descriptor.project != project || descriptor.revision != revision {
        return Err(Error::Invalid(
            "scene descriptor names another revision".into(),
        ));
    }
    let sink = stream_checked_scene(provider, &descriptor, limits, sink, cx)?;
    Ok((descriptor, sink))
}

fn stream_checked_scene<P: SceneProvider + ?Sized, S: SceneSink>(
    provider: &P,
    descriptor: &SceneDescriptor,
    limits: SceneLimits,
    sink: S,
    cx: &mut OperationContext<'_>,
) -> Result<S> {
    let mut checked = CheckedSceneSink::from_descriptor(sink, limits, descriptor, cx)?;
    let scope = cx.scope();
    if let Err(error) = provider.stream_scene(descriptor, &mut checked, cx) {
        if !cx.same_scope(&scope) {
            drop(checked);
            return Err(Error::Invalid("scene provider replaced its context".into()));
        }
        checked.abort(cx)?;
        return Err(error);
    }
    if !cx.same_scope(&scope) {
        drop(checked);
        return Err(Error::Invalid("scene provider replaced its context".into()));
    }
    let sink = checked.finish(cx)?;
    Ok(sink)
}

/// Validates each streamed mesh before passing it on, with one cumulative
/// object/vertex/index/byte/work budget for the complete scene operation.
pub struct CheckedSceneSink<S> {
    sink: S,
    limits: SceneLimits,
    expected_objects: Option<usize>,
    bounds: Option<Bounds3>,
    scope: super::OperationScope,
    object_keys: BTreeSet<Vec<u8>>,
    identity_staging_bytes: usize,
    work: SceneWork,
}

impl<S: SceneSink> CheckedSceneSink<S> {
    pub fn from_descriptor(
        sink: S,
        limits: SceneLimits,
        descriptor: &SceneDescriptor,
        cx: &mut OperationContext<'_>,
    ) -> Result<Self> {
        let scope = cx.scope();
        descriptor.validate(limits, cx)?;
        if !cx.same_scope(&scope) {
            return Err(Error::Invalid(
                "scene descriptor validation replaced its context".into(),
            ));
        }
        Ok(Self {
            sink,
            limits,
            expected_objects: Some(descriptor.object_count),
            bounds: Some(descriptor.bounds),
            scope,
            object_keys: BTreeSet::new(),
            identity_staging_bytes: 0,
            work: SceneWork::default(),
        })
    }

    pub fn work(&self) -> SceneWork {
        self.work
    }

    pub fn finish(mut self, cx: &mut OperationContext<'_>) -> Result<S> {
        if !cx.same_scope(&self.scope) {
            return Err(Error::Invalid("scene finish context changed".into()));
        }
        let matches_count = !self
            .expected_objects
            .is_some_and(|expected| self.work.objects != expected);
        self.release_identity_staging(cx)?;
        if !matches_count {
            return Err(Error::Invalid(
                "scene object count differs from descriptor".into(),
            ));
        }
        Ok(self.sink)
    }

    /// Abort a failed stream and release its bounded identity index.
    pub fn abort(mut self, cx: &mut OperationContext<'_>) -> Result<()> {
        if !cx.same_scope(&self.scope) {
            return Err(Error::Invalid("scene abort context changed".into()));
        }
        self.release_identity_staging(cx)
    }

    fn release_identity_staging(&mut self, cx: &mut OperationContext<'_>) -> Result<()> {
        let reserved = std::mem::take(&mut self.identity_staging_bytes);
        cx.release_staging(reserved)
    }

    pub fn emit(
        &mut self,
        object: SceneObjectRef<'_>,
        cx: &mut OperationContext<'_>,
    ) -> Result<()> {
        if !cx.same_scope(&self.scope) {
            return Err(Error::Invalid("scene object context changed".into()));
        }
        cx.check()?;
        if object.object_key.is_empty() {
            return Err(Error::Invalid("empty scene object key".into()));
        }
        if object.object_key.len() > self.limits.max_object_key_bytes {
            return Err(Error::Limit("scene object key bytes"));
        }
        if object.label.is_empty() || object.label.as_bytes().contains(&0) {
            return Err(Error::Invalid("invalid scene label".into()));
        }
        if object.label.len() > self.limits.max_label_bytes {
            return Err(Error::Limit("scene label bytes"));
        }
        if object.vertices.len() > self.limits.max_vertices_per_object
            || object.indices.len() > self.limits.max_indices_per_object
        {
            return Err(Error::Limit("scene object geometry"));
        }
        if !object.indices.len().is_multiple_of(3) {
            return Err(Error::Invalid("scene indices are not triangles".into()));
        }
        if object.vertices.is_empty() || object.indices.is_empty() {
            return Err(Error::Invalid("empty scene mesh".into()));
        }
        for vertex in object.vertices {
            if vertex.iter().any(|coordinate| !coordinate.is_finite()) {
                return Err(Error::Invalid("non-finite scene coordinate".into()));
            }
            if self.bounds.is_some_and(|bounds| {
                (0..3).any(|axis| {
                    f64::from(vertex[axis]) < bounds.min[axis]
                        || f64::from(vertex[axis]) > bounds.max[axis]
                })
            }) {
                return Err(Error::Invalid(
                    "scene vertex outside declared bounds".into(),
                ));
            }
        }
        if object
            .indices
            .iter()
            .any(|&index| match usize::try_from(index) {
                Ok(index) => index >= object.vertices.len(),
                Err(_) => true,
            })
        {
            return Err(Error::Invalid("scene index outside vertex array".into()));
        }

        let next_objects = self
            .work
            .objects
            .checked_add(1)
            .ok_or(Error::Limit("scene object count"))?;
        let next_vertices = self
            .work
            .vertices
            .checked_add(object.vertices.len())
            .ok_or(Error::Limit("scene vertex count"))?;
        let next_indices = self
            .work
            .indices
            .checked_add(object.indices.len())
            .ok_or(Error::Limit("scene index count"))?;
        let object_bytes = object
            .object_key
            .len()
            .checked_add(object.label.len())
            .and_then(|n| n.checked_add(object.vertices.len().checked_mul(12)?))
            .and_then(|n| n.checked_add(object.indices.len().checked_mul(4)?))
            .and_then(|n| n.checked_add(4))
            .ok_or(Error::Limit("scene bytes"))?;
        let next_bytes = self
            .work
            .bytes
            .checked_add(object_bytes)
            .ok_or(Error::Limit("scene bytes"))?;
        if next_objects > self.limits.max_objects
            || self
                .expected_objects
                .is_some_and(|expected| next_objects > expected)
            || next_vertices > self.limits.max_total_vertices
            || next_indices > self.limits.max_total_indices
            || next_bytes > self.limits.max_scene_bytes
        {
            return Err(Error::Limit("scene stream"));
        }
        let identity_bytes = object
            .object_key
            .len()
            .checked_add(48)
            .ok_or(Error::Limit("scene identity staging"))?;
        let next_identity_staging = self
            .identity_staging_bytes
            .checked_add(identity_bytes)
            .ok_or(Error::Limit("scene identity staging"))?;
        cx.reserve_staging(identity_bytes)?;
        if !self.object_keys.insert(object.object_key.to_vec()) {
            cx.release_staging(identity_bytes)?;
            return Err(Error::Invalid("duplicate scene object key".into()));
        }
        self.identity_staging_bytes = next_identity_staging;
        let work_units = object
            .vertices
            .len()
            .checked_add(object.indices.len())
            .and_then(|n| n.checked_add(1))
            .ok_or(Error::Limit("scene work"))?;
        cx.charge_output(object_bytes)?;
        cx.charge_work(work_units)?;
        self.sink.object(object, cx)?;
        if !cx.same_scope(&self.scope) {
            return Err(Error::Invalid("scene sink replaced its context".into()));
        }
        self.work = SceneWork {
            objects: next_objects,
            vertices: next_vertices,
            indices: next_indices,
            bytes: next_bytes,
        };
        Ok(())
    }
}

impl<S: SceneSink> SceneSink for CheckedSceneSink<S> {
    fn object(&mut self, object: SceneObjectRef<'_>, cx: &mut OperationContext<'_>) -> Result<()> {
        self.emit(object, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapter::{Clock, NeverCancelled, OperationLimits};
    use std::{cell::Cell, rc::Rc};

    struct ZeroClock;
    impl Clock for ZeroClock {
        fn now(&self) -> std::time::Duration {
            std::time::Duration::ZERO
        }
    }

    #[derive(Clone, Default)]
    struct CountSink(Rc<Cell<usize>>);
    impl SceneSink for CountSink {
        fn object(&mut self, _: SceneObjectRef<'_>, cx: &mut OperationContext<'_>) -> Result<()> {
            cx.check()?;
            self.0.set(self.0.get() + 1);
            Ok(())
        }
    }

    fn context(limits: OperationLimits) -> OperationContext<'static> {
        static CLOCK: ZeroClock = ZeroClock;
        static CANCEL: NeverCancelled = NeverCancelled;
        OperationContext::new(limits, &CLOCK, &CANCEL).unwrap()
    }

    fn make_descriptor() -> SceneDescriptor {
        SceneDescriptor {
            protocol_version: SCENE_PROTOCOL_VERSION,
            project: ProjectId::from_bytes([7; 16]),
            revision: ContentId::hash(b"revision"),
            adapter_declaration: ContentId::hash(b"adapter declaration"),
            scene_id: ContentId::hash(b"scene"),
            generator_id: "it.bimopen.versions.scene-test".into(),
            generator_version: "1".into(),
            coordinate_system: "world".into(),
            units: "m".into(),
            geometry_scope: "whole_model".into(),
            bounds: Bounds3 {
                min: [0.0, 0.0, 0.0],
                max: [1.0, 1.0, 1.0],
            },
            object_count: 1,
            identity_coverage: IdentityCoverage::Permanent,
            geometry_coverage: GeometryCoverage::Complete,
        }
    }

    fn limits() -> SceneLimits {
        SceneLimits {
            max_objects: 2,
            max_vertices_per_object: 4,
            max_indices_per_object: 6,
            max_total_vertices: 6,
            max_total_indices: 6,
            max_object_key_bytes: 8,
            max_label_bytes: 16,
            max_scene_bytes: 256,
        }
    }

    fn object<'a>(
        object_key: &'a [u8],
        label: &'a str,
        vertices: &'a [[f32; 3]],
        indices: &'a [u32],
    ) -> SceneObjectRef<'a> {
        SceneObjectRef {
            object_key,
            label,
            color_rgba: [20, 40, 60, 255],
            vertices,
            indices,
        }
    }

    #[test]
    fn descriptor_binds_exact_revision_and_rejects_bad_bounds_or_versions() {
        let mut cx = context(OperationLimits::default());
        assert!(
            make_descriptor()
                .validate(SceneLimits::default(), &mut cx)
                .is_ok()
        );

        let mut invalid = make_descriptor();
        invalid.bounds.max[1] = f64::NAN;
        assert!(
            invalid
                .validate(
                    SceneLimits::default(),
                    &mut context(OperationLimits::default())
                )
                .is_err()
        );

        let mut unsupported = make_descriptor();
        unsupported.protocol_version += 1;
        assert!(
            unsupported
                .validate(
                    SceneLimits::default(),
                    &mut context(OperationLimits::default())
                )
                .is_err()
        );
    }

    #[test]
    fn checked_scene_stream_forwards_valid_meshes_and_accounts_cumulative_work() {
        let vertices = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
        let indices = [0, 1, 2];
        let mut cx = context(OperationLimits::default());
        let desc = SceneDescriptor {
            object_count: 2,
            ..make_descriptor()
        };
        let downstream = CountSink::default();
        let observed = downstream.clone();
        let mut checked =
            CheckedSceneSink::from_descriptor(downstream, limits(), &desc, &mut cx).unwrap();
        checked
            .emit(object(b"wall-1", "Wall 1", &vertices, &indices), &mut cx)
            .unwrap();
        checked
            .emit(object(b"wall-2", "Wall 2", &vertices, &indices), &mut cx)
            .unwrap();

        assert_eq!(checked.work().objects, 2);
        assert_eq!(checked.work().vertices, 6);
        assert_eq!(checked.work().indices, 6);
        let _sink = checked.finish(&mut cx).unwrap();
        assert_eq!(observed.0.get(), 2);
        assert_eq!(cx.work().output_bytes, 2 * (6 + 6 + 36 + 12 + 4));
    }

    #[test]
    fn checked_scene_stream_refuses_malformed_geometry_before_callback() {
        let vertices = [[0.0, 0.0, 0.0], [f32::INFINITY, 0.0, 0.0]];
        let indices = [0, 1, 0];
        let mut cx = context(OperationLimits::default());
        let downstream = CountSink::default();
        let observed = downstream.clone();
        let mut checked =
            CheckedSceneSink::from_descriptor(downstream, limits(), &make_descriptor(), &mut cx)
                .unwrap();
        assert!(
            checked
                .emit(object(b"wall-1", "Wall", &vertices, &indices), &mut cx)
                .is_err()
        );
        assert_eq!(checked.work().objects, 0);
        assert_eq!(observed.0.get(), 0);
    }

    #[test]
    fn checked_scene_stream_rejects_duplicate_identity_and_releases_staging() {
        let vertices = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
        let indices = [0, 1, 2];
        let mut cx = context(OperationLimits::default());
        let descriptor = SceneDescriptor {
            object_count: 2,
            ..make_descriptor()
        };
        let downstream = CountSink::default();
        let observed = downstream.clone();
        let mut checked =
            CheckedSceneSink::from_descriptor(downstream, limits(), &descriptor, &mut cx).unwrap();
        checked
            .emit(object(b"wall-1", "Wall 1", &vertices, &indices), &mut cx)
            .unwrap();
        assert!(
            checked
                .emit(object(b"wall-1", "Wall 2", &vertices, &indices), &mut cx)
                .is_err()
        );
        assert_eq!(observed.0.get(), 1);
        assert!(cx.work().staging_bytes > 0);
        checked.abort(&mut cx).unwrap();
        assert_eq!(cx.work().staging_bytes, 0);
    }

    #[test]
    fn checked_scene_stream_enforces_global_and_context_budgets() {
        let vertices = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
        let indices = [0, 1, 2];
        let mut cx = context(OperationLimits {
            max_output_bytes: 1,
            ..OperationLimits::default()
        });
        let downstream = CountSink::default();
        let observed = downstream.clone();
        let mut checked =
            CheckedSceneSink::from_descriptor(downstream, limits(), &make_descriptor(), &mut cx)
                .unwrap();
        assert!(
            checked
                .emit(object(b"wall-1", "Wall", &vertices, &indices), &mut cx)
                .is_err()
        );
        assert_eq!(observed.0.get(), 0);

        let mut cx = context(OperationLimits::default());
        let downstream = CountSink::default();
        let observed = downstream.clone();
        let mut checked = CheckedSceneSink::from_descriptor(
            downstream,
            SceneLimits {
                max_vertices_per_object: 2,
                ..limits()
            },
            &make_descriptor(),
            &mut cx,
        )
        .unwrap();
        assert!(
            checked
                .emit(object(b"wall-1", "Wall", &vertices, &indices), &mut cx)
                .is_err()
        );
        assert_eq!(checked.work().objects, 0);
        assert_eq!(observed.0.get(), 0);
    }

    struct TriangleProvider {
        descriptor: SceneDescriptor,
        lie_about_revision: bool,
    }

    impl SceneProvider for TriangleProvider {
        fn describe_scene(
            &self,
            _: ProjectId,
            _: ContentId,
            _: &mut OperationContext<'_>,
        ) -> Result<SceneDescriptor> {
            let mut descriptor = self.descriptor.clone();
            if self.lie_about_revision {
                descriptor.revision = ContentId::hash(b"different revision");
            }
            Ok(descriptor)
        }

        fn stream_scene(
            &self,
            _: &SceneDescriptor,
            sink: &mut dyn SceneSink,
            cx: &mut OperationContext<'_>,
        ) -> Result<()> {
            let vertices = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
            let indices = [0, 1, 2];
            sink.object(object(b"wall-1", "Wall", &vertices, &indices), cx)
        }
    }

    #[test]
    fn provider_scene_is_bound_to_requested_revision_and_complete_count() {
        let project = ProjectId::from_bytes([7; 16]);
        let revision = ContentId::hash(b"revision");
        let descriptor = SceneDescriptor {
            project,
            revision,
            ..make_descriptor()
        };
        let provider = TriangleProvider {
            descriptor,
            lie_about_revision: false,
        };
        let mut cx = context(OperationLimits::default());
        let (scene, sink) = read_scene(
            &provider,
            project,
            revision,
            limits(),
            CountSink::default(),
            &mut cx,
        )
        .unwrap();
        assert_eq!(scene.revision, revision);
        assert_eq!(sink.0.get(), 1);

        let provider = TriangleProvider {
            descriptor: scene,
            lie_about_revision: true,
        };
        assert!(
            read_scene(
                &provider,
                project,
                revision,
                limits(),
                CountSink::default(),
                &mut context(OperationLimits::default()),
            )
            .is_err()
        );

        let provider = TriangleProvider {
            descriptor: SceneDescriptor {
                object_count: 2,
                project,
                revision,
                ..make_descriptor()
            },
            lie_about_revision: false,
        };
        assert!(
            read_scene(
                &provider,
                project,
                revision,
                limits(),
                CountSink::default(),
                &mut context(OperationLimits::default()),
            )
            .is_err()
        );
    }
}
