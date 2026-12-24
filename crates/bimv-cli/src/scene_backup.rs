// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Optional packaging of the canonical history backup and derived scenes.

use crate::scenes::{
    SPATIAL, SceneArchiveReport, SpatialArchiveReport, copy_archive, copy_spatial,
    create_archive_directory, private_archive_stage, sync_archive_directory,
};
use bimv_core::{BackupReport, ContentId, Error, MaintenanceLimits, ProjectId, Repository, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{self, Write},
    path::Path,
    time::{Duration, Instant},
};

const HISTORY: &str = "history.bimv";
const SCENES: &str = "scenes";
const INDEX: &str = "scene-index.json";
const MAX_INDEX_BYTES: usize = 4096;
const VERSION: u8 = 1;
const SPATIAL_VERSION: u8 = 2;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct SceneIndex {
    version: u8,
    project: ProjectId,
    snapshot: ContentId,
    scenes: SceneArchiveReport,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    spatial: Option<SpatialArchiveReport>,
}

#[derive(Serialize)]
pub(crate) struct BackupWithScenes {
    #[serde(flatten)]
    history: BackupReport,
    scenes: SceneArchiveReport,
    #[serde(skip_serializing_if = "Option::is_none")]
    spatial: Option<SpatialArchiveReport>,
    scene_index: ContentId,
}

pub(crate) fn export(
    source: &Path,
    output: &Path,
    limits: MaintenanceLimits,
) -> Result<BackupWithScenes> {
    let deadline = deadline(limits.max_duration)?;
    let parent = parent_of(output);
    match fs::symlink_metadata(output) {
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "backup destination already exists",
            )
            .into());
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let staging = private_archive_stage(parent, ".bimv-scene-backup-")?;
    let repo = Repository::open(source)?;
    let history = repo.export_backup(
        staging.path().join(HISTORY),
        remaining_time(limits, deadline)?,
    )?;
    let max_scene_bytes = remaining_bytes(limits.max_bytes, history.bytes)?;
    let scenes = copy_archive(
        &repo,
        &source.join(SCENES),
        &staging.path().join(SCENES),
        max_scene_bytes,
        deadline,
        false,
        true,
    )?;
    let max_spatial_bytes = remaining_bytes(max_scene_bytes, scenes.bytes)?;
    let spatial = copy_spatial(
        &repo,
        source,
        &staging.path().join(SCENES).join(SPATIAL),
        max_spatial_bytes,
        deadline,
    )?;
    let spatial_bytes = spatial.as_ref().map_or(0, |report| report.bytes);
    let index = SceneIndex {
        version: if spatial.is_some() {
            SPATIAL_VERSION
        } else {
            VERSION
        },
        project: history.project,
        snapshot: history.snapshot,
        scenes,
        spatial,
    };
    let bytes = serde_json::to_vec(&index)
        .map_err(|error| Error::Invalid(format!("could not encode scene index: {error}")))?;
    remaining_bytes(
        remaining_bytes(max_spatial_bytes, spatial_bytes)?,
        bytes.len() as u64,
    )?;
    let digest = ContentId::hash(&bytes);
    let mut file = File::create(staging.path().join(INDEX))?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    drop(file);
    drop(repo);

    remaining_time(limits, deadline)?;
    create_archive_directory(output)?;
    let publish: Result<()> = (|| {
        fs::rename(staging.path().join(SCENES), output.join(SCENES))?;
        fs::rename(staging.path().join(INDEX), output.join(INDEX))?;
        sync_archive_directory(output)?;
        fs::rename(staging.path().join(HISTORY), output.join(HISTORY))?;
        sync_archive_directory(output)?;
        sync_archive_directory(parent)?;
        Ok(())
    })();
    publish.map_err(|error| {
        Error::StorageUncertain(format!(
            "scene backup publication requires inspection: {error}"
        ))
    })?;
    Ok(BackupWithScenes {
        history,
        scenes: index.scenes,
        spatial: index.spatial,
        scene_index: digest,
    })
}

pub(crate) fn restore(
    source: &Path,
    destination: &Path,
    expected_snapshot: Option<ContentId>,
    expected_index: Option<ContentId>,
    limits: MaintenanceLimits,
) -> Result<BackupWithScenes> {
    let deadline = deadline(limits.max_duration)?;
    let bytes = crate::input::read_regular(
        &source.join(INDEX),
        MAX_INDEX_BYTES,
        "scene index",
        "scene index bytes",
    )?;
    let digest = ContentId::hash(&bytes);
    if expected_index.is_some_and(|expected| expected != digest) {
        return Err(Error::Integrity(
            "backup does not match the expected scene index".into(),
        ));
    }
    let index: SceneIndex =
        serde_json::from_slice(&bytes).map_err(|_| Error::Invalid("invalid scene index".into()))?;
    if !matches!(
        (index.version, index.spatial.is_some()),
        (VERSION, false) | (SPATIAL_VERSION, true)
    ) {
        return Err(Error::Invalid("unsupported scene index version".into()));
    }
    let remaining = remaining_bytes(limits.max_bytes, bytes.len() as u64)?;
    let pending_spatial = index.spatial.as_ref().map_or(0, |report| report.bytes);
    let model_limit = remaining_bytes(
        remaining_bytes(remaining, index.scenes.bytes)?,
        pending_spatial,
    )?;
    let history_path = source.join(HISTORY);
    if !fs::symlink_metadata(&history_path)?.is_file() {
        return Err(Error::Invalid(
            "scene backup history must be a non-symlink file".into(),
        ));
    }
    let snapshot = expected_snapshot.unwrap_or(index.snapshot);
    if index.snapshot != snapshot {
        return Err(Error::Integrity(
            "scene index names another backup snapshot".into(),
        ));
    }
    let (_repository, history, scenes) = Repository::restore_backup_with_attachment(
        &history_path,
        destination,
        Some(snapshot),
        remaining_time(
            MaintenanceLimits {
                max_bytes: model_limit,
                ..limits
            },
            deadline,
        )?,
        SCENES,
        |repository, staged_scenes, report| {
            if index.project != report.project || index.snapshot != report.snapshot {
                return Err(Error::Integrity(
                    "scene index names another project or backup snapshot".into(),
                ));
            }
            let scenes = copy_archive(
                repository,
                &source.join(SCENES),
                staged_scenes,
                index.scenes.bytes,
                deadline,
                true,
                index.spatial.is_some(),
            )?;
            if scenes != index.scenes {
                return Err(Error::Integrity(
                    "saved scenes do not match the backup index".into(),
                ));
            }
            if let Some(expected) = &index.spatial {
                let spatial = copy_spatial(
                    repository,
                    source,
                    &staged_scenes.join(SPATIAL),
                    expected.bytes,
                    deadline,
                )?;
                if spatial.as_ref() != Some(expected) {
                    return Err(Error::Integrity(
                        "spatial scenes do not match the backup index".into(),
                    ));
                }
            }
            Ok(scenes)
        },
    )?;
    Ok(BackupWithScenes {
        history,
        scenes,
        spatial: index.spatial,
        scene_index: digest,
    })
}

fn deadline(duration: Duration) -> Result<Instant> {
    Instant::now()
        .checked_add(duration)
        .ok_or(Error::Limit("scene backup duration"))
}

fn remaining_time(mut limits: MaintenanceLimits, deadline: Instant) -> Result<MaintenanceLimits> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(Error::Limit("scene backup duration"));
    }
    let elapsed = limits.max_duration.saturating_sub(remaining);
    limits.max_duration = remaining;
    limits.rebase_audit.max_duration = limits.rebase_audit.max_duration.saturating_sub(elapsed);
    Ok(limits)
}

fn remaining_bytes(maximum: u64, used: u64) -> Result<u64> {
    maximum
        .checked_sub(used)
        .ok_or(Error::Limit("scene backup bytes"))
}

fn parent_of(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}
