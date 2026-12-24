// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Portable selection of derived scene data for an existing model history.

use super::{
    SCENE_PACKAGE_REVISION_LIMIT, SceneArchiveReport, SceneEntries, SceneLevel, ScenePackageLimits,
    archive_entries, check_directory, check_scene_time, copy_entries, create_archive_directory,
    ensure_archive, private_archive_stage, read_scene_file, sync_archive_directory,
};
use bimv_core::{ContentId, Error, ProjectId, Repository, Result};
use serde::{Deserialize, Serialize};
use std::{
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
const MAX_INDEX_BYTES: usize = 32 * 1024;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct SceneSet {
    version: u8,
    project: ProjectId,
    revisions: Vec<ContentId>,
    scenes: SceneArchiveReport,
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
}

pub(super) fn pack(
    path: &Path,
    output: &Path,
    revisions: Vec<ContentId>,
    limits: ScenePackageLimits,
) -> Result<PackedScenes> {
    let deadline = package_deadline(&limits)?;
    let repo = Repository::open(path)?;
    pack_retained(&repo, path, output, revisions, limits.max_bytes, deadline)
}

fn pack_retained(
    repo: &Repository,
    path: &Path,
    output: &Path,
    mut revisions: Vec<ContentId>,
    max_bytes: u64,
    deadline: Instant,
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
        if entries.len() == before {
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
    let set = SceneSet {
        version: VERSION,
        project: repo.project(),
        revisions: found,
        scenes,
    };
    let index = serde_json::to_vec(&set)
        .map_err(|error| Error::Invalid(format!("could not encode scene set index: {error}")))?;
    if index.len() > MAX_INDEX_BYTES {
        return Err(Error::Limit("scene set index bytes"));
    }
    check_bytes(max_bytes, index.len(), set.scenes.bytes)?;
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
    prepare_unpack(&repo, path, input, expected_index, limits)?.publish()
}

pub(super) fn prepare_unpack(
    repo: &Repository,
    path: &Path,
    input: &Path,
    expected_index: Option<ContentId>,
    limits: ScenePackageLimits,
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
    let entries = package_entries(input, &set, deadline)?;

    let stage = private_archive_stage(path, ".bimv-scene-set-")?;
    let staged_scenes = stage.path().join(SCENES);
    let observed = copy_entries(repo, &entries, &staged_scenes, set.scenes.bytes, deadline)?;
    if observed != set.scenes {
        return Err(Error::Invalid(
            "scene package bytes differ from the index".into(),
        ));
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
        set,
        scene_index,
    })
}

pub(super) struct PreparedSceneSet {
    _stage: tempfile::TempDir,
    repository: PathBuf,
    fresh: Vec<(PathBuf, PathBuf)>,
    set: SceneSet,
    scene_index: ContentId,
}

impl PreparedSceneSet {
    pub(super) fn publish(self) -> Result<UnpackedScenes> {
        let installed = self.fresh.len();
        let publication: Result<()> = (|| {
            let archive = ensure_archive(&self.repository)?;
            for (staged, target) in self.fresh {
                tempfile::TempPath::try_from_path(staged)?
                    .persist_noclobber(target)
                    .map_err(|error| error.error)?;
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
    if set.version != VERSION {
        return Err(Error::Invalid("unsupported scene set version".into()));
    }
    check_revisions(&set.revisions)?;
    if !(set.revisions.len()..=set.revisions.len() * 2).contains(&set.scenes.count) {
        return Err(Error::Invalid("invalid scene package count".into()));
    }
    check_bytes(max_bytes, index.len(), set.scenes.bytes)?;
    Ok(set)
}

fn package_entries(input: &Path, set: &SceneSet, deadline: Instant) -> Result<SceneEntries> {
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
