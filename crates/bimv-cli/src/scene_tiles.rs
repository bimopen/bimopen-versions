// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Independently verified spatial scenes, published as one immutable set.

use super::{
    MAX_PREVIEW_BYTES, SceneLevel, check_directory, check_scene_time, create_archive_directory,
    private_archive_stage, publish_file, read_export, sync_archive_directory, verified_descriptor,
};
use bimv_core::{
    ContentId, Error, ProjectId, Repository, Result,
    adapter::scene::{
        Bounds3, GeometryCoverage, SceneDescriptor,
        wire::{SCENE_WIRE_GROUPED_VERSION, SCENE_WIRE_MAGIC},
    },
};
use serde::Serialize;
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const MAX_TILES: usize = 1024;
const MAX_SET_BYTES: usize = 512 * 1024 * 1024;
const SET_DURATION: Duration = Duration::from_secs(120);

#[derive(Serialize)]
pub(super) struct TileSet {
    version: u8,
    project: ProjectId,
    revision: ContentId,
    tiles: BTreeMap<ContentId, Tile>,
}

#[derive(Serialize)]
struct Tile {
    bounds: Bounds3,
    mesh_count: usize,
    bytes: usize,
}

fn same_pipeline(left: &SceneDescriptor, right: &SceneDescriptor) -> bool {
    left.generator_id == right.generator_id
        && left.generator_version == right.generator_version
        && left.geometry_scope == right.geometry_scope
        && left.coordinate_system == right.coordinate_system
        && left.units == right.units
        && left.identity_coverage == right.identity_coverage
}

pub(super) fn attach(
    repo: &Repository,
    root: &Path,
    revision: ContentId,
    inputs: &[PathBuf],
) -> Result<TileSet> {
    if inputs.is_empty() || inputs.len() > MAX_TILES {
        return Err(Error::Limit("scene tile count"));
    }
    repo.revision(revision)?;
    let parent = root.join("scene-tiles");
    match create_archive_directory(&parent) {
        Ok(()) => sync_archive_directory(root)?,
        Err(Error::Io(error)) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    check_directory(&parent)?
        .ok_or_else(|| Error::Invalid("scene tile directory disappeared".into()))?;
    let destination = parent.join(revision.to_string());
    if check_directory(&destination)?.is_some() {
        return Err(Error::Invalid(
            "this revision already has a spatial scene set".into(),
        ));
    }
    let stage = private_archive_stage(&parent, ".tile-stage-")?;
    let deadline = Instant::now() + SET_DURATION;
    let mut tiles = BTreeMap::new();
    let mut pipeline = None;
    let mut remaining = MAX_SET_BYTES;
    for input in inputs {
        check_scene_time(deadline)?;
        let bytes = read_export(input, remaining.min(MAX_PREVIEW_BYTES))?;
        let descriptor = verified_descriptor(
            repo,
            &bytes,
            SceneLevel::Preview,
            deadline.saturating_duration_since(Instant::now()),
        )?;
        let grouped = bytes.starts_with(&SCENE_WIRE_MAGIC)
            && bytes.get(4..6) == Some(&SCENE_WIRE_GROUPED_VERSION.to_be_bytes());
        if !grouped
            || descriptor.revision != revision
            || descriptor.geometry_coverage != GeometryCoverage::Partial
            || descriptor.object_count == 0
            || pipeline
                .as_ref()
                .is_some_and(|first| !same_pipeline(first, &descriptor))
        {
            return Err(Error::Invalid(
                "scene tile does not match the retained spatial set".into(),
            ));
        }
        let digest = ContentId::hash(&bytes);
        if tiles
            .insert(
                digest,
                Tile {
                    bounds: descriptor.bounds,
                    mesh_count: descriptor.object_count,
                    bytes: bytes.len(),
                },
            )
            .is_some()
        {
            return Err(Error::Invalid("duplicate scene tile".into()));
        }
        pipeline.get_or_insert(descriptor);
        remaining -= bytes.len();
        publish_file(
            stage.path(),
            &stage.path().join(format!("{digest}.gbsc")),
            &bytes,
        )?;
    }
    let set = TileSet {
        version: 1,
        project: repo.project(),
        revision,
        tiles,
    };
    let index = serde_json::to_vec(&set)
        .map_err(|error| Error::Invalid(format!("could not encode scene tile index: {error}")))?;
    publish_file(stage.path(), &stage.path().join("tiles.json"), &index)?;
    check_scene_time(deadline)?;
    // A competing publication also has a nonempty directory. Renaming a
    // directory cannot replace it, so no successful publication is lost.
    fs::rename(stage.path(), destination)?;
    sync_archive_directory(&parent)?;
    Ok(set)
}
