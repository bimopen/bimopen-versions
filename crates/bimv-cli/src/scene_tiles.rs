// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Independently verified spatial scenes, published as one immutable set.

use super::{
    MAX_PREVIEW_BYTES, SceneLevel, check_directory, check_scene_time, create_archive_directory,
    ensure_archive, private_archive_stage, publish_file, read_export, sync_archive_directory,
    verified_descriptor,
};
use bimv_core::{
    ContentId, Error, ProjectId, Repository, Result,
    adapter::scene::{
        Bounds3, GeometryCoverage, SceneDescriptor,
        wire::{SCENE_WIRE_GROUPED_VERSION, SCENE_WIRE_MAGIC},
    },
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

pub(super) const SPATIAL: &str = "spatial";
pub(super) const MAX_INDEX_BYTES: usize = 512 * 1024;
const MAX_TILES: usize = 1024;
pub(super) const MAX_ARCHIVE_TILES: usize = 16_384;
pub(super) const MAX_SET_BYTES: usize = 512 * 1024 * 1024;
const SET_DURATION: Duration = Duration::from_secs(120);

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TileSet {
    version: u8,
    project: ProjectId,
    revision: ContentId,
    pub(super) tiles: BTreeMap<ContentId, Tile>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Tile {
    bounds: Bounds3,
    mesh_count: usize,
    pub(super) bytes: usize,
}

#[derive(Serialize)]
pub(crate) struct SceneTileReceipt {
    revision: ContentId,
    tile_count: usize,
    tile_bytes: usize,
    scene_index: ContentId,
}

pub(super) fn attach_digests(
    repo: &Repository,
    root: &Path,
    inbox: &Path,
    revision: ContentId,
    digests: &[ContentId],
    limits: super::SceneAttachmentLimits,
) -> Result<SceneTileReceipt> {
    if !(1..=MAX_TILES).contains(&digests.len()) {
        return Err(Error::Limit("scene tile count"));
    }
    let duration = Duration::from_secs(limits.max_seconds);
    let (set, scene_index) = if let Some(directory) = tile_directory(root, revision)? {
        retry_attachment(
            repo,
            &directory,
            inbox,
            revision,
            digests,
            limits.max_bytes,
            Instant::now() + duration,
        )?
    } else {
        attach_checked(
            repo,
            root,
            revision,
            digests
                .iter()
                .map(|&digest| (inbox.join(format!("{digest}.gbsc")), Some(digest))),
            limits.max_bytes,
            duration,
        )?
    };
    Ok(SceneTileReceipt {
        revision,
        tile_count: set.tiles.len(),
        tile_bytes: set.tiles.values().map(|tile| tile.bytes).sum(),
        scene_index,
    })
}

fn retry_attachment(
    repo: &Repository,
    directory: &Path,
    inbox: &Path,
    revision: ContentId,
    digests: &[ContentId],
    max_bytes: usize,
    deadline: Instant,
) -> Result<(TileSet, ContentId)> {
    let (set, index) = read_index(repo, directory, revision)?;
    let requested: BTreeSet<_> = digests.iter().copied().collect();
    if requested.len() != digests.len()
        || !requested.iter().eq(set.tiles.keys())
        || encode_index(&set)? != index
    {
        return Err(Error::Invalid(
            "scene attachment conflicts with an archived spatial set".into(),
        ));
    }
    if set.tiles.values().map(|tile| tile.bytes).sum::<usize>() > max_bytes {
        return Err(Error::Limit("scene tile set bytes"));
    }
    let mut pipeline = None;
    for (&digest, entry) in &set.tiles {
        check_scene_time(deadline)?;
        let name = format!("{digest}.gbsc");
        let supplied = read_export(&inbox.join(&name), entry.bytes)?;
        if supplied.len() != entry.bytes || ContentId::hash(&supplied) != digest {
            return Err(Error::Invalid(
                "scene inbox tile does not match its digest".into(),
            ));
        }
        drop(supplied);
        let archived = read_export(&directory.join(name), entry.bytes)?;
        let descriptor = verify_tile(
            repo,
            &archived,
            revision,
            digest,
            entry,
            deadline.saturating_duration_since(Instant::now()),
        )?;
        if pipeline
            .as_ref()
            .is_some_and(|first| !same_pipeline(first, &descriptor))
        {
            return Err(Error::Invalid(
                "archived scene tiles describe different views".into(),
            ));
        }
        pipeline.get_or_insert(descriptor);
    }
    check_scene_time(deadline)?;
    // A previous publication can have renamed the set before losing its
    // acknowledgment or reporting a directory sync error.
    sync_archive_directory(directory)?;
    if let Some(parent) = directory.parent() {
        sync_archive_directory(parent)?;
    }
    check_scene_time(deadline)?;
    Ok((set, ContentId::hash(&index)))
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
    attach_checked(
        repo,
        root,
        revision,
        inputs.iter().cloned().map(|path| (path, None)),
        MAX_SET_BYTES,
        SET_DURATION,
    )
    .map(|(set, _)| set)
}

fn attach_checked(
    repo: &Repository,
    root: &Path,
    revision: ContentId,
    inputs: impl ExactSizeIterator<Item = (PathBuf, Option<ContentId>)>,
    max_bytes: usize,
    duration: Duration,
) -> Result<(TileSet, ContentId)> {
    if !(1..=MAX_TILES).contains(&inputs.len()) {
        return Err(Error::Limit("scene tile count"));
    }
    repo.revision(revision)?;
    let scenes = ensure_archive(root)?;
    let parent = scenes.join(SPATIAL);
    match create_archive_directory(&parent) {
        Ok(()) => sync_archive_directory(&scenes)?,
        Err(Error::Io(error)) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    check_directory(&parent)?
        .ok_or_else(|| Error::Invalid("scene tile directory disappeared".into()))?;
    let destination = parent.join(revision.to_string());
    let stage = private_archive_stage(&parent, ".tile-stage-")?;
    let deadline = Instant::now() + duration;
    let mut tiles = BTreeMap::new();
    let mut pipeline = None;
    let mut remaining = max_bytes;
    for (input, expected) in inputs {
        check_scene_time(deadline)?;
        let bytes = read_export(&input, remaining.min(MAX_PREVIEW_BYTES))?;
        let digest = ContentId::hash(&bytes);
        if expected.is_some_and(|expected| expected != digest) {
            return Err(Error::Invalid(
                "scene inbox tile does not match its digest".into(),
            ));
        }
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
    let index = encode_index(&set)?;
    publish_file(stage.path(), &stage.path().join("tiles.json"), &index)?;
    check_scene_time(deadline)?;
    let index_digest = ContentId::hash(&index);
    if let Some(existing) = tile_directory(root, revision)? {
        check_existing(repo, revision, stage.path(), &existing, deadline)?;
    } else {
        // A competing publication has a nonempty directory, which rename
        // cannot replace. An exact retry verifies the installed set.
        fs::rename(stage.path(), destination)?;
        sync_archive_directory(&parent)?;
    }
    Ok((set, index_digest))
}

fn tile_roots(root: &Path) -> Result<[Option<PathBuf>; 2]> {
    let scenes = root.join("scenes");
    let primary = scenes.join(SPATIAL);
    let canonical = if check_directory(&scenes)?.is_some() {
        check_directory(&primary)?.map(|()| primary)
    } else {
        None
    };
    let legacy = root.join("scene-tiles");
    Ok([canonical, check_directory(&legacy)?.map(|()| legacy)])
}

pub(super) fn tile_directory(root: &Path, revision: ContentId) -> Result<Option<PathBuf>> {
    let mut found = None;
    for archive in tile_roots(root)?.into_iter().flatten() {
        let directory = archive.join(revision.to_string());
        if check_directory(&directory)?.is_some() && found.replace(directory).is_some() {
            return Err(Error::Invalid("duplicate spatial scene set".into()));
        }
    }
    Ok(found)
}

fn encode_index(set: &TileSet) -> Result<Vec<u8>> {
    let bytes = serde_json::to_vec(set)
        .map_err(|error| Error::Invalid(format!("could not encode scene tile index: {error}")))?;
    if bytes.len() > MAX_INDEX_BYTES {
        return Err(Error::Limit("scene tile index bytes"));
    }
    Ok(bytes)
}

fn read_index(
    repo: &Repository,
    directory: &Path,
    revision: ContentId,
) -> Result<(TileSet, Vec<u8>)> {
    repo.revision(revision)?;
    let index = read_export(&directory.join("tiles.json"), MAX_INDEX_BYTES)?;
    Ok((decode_tile_index(&index, repo.project(), revision)?, index))
}

pub(super) fn decode_tile_index(
    index: &[u8],
    project: ProjectId,
    revision: ContentId,
) -> Result<TileSet> {
    let set: TileSet = serde_json::from_slice(index)
        .map_err(|error| Error::Invalid(format!("invalid scene tile index: {error}")))?;
    if set.version != 1
        || set.project != project
        || set.revision != revision
        || set.tiles.is_empty()
        || set.tiles.len() > MAX_TILES
    {
        return Err(Error::Invalid(
            "scene tile index does not match the retained revision".into(),
        ));
    }
    let mut total = 0;
    for entry in set.tiles.values() {
        entry.bounds.validate()?;
        if entry.bytes == 0
            || entry.bytes > MAX_PREVIEW_BYTES
            || entry.mesh_count == 0
            || entry.mesh_count > super::MAX_PREVIEW_OBJECTS
        {
            return Err(Error::Limit("scene tile index entry"));
        }
        total += entry.bytes;
        if total > MAX_SET_BYTES {
            return Err(Error::Limit("scene tile set bytes"));
        }
    }
    Ok(set)
}

fn read_tile(
    repo: &Repository,
    directory: &Path,
    revision: ContentId,
    digest: ContentId,
    entry: &Tile,
    time_left: Duration,
) -> Result<Vec<u8>> {
    let bytes = read_export(&directory.join(format!("{digest}.gbsc")), entry.bytes)?;
    verify_tile(repo, &bytes, revision, digest, entry, time_left)?;
    Ok(bytes)
}

fn verify_tile(
    repo: &Repository,
    bytes: &[u8],
    revision: ContentId,
    digest: ContentId,
    entry: &Tile,
    time_left: Duration,
) -> Result<SceneDescriptor> {
    if bytes.len() != entry.bytes || ContentId::hash(bytes) != digest {
        return Err(Error::Invalid("saved scene tile checksum differs".into()));
    }
    let descriptor = verified_descriptor(repo, bytes, SceneLevel::Preview, time_left)?;
    if descriptor.revision != revision
        || descriptor.object_count != entry.mesh_count
        || descriptor.bounds != entry.bounds
        || descriptor.geometry_coverage != GeometryCoverage::Partial
        || bytes.get(4..6) != Some(&SCENE_WIRE_GROUPED_VERSION.to_be_bytes())
    {
        return Err(Error::Invalid(
            "saved scene tile does not match its index".into(),
        ));
    }
    Ok(descriptor)
}

pub(super) fn read(
    repo: &Repository,
    root: &Path,
    revision: ContentId,
    tile: Option<ContentId>,
) -> Result<Option<Vec<u8>>> {
    let Some(directory) = tile_directory(root, revision)? else {
        return Ok(None);
    };
    let (set, index) = read_index(repo, &directory, revision)?;
    let Some(digest) = tile else {
        return Ok(Some(index));
    };
    set.tiles
        .get(&digest)
        .map(|entry| read_tile(repo, &directory, revision, digest, entry, SET_DURATION))
        .transpose()
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SpatialArchiveReport {
    pub(crate) bytes: u64,
    pub(super) sets: usize,
    pub(super) tiles: usize,
    pub(super) digest: ContentId,
}

pub(crate) fn copy_spatial(
    repo: &Repository,
    root: &Path,
    destination: &Path,
    max_bytes: u64,
    deadline: Instant,
) -> Result<Option<SpatialArchiveReport>> {
    copy_spatial_entries(
        repo,
        &spatial_sources(root, deadline)?,
        destination,
        max_bytes,
        deadline,
    )
}

pub(super) fn spatial_sources(
    root: &Path,
    deadline: Instant,
) -> Result<BTreeMap<ContentId, PathBuf>> {
    let mut sources = BTreeMap::new();
    for archive in tile_roots(root)?.into_iter().flatten() {
        for entry in fs::read_dir(archive)? {
            check_scene_time(deadline)?;
            let entry = entry?;
            let name = entry.file_name();
            let name = name
                .to_str()
                .ok_or_else(|| Error::Invalid("invalid spatial archive name".into()))?;
            if name.starts_with(".tile-stage-") && entry.file_type()?.is_dir() {
                continue;
            }
            if sources.len() == 4096 {
                return Err(Error::Limit("spatial archive revision count"));
            }
            let revision: ContentId = name.parse()?;
            if name != revision.to_string() || sources.insert(revision, entry.path()).is_some() {
                return Err(Error::Invalid(
                    "noncanonical or duplicate spatial archive revision".into(),
                ));
            }
        }
    }
    Ok(sources)
}

pub(super) fn copy_spatial_entries(
    repo: &Repository,
    sources: &BTreeMap<ContentId, PathBuf>,
    destination: &Path,
    max_bytes: u64,
    deadline: Instant,
) -> Result<Option<SpatialArchiveReport>> {
    if sources.is_empty() {
        return Ok(None);
    }
    create_archive_directory(destination)?;
    let mut bytes = 0u64;
    let mut tiles = 0usize;
    let mut fingerprint = spatial_fingerprint();
    for (revision, source) in sources {
        check_scene_time(deadline)?;
        check_directory(source)?
            .ok_or_else(|| Error::Invalid("spatial scene directory disappeared".into()))?;
        let (set, index) = read_index(repo, source, *revision)?;
        bytes += index.len() as u64;
        tiles += set.tiles.len();
        if tiles > MAX_ARCHIVE_TILES {
            return Err(Error::Limit("spatial archive tile count"));
        }
        let output = destination.join(revision.to_string());
        create_archive_directory(&output)?;
        for (digest, tile) in &set.tiles {
            check_scene_time(deadline)?;
            bytes += tile.bytes as u64;
            if bytes > max_bytes {
                return Err(Error::Limit("spatial archive bytes"));
            }
            let payload = read_tile(
                repo,
                source,
                *revision,
                *digest,
                tile,
                deadline.saturating_duration_since(Instant::now()),
            )?;
            publish_file(&output, &output.join(format!("{digest}.gbsc")), &payload)?;
        }
        publish_file(&output, &output.join("tiles.json"), &index)?;
        add_spatial_commitment(&mut fingerprint, *revision, &index);
    }
    sync_archive_directory(destination)?;
    check_scene_time(deadline)?;
    Ok(Some(SpatialArchiveReport {
        bytes,
        sets: sources.len(),
        tiles,
        digest: ContentId::hash(&fingerprint),
    }))
}

pub(super) fn check_existing(
    repo: &Repository,
    revision: ContentId,
    expected: &Path,
    existing: &Path,
    deadline: Instant,
) -> Result<()> {
    let (set, index) = read_index(repo, existing, revision)?;
    if index != read_export(&expected.join("tiles.json"), MAX_INDEX_BYTES)? {
        return Err(Error::Invalid(
            "scene package conflicts with an archived spatial set".into(),
        ));
    }
    for (digest, tile) in &set.tiles {
        check_scene_time(deadline)?;
        read_tile(
            repo,
            existing,
            revision,
            *digest,
            tile,
            deadline.saturating_duration_since(Instant::now()),
        )?;
    }
    Ok(())
}

pub(super) fn spatial_fingerprint() -> Vec<u8> {
    b"bimv-spatial-scene-backup-v1".to_vec()
}

pub(super) fn add_spatial_commitment(fingerprint: &mut Vec<u8>, revision: ContentId, index: &[u8]) {
    fingerprint.extend_from_slice(revision.as_bytes());
    fingerprint.extend_from_slice(ContentId::hash(index).as_bytes());
}
