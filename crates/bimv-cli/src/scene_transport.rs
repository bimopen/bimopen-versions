// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Stream an indexed scene directory as a fixed-block exchange artifact.

use super::{
    INDEX, MAX_INDEX_BYTES, SCENES, SceneLevel, SceneSet, check_directory, check_entry_revisions,
    check_scene_time, create_archive_directory, decode_index, package_entries,
    private_archive_stage, publish_directory, read_index, sync_archive_directory,
};
use crate::scenes::SceneInventory;
use bimv_core::{ContentId, Error, ProjectId, Repository, Result};
use bimv_exchange::transfer::{Limits, build_scene_set_manifest};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, BufReader, BufWriter, Read, Write},
    path::Path,
    time::Instant,
};

const MAGIC: &[u8; 8] = b"GBSCSET1";
const CARRIER: &str = "scene-set.bin";
const MANIFEST: &str = "manifest.bin";
const PREFIX_BYTES: u64 = 12;
const ENTRY_BYTES: u64 = 41;

#[derive(Serialize)]
pub(crate) struct PreparedTransfer {
    transfer_id: ContentId,
    project: ProjectId,
    scene_index: ContentId,
    total_chunks: usize,
    total_bytes: u64,
}

pub(crate) fn publish_revision(
    repository: &Repository,
    repository_path: &Path,
    outbox: &Path,
    revision: ContentId,
    limits: Limits,
) -> Result<PreparedTransfer> {
    let deadline = Instant::now()
        .checked_add(limits.max_duration)
        .ok_or(Error::Limit("scene publication duration"))?;
    let stage = private_archive_stage(outbox, ".bimv-editor-scenes-")?;
    let package = stage.path().join("package");
    let packed = super::pack_retained(
        repository,
        repository_path,
        &package,
        vec![revision],
        limits.max_bundle_bytes,
        deadline,
    )?;
    prepare(
        &package,
        &outbox.join(revision.to_string()),
        packed.scene_index,
        limits,
        deadline,
    )
}

pub(crate) fn prepare(
    input: &Path,
    output: &Path,
    expected_index: ContentId,
    limits: Limits,
    deadline: Instant,
) -> Result<PreparedTransfer> {
    let (index, set) = read_index(input, limits.max_bundle_bytes, Some(expected_index))?;
    let total_bytes = carrier_bytes(&set, index.len(), limits.max_bundle_bytes)?;
    let entries = package_entries(input, &set, deadline)?;
    let parent = super::output_parent(output);
    if check_directory(parent)?.is_none() {
        return Err(Error::Invalid("scene output parent is missing".into()));
    }
    let stage = private_archive_stage(parent, ".bimv-scene-transfer-")?;
    let carrier = stage.path().join(CARRIER);
    let mut file = BufWriter::new(File::create(&carrier)?);
    let mut inventory = SceneInventory::new();
    file.write_all(MAGIC)?;
    file.write_all(&(index.len() as u32).to_be_bytes())?;
    file.write_all(&index)?;
    for ((revision, level), source) in entries {
        let (mut source, length) = crate::input::open_regular(
            &source,
            level.max_bytes() + 32,
            "saved scene",
            "saved scene bytes",
        )?;
        let length = length as u64;
        check_entry_length(&inventory, &set, level, length)?;
        file.write_all(revision.as_bytes())?;
        file.write_all(&[match level {
            SceneLevel::Detail => 0,
            SceneLevel::Preview => 1,
        }])?;
        file.write_all(&length.to_be_bytes())?;
        let digest = copy_wrapped(&mut source, &mut file, length, deadline)?;
        check_eof(&mut source)?;
        inventory.add(revision, level, length - 32, digest);
    }
    check_inventory(inventory, &set)?;
    file.flush()?;
    file.get_ref().sync_all()?;
    drop(file);
    let time_left = || Limits {
        max_duration: deadline.saturating_duration_since(Instant::now()),
        ..limits
    };
    let manifest = build_scene_set_manifest(&carrier, set.project, expected_index, time_left())?;
    if manifest.total_bytes != total_bytes {
        return Err(Error::Integrity("scene carrier length changed".into()));
    }
    let transfer_id = manifest.id(time_left())?;
    let encoded = manifest.encode(time_left())?;
    write_synced(&stage.path().join(MANIFEST), &encoded)?;
    check_scene_time(deadline)?;
    publish_directory(stage.path(), output, CARRIER, MANIFEST)?;
    Ok(PreparedTransfer {
        transfer_id,
        project: set.project,
        scene_index: expected_index,
        total_chunks: manifest.chunks.len(),
        total_bytes: manifest.total_bytes,
    })
}

#[derive(Serialize)]
pub(crate) struct UnpackedTransfer {
    project: ProjectId,
    scene_index: ContentId,
    revisions: Vec<ContentId>,
    scenes: crate::scenes::SceneArchiveReport,
}

#[derive(Clone, Copy)]
pub(crate) struct SceneTarget {
    pub project: ProjectId,
    pub index: ContentId,
    pub revision: Option<ContentId>,
}

impl SceneTarget {
    fn check(self, set: &SceneSet) -> Result<()> {
        if set.project != self.project
            || self
                .revision
                .is_some_and(|revision| set.revisions.binary_search(&revision).is_err())
        {
            return Err(Error::Integrity(
                "scene set differs from the requested project or revision".into(),
            ));
        }
        Ok(())
    }
}

pub(crate) fn unpack(
    file: impl Read,
    length: u64,
    inbox: &Path,
    target: SceneTarget,
    max_bytes: u64,
    deadline: Instant,
) -> Result<UnpackedTransfer> {
    let destination = inbox.join(target.index.to_string());
    if check_directory(&destination)?.is_some() {
        return verify_published(&destination, length, target, max_bytes, deadline);
    }

    let mut file = BufReader::new(file);
    if read_array::<8>(&mut file)? != *MAGIC {
        return Err(Error::Invalid("unsupported scene carrier version".into()));
    }
    let index_len = u32::from_be_bytes(read_array(&mut file)?) as usize;
    if index_len > MAX_INDEX_BYTES {
        return Err(Error::Limit("scene set index bytes"));
    }
    let mut index = vec![0; index_len];
    file.read_exact(&mut index)?;
    let set = decode_index(&index, max_bytes, Some(target.index))?;
    if set.spatial.is_some() {
        return Err(Error::Invalid(
            "scene carrier requires a version-1 scene package".into(),
        ));
    }
    target.check(&set)?;
    if carrier_bytes(&set, index.len(), max_bytes)? != length {
        return Err(Error::Invalid(
            "scene carrier contents differ from the manifest".into(),
        ));
    }

    let stage = private_archive_stage(inbox, ".bimv-scene-transfer-")?;
    let files = stage.path().join(SCENES);
    create_archive_directory(&files)?;
    let mut inventory = SceneInventory::new();
    let mut revisions = Vec::with_capacity(set.scenes.count);
    let mut previous = None;
    for _ in 0..set.scenes.count {
        check_scene_time(deadline)?;
        let revision = ContentId::from_bytes(read_array(&mut file)?);
        let level = match read_array(&mut file)? {
            [0] => SceneLevel::Detail,
            [1] => SceneLevel::Preview,
            _ => return Err(Error::Invalid("invalid scene carrier level".into())),
        };
        let row = (revision, level);
        if previous.is_some_and(|previous| previous >= row)
            || set.revisions.binary_search(&revision).is_err()
        {
            return Err(Error::Invalid(
                "invalid scene carrier record order or revision".into(),
            ));
        }
        let length = u64::from_be_bytes(read_array(&mut file)?);
        check_entry_length(&inventory, &set, level, length)?;
        let mut output = File::create(level.archive_entry(&files, revision))?;
        let digest = copy_wrapped(&mut file, &mut output, length, deadline)?;
        output.sync_all()?;
        inventory.add(revision, level, length - 32, digest);
        revisions.push(revision);
        previous = Some(row);
    }
    check_eof(&mut file)?;
    check_entry_revisions(&set, revisions.len(), revisions.into_iter())?;
    check_inventory(inventory, &set)?;
    sync_archive_directory(&files)?;
    write_synced(&stage.path().join(INDEX), &index)?;
    check_scene_time(deadline)?;
    match publish_directory(stage.path(), &destination, SCENES, INDEX) {
        Ok(()) => Ok(unpacked(set, target.index)),
        Err(Error::Io(error)) if error.kind() == io::ErrorKind::AlreadyExists => {
            verify_published(&destination, length, target, max_bytes, deadline)
        }
        Err(error) => Err(error),
    }
}

fn verify_published(
    destination: &Path,
    length: u64,
    target: SceneTarget,
    max_bytes: u64,
    deadline: Instant,
) -> Result<UnpackedTransfer> {
    let (index, set) = read_index(destination, max_bytes, Some(target.index))?;
    target.check(&set)?;
    if carrier_bytes(&set, index.len(), max_bytes)? != length {
        return Err(Error::Integrity(
            "published scene set differs from the manifest".into(),
        ));
    }
    let entries = package_entries(destination, &set, deadline)?;
    let mut inventory = SceneInventory::new();
    for ((revision, level), source) in entries {
        let (mut source, size) = crate::input::open_regular(
            &source,
            level.max_bytes() + 32,
            "saved scene",
            "saved scene bytes",
        )?;
        let size = size as u64;
        check_entry_length(&inventory, &set, level, size)?;
        let digest = copy_wrapped(&mut source, &mut io::sink(), size, deadline)?;
        check_eof(&mut source)?;
        inventory.add(revision, level, size - 32, digest);
    }
    check_inventory(inventory, &set)?;
    check_scene_time(deadline)?;
    sync_archive_directory(destination)?;
    sync_archive_directory(super::output_parent(destination))?;
    Ok(unpacked(set, target.index))
}

fn unpacked(set: SceneSet, scene_index: ContentId) -> UnpackedTransfer {
    UnpackedTransfer {
        project: set.project,
        scene_index,
        revisions: set.revisions,
        scenes: set.scenes,
    }
}

fn check_entry_length(
    inventory: &SceneInventory,
    set: &SceneSet,
    level: SceneLevel,
    length: u64,
) -> Result<()> {
    if !(33..=level.max_bytes() as u64 + 32).contains(&length)
        || length > set.scenes.bytes - inventory.bytes
    {
        return Err(Error::Limit("scene carrier entry bytes"));
    }
    Ok(())
}

fn carrier_bytes(set: &SceneSet, index: usize, maximum: u64) -> Result<u64> {
    set.scenes
        .bytes
        .checked_add(PREFIX_BYTES + index as u64 + set.scenes.count as u64 * ENTRY_BYTES)
        .filter(|bytes| *bytes <= maximum)
        .ok_or(Error::Limit("scene carrier bytes"))
}

fn copy_wrapped(
    input: &mut impl Read,
    output: &mut impl Write,
    length: u64,
    deadline: Instant,
) -> Result<ContentId> {
    let digest = ContentId::from_bytes(read_array(input)?);
    output.write_all(digest.as_bytes())?;
    let mut state = Sha256::new();
    let mut buffer = [0; 64 * 1024];
    let mut left = length - 32;
    while left != 0 {
        check_scene_time(deadline)?;
        let size = left.min(buffer.len() as u64) as usize;
        let part = &mut buffer[..size];
        input.read_exact(part)?;
        state.update(&*part);
        output.write_all(part)?;
        left -= size as u64;
    }
    if digest != ContentId::from_bytes(state.finalize().into()) {
        return Err(Error::Integrity(
            "scene carrier entry checksum differs".into(),
        ));
    }
    Ok(digest)
}

fn read_array<const N: usize>(input: &mut impl Read) -> Result<[u8; N]> {
    let mut bytes = [0; N];
    input.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn check_eof(input: &mut impl Read) -> Result<()> {
    if input.read(&mut [0])? != 0 {
        return Err(Error::Integrity("unexpected trailing scene bytes".into()));
    }
    Ok(())
}

fn check_inventory(inventory: SceneInventory, set: &SceneSet) -> Result<()> {
    if inventory.report() != set.scenes {
        return Err(Error::Integrity(
            "scene carrier inventory differs from the index".into(),
        ));
    }
    Ok(())
}

fn write_synced(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut file = File::create(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}
