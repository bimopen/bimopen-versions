// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Bounded offline transport; checksums do not authenticate the sender.
use crate::{Advertisement, BundleHeader, ExchangeLimits};
use gitb_core::{
    ContentId, Error, MaintenanceLimits, ProjectId, Repository, RepositoryProfile, Result,
    VerificationReport,
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    fs::{File, OpenOptions},
    io::{BufReader, BufWriter, Read, Write},
    path::Path,
    time::Instant,
};

const MAGIC: &[u8; 8] = b"GBEXCH\x01\0";
const MAGIC_DAG: &[u8; 8] = b"GBEXCH\x02\0";
const CHUNK: usize = 64 * 1024;

#[derive(Clone, Debug, Serialize)]
pub struct BundleReport {
    pub project: ProjectId,
    pub checksum: ContentId,
    pub backup_snapshot: ContentId,
    pub bytes: u64,
    pub payload_bytes: u64,
    pub advertisements: u64,
    pub verification: VerificationReport,
}

/// A privately staged, fully verified LocalDraft source. Public access cannot
/// mutate its repository; advertisements remain unauthenticated origin claims.
pub struct StagedBundle {
    // Repository must close before its directory is removed on Windows.
    repository: Repository,
    header: BundleHeader,
    report: BundleReport,
    _staging: tempfile::TempDir,
}
impl StagedBundle {
    pub(crate) fn repository(&self) -> &Repository {
        &self.repository
    }
    pub fn project(&self) -> ProjectId {
        self.header.project
    }
    pub fn advertisements(&self) -> &[Advertisement] {
        &self.header.advertisements
    }
    pub fn checksum(&self) -> ContentId {
        self.report.checksum
    }
    pub fn report(&self) -> &BundleReport {
        &self.report
    }
}
fn remaining(limits: ExchangeLimits, start: Instant) -> Result<MaintenanceLimits> {
    let duration = limits
        .maintenance
        .max_duration
        .checked_sub(start.elapsed())
        .filter(|duration| !duration.is_zero())
        .ok_or(Error::Limit("exchange duration"))?;
    Ok(MaintenanceLimits {
        max_duration: duration,
        ..limits.maintenance
    })
}
fn total_bytes(header: usize, payload: u64, limits: ExchangeLimits) -> Result<u64> {
    let header =
        u64::try_from(header).map_err(|_| Error::Limit("exchange metadata address space"))?;
    let total = 16u64
        .checked_add(header)
        .and_then(|n| n.checked_add(payload))
        .and_then(|n| n.checked_add(32))
        .ok_or(Error::Limit("exchange bundle bytes"))?;
    if total > limits.max_bundle_bytes {
        return Err(Error::Limit("exchange bundle bytes"));
    }
    Ok(total)
}
fn validate_source(
    repository: &Repository,
    header: &BundleHeader,
    limits: ExchangeLimits,
    start: Instant,
) -> Result<()> {
    if repository.profile()? != RepositoryProfile::LocalDraft
        || repository.project() != header.project
    {
        return Err(Error::Invalid(
            "exchange requires the declared LocalDraft project".into(),
        ));
    }
    if repository.supports_merge_dag()? != (header.profile == 2) {
        return Err(Error::Integrity(
            "exchange payload capability mismatch".into(),
        ));
    }
    for advertisement in &header.advertisements {
        remaining(limits, start)?;
        if let Some(head) = advertisement.head {
            repository.bounded_revision_envelope(head)?;
        }
    }
    Ok(())
}
fn sync_parent(path: &Path) -> Result<()> {
    #[cfg(unix)]
    File::open(path)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}
fn parent(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

/// Export explicit advertisements and a pinned complete backup. Physical source
/// refs are retained in the payload, but never automatically advertised.
/// The destination is created without replacing an existing file. Staging and
/// destination parents must be trusted local directories.
pub fn write_bundle(
    repository: &mut Repository,
    advertisements: &[Advertisement],
    destination: &Path,
    staging: &Path,
    limits: ExchangeLimits,
) -> Result<BundleReport> {
    let start = Instant::now();
    if repository.profile()? != RepositoryProfile::LocalDraft {
        return Err(Error::Invalid("exchange requires LocalDraft".into()));
    }
    if advertisements.len() > limits.catalog.max_advertisements {
        return Err(Error::Limit("exchange advertisements"));
    }
    // Validate borrowed inputs before copying caller-owned strings. Count a
    // conservative subset of header bytes before allocating the owned vector.
    let mut advertisement_bytes = 0usize;
    for advertisement in advertisements {
        remaining(limits, start)?;
        advertisement.validate()?;
        if advertisement.project != repository.project() {
            return Err(Error::Integrity("advertisement project mismatch".into()));
        }
        let size = serde_json::to_vec(advertisement)
            .map_err(|_| Error::Invalid("advertisement encoding".into()))?
            .len();
        advertisement_bytes = advertisement_bytes
            .checked_add(size)
            .ok_or(Error::Limit("exchange metadata bytes"))?;
        if advertisement_bytes > limits.max_metadata_bytes {
            return Err(Error::Limit("exchange metadata bytes"));
        }
    }
    let mut advertisements = advertisements.to_vec();
    advertisements.sort_by_key(Advertisement::id);
    let mut header = BundleHeader {
        profile: if repository.supports_merge_dag()? {
            2
        } else {
            1
        },
        project: repository.project(),
        advertisements,
        payload_bytes: 0,
        backup_snapshot: ContentId::from_bytes([0; 32]),
    };
    header.validate(limits)?;
    let work = tempfile::Builder::new()
        .prefix(".gitb-exchange-export-")
        .tempdir_in(staging)?;
    let payload = work.path().join("payload.backup");
    let backup = repository.export_backup(&payload, remaining(limits, start)?)?;
    header.payload_bytes = backup.bytes;
    header.backup_snapshot = backup.snapshot;
    header.validate(limits)?;
    let encoded = serde_json::to_vec(&header)
        .map_err(|_| Error::Invalid("exchange metadata encoding".into()))?;
    if encoded.len() > limits.max_metadata_bytes {
        return Err(Error::Limit("exchange metadata bytes"));
    }
    let bytes = total_bytes(encoded.len(), backup.bytes, limits)?;
    let (source, _) = Repository::restore_backup(
        &payload,
        work.path().join("verified"),
        Some(backup.snapshot),
        remaining(limits, start)?,
    )?;
    validate_source(&source, &header, limits, start)?;
    // Close the source before the staging TempDir can be dropped.
    drop(source);
    let mut output = tempfile::NamedTempFile::new_in(parent(destination))?;
    let mut hash = Sha256::new();
    {
        let mut writer = BufWriter::new(output.as_file_mut());
        for block in [
            if header.profile == 2 {
                MAGIC_DAG.as_slice()
            } else {
                MAGIC.as_slice()
            },
            &(encoded.len() as u64).to_be_bytes(),
            encoded.as_slice(),
        ] {
            writer.write_all(block)?;
            hash.update(block);
        }
        let mut input = BufReader::new(File::open(&payload)?);
        let mut buffer = [0u8; CHUNK];
        let mut left = header.payload_bytes;
        while left != 0 {
            remaining(limits, start)?;
            let count = usize::try_from(left.min(CHUNK as u64)).expect("bounded chunk");
            input.read_exact(&mut buffer[..count])?;
            writer.write_all(&buffer[..count])?;
            hash.update(&buffer[..count]);
            left -= count as u64;
        }
        let mut extra = [0];
        if input.read(&mut extra)? != 0 {
            return Err(Error::Integrity("exchange payload length changed".into()));
        }
        let checksum = hash.finalize();
        writer.write_all(&checksum)?;
        writer.flush()?;
        let checksum = ContentId::from_bytes(checksum.into());
        drop(writer);
        output.as_file().sync_all()?;
        remaining(limits, start)?;
        output
            .persist_noclobber(destination)
            .map_err(|error| Error::Io(error.error))?;
        sync_parent(parent(destination))?;
        Ok(BundleReport {
            project: header.project,
            checksum,
            backup_snapshot: backup.snapshot,
            bytes,
            payload_bytes: backup.bytes,
            advertisements: header.advertisements.len() as u64,
            verification: backup.verification,
        })
    }
}

/// Check framing, canonical metadata, both checksums and complete native
/// closure before returning a private source for atomic repository intake.
pub fn stage_bundle(path: &Path, staging: &Path, limits: ExchangeLimits) -> Result<StagedBundle> {
    let start = Instant::now();
    let input = File::open(path)?;
    let metadata = input.metadata()?;
    if !metadata.is_file() {
        return Err(Error::Invalid(
            "exchange source must be a regular file".into(),
        ));
    }
    if metadata.len() > limits.max_bundle_bytes {
        return Err(Error::Limit("exchange bundle bytes"));
    }
    let mut input = BufReader::new(input);
    let mut hash = Sha256::new();
    let mut prefix = [0u8; 16];
    input.read_exact(&mut prefix)?;
    let expected_profile = if &prefix[..8] == MAGIC {
        1
    } else if &prefix[..8] == MAGIC_DAG {
        2
    } else {
        return Err(Error::Integrity("unsupported exchange profile".into()));
    };
    hash.update(prefix);
    let length = u64::from_be_bytes(prefix[8..].try_into().expect("fixed prefix"));
    let length =
        usize::try_from(length).map_err(|_| Error::Limit("exchange metadata address space"))?;
    if length > limits.max_metadata_bytes || total_bytes(length, 0, limits)? > metadata.len() {
        return Err(Error::Limit("exchange metadata bytes"));
    }
    let mut encoded = Vec::new();
    encoded
        .try_reserve_exact(length)
        .map_err(|_| Error::Limit("exchange metadata allocation"))?;
    encoded.resize(length, 0);
    input.read_exact(&mut encoded)?;
    hash.update(&encoded);
    let header: BundleHeader = serde_json::from_slice(&encoded)
        .map_err(|_| Error::Integrity("invalid exchange metadata".into()))?;
    header.validate(limits)?;
    if header.profile != expected_profile {
        return Err(Error::Integrity(
            "exchange framing capability mismatch".into(),
        ));
    }
    if serde_json::to_vec(&header)
        .map_err(|_| Error::Integrity("invalid exchange metadata".into()))?
        != encoded
    {
        return Err(Error::Integrity("noncanonical exchange metadata".into()));
    }
    let bytes = total_bytes(length, header.payload_bytes, limits)?;
    if bytes != metadata.len() {
        return Err(Error::Integrity("exchange file length mismatch".into()));
    }
    if header.payload_bytes > limits.maintenance.max_bytes {
        return Err(Error::Limit("exchange payload bytes"));
    }
    let work = tempfile::Builder::new()
        .prefix(".gitb-exchange-intake-")
        .tempdir_in(staging)?;
    let payload = work.path().join("payload.backup");
    let mut output = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&payload)?;
    let mut buffer = [0u8; CHUNK];
    let mut left = header.payload_bytes;
    while left != 0 {
        remaining(limits, start)?;
        let count = usize::try_from(left.min(CHUNK as u64)).expect("bounded chunk");
        input.read_exact(&mut buffer[..count])?;
        output.write_all(&buffer[..count])?;
        hash.update(&buffer[..count]);
        left -= count as u64;
    }
    output.flush()?;
    drop(output);
    let mut trailer = [0u8; 32];
    input.read_exact(&mut trailer)?;
    let checksum = ContentId::from_bytes(hash.finalize().into());
    if trailer != *checksum.as_bytes() {
        return Err(Error::Integrity("exchange checksum mismatch".into()));
    }
    let mut extra = [0];
    if input.read(&mut extra)? != 0 {
        return Err(Error::Integrity("trailing exchange bytes".into()));
    }
    let (repository, backup) = Repository::restore_backup(
        &payload,
        work.path().join("repository"),
        Some(header.backup_snapshot),
        remaining(limits, start)?,
    )?;
    validate_source(&repository, &header, limits, start)?;
    remaining(limits, start)?;
    let report = BundleReport {
        project: header.project,
        checksum,
        backup_snapshot: backup.snapshot,
        bytes,
        payload_bytes: backup.bytes,
        advertisements: header.advertisements.len() as u64,
        verification: backup.verification,
    };
    Ok(StagedBundle {
        repository,
        header,
        report,
        _staging: work,
    })
}
