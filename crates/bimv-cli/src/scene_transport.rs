// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Stream an indexed scene directory as a fixed-block exchange artifact.

use super::{
    INDEX, MAX_INDEX_BYTES, SCENES, SPATIAL, SceneLevel, SceneSet, SpatialArchiveReport,
    check_directory, check_entry_revisions, check_scene_time, create_archive_directory,
    decode_index, package_entries, private_archive_stage, publish_directory, read_index,
    sync_archive_directory, tiles,
};
use crate::scenes::SceneInventory;
use bimv_core::{ContentId, Error, ProjectId, Repository, Result};
use bimv_exchange::transfer::{Limits, build_scene_set_manifest};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
    time::Instant,
};

const SPATIAL_MAGIC: &[u8; 8] = b"GBSCSET2";
const SPATIAL_ENTRY_BYTES: u64 = 36;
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
    include_spatial: bool,
) -> Result<PreparedTransfer> {
    let deadline = Instant::now()
        .checked_add(limits.max_duration)
        .ok_or(Error::Limit("scene publication duration"))?;
    let stage = private_archive_stage(outbox, ".bimv-editor-scenes-")?;
    let package = stage.path().join("package");
    let packed = super::pack_selection(
        repository,
        repository_path,
        &package,
        vec![revision],
        limits.max_bundle_bytes,
        deadline,
        include_spatial,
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
    let (entries, spatial) = package_entries(input, &set, deadline)?;
    let parent = super::output_parent(output);
    if check_directory(parent)?.is_none() {
        return Err(Error::Invalid("scene output parent is missing".into()));
    }
    let stage = private_archive_stage(parent, ".bimv-scene-transfer-")?;
    let carrier = stage.path().join(CARRIER);
    let mut file = BufWriter::new(File::create(&carrier)?);
    let mut inventory = SceneInventory::new();
    file.write_all(if set.spatial.is_some() {
        SPATIAL_MAGIC
    } else {
        MAGIC
    })?;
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
    write_spatial(&mut file, &spatial, &set, deadline)?;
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
    #[serde(skip_serializing_if = "Option::is_none")]
    spatial: Option<SpatialArchiveReport>,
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
    let magic = read_array::<8>(&mut file)?;
    if magic != *MAGIC && magic != *SPATIAL_MAGIC {
        return Err(Error::Invalid("unsupported scene carrier version".into()));
    }
    let index_len = u32::from_be_bytes(read_array(&mut file)?) as usize;
    if index_len > MAX_INDEX_BYTES {
        return Err(Error::Limit("scene set index bytes"));
    }
    let mut index = vec![0; index_len];
    file.read_exact(&mut index)?;
    let set = decode_index(&index, max_bytes, Some(target.index))?;
    if set.spatial.is_some() != (magic == *SPATIAL_MAGIC) {
        return Err(Error::Invalid(
            "scene carrier version differs from its index".into(),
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
    revisions.extend(read_spatial(&mut file, &files, &set, deadline)?);
    revisions.sort_unstable();
    check_eof(&mut file)?;
    check_entry_revisions(&set, inventory.count, revisions.into_iter())?;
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
    let (entries, spatial) = package_entries(destination, &set, deadline)?;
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
    write_spatial(&mut io::sink(), &spatial, &set, deadline)?;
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
        spatial: set.spatial,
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
    let spatial_header = set
        .spatial
        .as_ref()
        .map_or(0, |report| report.sets as u64 * SPATIAL_ENTRY_BYTES);
    set.total_bytes()?
        .checked_add(
            PREFIX_BYTES + index as u64 + set.scenes.count as u64 * ENTRY_BYTES + spatial_header,
        )
        .filter(|bytes| *bytes <= maximum)
        .ok_or(Error::Limit("scene carrier bytes"))
}

struct SpatialCheck {
    bytes: u64,
    tiles: usize,
    fingerprint: Vec<u8>,
}

impl SpatialCheck {
    fn new() -> Self {
        Self {
            bytes: 0,
            tiles: 0,
            fingerprint: tiles::spatial_fingerprint(),
        }
    }

    fn add_bytes(&mut self, length: usize, report: &SpatialArchiveReport) -> Result<()> {
        self.bytes = self
            .bytes
            .checked_add(length as u64)
            .filter(|value| *value <= report.bytes)
            .ok_or(Error::Limit("scene carrier spatial bytes"))?;
        Ok(())
    }

    fn finish(self, report: &SpatialArchiveReport) -> Result<()> {
        if self.bytes != report.bytes
            || self.tiles != report.tiles
            || ContentId::hash(&self.fingerprint) != report.digest
        {
            return Err(Error::Integrity(
                "scene carrier spatial inventory differs from the index".into(),
            ));
        }
        Ok(())
    }
}

fn write_spatial(
    output: &mut impl Write,
    sources: &BTreeMap<ContentId, PathBuf>,
    set: &SceneSet,
    deadline: Instant,
) -> Result<()> {
    let Some(report) = &set.spatial else {
        return Ok(());
    };
    if sources.len() != report.sets {
        return Err(Error::Invalid(
            "scene carrier spatial set count differs from the index".into(),
        ));
    }
    let mut check = SpatialCheck::new();
    for (&revision, directory) in sources {
        check_scene_time(deadline)?;
        check_directory(directory)?
            .ok_or_else(|| Error::Invalid("spatial scene directory disappeared".into()))?;
        let index =
            super::super::read_export(&directory.join("tiles.json"), tiles::MAX_INDEX_BYTES)?;
        let tile_set = tiles::decode_tile_index(&index, set.project, revision)?;
        check.add_bytes(index.len(), report)?;
        tiles::add_spatial_commitment(&mut check.fingerprint, revision, &index);
        output.write_all(revision.as_bytes())?;
        output.write_all(&(index.len() as u32).to_be_bytes())?;
        output.write_all(&index)?;
        for (digest, tile) in tile_set.tiles {
            check_scene_time(deadline)?;
            check.add_bytes(tile.bytes, report)?;
            let bytes =
                super::super::read_export(&directory.join(format!("{digest}.gbsc")), tile.bytes)?;
            check_tile(&bytes, tile.bytes, digest)?;
            output.write_all(&bytes)?;
            check.tiles += 1;
            if check.tiles > report.tiles {
                return Err(Error::Limit("scene carrier spatial tile count"));
            }
        }
    }
    check.finish(report)
}

fn read_spatial(
    input: &mut impl Read,
    files: &Path,
    set: &SceneSet,
    deadline: Instant,
) -> Result<Vec<ContentId>> {
    let Some(report) = &set.spatial else {
        return Ok(Vec::new());
    };
    let root = files.join(SPATIAL);
    create_archive_directory(&root)?;
    let mut revisions = Vec::new();
    let mut check = SpatialCheck::new();
    for _ in 0..report.sets {
        check_scene_time(deadline)?;
        let revision = ContentId::from_bytes(read_array(input)?);
        if revisions
            .last()
            .is_some_and(|previous| *previous >= revision)
            || set.revisions.binary_search(&revision).is_err()
        {
            return Err(Error::Invalid(
                "invalid spatial carrier revision order".into(),
            ));
        }
        let length = u32::from_be_bytes(read_array(input)?) as usize;
        if length == 0 || length > tiles::MAX_INDEX_BYTES {
            return Err(Error::Limit("scene carrier tile index bytes"));
        }
        check.add_bytes(length, report)?;
        let mut index = vec![0; length];
        input.read_exact(&mut index)?;
        let tile_set = tiles::decode_tile_index(&index, set.project, revision)?;
        tiles::add_spatial_commitment(&mut check.fingerprint, revision, &index);
        let path = root.join(revision.to_string());
        create_archive_directory(&path)?;
        for (digest, tile) in tile_set.tiles {
            check_scene_time(deadline)?;
            check.add_bytes(tile.bytes, report)?;
            let mut bytes = vec![0; tile.bytes];
            input.read_exact(&mut bytes)?;
            check_tile(&bytes, tile.bytes, digest)?;
            write_synced(&path.join(format!("{digest}.gbsc")), &bytes)?;
            check.tiles += 1;
            if check.tiles > report.tiles {
                return Err(Error::Limit("scene carrier spatial tile count"));
            }
        }
        write_synced(&path.join("tiles.json"), &index)?;
        sync_archive_directory(&path)?;
        revisions.push(revision);
    }
    check.finish(report)?;
    sync_archive_directory(&root)?;
    Ok(revisions)
}

fn check_tile(bytes: &[u8], expected: usize, digest: ContentId) -> Result<()> {
    if bytes.len() != expected || ContentId::hash(bytes) != digest {
        return Err(Error::Integrity(
            "scene carrier tile checksum differs".into(),
        ));
    }
    Ok(())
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
