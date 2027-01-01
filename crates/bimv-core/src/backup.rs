// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Canonical snapshot backup and restoration; not the authenticated sync protocol.
use crate::authority_store::{
    ACTIONS, ANCHORS, CONTROLS, MAX_ACTION_JSON_BYTES, MAX_CONTROL_JSON_BYTES,
};
use crate::credential_store::{
    ENROLLMENT_CHALLENGES, MAX_PROJECT_CREDENTIAL_JSON_BYTES, PROJECT_CREDENTIALS,
};
use crate::realization_store::{
    BRANCH_IDENTITIES, EDIT_DESCRIPTORS, EDIT_REALIZATIONS, EDIT_RESOURCES, REALIZATION_TX,
};
use crate::repository::{
    META, OBJECTS, REFS, TRANSACTIONS, branch_name, read_head, sync_directory,
};
use crate::verification::verify_snapshot;
use crate::{
    ContentId, Error, MaintenanceLimits, ProjectId, Repository, Result, VerificationReport,
    ref_event::{MAX_REF_UPDATE_EVENT_BYTES, RefUpdateEvent},
    schema::REF_EVENTS,
};
use redb::{Durability, ReadableTable, ReadableTableMetadata};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{BufReader, BufWriter, Read, Write},
    path::Path,
    time::Instant,
};

mod event_capsule;
pub use event_capsule::{
    RefEventArtifact, RefEventArtifactKind, RefEventCapsuleReport, RefEventDeltaReport,
    RefEventFrame, RefEventFrameKind, RefEventImportReport, inspect_ref_event_artifact,
};

/// The project identity and row counts declared by a LocalDraft backup header.
pub struct DraftBackupHeader {
    pub project: ProjectId,
    pub objects: u64,
    pub branches: u64,
    pub transactions: u64,
}

/// Inspect a bounded header. The complete backup still needs checksum and
/// native verification before it can become a repository.
pub fn inspect_draft_backup_header(
    input: &mut impl Read,
    limits: MaintenanceLimits,
) -> Result<DraftBackupHeader> {
    let mut decoder = Decoder {
        inner: input,
        hash: Sha256::new(),
        bytes: 0,
        limits,
        start: Instant::now(),
    };
    let (profile, project, counts) = read_header(&mut decoder)?;
    require_draft_project(profile, project, project)?;
    let [objects, branches, transactions] = counts.base;
    let transactions = transactions
        .checked_add(counts.ref_events)
        .ok_or(Error::Limit("backup combined transactions"))?;
    limits.counts(objects, branches, transactions)?;
    Ok(DraftBackupHeader {
        project,
        objects,
        branches,
        transactions,
    })
}

fn require_draft_project(
    profile: crate::schema::Profile,
    actual: ProjectId,
    expected: ProjectId,
) -> Result<()> {
    if profile.base() != crate::schema::Profile::Draft || actual != expected {
        return Err(Error::Invalid(
            "replica bootstrap requires a backup of the declared LocalDraft project".into(),
        ));
    }
    Ok(())
}

const MAGIC: &[u8; 8] = b"BVBACK\x01\0";
const MAGIC_V2: &[u8; 8] = b"BVBACK\x02\0";
const MAGIC_V3: &[u8; 8] = b"BVBACK\x03\0";
const MAGIC_V4: &[u8; 8] = b"BVBACK\x04\0";
const MAGIC_V5: &[u8; 8] = b"BVBACK\x05\0";
const MAGIC_V6: &[u8; 8] = b"BVBACK\x06\0";
const MAGIC_V7: &[u8; 8] = b"BVBACK\x07\0";
#[derive(Clone, Debug, Serialize)]
pub struct BackupReport {
    pub project: ProjectId,
    pub snapshot: ContentId,
    pub bytes: u64,
    pub verification: VerificationReport,
}
struct Encoder<'a, W> {
    inner: &'a mut W,
    hash: Sha256,
    bytes: u64,
    limits: MaintenanceLimits,
    start: Instant,
}
impl<W: Write> Encoder<'_, W> {
    fn write(&mut self, bytes: &[u8]) -> Result<()> {
        self.limits.deadline(self.start)?;
        let next = self
            .bytes
            .checked_add(bytes.len() as u64)
            .ok_or(Error::Limit("backup bytes"))?;
        if next
            .checked_add(32)
            .is_none_or(|total| total > self.limits.max_bytes)
        {
            return Err(Error::Limit("backup bytes"));
        }
        self.inner.write_all(bytes)?;
        self.hash.update(bytes);
        self.bytes = next;
        Ok(())
    }
    fn finish(self) -> Result<(ContentId, u64)> {
        self.limits.deadline(self.start)?;
        let id = ContentId::from_bytes(self.hash.finalize().into());
        self.inner.write_all(id.as_bytes())?;
        Ok((id, self.bytes + 32))
    }
}
struct Decoder<R> {
    inner: R,
    hash: Sha256,
    bytes: u64,
    limits: MaintenanceLimits,
    start: Instant,
}
impl<R: Read> Decoder<R> {
    fn exact(&mut self, out: &mut [u8]) -> Result<()> {
        self.limits.deadline(self.start)?;
        let next = self
            .bytes
            .checked_add(out.len() as u64)
            .ok_or(Error::Limit("backup bytes"))?;
        if next
            .checked_add(32)
            .is_none_or(|total| total > self.limits.max_bytes)
        {
            return Err(Error::Limit("backup bytes"));
        }
        self.inner.read_exact(out)?;
        self.hash.update(&*out);
        self.bytes = next;
        Ok(())
    }
    fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        let mut out = [0; N];
        self.exact(&mut out)?;
        Ok(out)
    }
    fn integer(&mut self) -> Result<u64> {
        Ok(u64::from_be_bytes(self.array()?))
    }
    fn field(&mut self, max: u64) -> Result<Vec<u8>> {
        self.field_with_limit(max, "backup field bytes")
    }
    fn field_with_limit(&mut self, max: u64, limit_name: &'static str) -> Result<Vec<u8>> {
        let length = self.integer()?;
        if length > max {
            return Err(Error::Limit(limit_name));
        }
        if self
            .bytes
            .checked_add(length)
            .and_then(|n| n.checked_add(32))
            .is_none_or(|n| n > self.limits.max_bytes)
        {
            return Err(Error::Limit("backup field bytes"));
        }
        let count =
            usize::try_from(length).map_err(|_| Error::Limit("backup field address space"))?;
        let mut out = Vec::new();
        out.try_reserve_exact(count)
            .map_err(|_| Error::Limit("backup field allocation"))?;
        out.resize(count, 0);
        self.exact(&mut out)?;
        Ok(out)
    }
    fn finish(mut self) -> Result<(ContentId, u64)> {
        self.limits.deadline(self.start)?;
        let mut trailer = [0; 32];
        self.inner.read_exact(&mut trailer)?;
        let snapshot = ContentId::from_bytes(self.hash.finalize().into());
        if trailer != *snapshot.as_bytes() {
            return Err(Error::Integrity("backup checksum mismatch".into()));
        }
        let mut extra = [0; 1];
        if self.inner.read(&mut extra)? != 0 {
            return Err(Error::Integrity("trailing backup bytes".into()));
        }
        Ok((snapshot, self.bytes + 32))
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ArchiveCounts {
    base: [u64; 3],
    audit: [u64; 3],
    realization: [u64; 5],
    credential: [u64; 2],
    ref_events: u64,
}
fn write_header(
    encoder: &mut Encoder<'_, impl Write>,
    profile: crate::schema::Profile,
    project: ProjectId,
    counts: ArchiveCounts,
) -> Result<()> {
    if profile.has_ref_events() {
        let magic = if profile == crate::schema::Profile::InventoryDraft {
            MAGIC_V7
        } else {
            MAGIC_V6
        };
        encoder.write(magic)?;
        encoder.write(&[profile.base_tag()])?;
    } else if profile.has_dag() {
        encoder.write(MAGIC_V5)?;
        encoder.write(&[profile.base_tag()])?;
    } else {
        encoder.write(if profile.has_credential_lifecycle() {
            MAGIC_V4
        } else if profile.has_realizations() {
            MAGIC_V3
        } else if profile.has_journal() {
            MAGIC_V2
        } else {
            MAGIC
        })?;
    }
    encoder.write(project.as_bytes())?;
    for count in counts.base {
        encoder.write(&count.to_be_bytes())?;
    }
    if profile.has_journal() {
        for count in counts.audit {
            encoder.write(&count.to_be_bytes())?;
        }
    }
    if profile.has_realizations() {
        for count in counts.realization {
            encoder.write(&count.to_be_bytes())?;
        }
    }
    if profile.has_credential_lifecycle() {
        for count in counts.credential {
            encoder.write(&count.to_be_bytes())?;
        }
    }
    if profile.has_ref_events() {
        encoder.write(&counts.ref_events.to_be_bytes())?;
    }
    Ok(())
}
fn read_header(
    decoder: &mut Decoder<impl Read>,
) -> Result<(crate::schema::Profile, ProjectId, ArchiveCounts)> {
    let magic = decoder.array::<8>()?;
    if magic.starts_with(b"GBBACK") {
        return Err(Error::Integrity(
            "legacy GitB backups cannot be opened by BIMopen Versions".into(),
        ));
    }
    let profile = if magic == *MAGIC_V7 {
        let profile = crate::schema::Profile::InventoryDraft;
        if decoder.array::<1>()?[0] != profile.base_tag() {
            return Err(Error::Integrity("unsupported inventory backup role".into()));
        }
        profile
    } else if magic == *MAGIC_V6 {
        crate::schema::Profile::dag_from_tag(decoder.array::<1>()?[0])?.with_ref_events()?
    } else if magic == *MAGIC_V5 {
        crate::schema::Profile::dag_from_tag(decoder.array::<1>()?[0])?
    } else if magic == *MAGIC_V4 {
        crate::schema::Profile::CredentialLifecycle
    } else if magic == *MAGIC_V3 {
        crate::schema::Profile::Realization
    } else if magic == *MAGIC_V2 {
        crate::schema::Profile::Journal
    } else if magic == *MAGIC {
        crate::schema::Profile::Draft
    } else {
        return Err(Error::Integrity("unsupported backup profile".into()));
    };
    let project = ProjectId::from_bytes(decoder.array()?);
    let mut counts = ArchiveCounts::default();
    for count in &mut counts.base {
        *count = decoder.integer()?;
    }
    if profile.has_journal() {
        for count in &mut counts.audit {
            *count = decoder.integer()?;
        }
    }
    if profile.has_realizations() {
        for count in &mut counts.realization {
            *count = decoder.integer()?;
        }
    }
    if profile.has_credential_lifecycle() {
        for count in &mut counts.credential {
            *count = decoder.integer()?;
        }
    }
    if profile.has_ref_events() {
        counts.ref_events = decoder.integer()?;
    }
    Ok((profile, project, counts))
}

fn read_event_value(
    decoder: &mut Decoder<impl Read>,
    key: &[u8; 16],
    project: ProjectId,
) -> Result<Vec<u8>> {
    let value = decoder.field(
        decoder
            .limits
            .max_object_bytes
            .min(MAX_REF_UPDATE_EVENT_BYTES as u64),
    )?;
    let event = RefUpdateEvent::decode(&value)?;
    if event.request.transaction.as_bytes() != key || event.request.project != project {
        return Err(Error::Integrity(
            "backup reference event context mismatch".into(),
        ));
    }
    Ok(value)
}
fn parent_of(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

#[derive(Clone, Copy)]
enum ArchiveProfile {
    Ordinary,
    Inventory,
}

impl ArchiveProfile {
    fn check(self, profile: crate::schema::Profile) -> Result<crate::schema::Profile> {
        match self {
            Self::Ordinary => profile.require_operational(),
            Self::Inventory if profile == crate::schema::Profile::InventoryDraft => Ok(profile),
            Self::Inventory => Err(Error::Integrity(
                "expected a project inventory archive profile".into(),
            )),
        }
    }
}

enum RestoreTarget<'a> {
    Destination(&'a Path),
    InventoryStaging(&'a Path),
}

impl Repository {
    /// Write a verified, pinned repository snapshot. The caller owns output
    /// flushing/durability. The checksum is integrity evidence, not a signature.
    pub fn write_backup(
        &self,
        output: &mut impl Write,
        limits: MaintenanceLimits,
    ) -> Result<BackupReport> {
        let start = Instant::now();
        let tx = self.db.begin_read()?;
        Self::write_backup_snapshot(
            &tx,
            self.project,
            output,
            limits,
            ArchiveProfile::Ordinary,
            start,
        )
    }

    fn write_backup_snapshot(
        tx: &redb::ReadTransaction,
        project: ProjectId,
        output: &mut impl Write,
        limits: MaintenanceLimits,
        expected: ArchiveProfile,
        start: Instant,
    ) -> Result<BackupReport> {
        let profile = expected.check(crate::schema::read_verification_profile(tx)?)?;
        let verification = verify_snapshot(tx, project, limits, start)?;
        let objects = tx.open_table(OBJECTS)?;
        let refs = tx.open_table(REFS)?;
        let transactions = tx.open_table(TRANSACTIONS)?;
        let mut encoder = Encoder {
            inner: output,
            hash: Sha256::new(),
            bytes: 0,
            limits,
            start,
        };
        let journal = profile.has_journal();
        let realization = profile.has_realizations();
        let lifecycle = profile.has_credential_lifecycle();
        let reference_events = profile.has_ref_events();
        let counts = ArchiveCounts {
            base: [objects.len()?, refs.len()?, transactions.len()?],
            audit: if journal {
                [
                    tx.open_table(ANCHORS)?.len()?,
                    tx.open_table(CONTROLS)?.len()?,
                    tx.open_table(ACTIONS)?.len()?,
                ]
            } else {
                [0; 3]
            },
            realization: if realization {
                [
                    tx.open_table(BRANCH_IDENTITIES)?.len()?,
                    tx.open_table(EDIT_DESCRIPTORS)?.len()?,
                    tx.open_table(EDIT_RESOURCES)?.len()?,
                    tx.open_table(EDIT_REALIZATIONS)?.len()?,
                    tx.open_table(REALIZATION_TX)?.len()?,
                ]
            } else {
                [0; 5]
            },
            credential: if lifecycle {
                [
                    tx.open_table(PROJECT_CREDENTIALS)?.len()?,
                    tx.open_table(ENROLLMENT_CHALLENGES)?.len()?,
                ]
            } else {
                [0; 2]
            },
            ref_events: if reference_events {
                tx.open_table(REF_EVENTS)?.len()?
            } else {
                0
            },
        };
        if counts.ref_events > limits.max_transactions {
            return Err(Error::Limit("backup reference event count"));
        }
        write_header(&mut encoder, profile, project, counts)?;
        for row in objects.iter()? {
            let (id, value) = row?;
            encoder.write(id.value())?;
            encoder.write(&(value.value().len() as u64).to_be_bytes())?;
            encoder.write(value.value())?;
        }
        for row in refs.iter()? {
            let (name, head) = row?;
            encoder.write(&(name.value().len() as u64).to_be_bytes())?;
            encoder.write(name.value().as_bytes())?;
            match read_head(head.value())? {
                None => encoder.write(&[0])?,
                Some(id) => {
                    encoder.write(&[1])?;
                    encoder.write(id.as_bytes())?;
                }
            }
        }
        for row in transactions.iter()? {
            let (id, receipt) = row?;
            encoder.write(id.value())?;
            encoder.write(receipt.value())?;
        }
        if journal {
            for definition in [ANCHORS, CONTROLS, ACTIONS] {
                let table = tx.open_table(definition)?;
                for row in table.iter()? {
                    let (key, value) = row?;
                    encoder.write(&(key.value().len() as u64).to_be_bytes())?;
                    encoder.write(key.value())?;
                    encoder.write(&(value.value().len() as u64).to_be_bytes())?;
                    encoder.write(value.value())?;
                }
            }
        }
        if realization {
            for row in tx.open_table(BRANCH_IDENTITIES)?.iter()? {
                let (key, value) = row?;
                encoder.write(&(key.value().len() as u64).to_be_bytes())?;
                encoder.write(key.value().as_bytes())?;
                encoder.write(&(value.value().len() as u64).to_be_bytes())?;
                encoder.write(value.value())?;
            }
            for definition in [
                EDIT_DESCRIPTORS,
                EDIT_RESOURCES,
                EDIT_REALIZATIONS,
                REALIZATION_TX,
            ] {
                for row in tx.open_table(definition)?.iter()? {
                    let (key, value) = row?;
                    encoder.write(&(key.value().len() as u64).to_be_bytes())?;
                    encoder.write(key.value())?;
                    encoder.write(&(value.value().len() as u64).to_be_bytes())?;
                    encoder.write(value.value())?;
                }
            }
        }
        if lifecycle {
            for definition in [PROJECT_CREDENTIALS, ENROLLMENT_CHALLENGES] {
                for row in tx.open_table(definition)?.iter()? {
                    let (key, value) = row?;
                    encoder.write(&(key.value().len() as u64).to_be_bytes())?;
                    encoder.write(key.value())?;
                    encoder.write(&(value.value().len() as u64).to_be_bytes())?;
                    encoder.write(value.value())?;
                }
            }
        }
        if reference_events {
            let mut event_bytes = 0u64;
            for row in tx.open_table(REF_EVENTS)?.iter()? {
                let (key, value) = row?;
                if key.value().len() != 16 {
                    return Err(Error::Integrity("invalid reference event key".into()));
                }
                let value = value.value();
                if value.len() as u64 > limits.max_object_bytes
                    || value.len() > MAX_REF_UPDATE_EVENT_BYTES
                {
                    return Err(Error::Limit("backup reference event bytes"));
                }
                event_bytes = event_bytes
                    .checked_add(16)
                    .and_then(|bytes| bytes.checked_add(value.len() as u64))
                    .ok_or(Error::Limit("backup reference event bytes"))?;
                if event_bytes > limits.max_bytes {
                    return Err(Error::Limit("backup reference event bytes"));
                }
                encoder.write(key.value())?;
                encoder.write(&(value.len() as u64).to_be_bytes())?;
                encoder.write(value)?;
            }
        }
        let (snapshot, bytes) = encoder.finish()?;
        Ok(BackupReport {
            project,
            snapshot,
            bytes,
            verification,
        })
    }
    /// Create a new complete backup file without replacing an existing file.
    pub fn export_backup(
        &self,
        path: impl AsRef<Path>,
        limits: MaintenanceLimits,
    ) -> Result<BackupReport> {
        export_backup_file(path.as_ref(), |output| self.write_backup(output, limits))
    }
    /// Restore into a new directory only. The archive never supplies filesystem
    /// paths. Verify in isolated staging before publishing the database.
    pub fn restore_backup(
        source: impl AsRef<Path>,
        destination: impl AsRef<Path>,
        expected_snapshot: Option<ContentId>,
        limits: MaintenanceLimits,
    ) -> Result<(Self, BackupReport)> {
        Self::restore_backup_checked(
            || open_backup_input(source.as_ref(), limits),
            destination.as_ref(),
            expected_snapshot,
            None,
            limits,
        )
    }

    /// Restore a verified LocalDraft checkpoint for an independently selected
    /// project into a new repository. The project check precedes staging.
    pub fn restore_draft_backup(
        source: &Path,
        destination: &Path,
        project: ProjectId,
        snapshot: ContentId,
        limits: MaintenanceLimits,
    ) -> Result<(Self, BackupReport)> {
        Self::restore_backup_checked(
            || open_backup_input(source, limits),
            destination,
            Some(snapshot),
            Some(project),
            limits,
        )
    }

    /// Restore one bounded LocalDraft backup stream into a new repository.
    /// The caller provides a reader ending exactly at the backup boundary.
    /// Both the expected checkpoint and project are verified before publication.
    pub fn restore_draft_backup_from_reader(
        input: impl Read,
        destination: &Path,
        project: ProjectId,
        snapshot: ContentId,
        limits: MaintenanceLimits,
    ) -> Result<(Self, BackupReport)> {
        Self::restore_backup_checked(
            || Ok(input),
            destination,
            Some(snapshot),
            Some(project),
            limits,
        )
    }

    /// Dry-run a complete v7 backup restore in a private temporary directory.
    /// The caller selects the expected project and snapshot. No repository is
    /// published and the verified staged container is discarded on return.
    pub fn verify_inventory_backup(
        input: impl Read,
        temporary_parent: &Path,
        expected_project: ProjectId,
        expected_snapshot: ContentId,
        limits: MaintenanceLimits,
    ) -> Result<BackupReport> {
        let (repo, staging, report) = Self::stage_backup_restore(
            || Ok(input),
            RestoreTarget::InventoryStaging(temporary_parent),
            Some(expected_snapshot),
            Some(expected_project),
            limits,
        )?;
        drop(repo);
        staging.close()?;
        Ok(report)
    }

    /// Restore an explicit v7 archive into a new protected destination.
    /// The restored repository is available through the read-only inventory
    /// API while ordinary repository opening remains gated.
    pub fn restore_inventory_backup(
        input: impl Read,
        destination: &Path,
        expected_project: ProjectId,
        expected_snapshot: ContentId,
        limits: MaintenanceLimits,
    ) -> Result<(crate::InventorySnapshot, BackupReport)> {
        if destination.try_exists()? {
            return Err(Error::Io(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "restore destination already exists",
            )));
        }
        let (repo, staging, report) = Self::stage_backup_restore(
            || Ok(input),
            RestoreTarget::InventoryStaging(parent_of(destination)),
            Some(expected_snapshot),
            Some(expected_project),
            limits,
        )?;
        drop(repo);
        publish_closed_repository(&staging.path().join("repository"), destination)?;
        Ok((crate::InventorySnapshot::open(destination)?, report))
    }

    /// Restore a backup and one derived-data directory under the same staging
    /// boundary. The caller verifies and fills the supplied staging path.
    /// The attachment never becomes part of the model snapshot commitment.
    pub fn restore_backup_with_attachment<T>(
        source: &Path,
        destination: &Path,
        expected_snapshot: Option<ContentId>,
        limits: MaintenanceLimits,
        name: &str,
        prepare: impl FnOnce(&Self, &Path, &BackupReport) -> Result<T>,
    ) -> Result<(Self, BackupReport, T)> {
        if name.is_empty()
            || name.len() > 32
            || matches!(name, "con" | "prn" | "aux" | "nul")
            || !name
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte == b'-')
        {
            return Err(Error::Invalid(
                "invalid backup attachment directory name".into(),
            ));
        }
        let (repo, staging, report) = Self::stage_backup_restore(
            || open_backup_input(source, limits),
            RestoreTarget::Destination(destination),
            expected_snapshot,
            None,
            limits,
        )?;
        let attachment = staging.path().join("attachment");
        let prepared = prepare(&repo, &attachment, &report);
        drop(repo);
        let prepared = prepared?;
        if !fs::symlink_metadata(&attachment)?.is_dir() {
            return Err(Error::Invalid(
                "backup attachment must be a non-symlink directory".into(),
            ));
        }
        sync_directory(&attachment)?;
        publish_closed_repository_with_attachment(
            &staging.path().join("repository"),
            destination,
            Some((&attachment, name)),
        )?;
        Ok((Repository::open(destination)?, report, prepared))
    }

    fn restore_backup_checked<R: Read>(
        open_input: impl FnOnce() -> Result<R>,
        destination: &Path,
        expected_snapshot: Option<ContentId>,
        expected_project: Option<ProjectId>,
        limits: MaintenanceLimits,
    ) -> Result<(Self, BackupReport)> {
        let (repo, staging, report) = Self::stage_backup_restore(
            open_input,
            RestoreTarget::Destination(destination),
            expected_snapshot,
            expected_project,
            limits,
        )?;
        drop(repo);
        publish_closed_repository(&staging.path().join("repository"), destination)?;
        Ok((Repository::open(destination)?, report))
    }

    fn stage_backup_restore<R: Read>(
        open_input: impl FnOnce() -> Result<R>,
        target: RestoreTarget<'_>,
        expected_snapshot: Option<ContentId>,
        expected_project: Option<ProjectId>,
        limits: MaintenanceLimits,
    ) -> Result<(Self, tempfile::TempDir, BackupReport)> {
        let start = Instant::now();
        let (parent, expected_profile) = match target {
            RestoreTarget::Destination(destination) => {
                if destination.try_exists()? {
                    return Err(Error::Io(std::io::Error::new(
                        std::io::ErrorKind::AlreadyExists,
                        "restore destination already exists",
                    )));
                }
                (parent_of(destination), ArchiveProfile::Ordinary)
            }
            RestoreTarget::InventoryStaging(parent) => (parent, ArchiveProfile::Inventory),
        };
        let input = open_input()?;
        let mut decoder = Decoder {
            inner: input,
            hash: Sha256::new(),
            bytes: 0,
            limits,
            start,
        };
        let (profile, project, counts) = read_header(&mut decoder)?;
        let profile = expected_profile.check(profile)?;
        if let Some(expected) = expected_project {
            require_draft_project(profile, project, expected)?;
        }
        let lifecycle = profile.has_credential_lifecycle();
        let realization = profile.has_realizations();
        let journal = profile.has_journal();
        let [objects, branches, transactions] = counts.base;
        let audit_counts = counts.audit;
        let realized_counts = counts.realization;
        let credential_counts = counts.credential;
        let reference_events = profile.has_ref_events();
        let event_count = counts.ref_events;
        if event_count > limits.max_transactions {
            return Err(Error::Limit("backup reference event count"));
        }
        let object_records = [
            objects,
            audit_counts[1],
            audit_counts[2],
            realized_counts[1],
            realized_counts[2],
            realized_counts[3],
            credential_counts[0],
        ]
        .into_iter()
        .try_fold(0u64, |n, k| {
            n.checked_add(k)
                .ok_or(Error::Limit("backup combined objects"))
        })?;
        let branch_records = branches
            .checked_add(audit_counts[0])
            .and_then(|n| n.checked_add(realized_counts[0]))
            .ok_or(Error::Limit("backup combined branches"))?;
        let transaction_rows = [
            transactions,
            audit_counts[2],
            realized_counts[3],
            realized_counts[4],
            credential_counts[1],
            event_count,
        ]
        .into_iter()
        .try_fold(0u64, |n, k| {
            n.checked_add(k)
                .ok_or(Error::Limit("backup combined transactions"))
        })?;
        limits.counts(object_records, branch_records, transaction_rows)?;
        let staging = crate::private_temp::directory(".bimv-restore-", Some(parent))?;
        let repo = Repository::create(staging.path().join("repository"), project)?;
        let mut tx = repo.db.begin_write()?;
        tx.set_durability(Durability::Immediate)?;
        {
            let mut table = tx.open_table(OBJECTS)?;
            let mut previous = None;
            for _ in 0..objects {
                let id = ContentId::from_bytes(decoder.array()?);
                if previous.is_some_and(|p| p >= id) {
                    return Err(Error::Integrity("backup object order or duplicate".into()));
                }
                previous = Some(id);
                let value =
                    decoder.field_with_limit(limits.max_object_bytes, "backup object bytes")?;
                if ContentId::hash(&value) != id {
                    return Err(Error::Integrity("backup object hash mismatch".into()));
                }
                table.insert(id.as_bytes().as_slice(), value.as_slice())?;
            }
        }
        {
            let mut refs = tx.open_table(REFS)?;
            refs.remove("main")?;
            let mut previous: Option<String> = None;
            for _ in 0..branches {
                let name = String::from_utf8(decoder.field(128)?)
                    .map_err(|_| Error::Integrity("backup branch is not UTF-8".into()))?;
                branch_name(&name)
                    .map_err(|_| Error::Integrity("invalid backup branch name".into()))?;
                if previous.as_ref().is_some_and(|p| p >= &name) {
                    return Err(Error::Integrity("backup branch order or duplicate".into()));
                }
                let tag = decoder.array::<1>()?[0];
                match tag {
                    0 => {
                        refs.insert(name.as_str(), &[][..])?;
                    }
                    1 => {
                        let id = decoder.array::<32>()?;
                        refs.insert(name.as_str(), id.as_slice())?;
                    }
                    _ => return Err(Error::Integrity("invalid backup branch tag".into())),
                }
                previous = Some(name);
            }
        }
        {
            let mut table = tx.open_table(TRANSACTIONS)?;
            let mut previous = None;
            for _ in 0..transactions {
                let id = decoder.array::<16>()?;
                if previous.is_some_and(|p| p >= id) {
                    return Err(Error::Integrity(
                        "backup transaction order or duplicate".into(),
                    ));
                }
                previous = Some(id);
                table.insert(id.as_slice(), decoder.array::<64>()?.as_slice())?;
            }
        }
        tx.open_table(META)?.insert("format", profile.marker())?;
        if journal {
            for (definition, count, key_len) in [
                (ANCHORS, audit_counts[0], 16),
                (CONTROLS, audit_counts[1], 24),
                (ACTIONS, audit_counts[2], 32),
            ] {
                let mut table = tx.open_table(definition)?;
                let mut previous: Option<Vec<u8>> = None;
                for _ in 0..count {
                    let key = decoder.field(key_len)?;
                    if key.len() as u64 != key_len || previous.as_ref().is_some_and(|p| p >= &key) {
                        return Err(Error::Integrity(
                            "invalid authority row key or order".into(),
                        ));
                    }
                    let value_bound = match key_len {
                        16 => limits.max_object_bytes.min(32),
                        24 => limits.max_object_bytes.min(MAX_CONTROL_JSON_BYTES as u64),
                        _ => limits.max_object_bytes.min(MAX_ACTION_JSON_BYTES as u64),
                    };
                    let value = decoder.field(value_bound)?;
                    if key_len == 16 && value.len() != 32 {
                        return Err(Error::Integrity("invalid authority anchor bytes".into()));
                    }
                    table.insert(key.as_slice(), value.as_slice())?;
                    previous = Some(key);
                }
            }
        }
        if realization {
            let mut bindings = tx.open_table(BRANCH_IDENTITIES)?;
            let mut previous: Option<String> = None;
            for _ in 0..realized_counts[0] {
                let name = String::from_utf8(decoder.field(128)?)
                    .map_err(|_| Error::Integrity("invalid branch identity text".into()))?;
                branch_name(&name)
                    .map_err(|_| Error::Integrity("invalid branch identity name".into()))?;
                if previous.as_ref().is_some_and(|p| p >= &name) {
                    return Err(Error::Integrity("unordered branch identity rows".into()));
                }
                let value = decoder.field(32)?;
                if value.len() != 32 {
                    return Err(Error::Integrity("invalid branch identity value".into()));
                }
                bindings.insert(name.as_str(), value.as_slice())?;
                previous = Some(name);
            }
            drop(bindings);
            for (definition, count, key_len, value_cap) in [
                (
                    EDIT_DESCRIPTORS,
                    realized_counts[1],
                    32,
                    limits.max_descriptor_bytes.min(32 * 1024 * 1024),
                ),
                (
                    EDIT_RESOURCES,
                    realized_counts[2],
                    32,
                    limits.max_resource_bytes.min(16 * 1024 * 1024 + 128),
                ),
                (
                    EDIT_REALIZATIONS,
                    realized_counts[3],
                    32,
                    limits.max_object_bytes.min(4096),
                ),
                (REALIZATION_TX, realized_counts[4], 16, 32),
            ] {
                let mut table = tx.open_table(definition)?;
                let mut previous: Option<Vec<u8>> = None;
                for _ in 0..count {
                    let key = decoder.field(key_len)?;
                    if key.len() as u64 != key_len || previous.as_ref().is_some_and(|p| p >= &key) {
                        return Err(Error::Integrity(
                            "invalid signed realization key or row order".into(),
                        ));
                    }
                    let value = decoder.field(value_cap)?;
                    if key_len == 16 && value.len() != 32 {
                        return Err(Error::Integrity(
                            "invalid realization transaction binding".into(),
                        ));
                    }
                    table.insert(key.as_slice(), value.as_slice())?;
                    previous = Some(key);
                }
            }
        }
        if lifecycle {
            for (definition, count, value_cap, exact_length) in [
                (
                    PROJECT_CREDENTIALS,
                    credential_counts[0],
                    limits
                        .max_object_bytes
                        .min(MAX_PROJECT_CREDENTIAL_JSON_BYTES as u64),
                    None,
                ),
                (
                    ENROLLMENT_CHALLENGES,
                    credential_counts[1],
                    limits.max_object_bytes.min(32),
                    Some(32),
                ),
            ] {
                let mut table = tx.open_table(definition)?;
                let mut previous: Option<Vec<u8>> = None;
                for _ in 0..count {
                    let key = decoder.field(32)?;
                    if key.len() != 32 || previous.as_ref().is_some_and(|p| p >= &key) {
                        return Err(Error::Integrity(
                            "invalid credential lifecycle key or row order".into(),
                        ));
                    }
                    let value = decoder.field(value_cap)?;
                    if exact_length.is_some_and(|length| value.len() != length) {
                        return Err(Error::Integrity(
                            "invalid enrollment challenge receipt".into(),
                        ));
                    }
                    table.insert(key.as_slice(), value.as_slice())?;
                    previous = Some(key);
                }
            }
        }
        if reference_events {
            let mut events = tx.open_table(REF_EVENTS)?;
            let mut previous = None;
            let mut event_bytes = 0u64;
            for _ in 0..event_count {
                let key = decoder.array::<16>()?;
                if previous.is_some_and(|old| old >= key) {
                    return Err(Error::Integrity(
                        "backup reference event order or duplicate".into(),
                    ));
                }
                let value = read_event_value(&mut decoder, &key, project)?;
                event_bytes = event_bytes
                    .checked_add(16)
                    .and_then(|bytes| bytes.checked_add(value.len() as u64))
                    .ok_or(Error::Limit("backup reference event bytes"))?;
                if event_bytes > limits.max_bytes {
                    return Err(Error::Limit("backup reference event bytes"));
                }
                events.insert(key.as_slice(), value.as_slice())?;
                previous = Some(key);
            }
        }
        let (snapshot, bytes) = decoder.finish()?;
        if expected_snapshot.is_some_and(|expected| expected != snapshot) {
            return Err(Error::Integrity(
                "backup does not match the expected checkpoint".into(),
            ));
        }
        tx.commit()?;
        let elapsed = start.elapsed();
        let remaining = limits
            .max_duration
            .checked_sub(elapsed)
            .ok_or(Error::Limit("maintenance duration"))?;
        // verify() starts its own clock; preserve the outer typed deadline too.
        let verification = repo.verify(MaintenanceLimits {
            max_duration: remaining,
            rebase_audit: crate::RebaseAuditLimits {
                max_duration: limits
                    .rebase_audit
                    .max_duration
                    .checked_sub(elapsed)
                    .unwrap_or_default(),
                ..limits.rebase_audit
            },
            ..limits
        })?;
        Ok((
            repo,
            staging,
            BackupReport {
                project,
                snapshot,
                bytes,
                verification,
            },
        ))
    }
}

impl crate::InventorySnapshot {
    /// Write a complete verified v7 archive from the pinned protected
    /// inventory snapshot. The caller owns output publication and durability.
    pub fn write_inventory_backup(
        &self,
        output: &mut impl Write,
        limits: MaintenanceLimits,
    ) -> Result<BackupReport> {
        Repository::write_backup_snapshot(
            self.backup_transaction(),
            self.project(),
            output,
            limits,
            ArchiveProfile::Inventory,
            Instant::now(),
        )
    }
}

impl crate::InventorySnapshot {
    /// Export a complete inventory backup to a new file.
    pub fn export_inventory_backup(
        &self,
        path: impl AsRef<Path>,
        limits: MaintenanceLimits,
    ) -> Result<BackupReport> {
        export_backup_file(path.as_ref(), |output| {
            self.write_inventory_backup(output, limits)
        })
    }
}

fn export_backup_file(
    path: &Path,
    write: impl FnOnce(&mut BufWriter<&mut File>) -> Result<BackupReport>,
) -> Result<BackupReport> {
    let parent = parent_of(path);
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    let report = {
        let mut output = BufWriter::new(temporary.as_file_mut());
        let report = write(&mut output)?;
        output.flush()?;
        report
    };
    temporary.as_file().sync_all()?;
    temporary
        .persist_noclobber(path)
        .map_err(|error| Error::Io(error.error))?;
    sync_directory(parent)?;
    Ok(report)
}

fn open_backup_input(source: &Path, limits: MaintenanceLimits) -> Result<BufReader<File>> {
    let input = File::open(source)?;
    let metadata = input.metadata()?;
    if !metadata.is_file() {
        return Err(Error::Invalid(
            "backup source must be a regular file".into(),
        ));
    }
    if metadata.len() > limits.max_bytes {
        return Err(Error::Limit("backup bytes"));
    }
    Ok(BufReader::new(input))
}

/// Publish a closed, complete container without replacing any destination.
/// Guard evidence arrives first; the database is the final visible component.
/// A failed publication is uncertain and leaves destination
/// evidence rather than claiming no state could have become visible.
pub(crate) fn publish_closed_repository(source: &Path, destination: &Path) -> Result<()> {
    publish_closed_repository_with_attachment(source, destination, None)
}

fn publish_closed_repository_with_attachment(
    source: &Path,
    destination: &Path,
    attachment: Option<(&Path, &str)>,
) -> Result<()> {
    fs::create_dir(destination)?;
    let publish: Result<()> = (|| {
        fs::rename(
            source.join(".bimv-storage"),
            destination.join(".bimv-storage"),
        )?;
        if let Some((path, name)) = attachment {
            fs::rename(path, destination.join(name))?;
            sync_directory(destination)?;
        }
        fs::rename(
            source.join("repository.redb"),
            destination.join("repository.redb"),
        )?;
        sync_directory(destination)?;
        sync_directory(parent_of(destination))?;
        Ok(())
    })();
    publish.map_err(|error| {
        Error::StorageUncertain(format!(
            "repository publication requires inspection: {error}"
        ))
    })
}

#[cfg(test)]
mod wire_tests {
    use super::*;
    use crate::{
        RebaseOperationId, TransactionId,
        ref_event::{RefGuard, RefOnto, RefState, RefUpdateRequest},
        schema::Profile,
    };
    fn encoder(bytes: &mut Vec<u8>) -> Encoder<'_, Vec<u8>> {
        Encoder {
            inner: bytes,
            hash: Sha256::new(),
            bytes: 0,
            limits: MaintenanceLimits::default(),
            start: Instant::now(),
        }
    }
    fn decoder(bytes: &[u8], limits: MaintenanceLimits) -> Decoder<&[u8]> {
        Decoder {
            inner: bytes,
            hash: Sha256::new(),
            bytes: 0,
            limits,
            start: Instant::now(),
        }
    }
    fn counts() -> ArchiveCounts {
        ArchiveCounts {
            base: [1, 2, 3],
            audit: [4, 5, 6],
            realization: [7, 8, 9, 10, 11],
            credential: [12, 13],
            ref_events: 14,
        }
    }
    #[test]
    fn archive_headers_have_independent_vectors() {
        let fixtures = [
            (
                Profile::Draft,
                1,
                None,
                3,
                "1f0040ad1b746db6c0e64508c37b773f93700f6e8ff9c2d216e6f79ca3f49c95",
            ),
            (
                Profile::Journal,
                2,
                None,
                6,
                "b8245164910f97775c45d709569e74c17c6621ddea20d2114aa98e49e1e938bf",
            ),
            (
                Profile::Realization,
                3,
                None,
                11,
                "466d119a484c368676e62403185e2cdcf4cbd8206dc55310e7689c49352cd526",
            ),
            (
                Profile::CredentialLifecycle,
                4,
                None,
                13,
                "fbecd71dbdd4894d44c8bdcfac594ae3360144ea9f8b19d7e8234e688edcb992",
            ),
            (
                Profile::DagDraft,
                5,
                Some(1),
                3,
                "718b4d25d75eb4bb737a649e13bc111170f7babe3d8ec8c4a1cedaa6219276a1",
            ),
            (
                Profile::DagJournal,
                5,
                Some(2),
                6,
                "9a7e14ea0dbfb69e2d28f791ecaa908aae3dc8bbf985141b28ef4fb398151331",
            ),
            (
                Profile::DagRealization,
                5,
                Some(3),
                11,
                "267b29fc8066283ccee79a348349b155d344df1a9205272e82e490ab79a53c6c",
            ),
            (
                Profile::DagCredentialLifecycle,
                5,
                Some(4),
                13,
                "8c24fb7fdfc11b0cd3b157d3e835fbfd890c8f3d776ede6f565ce3cfb80a8210",
            ),
            (
                Profile::RefDraft,
                6,
                Some(1),
                3,
                "e3899379421a3726a0eaa6ebb505564dc966ce22e37533cb387dd7c651b11547",
            ),
            (
                Profile::RefJournal,
                6,
                Some(2),
                6,
                "2bcd7f4a4b9249ca8d062f06606e7cd76815d210da8af39445ec64b280217fd2",
            ),
            (
                Profile::RefRealization,
                6,
                Some(3),
                11,
                "74384aaf4de59e74d699e1da6a2683b5851087c3921baaa583f119af06d4b8da",
            ),
            (
                Profile::RefCredentialLifecycle,
                6,
                Some(4),
                13,
                "bef4e6dea70474e848796591e34604d55b71a759334aabf545662a71085c0f59",
            ),
            (
                Profile::InventoryDraft,
                7,
                Some(1),
                3,
                "5735beb6c60447237d40e8478817f5aedc6e917758cdda1c0a7fea39b842f96e",
            ),
        ];
        for (profile, version, role, last, digest) in fixtures {
            let project = ProjectId::from_bytes([7; 16]);
            let mut expected = b"BVBACK".to_vec();
            expected.extend([version, 0]);
            if let Some(role) = role {
                expected.push(role);
            }
            expected.extend([7; 16]);
            for n in 1..=last {
                expected.extend((n as u64).to_be_bytes());
            }
            if profile.has_ref_events() {
                expected.extend(14u64.to_be_bytes());
            }
            assert_eq!(ContentId::hash(&expected).to_string(), digest);
            let mut actual = Vec::new();
            let mut output = encoder(&mut actual);
            write_header(&mut output, profile, project, counts()).unwrap();
            let (snapshot, _) = output.finish().unwrap();
            assert_eq!(snapshot.to_string(), digest);
            expected.extend(snapshot.as_bytes());
            assert_eq!(actual, expected);
            let mut input = decoder(&actual, MaintenanceLimits::default());
            let (parsed, identity, decoded) = read_header(&mut input).unwrap();
            assert_eq!(parsed, profile);
            assert_eq!(identity, project);
            assert_eq!(decoded.base, counts().base);
            assert_eq!(
                decoded.audit,
                if profile.has_journal() {
                    counts().audit
                } else {
                    [0; 3]
                }
            );
            assert_eq!(
                decoded.realization,
                if profile.has_realizations() {
                    counts().realization
                } else {
                    [0; 5]
                }
            );
            assert_eq!(
                decoded.credential,
                if profile.has_credential_lifecycle() {
                    counts().credential
                } else {
                    [0; 2]
                }
            );
            assert_eq!(
                decoded.ref_events,
                if profile.has_ref_events() { 14 } else { 0 }
            );
            assert_eq!(input.finish().unwrap().0, snapshot);
        }
    }
    #[test]
    fn public_restore_rejects_unavailable_families_before_payload_or_staging() {
        for profile in [
            Profile::RefDraft,
            Profile::RefJournal,
            Profile::RefRealization,
            Profile::RefCredentialLifecycle,
            Profile::InventoryDraft,
        ] {
            let directory = tempfile::tempdir().unwrap();
            let source = directory.path().join("unavailable.backup");
            let mut raw = Vec::new();
            // A complete header declares rows but contains no payload/trailer.
            // The operational refusal must precede parsing the missing rows.
            write_header(
                &mut encoder(&mut raw),
                profile,
                ProjectId::from_bytes([7; 16]),
                counts(),
            )
            .unwrap();
            let expected = if profile == Profile::InventoryDraft {
                "project inventory repository profile is not operational"
            } else {
                raw[6] = 8; // Unknown archive family, irrespective of its role/count bytes.
                "unsupported backup profile"
            };
            fs::write(&source, &raw).unwrap();
            let entries = || {
                let mut paths: Vec<_> = fs::read_dir(directory.path())
                    .unwrap()
                    .map(|entry| entry.unwrap().file_name())
                    .collect();
                paths.sort();
                paths
            };
            let before = entries();
            for destination in [
                directory.path().join("destination"),
                directory.path().join("missing-parent/destination"),
            ] {
                let error = match Repository::restore_backup(
                    &source,
                    &destination,
                    None,
                    MaintenanceLimits::default(),
                ) {
                    Ok(_) => panic!("unavailable archive family must not restore"),
                    Err(error) => error,
                };
                assert!(
                    matches!(error, Error::Integrity(ref message)
                    if message == expected),
                    "unexpected failure for {profile:?}: {error}"
                );
                assert_eq!(fs::read(&source).unwrap(), raw);
                assert!(!destination.exists());
                assert_eq!(entries(), before);
            }
        }
    }

    #[test]
    fn inventory_archive_dry_run_verifies_complete_history_without_publication() {
        use crate::{
            Change, CommitRequest, ElementId,
            project_directory::{DirectoryEncodingLimits, ProjectDirectory},
            revision::ProjectInventoryRevision,
        };

        let temp = tempfile::tempdir().unwrap();
        let project = ProjectId::from_bytes([7; 16]);
        let repo = Repository::create(temp.path().join("source"), project).unwrap();
        let legacy = repo
            .commit(&CommitRequest {
                branch: "main".into(),
                expected_head: None,
                transaction: TransactionId::from_bytes([8; 16]),
                message: "Initial model".into(),
                changes: vec![Change {
                    element: ElementId::from_bytes([9; 16]),
                    expected: None,
                    value: Some(b"retained contents".to_vec()),
                }],
            })
            .unwrap()
            .revision;
        let old_revision = repo.revision(legacy).unwrap();
        let directory = ProjectDirectory::new(Vec::new(), 0, 0)
            .unwrap()
            .encode_native_object(DirectoryEncodingLimits {
                max_entries: 0,
                max_name_bytes: 0,
                max_encoded_bytes: 64,
            })
            .unwrap();
        let root = ContentId::hash(&directory);
        let revision = ProjectInventoryRevision {
            project,
            transaction: TransactionId::from_bytes([10; 16]),
            parents: vec![legacy],
            directory_root: root,
            request: ContentId::hash(b"inventory archive test"),
            message: "Inventory transition".into(),
        };
        let bytes = revision.encode_stored().unwrap();
        let head = ContentId::hash(&bytes);
        let receipt = [
            revision.request.as_bytes().as_slice(),
            head.as_bytes().as_slice(),
        ]
        .concat();
        let write = repo.db.begin_write().unwrap();
        {
            let mut objects = write.open_table(OBJECTS).unwrap();
            objects
                .insert(root.as_bytes().as_slice(), directory.as_slice())
                .unwrap();
            objects
                .insert(head.as_bytes().as_slice(), bytes.as_slice())
                .unwrap();
            drop(objects);
            write
                .open_table(REFS)
                .unwrap()
                .insert("inventory", head.as_bytes().as_slice())
                .unwrap();
            write
                .open_table(TRANSACTIONS)
                .unwrap()
                .insert(
                    revision.transaction.as_bytes().as_slice(),
                    receipt.as_slice(),
                )
                .unwrap();
            write.open_table(REF_EVENTS).unwrap();
            write
                .open_table(META)
                .unwrap()
                .insert("format", Profile::InventoryDraft.marker())
                .unwrap();
        }
        write.commit().unwrap();

        let limits = MaintenanceLimits::default();
        let mut archive = Vec::new();
        assert!(repo.write_backup(&mut archive, limits).is_err());
        assert!(archive.is_empty());
        drop(repo);
        let inventory = crate::InventorySnapshot::open(temp.path().join("source")).unwrap();
        let exported = inventory
            .write_inventory_backup(&mut archive, limits)
            .unwrap();
        assert_eq!(&archive[..8], MAGIC_V7);
        let scratch = tempfile::tempdir_in(temp.path()).unwrap();
        let restored = Repository::verify_inventory_backup(
            archive.as_slice(),
            scratch.path(),
            project,
            exported.snapshot,
            limits,
        )
        .unwrap();
        assert_eq!(restored.snapshot, exported.snapshot);
        assert_eq!(restored.bytes, exported.bytes);
        assert_eq!(restored.verification.revisions, 2);
        assert_eq!(restored.verification.branches, 2);
        assert!(fs::read_dir(scratch.path()).unwrap().next().is_none());

        let destination = temp.path().join("restored-v7");
        let (restored_inventory, restored_report) = Repository::restore_inventory_backup(
            archive.as_slice(),
            &destination,
            project,
            exported.snapshot,
            limits,
        )
        .unwrap();
        assert_eq!(restored_report.snapshot, exported.snapshot);
        assert_eq!(restored_inventory.head("main").unwrap(), Some(legacy));
        assert_eq!(restored_inventory.head("inventory").unwrap(), Some(head));
        assert!(matches!(
            restored_inventory.revision(head).unwrap(),
            crate::revision::StoredRevisionEnvelope::Inventory(_)
        ));
        assert!(
            Repository::restore_inventory_backup(
                archive.as_slice(),
                &destination,
                project,
                exported.snapshot,
                limits,
            )
            .is_err()
        );

        assert_eq!(inventory.head("main").unwrap(), Some(legacy));
        assert_eq!(inventory.head("inventory").unwrap(), Some(head));
        assert_eq!(
            inventory.revision(legacy).unwrap(),
            crate::revision::StoredRevisionEnvelope::Model(
                crate::revision::RevisionEnvelope::Linear(old_revision)
            )
        );

        let source = temp.path().join("inventory.backup");
        fs::write(&source, &archive).unwrap();
        let destination = temp.path().join("ordinary-restore");
        assert!(matches!(
            Repository::restore_backup(&source, &destination, Some(exported.snapshot), limits),
            Err(Error::Integrity(message)) if message.contains("not operational")
        ));
        assert!(!destination.exists());
    }

    #[test]
    fn inventory_header_rejects_wrong_role_and_truncated_event_count() {
        let mut bytes = Vec::new();
        write_header(
            &mut encoder(&mut bytes),
            Profile::InventoryDraft,
            ProjectId::from_bytes([7; 16]),
            counts(),
        )
        .unwrap();
        assert_eq!(
            inspect_draft_backup_header(&mut bytes.as_slice(), MaintenanceLimits::default())
                .unwrap()
                .transactions,
            17
        );
        let truncated = &bytes[..bytes.len() - 1];
        assert!(read_header(&mut decoder(truncated, MaintenanceLimits::default())).is_err());
        bytes[8] = Profile::RefJournal.base_tag();
        assert!(read_header(&mut decoder(&bytes, MaintenanceLimits::default())).is_err());
    }

    #[test]
    fn unknown_role_and_every_v6_header_truncation_are_rejected() {
        let mut raw = Vec::new();
        {
            let mut output = encoder(&mut raw);
            write_header(
                &mut output,
                Profile::RefCredentialLifecycle,
                ProjectId::from_bytes([7; 16]),
                counts(),
            )
            .unwrap();
        }
        for end in 0..raw.len() {
            assert!(read_header(&mut decoder(&raw[..end], MaintenanceLimits::default())).is_err());
        }
        for role in [0, 5, 255] {
            let mut bad = raw.clone();
            bad[8] = role;
            assert!(read_header(&mut decoder(&bad, MaintenanceLimits::default())).is_err());
        }
    }
    fn maximum_event() -> RefUpdateEvent {
        let old = ContentId::from_bytes([1; 32]);
        let new = ContentId::from_bytes([2; 32]);
        let mapping = ContentId::from_bytes([3; 32]);
        let onto = ContentId::from_bytes([4; 32]);
        let archive = "a".repeat(128);
        let candidate = "c".repeat(128);
        let workspace = "w".repeat(128);
        let upstream = "o".repeat(128);
        let mut guards = vec![
            RefGuard {
                branch: archive.clone(),
                state: RefState::Present(old),
            },
            RefGuard {
                branch: candidate.clone(),
                state: RefState::Present(new),
            },
            RefGuard {
                branch: workspace.clone(),
                state: RefState::Present(mapping),
            },
            RefGuard {
                branch: upstream.clone(),
                state: RefState::Present(onto),
            },
        ];
        for n in 0..28 {
            guards.push(RefGuard {
                branch: format!("g{n:02}{}", "x".repeat(125)),
                state: RefState::Present(old),
            });
        }
        guards.sort_unstable_by(|a, b| a.branch.cmp(&b.branch));
        RefUpdateEvent::new(RefUpdateRequest {
            project: ProjectId::from_bytes([7; 16]),
            transaction: TransactionId::from_bytes([8; 16]),
            operation: RebaseOperationId::from_bytes([9; 16]),
            source: "s".repeat(128),
            expected_source: RefState::Present(old),
            replacement_source: RefState::Present(new),
            plan_checkpoint: old,
            mapping_checkpoint: mapping,
            ownership_checkpoint: old,
            selected_range_commitment: old,
            archive,
            archive_head: old,
            onto: RefOnto::ObservedHead {
                branch: upstream,
                revision: onto,
            },
            candidate,
            workspace,
            completion_transaction: TransactionId::from_bytes([10; 16]),
            completion_message: "é".repeat(2048),
            read_guards: guards,
        })
        .unwrap()
    }
    #[test]
    fn fixed_event_key_and_bounded_value_preserve_exact_bytes_and_context() {
        let event = maximum_event();
        let value = event.canonical_bytes().unwrap();
        assert_eq!(value.len(), 10268);
        let mut raw = Vec::new();
        raw.extend(event.request.transaction.as_bytes());
        raw.extend(10268u64.to_be_bytes());
        raw.extend(&value);
        assert_eq!(raw.len(), 10292);
        let limits = MaintenanceLimits {
            max_object_bytes: 10268,
            ..MaintenanceLimits::default()
        };
        let mut input = decoder(&raw, limits);
        let key = input.array::<16>().unwrap();
        assert_eq!(
            read_event_value(&mut input, &key, event.request.project).unwrap(),
            value
        );
        assert!(input.inner.is_empty());
        let mut input = decoder(
            &raw,
            MaintenanceLimits {
                max_object_bytes: 10267,
                ..limits
            },
        );
        let key = input.array::<16>().unwrap();
        assert!(read_event_value(&mut input, &key, event.request.project).is_err());
        let mut input = decoder(&raw, limits);
        let key = input.array::<16>().unwrap();
        assert!(read_event_value(&mut input, &key, ProjectId::from_bytes([99; 16])).is_err());
        let mut input = decoder(&raw, limits);
        input.array::<16>().unwrap();
        assert!(read_event_value(&mut input, &[99; 16], event.request.project).is_err());
        let oversized = 10269u64.to_be_bytes();
        assert!(
            read_event_value(
                &mut decoder(&oversized, limits),
                event.request.transaction.as_bytes(),
                event.request.project
            )
            .is_err()
        );
    }
}
