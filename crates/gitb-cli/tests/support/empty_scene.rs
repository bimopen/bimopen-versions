// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use gitb_core::{
    ContentId, ProjectId,
    adapter::{
        OperationContext,
        scene::{
            Bounds3, GeometryCoverage, IdentityCoverage, SCENE_PROTOCOL_VERSION, SceneDescriptor,
            SceneProvider, SceneSink,
        },
    },
};

pub(super) fn empty_scene(
    project: ProjectId,
    revision: ContentId,
    adapter_declaration: ContentId,
) -> EmptyScene {
    EmptyScene(SceneDescriptor {
        protocol_version: SCENE_PROTOCOL_VERSION,
        project,
        revision,
        adapter_declaration,
        scene_id: ContentId::hash(b"scene"),
        generator_id: "fixture".into(),
        generator_version: "1".into(),
        coordinate_system: "right-handed-y-up".into(),
        units: "m".into(),
        geometry_scope: "model".into(),
        bounds: Bounds3 {
            min: [0.; 3],
            max: [0.; 3],
        },
        object_count: 0,
        identity_coverage: IdentityCoverage::Permanent,
        geometry_coverage: GeometryCoverage::Complete,
    })
}

pub(super) struct EmptyScene(pub(super) SceneDescriptor);
impl SceneProvider for EmptyScene {
    fn describe_scene(
        &self,
        _: ProjectId,
        _: ContentId,
        _: &mut OperationContext<'_>,
    ) -> gitb_core::Result<SceneDescriptor> {
        Ok(self.0.clone())
    }

    fn stream_scene(
        &self,
        _: &SceneDescriptor,
        _: &mut dyn SceneSink,
        _: &mut OperationContext<'_>,
    ) -> gitb_core::Result<()> {
        Ok(())
    }
}
