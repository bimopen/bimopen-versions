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
        check_inbox(inbox)?;
        limits.max_objects = limits.max_objects.min(MAX_TILE_MESHES);
        limits.max_scene_bytes = limits.max_scene_bytes.min(MAX_TILE_BYTES);
        let mut bytes = Vec::new();
        let (_, report) =
            self.write_wire_region(descriptor, coverage, region, &mut bytes, limits, cx)?;
        if report.scene.objects == 0 {
            return Err(Error::Invalid("cannot stage an empty scene region".into()));
        }
        cx.check()?;
        let (file, digest) = stage_block(inbox, &bytes)?;
        cx.check()?;
        publish_block(file, inbox, digest, bytes.len())?;
        sync_inbox(inbox)?;
        Ok((digest, report))
    }

    /// Prepare all blocks before publishing digest-named files for attachment.
    /// The caller sets the editor's total wire-byte budget and must retain the
    /// resulting files until the editor acknowledges the set.
    pub fn stage_wire_tiles(
        &self,
        descriptor: SceneDescriptor,
        coverage: SceneCoverageDetails,
        inbox: &Path,
        limits: SceneLimits,
        max_total_bytes: usize,
        cx: &mut OperationContext<'_>,
    ) -> Result<Vec<ContentId>> {
        check_inbox(inbox)?;
        let stage = tempfile::tempdir_in(inbox)?;
        let mut blocks = Vec::new();
        let mut remaining = max_total_bytes;
        self.write_wire_tiles(
            descriptor,
            coverage,
            limits,
            |bytes, _| {
                remaining = remaining
                    .checked_sub(bytes.len())
                    .ok_or(Error::Limit("scene inbox tile set bytes"))?;
                let (file, digest) = stage_block(stage.path(), &bytes)?;
                blocks.push((file, digest, bytes.len()));
                Ok(())
            },
            cx,
        )?;
        if blocks.is_empty() {
            return Err(Error::Invalid("cannot stage an empty spatial scene".into()));
        }
        let mut digests = Vec::with_capacity(blocks.len());
        for (file, digest, length) in blocks {
            cx.check()?;
            publish_block(file, inbox, digest, length)?;
            digests.push(digest);
        }
        sync_inbox(inbox)?;
        Ok(digests)
    }
}

fn check_inbox(inbox: &Path) -> Result<()> {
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
    Ok(())
}

fn stage_block(directory: &Path, bytes: &[u8]) -> Result<(tempfile::TempPath, ContentId)> {
    let digest = ContentId::hash(bytes);
    let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
    temporary.write_all(bytes)?;
    temporary.as_file().sync_all()?;
    Ok((temporary.into_temp_path(), digest))
}

fn publish_block(
    file: tempfile::TempPath,
    inbox: &Path,
    digest: ContentId,
    length: usize,
) -> Result<()> {
    let path = inbox.join(format!("{digest}.gbsc"));
    match file.persist_noclobber(&path) {
        Ok(()) => Ok(()),
        Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
            let metadata = fs::symlink_metadata(&path)?;
            if !metadata.is_file() || reparse_point(&metadata) || metadata.len() != length as u64 {
                return Err(Error::Invalid(
                    "scene inbox tile differs from the generated scene".into(),
                ));
            }
            let mut existing = Vec::new();
            File::open(&path)?
                .take(length as u64 + 1)
                .read_to_end(&mut existing)?;
            if existing.len() != length || ContentId::hash(&existing) != digest {
                return Err(Error::Invalid(
                    "scene inbox tile differs from the generated scene".into(),
                ));
            }
            Ok(())
        }
        Err(error) => Err(error.error.into()),
    }
}

fn sync_inbox(inbox: &Path) -> Result<()> {
    #[cfg(unix)]
    File::open(inbox)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = inbox;
    Ok(())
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
