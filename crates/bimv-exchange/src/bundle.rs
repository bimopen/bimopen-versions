// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Bounded offline transport; checksums do not authenticate the sender.
use crate::{Advertisement, BundleHeader, ExchangeLimits};
use bimv_core::{
    ContentId, Error, MaintenanceLimits, ProjectId, Repository, RepositoryProfile, Result,
    VerificationReport,
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write},
    path::Path,
    time::{Duration, Instant},
};

const MAGIC: &[u8; 8] = b"GBEXCH\x01\0";
const MAGIC_DAG: &[u8; 8] = b"GBEXCH\x02\0";
const MAGIC_REF_EVENTS: &[u8; 8] = b"GBEXCH\x03\0";
const CHUNK: usize = 64 * 1024;

#[derive(Clone, Debug, Serialize)]
pub struct BundleReport {
    pub project: ProjectId,
    pub checksum: ContentId,
    pub backup_snapshot: ContentId,
    pub bytes: u64,
    pub payload_bytes: u64,
    pub advertisements: u64,
    /// Completed typed event audits across the operation's internal passes.
    /// Cumulative work is summed; serial concurrent-retention peaks use maximum.
    pub ref_event_audit: bimv_core::RebaseAuditReport,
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
    remaining_after(limits, start.elapsed())
}

// A new inner clock inherits both outer deadlines. Exhausted typed time is
// deferred to the event verifier; legacy profiles have no typed event pass.
pub(crate) fn remaining_after(
    limits: ExchangeLimits,
    elapsed: Duration,
) -> Result<MaintenanceLimits> {
    let duration = limits
        .maintenance
        .max_duration
        .checked_sub(elapsed)
        .filter(|duration| !duration.is_zero())
        .ok_or(Error::Limit("exchange duration"))?;
    Ok(MaintenanceLimits {
        max_duration: duration,
        rebase_audit: bimv_core::RebaseAuditLimits {
            max_duration: limits
                .maintenance
                .rebase_audit
                .max_duration
                .checked_sub(elapsed)
                .unwrap_or_default(),
            ..limits.maintenance.rebase_audit
        },
        ..limits.maintenance
    })
}
pub(crate) fn subtract_audit(
    limits: bimv_core::RebaseAuditLimits,
    used: bimv_core::RebaseAuditReport,
) -> Result<bimv_core::RebaseAuditLimits> {
    let subtract = |maximum: u64, work: u64| {
        maximum
            .checked_sub(work)
            .ok_or(Error::Limit("exchange reference event audit work"))
    };
    Ok(bimv_core::RebaseAuditLimits {
        max_immutable_fetches: subtract(limits.max_immutable_fetches, used.immutable_fetches)?,
        max_immutable_bytes: subtract(limits.max_immutable_bytes, used.immutable_bytes)?,
        max_workspace_revisions: subtract(
            limits.max_workspace_revisions,
            used.workspace_revisions,
        )?,
        max_row_work: subtract(limits.max_row_work, used.row_work)?,
        max_delta_work: subtract(limits.max_delta_work, used.delta_work)?,
        max_model_edges: subtract(limits.max_model_edges, used.model_edges)?,
        ..limits
    })
}
fn merge_audits(
    a: bimv_core::RebaseAuditReport,
    b: bimv_core::RebaseAuditReport,
) -> Result<bimv_core::RebaseAuditReport> {
    let add = |a: u64, b: u64| {
        a.checked_add(b)
            .ok_or(Error::Limit("exchange reference event audit work"))
    };
    Ok(bimv_core::RebaseAuditReport {
        immutable_fetches: add(a.immutable_fetches, b.immutable_fetches)?,
        immutable_bytes: add(a.immutable_bytes, b.immutable_bytes)?,
        workspace_revisions: add(a.workspace_revisions, b.workspace_revisions)?,
        row_work: add(a.row_work, b.row_work)?,
        delta_work: add(a.delta_work, b.delta_work)?,
        model_edges: add(a.model_edges, b.model_edges)?,
        peak_scratch_bytes: a.peak_scratch_bytes.max(b.peak_scratch_bytes),
        peak_decision_bytes: a.peak_decision_bytes.max(b.peak_decision_bytes),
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
    let expected = match header.profile {
        1 => (false, false),
        2 => (true, false),
        3 => (true, true),
        _ => return Err(Error::Integrity("unsupported exchange capability".into())),
    };
    if (
        repository.supports_merge_dag()?,
        repository.supports_ref_events()?,
    ) != expected
    {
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
    write_bundle_checked(
        repository,
        advertisements,
        destination,
        staging,
        limits,
        |_, _| Ok(()),
    )
}

pub(crate) fn write_bundle_checked(
    repository: &mut Repository,
    advertisements: &[Advertisement],
    destination: &Path,
    staging: &Path,
    limits: ExchangeLimits,
    check_snapshot: impl FnOnce(&Repository, ExchangeLimits) -> Result<()>,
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
        profile: if repository.supports_ref_events()? {
            3
        } else if repository.supports_merge_dag()? {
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
        .prefix(".bimv-exchange-export-")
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
    let mut restore_limits = remaining(limits, start)?;
    restore_limits.rebase_audit = subtract_audit(
        restore_limits.rebase_audit,
        backup.verification.ref_event_audit,
    )?;
    let (source, restored) = Repository::restore_backup(
        &payload,
        work.path().join("verified"),
        Some(backup.snapshot),
        restore_limits,
    )?;
    validate_source(&source, &header, limits, start)?;
    check_snapshot(
        &source,
        ExchangeLimits {
            maintenance: remaining(limits, start)?,
            ..limits
        },
    )?;
    let ref_event_audit = merge_audits(
        backup.verification.ref_event_audit,
        restored.verification.ref_event_audit,
    )?;
    // Close the source before the staging TempDir can be dropped.
    drop(source);
    let mut output = tempfile::NamedTempFile::new_in(parent(destination))?;
    let mut hash = Sha256::new();
    {
        let mut writer = BufWriter::new(output.as_file_mut());
        for block in [
            match header.profile {
                3 => MAGIC_REF_EVENTS.as_slice(),
                2 => MAGIC_DAG.as_slice(),
                _ => MAGIC.as_slice(),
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
            ref_event_audit,
            verification: backup.verification,
        })
    }
}

/// Check framing, canonical metadata, both checksums and complete native
/// closure before returning a private source for atomic repository intake.
pub fn stage_bundle(path: &Path, staging: &Path, limits: ExchangeLimits) -> Result<StagedBundle> {
    stage_bundle_checked(path, staging, limits, None, None)
}

pub(crate) fn stage_bundle_checked(
    path: &Path,
    staging: &Path,
    limits: ExchangeLimits,
    expected_project: Option<ProjectId>,
    expected_checksum: Option<ContentId>,
) -> Result<StagedBundle> {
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
    } else if &prefix[..8] == MAGIC_REF_EVENTS {
        3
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
    if expected_project.is_some_and(|project| project != header.project) {
        return Err(Error::Invalid("exchange project mismatch".into()));
    }
    let mut buffer = [0u8; CHUNK];
    let mut left = header.payload_bytes;
    while left != 0 {
        remaining(limits, start)?;
        let count = usize::try_from(left.min(CHUNK as u64)).expect("bounded chunk");
        input.read_exact(&mut buffer[..count])?;
        hash.update(&buffer[..count]);
        left -= count as u64;
    }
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
    if expected_checksum.is_some_and(|expected| expected != checksum) {
        return Err(Error::Integrity(
            "unexpected exchange bundle checksum".into(),
        ));
    }
    let work = tempfile::Builder::new()
        .prefix(".bimv-exchange-intake-")
        .tempdir_in(staging)?;
    // Reuse the open file and bound the read to the verified payload. Native
    // restore checks its checkpoint again, including if bytes changed in place.
    input.seek(SeekFrom::Start(16 + length as u64))?;
    let (repository, backup) = Repository::restore_draft_backup_from_reader(
        input.take(header.payload_bytes),
        &work.path().join("repository"),
        header.project,
        header.backup_snapshot,
        remaining(limits, start)?,
    )?;
    if backup.bytes != header.payload_bytes {
        return Err(Error::Integrity("exchange backup length mismatch".into()));
    }
    validate_source(&repository, &header, limits, start)?;
    remaining(limits, start)?;
    let ref_event_audit = backup.verification.ref_event_audit;
    let report = BundleReport {
        project: header.project,
        checksum,
        backup_snapshot: backup.snapshot,
        bytes,
        payload_bytes: backup.bytes,
        advertisements: header.advertisements.len() as u64,
        ref_event_audit,
        verification: backup.verification,
    };
    Ok(StagedBundle {
        repository,
        header,
        report,
        _staging: work,
    })
}

#[cfg(test)]
mod budget_tests {
    use super::*;
    use bimv_core::{RebaseAuditLimits, RebaseAuditReport};

    fn report(n: u64) -> RebaseAuditReport {
        RebaseAuditReport {
            immutable_fetches: n,
            immutable_bytes: n + 1,
            workspace_revisions: n + 2,
            row_work: n + 3,
            delta_work: n + 4,
            model_edges: n + 5,
            peak_scratch_bytes: n + 6,
            peak_decision_bytes: n + 7,
        }
    }

    #[test]
    fn new_clock_preserves_legacy_duration_after_typed_deadline() {
        let limits = ExchangeLimits::default();
        let remaining = remaining_after(limits, Duration::from_secs(31)).unwrap();
        assert_eq!(remaining.max_duration, Duration::from_secs(569));
        assert_eq!(remaining.rebase_audit.max_duration, Duration::ZERO);
        let zero_work =
            subtract_audit(remaining.rebase_audit, RebaseAuditReport::default()).unwrap();
        assert_eq!(
            zero_work.max_immutable_fetches,
            limits.maintenance.rebase_audit.max_immutable_fetches
        );
        assert_eq!(zero_work.max_duration, Duration::ZERO);
        assert!(remaining_after(limits, Duration::from_secs(600)).is_err());
        assert!(remaining_after(limits, Duration::from_secs(601)).is_err());
        let early = remaining_after(limits, Duration::from_secs(2)).unwrap();
        assert_eq!(early.max_duration, Duration::from_secs(598));
        assert_eq!(early.rebase_audit.max_duration, Duration::from_secs(28));
    }

    #[test]
    fn typed_work_is_cumulative_but_serial_retention_is_not_subtracted() {
        let used = report(10);
        let limits = RebaseAuditLimits {
            max_immutable_fetches: used.immutable_fetches,
            max_immutable_bytes: used.immutable_bytes,
            max_workspace_revisions: used.workspace_revisions,
            max_row_work: used.row_work,
            max_delta_work: used.delta_work,
            max_model_edges: used.model_edges,
            max_scratch_bytes: 1,
            max_decision_bytes: 2,
            max_duration: Duration::from_secs(9),
        };
        let remaining = subtract_audit(limits, used).unwrap();
        assert_eq!(remaining.max_immutable_fetches, 0);
        assert_eq!(remaining.max_immutable_bytes, 0);
        assert_eq!(remaining.max_workspace_revisions, 0);
        assert_eq!(remaining.max_row_work, 0);
        assert_eq!(remaining.max_delta_work, 0);
        assert_eq!(remaining.max_model_edges, 0);
        assert_eq!(remaining.max_scratch_bytes, 1);
        assert_eq!(remaining.max_decision_bytes, 2);
        assert_eq!(remaining.max_duration, limits.max_duration);
        for index in 0..6 {
            let mut under = limits;
            match index {
                0 => under.max_immutable_fetches -= 1,
                1 => under.max_immutable_bytes -= 1,
                2 => under.max_workspace_revisions -= 1,
                3 => under.max_row_work -= 1,
                4 => under.max_delta_work -= 1,
                _ => under.max_model_edges -= 1,
            }
            assert!(subtract_audit(under, used).is_err());
        }
    }

    #[test]
    fn combined_audits_sum_work_and_take_serial_peak_maxima() {
        let a = report(10);
        let mut b = report(20);
        b.peak_decision_bytes = 1;
        let combined = merge_audits(a, b).unwrap();
        assert_eq!(combined.immutable_fetches, 30);
        assert_eq!(combined.immutable_bytes, 32);
        assert_eq!(combined.workspace_revisions, 34);
        assert_eq!(combined.row_work, 36);
        assert_eq!(combined.delta_work, 38);
        assert_eq!(combined.model_edges, 40);
        assert_eq!(combined.peak_scratch_bytes, b.peak_scratch_bytes);
        assert_eq!(combined.peak_decision_bytes, a.peak_decision_bytes);
        for index in 0..6 {
            let mut overflow = RebaseAuditReport::default();
            match index {
                0 => overflow.immutable_fetches = u64::MAX,
                1 => overflow.immutable_bytes = u64::MAX,
                2 => overflow.workspace_revisions = u64::MAX,
                3 => overflow.row_work = u64::MAX,
                4 => overflow.delta_work = u64::MAX,
                _ => overflow.model_edges = u64::MAX,
            }
            assert!(merge_audits(overflow, a).is_err());
        }
    }
}
