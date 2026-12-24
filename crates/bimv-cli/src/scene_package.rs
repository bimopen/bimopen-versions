// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Portable selection of derived scene data for an existing model history.

use super::{
    SCENE_PACKAGE_REVISION_LIMIT, SPATIAL, SceneArchiveReport, SceneEntries, SceneLevel,
    ScenePackageLimits, SpatialArchiveReport, archive_entries, check_directory, check_scene_time,
    copy_entries, create_archive_directory, ensure_archive, private_archive_stage, read_scene_file,
    sync_archive_directory, tiles,
};
use bimv_core::{ContentId, Error, ProjectId, Repository, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

#[path = "scene_transport.rs"]
pub(crate) mod transport;

const INDEX: &str = "scene-set.json";
const SCENES: &str = "scenes";
const VERSION: u8 = 1;
const SPATIAL_VERSION: u8 = 2;
const MAX_INDEX_BYTES: usize = 32 * 1024;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct SceneSet {
    version: u8,
    project: ProjectId,
    revisions: Vec<ContentId>,
    scenes: SceneArchiveReport,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    spatial: Option<SpatialArchiveReport>,
}

#[derive(Serialize)]
pub(super) struct PackedScenes {
    #[serde(flatten)]
    set: SceneSet,
    scene_index: ContentId,
    missing_revisions: Vec<ContentId>,
}

#[derive(Serialize)]
pub(crate) struct UnpackedScenes {
    #[serde(flatten)]
    set: SceneSet,
    scene_index: ContentId,
    installed: usize,
    already_present: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    spatial_installed: Option<usize>,
}

pub(super) fn pack(
    path: &Path,
    output: &Path,
    revisions: Vec<ContentId>,
    limits: ScenePackageLimits,
    include_spatial: bool,
) -> Result<PackedScenes> {
    let deadline = package_deadline(&limits)?;
    let repo = Repository::open(path)?;
    pack_selection(
        &repo,
        path,
        output,
        revisions,
        limits.max_bytes,
        deadline,
        include_spatial,
    )
}

fn pack_retained(
    repo: &Repository,
    path: &Path,
    output: &Path,
    revisions: Vec<ContentId>,
    max_bytes: u64,
    deadline: Instant,
) -> Result<PackedScenes> {
    pack_selection(repo, path, output, revisions, max_bytes, deadline, false)
}

fn pack_selection(
    repo: &Repository,
    path: &Path,
    output: &Path,
    mut revisions: Vec<ContentId>,
    max_bytes: u64,
    deadline: Instant,
    include_spatial: bool,
) -> Result<PackedScenes> {
    revisions.sort_unstable();
    check_revisions(&revisions)?;
    match fs::symlink_metadata(output) {
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "scene package destination already exists",
            )
            .into());
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let archive = path.join(SCENES);
    let has_archive = check_directory(&archive)?.is_some();
    let mut entries = SceneEntries::new();
    let mut spatial_sources = BTreeMap::new();
    let mut found = Vec::new();
    let mut missing_revisions = Vec::new();
    for revision in revisions {
        check_scene_time(deadline)?;
        repo.revision(revision)?;
        let before = entries.len();
        if has_archive {
            for level in [SceneLevel::Detail, SceneLevel::Preview] {
                let file = level.archive_entry(&archive, revision);
                match fs::symlink_metadata(&file) {
                    Ok(_) => {
                        entries.insert((revision, level), file);
                    }
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error.into()),
                }
            }
        }
        if include_spatial && let Some(directory) = tiles::tile_directory(path, revision)? {
            spatial_sources.insert(revision, directory);
        }
        if entries.len() == before && !spatial_sources.contains_key(&revision) {
            missing_revisions.push(revision);
        } else {
            found.push(revision);
        }
    }
    if found.is_empty() {
        return Err(Error::Invalid(
            "none of the selected revisions has an archived scene".into(),
        ));
    }
    let parent = output_parent(output);
    let stage = private_archive_stage(parent, ".bimv-scene-set-")?;
    let scenes = copy_entries(
        repo,
        &entries,
        &stage.path().join(SCENES),
        max_bytes,
        deadline,
    )?;
    let spatial = tiles::copy_spatial_entries(
        repo,
        &spatial_sources,
        &stage.path().join(SCENES).join(SPATIAL),
        max_bytes - scenes.bytes,
        deadline,
    )?;
    let set = SceneSet {
        version: if spatial.is_some() {
            SPATIAL_VERSION
        } else {
            VERSION
        },
        project: repo.project(),
        revisions: found,
        scenes,
        spatial,
    };
    let index = serde_json::to_vec(&set)
        .map_err(|error| Error::Invalid(format!("could not encode scene set index: {error}")))?;
    if index.len() > MAX_INDEX_BYTES {
        return Err(Error::Limit("scene set index bytes"));
    }
    check_bytes(max_bytes, index.len(), set.total_bytes()?)?;
    let scene_index = ContentId::hash(&index);
    {
        let mut file = File::create(stage.path().join(INDEX))?;
        file.write_all(&index)?;
        file.sync_all()?;
    }

    check_scene_time(deadline)?;
    publish_directory(stage.path(), output, SCENES, INDEX)?;
    Ok(PackedScenes {
        set,
        scene_index,
        missing_revisions,
    })
}

pub(super) fn unpack(
    path: &Path,
    input: &Path,
    expected_index: Option<ContentId>,
    limits: ScenePackageLimits,
) -> Result<UnpackedScenes> {
    let repo = Repository::open(path)?;
    prepare_selection(&repo, path, input, expected_index, limits, true)?.publish()
}

pub(super) fn prepare_unpack(
    repo: &Repository,
    path: &Path,
    input: &Path,
    expected_index: Option<ContentId>,
    limits: ScenePackageLimits,
) -> Result<PreparedSceneSet> {
    prepare_selection(repo, path, input, expected_index, limits, false)
}

fn prepare_selection(
    repo: &Repository,
    path: &Path,
    input: &Path,
    expected_index: Option<ContentId>,
    limits: ScenePackageLimits,
    include_spatial: bool,
) -> Result<PreparedSceneSet> {
    let deadline = package_deadline(&limits)?;
    let (index, set) = read_index(input, limits.max_bytes, expected_index)?;
    let scene_index = ContentId::hash(&index);

    if repo.project() != set.project {
        return Err(Error::Invalid("scene package names another project".into()));
    }
    for &revision in &set.revisions {
        check_scene_time(deadline)?;
        repo.revision(revision)?;
    }
    if set.spatial.is_some() && !include_spatial {
        return Err(Error::Invalid(
            "this transport requires a version-1 scene package".into(),
        ));
    }
    let entries = archive_entries(&input.join(SCENES), deadline, true, set.spatial.is_some())?;
    let spatial_sources = if set.spatial.is_some() {
        tiles::spatial_sources(input, deadline)?
    } else {
        BTreeMap::new()
    };
    let found: BTreeSet<_> = entries
        .keys()
        .map(|(revision, _)| *revision)
        .chain(spatial_sources.keys().copied())
        .collect();
    check_entry_revisions(&set, entries.len(), found.into_iter())?;

    let stage = private_archive_stage(path, ".bimv-scene-set-")?;
    let staged_scenes = stage.path().join(SCENES);
    let observed = copy_entries(repo, &entries, &staged_scenes, set.scenes.bytes, deadline)?;
    if observed != set.scenes {
        return Err(Error::Invalid(
            "scene package bytes differ from the index".into(),
        ));
    }
    let mut fresh_spatial = Vec::new();
    if let Some(expected) = &set.spatial {
        let staged_spatial = staged_scenes.join(SPATIAL);
        let observed = tiles::copy_spatial_entries(
            repo,
            &spatial_sources,
            &staged_spatial,
            expected.bytes,
            deadline,
        )?;
        if observed.as_ref() != Some(expected) {
            return Err(Error::Invalid(
                "spatial scene package bytes differ from the index".into(),
            ));
        }
        for &revision in spatial_sources.keys() {
            let staged = staged_spatial.join(revision.to_string());
            if let Some(existing) = tiles::tile_directory(path, revision)? {
                tiles::check_existing(repo, revision, &staged, &existing, deadline)?;
            } else {
                fresh_spatial.push((staged, revision));
            }
        }
    }
    let destination = path.join(SCENES);
    check_directory(&destination)?;
    let mut fresh = Vec::new();
    for &(revision, level) in entries.keys() {
        check_scene_time(deadline)?;
        let staged = level.archive_entry(&staged_scenes, revision);
        let target = level.archive_entry(&destination, revision);
        if let Some(existing) = read_scene_file(&target, level.max_bytes())? {
            if read_scene_file(&staged, level.max_bytes())?.as_ref() != Some(&existing) {
                return Err(Error::Invalid(
                    "scene package conflicts with an archived scene".into(),
                ));
            }
        } else {
            fresh.push((staged, target));
        }
    }

    check_scene_time(deadline)?;
    Ok(PreparedSceneSet {
        _stage: stage,
        repository: path.to_owned(),
        fresh,
        fresh_spatial,
        set,
        scene_index,
    })
}

pub(super) struct PreparedSceneSet {
    _stage: tempfile::TempDir,
    repository: PathBuf,
    fresh: Vec<(PathBuf, PathBuf)>,
    fresh_spatial: Vec<(PathBuf, ContentId)>,
    set: SceneSet,
    scene_index: ContentId,
}

impl PreparedSceneSet {
    pub(super) fn publish(self) -> Result<UnpackedScenes> {
        let installed = self.fresh.len();
        let spatial_installed = self.set.spatial.as_ref().map(|_| self.fresh_spatial.len());
        let publication: Result<()> = (|| {
            let archive = ensure_archive(&self.repository)?;
            for (staged, target) in self.fresh {
                tempfile::TempPath::try_from_path(staged)?
                    .persist_noclobber(target)
                    .map_err(|error| error.error)?;
            }
            if !self.fresh_spatial.is_empty() {
                let spatial = archive.join(SPATIAL);
                if check_directory(&spatial)?.is_none() {
                    create_archive_directory(&spatial)?;
                }
                for (staged, revision) in self.fresh_spatial {
                    fs::rename(staged, spatial.join(revision.to_string()))?;
                }
                sync_archive_directory(&spatial)?;
            }
            sync_archive_directory(&archive)
        })();
        publication.map_err(|error| {
            Error::StorageUncertain(format!(
                "scene installation requires inspection or exact retry: {error}"
            ))
        })?;
        let already_present = self.set.scenes.count - installed;
        Ok(UnpackedScenes {
            set: self.set,
            scene_index: self.scene_index,
            installed,
            already_present,
            spatial_installed,
        })
    }
}

fn output_parent(output: &Path) -> &Path {
    output
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

// Reserve the final name without clobbering and publish the index last.
fn publish_directory(stage: &Path, output: &Path, data: &str, index: &str) -> Result<()> {
    create_archive_directory(output)?;
    let publication = (|| {
        fs::rename(stage.join(data), output.join(data))?;
        sync_archive_directory(output)?;
        fs::rename(stage.join(index), output.join(index))?;
        sync_archive_directory(output)?;
        sync_archive_directory(output_parent(output))
    })();
    publication.map_err(|error| {
        Error::StorageUncertain(format!(
            "scene package publication requires inspection: {error}"
        ))
    })
}

fn read_index(
    input: &Path,
    max_bytes: u64,
    expected: Option<ContentId>,
) -> Result<(Vec<u8>, SceneSet)> {
    if check_directory(input)?.is_none() {
        return Err(Error::Invalid("scene package directory is missing".into()));
    }
    let index = crate::input::read_regular(
        &input.join(INDEX),
        MAX_INDEX_BYTES,
        "scene set index",
        "scene set index bytes",
    )?;
    let set = decode_index(&index, max_bytes, expected)?;
    Ok((index, set))
}

fn decode_index(index: &[u8], max_bytes: u64, expected: Option<ContentId>) -> Result<SceneSet> {
    if expected.is_some_and(|expected| expected != ContentId::hash(index)) {
        return Err(Error::Invalid(
            "scene package does not match the expected index".into(),
        ));
    }
    let set: SceneSet = serde_json::from_slice(index)
        .map_err(|_| Error::Invalid("invalid scene set index".into()))?;
    if !matches!(
        (set.version, set.spatial.is_some()),
        (VERSION, false) | (SPATIAL_VERSION, true)
    ) {
        return Err(Error::Invalid("unsupported scene set version".into()));
    }
    check_revisions(&set.revisions)?;
    let spatial_sets = set.spatial.as_ref().map_or(0, |report| report.sets);
    if set.scenes.count > set.revisions.len() * 2
        || spatial_sets > set.revisions.len()
        || set.scenes.count + spatial_sets < set.revisions.len()
        || (set.spatial.is_some() && spatial_sets == 0)
    {
        return Err(Error::Invalid("invalid scene package count".into()));
    }
    check_bytes(max_bytes, index.len(), set.total_bytes()?)?;
    Ok(set)
}

impl SceneSet {
    fn total_bytes(&self) -> Result<u64> {
        self.scenes
            .bytes
            .checked_add(self.spatial.as_ref().map_or(0, |report| report.bytes))
            .ok_or(Error::Limit("scene package bytes"))
    }
}

fn package_entries(input: &Path, set: &SceneSet, deadline: Instant) -> Result<SceneEntries> {
    if set.spatial.is_some() {
        return Err(Error::Invalid(
            "this transport requires a version-1 scene package".into(),
        ));
    }
    let entries = archive_entries(&input.join(SCENES), deadline, true, false)?;
    check_entry_revisions(
        set,
        entries.len(),
        entries.keys().map(|(revision, _)| *revision),
    )?;
    Ok(entries)
}

fn check_entry_revisions(
    set: &SceneSet,
    count: usize,
    revisions: impl Iterator<Item = ContentId>,
) -> Result<()> {
    if count != set.scenes.count {
        return Err(Error::Invalid(
            "scene package count differs from the index".into(),
        ));
    }
    let mut found: Vec<_> = revisions.collect();
    found.dedup();
    if found != set.revisions {
        return Err(Error::Invalid(
            "scene package revisions differ from the index".into(),
        ));
    }
    Ok(())
}

fn check_revisions(revisions: &[ContentId]) -> Result<()> {
    if revisions.is_empty() || revisions.len() > SCENE_PACKAGE_REVISION_LIMIT {
        return Err(Error::Limit("scene package revision count"));
    }
    if !revisions.windows(2).all(|pair| pair[0] < pair[1]) {
        return Err(Error::Invalid(
            "scene package revisions must be unique and canonical".into(),
        ));
    }
    Ok(())
}

fn package_deadline(limits: &ScenePackageLimits) -> Result<Instant> {
    Instant::now()
        .checked_add(Duration::from_secs(limits.max_seconds))
        .ok_or(Error::Limit("scene package duration"))
}

fn check_bytes(maximum: u64, index: usize, scenes: u64) -> Result<()> {
    if maximum
        .checked_sub(index as u64)
        .is_none_or(|remaining| scenes > remaining)
    {
        return Err(Error::Limit("scene package bytes"));
    }
    Ok(())
}
