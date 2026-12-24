// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Native producer handoff to an existing account-private editor inbox.

use super::HostSceneInput;
use bimv_core::{
    ContentId, Error, Result,
    adapter::{
        OperationContext,
        scene::{
            Bounds3, SceneCoverageDetails, SceneDescriptor, SceneLimits, wire::SceneWireReport,
        },
    },
};
use std::{
    fs::{self, File, Metadata},
    io::{self, Read, Write},
    path::Path,
};

const MAX_TILE_BYTES: usize = 2 * 1024 * 1024;
const MAX_TILE_MESHES: usize = 10_000;

impl HostSceneInput {
    /// Produce one regional scene and atomically offer it as a digest-named
    /// file. The inbox must use trusted, account-private directory ancestry.
    /// Keep the file until the editor acknowledges the entire tile set.
    pub fn stage_wire_region(
        &self,
        descriptor: SceneDescriptor,
        coverage: SceneCoverageDetails,
        region: Bounds3,
        inbox: &Path,
        mut limits: SceneLimits,
        cx: &mut OperationContext<'_>,
    ) -> Result<(ContentId, SceneWireReport)> {
        let metadata = fs::symlink_metadata(inbox)?;
        if !metadata.is_dir() || reparse_point(&metadata) {
            return Err(Error::Invalid(
                "scene inbox must be a non-symlink directory".into(),
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if metadata.permissions().mode() & 0o077 != 0 {
                return Err(Error::Invalid(
                    "scene inbox permissions must be private".into(),
                ));
            }
        }
        limits.max_objects = limits.max_objects.min(MAX_TILE_MESHES);
        limits.max_scene_bytes = limits.max_scene_bytes.min(MAX_TILE_BYTES);
        let mut bytes = Vec::new();
        let (_, report) =
            self.write_wire_region(descriptor, coverage, region, &mut bytes, limits, cx)?;
        if report.scene.objects == 0 {
            return Err(Error::Invalid("cannot stage an empty scene region".into()));
        }
        cx.check()?;
        let digest = ContentId::hash(&bytes);
        let path = inbox.join(format!("{digest}.gbsc"));
        let mut temporary = tempfile::NamedTempFile::new_in(inbox)?;
        temporary.write_all(&bytes)?;
        temporary.as_file().sync_all()?;
        cx.check()?;
        match temporary.persist_noclobber(&path) {
            Ok(_) => {}
            Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
                let metadata = fs::symlink_metadata(&path)?;
                if !metadata.is_file()
                    || reparse_point(&metadata)
                    || metadata.len() != bytes.len() as u64
                {
                    return Err(Error::Invalid(
                        "scene inbox tile differs from the generated scene".into(),
                    ));
                }
                let mut existing = Vec::new();
                File::open(&path)?
                    .take(bytes.len() as u64 + 1)
                    .read_to_end(&mut existing)?;
                if existing != bytes {
                    return Err(Error::Invalid(
                        "scene inbox tile differs from the generated scene".into(),
                    ));
                }
            }
            Err(error) => return Err(error.error.into()),
        }
        #[cfg(unix)]
        File::open(inbox)?.sync_all()?;
        Ok((digest, report))
    }
}

fn reparse_point(metadata: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        let _ = metadata;
        false
    }
}
