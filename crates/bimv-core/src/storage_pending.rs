// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Explicit, isolated inspection of a retained prepared storage intention.
//!
//! Reconstructed candidates are write-denying inspection handles. Preparation
//! never changes the source or selects a business outcome. Low-level explicit
//! publication is not authentication, current permission, or shared admission.
use crate::{
    ContentId, Error, NodeId, ProjectId, RecoveryLimits, Repository, Result,
    native_write::{NativeDatabase, read_marker, validate_read},
    repository::sync_directory,
    storage_floor::{Floor, GuardFiles, Witness},
};
use redb::{Database, ReadableDatabase};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::Instant,
};

/// Explicit cooperative budgets for reconstructing and inspecting both states.
#[derive(Clone, Copy, Debug)]
pub struct PreparedRecoveryLimits {
    pub recovery: RecoveryLimits,
    /// Physical native file copied before any potentially repairing opening.
    pub max_database_bytes: u64,
}
impl Default for PreparedRecoveryLimits {
    fn default() -> Self {
        Self {
            recovery: RecoveryLimits::default(),
            max_database_bytes: 8 << 30,
        }
    }
}
/// Classification requires the exact storage marker and verified logical state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PreparedActualState {
    Prior,
    Proposed,
    EmptyGenesis,
    Unavailable,
    Unexpected,
    Ancestor,
}
#[derive(Clone, Debug, Serialize)]
pub struct PreparedRecoverySummary {
    pub project: ProjectId,
    pub replica: NodeId,
    pub prior_floor: ContentId,
    pub proposed_floor: ContentId,
    pub prior_sequence: u64,
    pub proposed_sequence: u64,
    pub prior_snapshot: Option<ContentId>,
    pub proposed_snapshot: ContentId,
    pub actual: PreparedActualState,
    pub actual_snapshot: Option<ContentId>,
    pub source_database_bytes: Option<u64>,
    pub source_database_digest: Option<ContentId>,
    pub reason: Option<String>,
    /// Exact-content acknowledgement; it is not an authorization credential.
    pub confirmation: ContentId,
}
#[derive(Clone, Debug, Serialize)]
pub struct PreparedRecoveryReport {
    pub version: u16,
    pub source: PreparedRecoverySummary,
    pub destination_replica: NodeId,
    pub snapshot: ContentId,
    pub authorization_verified: bool,
    pub shared_admission: bool,
}
#[derive(Clone, Debug, PartialEq, Eq)]
enum SourceImage {
    Absent,
    Present { bytes: u64, digest: ContentId },
}
/// Opaque retained evidence and isolated snapshots. Snapshot references deny all
/// logical writes, including APIs with interior mutability. Their write errors
/// currently use `LegacyStorageReadOnly`; that does not classify their format.
/// Files are owned by this handle and removed after its repositories close.
pub struct PreparedStorageRecovery {
    prior: Option<Repository>,
    proposed: Repository,
    ready: Option<StagedPublication>,
    staging: tempfile::TempDir,
    source: PathBuf,
    files: GuardFiles,
    witness: Witness,
    source_image: SourceImage,
    summary: PreparedRecoverySummary,
    limits: PreparedRecoveryLimits,
}
struct StagedPublication {
    target: PathBuf,
    replica: PathBuf,
    report: PreparedRecoveryReport,
    _directory: tempfile::TempDir,
}
fn staging_root(source: &Path, temporary_root: &Path) -> Result<PathBuf> {
    let temporary_root = fs::canonicalize(temporary_root)?;
    if temporary_root.starts_with(source) {
        return Err(Error::Invalid(
            "prepared recovery temporary directory must be outside source".into(),
        ));
    }
    Ok(temporary_root)
}
fn target_path(destination: &Path) -> Result<PathBuf> {
    let name = destination.file_name().ok_or_else(|| {
        Error::Invalid("prepared recovery destination requires a filename".into())
    })?;
    let parent = destination
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let target = fs::canonicalize(parent)?.join(name);
    match fs::symlink_metadata(&target) {
        Ok(_) => Err(Error::Io(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "prepared recovery destination exists",
        ))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(target),
        Err(error) => Err(error.into()),
    }
}
fn quarantine(message: impl Into<String>) -> Error {
    Error::StorageQuarantined(message.into())
}
fn remaining(limits: PreparedRecoveryLimits, start: Instant) -> Result<crate::MaintenanceLimits> {
    Ok(crate::MaintenanceLimits {
        max_duration: limits
            .recovery
            .maintenance
            .max_duration
            .checked_sub(start.elapsed())
            .ok_or(Error::Limit("prepared recovery duration"))?,
        ..limits.recovery.maintenance
    })
}
fn read_only(database: Database, floor: &Floor) -> Result<Repository> {
    let tx = database.begin_read()?;
    validate_read(&tx, floor, true)?;
    crate::schema::read_profile(&tx)?;
    drop(tx);
    Ok(Repository {
        db: NativeDatabase::from_legacy(database),
        project: floor.project,
        limits: crate::Limits::default(),
        cpu_execution: crate::CpuExecution::serial(),
        authority_cache: Default::default(),
    })
}
fn image_metadata(source: &Path, max_bytes: u64) -> Result<Option<fs::Metadata>> {
    let metadata = match fs::symlink_metadata(source) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(quarantine(
            "prepared source database is not a real regular file",
        ));
    }
    if metadata.len() > max_bytes {
        return Err(Error::Limit("prepared recovery native file bytes"));
    }
    Ok(Some(metadata))
}

fn image(
    source: &Path,
    output: &mut impl Write,
    limits: PreparedRecoveryLimits,
    start: Instant,
) -> Result<SourceImage> {
    let Some(metadata) = image_metadata(source, limits.max_database_bytes)? else {
        return Ok(SourceImage::Absent);
    };
    let mut input = File::open(source)?;
    let opened = input.metadata()?;
    if !opened.is_file() || opened.len() != metadata.len() {
        return Err(quarantine(
            "prepared source database changed before copying",
        ));
    }
    let mut hash = Sha256::new();
    let mut bytes = 0u64;
    let mut buffer = [0u8; 65536];
    loop {
        limits.recovery.maintenance.deadline(start)?;
        let count = input.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        bytes = bytes
            .checked_add(count as u64)
            .filter(|total| *total <= limits.max_database_bytes)
            .ok_or(Error::Limit("prepared recovery native file bytes"))?;
        hash.update(&buffer[..count]);
        output.write_all(&buffer[..count])?;
    }
    if bytes != metadata.len() || input.metadata()?.len() != bytes {
        return Err(quarantine(
            "prepared source database changed during copying",
        ));
    }
    Ok(SourceImage::Present {
        bytes,
        digest: ContentId::from_bytes(hash.finalize().into()),
    })
}
fn confirmation(summary: &PreparedRecoverySummary, image: &SourceImage) -> ContentId {
    let mut hash = Sha256::new();
    hash.update(b"bimv/prepared-storage-recovery/v1\0");
    hash.update(summary.project.as_bytes());
    hash.update(summary.replica.as_bytes());
    hash.update(summary.prior_floor.as_bytes());
    hash.update(summary.proposed_floor.as_bytes());
    if let Some(id) = summary.prior_snapshot {
        hash.update([1]);
        hash.update(id.as_bytes());
    } else {
        hash.update([0]);
    }
    hash.update(summary.proposed_snapshot.as_bytes());
    hash.update([match summary.actual {
        PreparedActualState::Prior => 0,
        PreparedActualState::Proposed => 1,
        PreparedActualState::EmptyGenesis => 2,
        PreparedActualState::Unavailable => 3,
        PreparedActualState::Unexpected => 4,
        PreparedActualState::Ancestor => 5,
    }]);
    if let Some(id) = summary.actual_snapshot {
        hash.update([1]);
        hash.update(id.as_bytes());
    } else {
        hash.update([0]);
    }
    match image {
        SourceImage::Absent => hash.update([0]),
        SourceImage::Present { bytes, digest } => {
            hash.update([1]);
            hash.update(bytes.to_be_bytes());
            hash.update(digest.as_bytes());
        }
    }
    ContentId::from_bytes(hash.finalize().into())
}
impl Repository {
    /// Reconstruct and verify both retained states in private staging. Source
    /// files are read only; any repairing backend opens an isolated copy.
    pub fn prepare_storage_recovery(
        source: impl AsRef<Path>,
        limits: PreparedRecoveryLimits,
    ) -> Result<PreparedStorageRecovery> {
        let start = Instant::now();
        let (files, witness) = GuardFiles::load(source.as_ref())?;
        let Witness::Prepared { prior, next } = &witness else {
            return Err(quarantine("prepared recovery requires a prepared witness"));
        };
        let source = fs::canonicalize(source.as_ref())?;
        let source_database = source.join("repository.redb");
        // Refuse an unusable source before reconstructing retained history.
        // Copying and final revalidation still check the live file independently.
        image_metadata(&source_database, limits.max_database_bytes)?;
        let temporary_root = staging_root(&source, &std::env::temp_dir())?;
        let staging =
            crate::private_temp::directory("bimv-prepared-recovery-", Some(&temporary_root))?;
        let prior_path = staging.path().join("prior.redb");
        let proposed_path = staging.path().join("proposed.redb");
        let (database, floors, bytes) = crate::storage_recovery::reconstruct_at(
            &files,
            prior,
            &prior_path,
            limits.recovery,
            start,
        )?;
        drop(database);
        let next_bytes = next
            .delta
            .as_ref()
            .ok_or_else(|| quarantine("missing proposed delta"))?
            .bytes;
        let used = ReplayWork {
            floors: floors
                .checked_add(1)
                .filter(|total| *total <= limits.recovery.max_floors)
                .ok_or(Error::Limit("combined prepared reconstruction work"))?,
            bytes: bytes
                .checked_add(next_bytes)
                .filter(|total| *total <= limits.recovery.max_redo_bytes)
                .ok_or(Error::Limit("combined prepared reconstruction work"))?,
        };
        let mut copy = File::create(&proposed_path)?;
        image(&prior_path, &mut copy, limits, start)?;
        copy.flush()?;
        drop(copy);
        let proposed_database = Database::open(&proposed_path)?;
        crate::storage_recovery::replay(
            &proposed_database,
            &files,
            prior,
            next,
            start,
            limits.recovery,
        )?;
        let prior_repository = if prior.sequence == 0 {
            None
        } else {
            Some(read_only(Database::open(&prior_path)?, prior)?)
        };
        let proposed = read_only(proposed_database, next)?;
        let prior_snapshot = prior_repository
            .as_ref()
            .map(|repository| {
                repository
                    .write_backup(&mut io::sink(), remaining(limits, start)?)
                    .map(|report| report.snapshot)
            })
            .transpose()?;
        let proposed_snapshot = proposed
            .write_backup(&mut io::sink(), remaining(limits, start)?)?
            .snapshot;
        let actual_path = staging.path().join("actual.redb");
        let mut copied = File::create(&actual_path)?;
        let source_image = image(&source_database, &mut copied, limits, start)?;
        copied.flush()?;
        drop(copied);
        let (actual, actual_snapshot, reason) = if source_image == SourceImage::Absent {
            (
                PreparedActualState::Unavailable,
                None,
                Some("source native database is missing".into()),
            )
        } else {
            match inspect_actual(ActualContext {
                path: &actual_path,
                files: &files,
                prior,
                next,
                prior_snapshot,
                proposed_snapshot,
                limits,
                start,
                used,
            }) {
                Ok(result) => result,
                Err(error @ Error::Limit(_)) => return Err(error),
                Err(error) => (
                    PreparedActualState::Unexpected,
                    None,
                    Some(error.to_string().chars().take(2048).collect()),
                ),
            }
        };
        let mut summary = PreparedRecoverySummary {
            project: next.project,
            replica: next.replica,
            prior_floor: prior.id()?,
            proposed_floor: next.id()?,
            prior_sequence: prior.sequence,
            proposed_sequence: next.sequence,
            prior_snapshot,
            proposed_snapshot,
            actual,
            actual_snapshot,
            source_database_bytes: match &source_image {
                SourceImage::Absent => None,
                SourceImage::Present { bytes, .. } => Some(*bytes),
            },
            source_database_digest: match &source_image {
                SourceImage::Absent => None,
                SourceImage::Present { digest, .. } => Some(*digest),
            },
            reason,
            confirmation: ContentId::from_bytes([0; 32]),
        };
        summary.confirmation = confirmation(&summary, &source_image);
        let prepared = PreparedStorageRecovery {
            prior: prior_repository,
            proposed,
            ready: None,
            staging,
            source,
            files,
            witness,
            source_image,
            summary,
            limits,
        };
        prepared.revalidate_source_at(start)?;
        Ok(prepared)
    }
}
#[derive(Clone, Copy)]
struct ReplayWork {
    floors: usize,
    bytes: u64,
}
struct ActualContext<'a> {
    path: &'a Path,
    files: &'a GuardFiles,
    prior: &'a Floor,
    next: &'a Floor,
    prior_snapshot: Option<ContentId>,
    proposed_snapshot: ContentId,
    limits: PreparedRecoveryLimits,
    start: Instant,
    used: ReplayWork,
}
fn inspect_actual(
    context: ActualContext<'_>,
) -> Result<(PreparedActualState, Option<ContentId>, Option<String>)> {
    let ActualContext {
        path,
        prior,
        next,
        prior_snapshot,
        proposed_snapshot,
        limits,
        start,
        ..
    } = &context;
    let database = match Database::open(path) {
        Ok(database) => database,
        Err(error) => {
            return Ok((
                PreparedActualState::Unavailable,
                None,
                Some(error.to_string().chars().take(2048).collect()),
            ));
        }
    };
    let tx = database.begin_read()?;
    if prior.sequence == 0
        && tx.list_tables()?.next().is_none()
        && tx.list_multimap_tables()?.next().is_none()
    {
        return Ok((PreparedActualState::EmptyGenesis, None, None));
    }
    let actual_floor = read_marker(&tx)?;
    drop(tx);
    let candidate = if actual_floor == **prior {
        Some((PreparedActualState::Prior, *prior_snapshot))
    } else if actual_floor == **next {
        Some((PreparedActualState::Proposed, Some(*proposed_snapshot)))
    } else {
        None
    };
    let repository = read_only(database, &actual_floor)?;
    let actual = repository
        .write_backup(&mut io::sink(), remaining(*limits, *start)?)?
        .snapshot;
    drop(repository);
    if let Some((state, Some(expected))) = candidate
        && actual == expected
    {
        return Ok((state, Some(actual), None));
    }
    if actual_floor.sequence != 0
        && actual_floor.sequence < prior.sequence
        && actual_floor.project == prior.project
        && actual_floor.replica == prior.replica
    {
        match verify_ancestor(&context, &actual_floor) {
            Ok(true) => return Ok((PreparedActualState::Ancestor, Some(actual), None)),
            Err(error @ Error::Limit(_)) => return Err(error),
            Err(error) => {
                return Ok((
                    PreparedActualState::Unexpected,
                    Some(actual),
                    Some(error.to_string().chars().take(2048).collect()),
                ));
            }
            Ok(false) => {}
        }
    }
    Ok((PreparedActualState::Unexpected, Some(actual), Some("native marker or full logical state differs from retained candidates and verified ancestor replay".into())))
}
fn verify_ancestor(context: &ActualContext<'_>, actual: &Floor) -> Result<bool> {
    let mut used = context.used;
    let mut suffix = Vec::new();
    let mut cursor = context.next.clone();
    while cursor.sequence > actual.sequence {
        context
            .limits
            .recovery
            .maintenance
            .deadline(context.start)?;
        used.floors = used
            .floors
            .checked_add(1)
            .filter(|total| *total <= context.limits.recovery.max_floors)
            .ok_or(Error::Limit("combined ancestor recovery floors"))?;
        used.bytes = used
            .bytes
            .checked_add(
                cursor
                    .delta
                    .as_ref()
                    .ok_or_else(|| quarantine("missing ancestor recovery delta"))?
                    .bytes,
            )
            .filter(|total| *total <= context.limits.recovery.max_redo_bytes)
            .ok_or(Error::Limit("combined ancestor recovery redo bytes"))?;
        let previous = context.files.read_floor(
            cursor
                .previous
                .ok_or_else(|| quarantine("missing ancestor recovery floor"))?,
        )?;
        if previous.sequence.checked_add(1) != Some(cursor.sequence)
            || previous.project != context.prior.project
            || previous.replica != context.prior.replica
        {
            return Ok(false);
        }
        suffix.push(cursor);
        cursor = previous;
    }
    if cursor != *actual {
        return Ok(false);
    }
    let database = Database::open(context.path)?;
    let mut prior = actual;
    for next in suffix.iter().rev() {
        crate::storage_recovery::replay(
            &database,
            context.files,
            prior,
            next,
            context.start,
            context.limits.recovery,
        )?;
        prior = next;
    }
    let repository = read_only(database, context.next)?;
    let final_snapshot = repository
        .write_backup(&mut io::sink(), remaining(context.limits, context.start)?)?
        .snapshot;
    Ok(final_snapshot == context.proposed_snapshot)
}
impl PreparedStorageRecovery {
    pub fn summary(&self) -> &PreparedRecoverySummary {
        &self.summary
    }
    /// Canonical source directory for caller account-store separation checks.
    pub fn source_path(&self) -> &Path {
        &self.source
    }
    pub fn prior_repository(&self) -> Option<&Repository> {
        self.prior.as_ref()
    }
    pub fn proposed_repository(&self) -> &Repository {
        &self.proposed
    }
    /// Check exact independent intent and physical source image/absence again.
    /// This never opens the source through a repairing backend.
    pub fn revalidate_source(&self) -> Result<()> {
        self.revalidate_source_at(Instant::now())
    }
    fn revalidate_source_at(&self, start: Instant) -> Result<()> {
        if self.files.witness()? != self.witness {
            return Err(quarantine("prepared source witness changed"));
        }
        let current = image(
            &self.source.join("repository.redb"),
            &mut io::sink(),
            self.limits,
            start,
        )?;
        if current != self.source_image || self.files.witness()? != self.witness {
            return Err(quarantine(
                "prepared source native image or witness changed",
            ));
        }
        Ok(())
    }
    /// Materialize and verify a closed new replica in private staging on the
    /// requested destination filesystem, without publishing that destination.
    /// Call this before acquiring an account-wide authorization lock. A ready
    /// handle is bound to one canonical destination and cannot be redirected.
    pub fn stage_publication_for(&mut self, destination: impl AsRef<Path>) -> Result<()> {
        let start = Instant::now();
        let target = target_path(destination.as_ref())?;
        if target.starts_with(&self.source) || self.source.starts_with(&target) {
            return Err(Error::Invalid(
                "prepared recovery source and destination must be disjoint".into(),
            ));
        }
        if let Some(ready) = &self.ready {
            if ready.target != target {
                return Err(Error::Invalid(
                    "prepared publication is staged for another destination".into(),
                ));
            }
            return Ok(());
        }
        if self.summary.actual == PreparedActualState::Unexpected {
            return Err(quarantine(
                "unexpected native state cannot stage proposed recovery",
            ));
        }
        self.revalidate_source_at(start)?;
        let archive_directory =
            crate::private_temp::directory("candidate-backup-", Some(self.staging.path()))?;
        let archive = archive_directory.path().join("proposed.backup");
        let backup = self
            .proposed
            .export_backup(&archive, remaining(self.limits, start)?)?;
        if backup.snapshot != self.summary.proposed_snapshot {
            return Err(quarantine("prepared candidate changed before publication"));
        }
        let directory = crate::private_temp::directory(
            ".bimv-prepared-publication-",
            Some(target.parent().expect("canonical target has a parent")),
        )?;
        let replica = directory.path().join("repository");
        let (repository, restored) = Repository::restore_backup(
            &archive,
            &replica,
            Some(backup.snapshot),
            remaining(self.limits, start)?,
        )?;
        let destination_floor = read_marker(&repository.db.begin_read()?)?;
        let report = PreparedRecoveryReport {
            version: 1,
            source: self.summary.clone(),
            destination_replica: destination_floor.replica,
            snapshot: restored.snapshot,
            authorization_verified: false,
            shared_admission: false,
        };
        let evidence_path = replica.join(".bimv-storage");
        let mut evidence = tempfile::NamedTempFile::new_in(&evidence_path)?;
        evidence.write_all(
            &serde_json::to_vec(&report)
                .map_err(|_| quarantine("prepared report encoding failed"))?,
        )?;
        evidence.as_file().sync_all()?;
        evidence
            .persist_noclobber(evidence_path.join("prepared-recovery.json"))
            .map_err(|error| Error::Io(error.error))?;
        sync_directory(&evidence_path)?;
        drop(repository);
        self.revalidate_source_at(start)?;
        self.ready = Some(StagedPublication {
            target,
            replica,
            report,
            _directory: directory,
        });
        Ok(())
    }
    /// Explicit low-level choice of the retained proposed state. This confirms
    /// exact bytes only; it does not verify an authenticated host pending action,
    /// current permissions, human presence, or shared admission. Higher-level
    /// policy coordination must authorize the choice before calling this API.
    /// Staging may be performed before that decision with stage_publication_for.
    pub fn publish_proposed(
        mut self,
        destination: impl AsRef<Path>,
        confirmation: ContentId,
    ) -> Result<(Repository, PreparedRecoveryReport)> {
        if confirmation != self.summary.confirmation {
            return Err(Error::Invalid(
                "prepared recovery exact confirmation differs".into(),
            ));
        }
        let target = target_path(destination.as_ref())?;
        if self.ready.is_none() {
            self.stage_publication_for(&target)?;
        }
        let ready = self.ready.as_ref().expect("publication was staged");
        if ready.target != target {
            return Err(Error::Invalid(
                "prepared publication is staged for another destination".into(),
            ));
        }
        self.revalidate_source()?;
        let ready = self.ready.take().expect("publication was staged");
        crate::backup::publish_closed_repository(&ready.replica, &target)?;
        Ok((Repository::open(&target)?, ready.report))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Change, CommitRequest, ElementId, TransactionId, repository::REFS};
    use std::collections::BTreeMap;

    struct Fixture {
        _dir: tempfile::TempDir,
        path: PathBuf,
        older: Vec<u8>,
        prior: Floor,
        next: Floor,
        request: CommitRequest,
        revision: ContentId,
    }
    fn prepared_witness(path: &Path, prior: &Floor, next: &Floor) {
        store_witness(
            path,
            Witness::Prepared {
                prior: prior.clone(),
                next: next.clone(),
            },
        );
    }
    fn store_witness(path: &Path, witness: Witness) {
        #[derive(Serialize)]
        struct Body<'a> {
            version: u16,
            witness: &'a Witness,
        }
        #[derive(Serialize)]
        struct Envelope<'a> {
            version: u16,
            witness: &'a Witness,
            checksum: ContentId,
        }
        let mut hash = Sha256::new();
        hash.update(b"bimv/storage-witness/v1\0");
        hash.update(
            serde_json::to_vec(&Body {
                version: 1,
                witness: &witness,
            })
            .unwrap(),
        );
        let bytes = serde_json::to_vec(&Envelope {
            version: 1,
            witness: &witness,
            checksum: ContentId::from_bytes(hash.finalize().into()),
        })
        .unwrap();
        fs::write(path.join(".bimv-storage/witness.json"), bytes).unwrap();
    }
    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("source");
        let repository = Repository::create(&path, ProjectId::from_bytes([51; 16])).unwrap();
        let prior = read_marker(&repository.db.begin_read().unwrap()).unwrap();
        drop(repository);
        let older = fs::read(path.join("repository.redb")).unwrap();
        let repository = Repository::open(&path).unwrap();
        let request = CommitRequest {
            branch: "main".into(),
            transaction: TransactionId::from_bytes([52; 16]),
            expected_head: None,
            message: "Prepared model candidate".into(),
            changes: vec![Change {
                element: ElementId::from_bytes([53; 16]),
                expected: None,
                value: Some(b"candidate".to_vec()),
            }],
        };
        let revision = repository.commit(&request).unwrap().revision;
        let next = read_marker(&repository.db.begin_read().unwrap()).unwrap();
        drop(repository);
        prepared_witness(&path, &prior, &next);
        Fixture {
            _dir: dir,
            path,
            older,
            prior,
            next,
            request,
            revision,
        }
    }
    fn ancestor_fixture() -> Fixture {
        let mut fixture = fixture();
        store_witness(
            &fixture.path,
            Witness::Completed {
                floor: fixture.next.clone(),
            },
        );
        fixture.older = fs::read(fixture.path.join("repository.redb")).unwrap();
        let repository = Repository::open(&fixture.path).unwrap();
        let second = CommitRequest {
            transaction: TransactionId::from_bytes([54; 16]),
            expected_head: Some(fixture.revision),
            message: "Intermediate retained model".into(),
            changes: vec![Change {
                element: ElementId::from_bytes([53; 16]),
                expected: Some(Repository::blob_id(b"candidate")),
                value: Some(b"intermediate".to_vec()),
            }],
            ..fixture.request.clone()
        };
        let second_id = repository.commit(&second).unwrap().revision;
        fixture.prior = read_marker(&repository.db.begin_read().unwrap()).unwrap();
        fixture.request = CommitRequest {
            transaction: TransactionId::from_bytes([55; 16]),
            expected_head: Some(second_id),
            message: "Latest retained candidate".into(),
            changes: vec![Change {
                element: ElementId::from_bytes([53; 16]),
                expected: Some(Repository::blob_id(b"intermediate")),
                value: Some(b"latest".to_vec()),
            }],
            ..fixture.request.clone()
        };
        fixture.revision = repository.commit(&fixture.request).unwrap().revision;
        fixture.next = read_marker(&repository.db.begin_read().unwrap()).unwrap();
        drop(repository);
        prepared_witness(&fixture.path, &fixture.prior, &fixture.next);
        fs::write(fixture.path.join("repository.redb"), &fixture.older).unwrap();
        fixture
    }
    #[test]
    fn exact_earlier_ancestor_replays_original_suffix_without_source_changes() {
        let fixture = ancestor_fixture();
        let before = snapshot(&fixture.path);
        let prepared =
            Repository::prepare_storage_recovery(&fixture.path, PreparedRecoveryLimits::default())
                .unwrap();
        assert_eq!(prepared.summary().actual, PreparedActualState::Ancestor);
        assert_ne!(
            prepared.summary().actual_snapshot,
            prepared.summary().prior_snapshot
        );
        assert_ne!(
            prepared.summary().actual_snapshot,
            Some(prepared.summary().proposed_snapshot)
        );
        assert_eq!(
            prepared.summary().source_database_digest,
            Some(ContentId::hash(&fixture.older))
        );
        assert_eq!(
            prepared.proposed_repository().head("main").unwrap(),
            Some(fixture.revision)
        );
        assert_eq!(snapshot(&fixture.path), before);
        let confirmation = prepared.summary().confirmation;
        let target = fixture.path.parent().unwrap().join("ancestor-recovered");
        let (repository, report) = prepared.publish_proposed(&target, confirmation).unwrap();
        assert_eq!(report.source.actual, PreparedActualState::Ancestor);
        assert_ne!(report.source.actual_snapshot, Some(report.snapshot));
        assert!(repository.commit(&fixture.request).unwrap().replayed);
        assert_eq!(snapshot(&fixture.path), before);
    }
    #[test]
    fn coherent_changed_branch_with_known_ancestor_marker_is_rejected() {
        let fixture = ancestor_fixture();
        let database = Database::open(fixture.path.join("repository.redb")).unwrap();
        let transaction = database.begin_write().unwrap();
        transaction
            .open_table(REFS)
            .unwrap()
            .insert("main", &[][..])
            .unwrap();
        transaction.commit().unwrap();
        drop(database);
        let before = snapshot(&fixture.path);
        let prepared =
            Repository::prepare_storage_recovery(&fixture.path, PreparedRecoveryLimits::default())
                .unwrap();
        assert_eq!(prepared.summary().actual, PreparedActualState::Unexpected);
        assert!(prepared.summary().actual_snapshot.is_some());
        let confirmation = prepared.summary().confirmation;
        let target = fixture.path.parent().unwrap().join("mixed-ancestor");
        assert!(prepared.publish_proposed(&target, confirmation).is_err());
        assert!(!target.exists());
        assert_eq!(snapshot(&fixture.path), before);
    }
    #[test]
    fn ancestor_suffix_uses_remaining_aggregate_floor_and_redo_budgets() {
        let fixture = ancestor_fixture();
        let before = snapshot(&fixture.path);
        let (files, _) = GuardFiles::load(&fixture.path).unwrap();
        let mut cursor = fixture.next.clone();
        let mut base_bytes = 0u64;
        while cursor.sequence != 0 {
            base_bytes += cursor.delta.as_ref().unwrap().bytes;
            cursor = files.read_floor(cursor.previous.unwrap()).unwrap();
        }
        let suffix_bytes = fixture.prior.delta.as_ref().unwrap().bytes
            + fixture.next.delta.as_ref().unwrap().bytes;
        let exact = PreparedRecoveryLimits {
            recovery: RecoveryLimits {
                max_floors: 6,
                max_redo_bytes: base_bytes + suffix_bytes,
                ..Default::default()
            },
            ..Default::default()
        };
        for limits in [
            PreparedRecoveryLimits {
                recovery: RecoveryLimits {
                    max_floors: 5,
                    ..exact.recovery
                },
                ..exact
            },
            PreparedRecoveryLimits {
                recovery: RecoveryLimits {
                    max_redo_bytes: base_bytes + suffix_bytes - 1,
                    ..exact.recovery
                },
                ..exact
            },
        ] {
            assert!(matches!(
                Repository::prepare_storage_recovery(&fixture.path, limits),
                Err(Error::Limit(_))
            ));
        }
        let prepared = Repository::prepare_storage_recovery(&fixture.path, exact).unwrap();
        assert_eq!(prepared.summary().actual, PreparedActualState::Ancestor);
        assert_eq!(snapshot(&fixture.path), before);
    }
    fn snapshot(path: &Path) -> BTreeMap<PathBuf, ContentId> {
        fn visit(root: &Path, at: &Path, output: &mut BTreeMap<PathBuf, ContentId>) {
            for entry in fs::read_dir(at).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    visit(root, &path, output);
                } else {
                    output.insert(
                        path.strip_prefix(root).unwrap().to_path_buf(),
                        ContentId::hash(&fs::read(path).unwrap()),
                    );
                }
            }
        }
        let mut output = BTreeMap::new();
        visit(path, path, &mut output);
        output
    }
    #[test]
    fn classifies_exact_prior_and_proposed_and_denies_snapshot_writes() {
        for state in [PreparedActualState::Prior, PreparedActualState::Proposed] {
            let fixture = fixture();
            if state == PreparedActualState::Prior {
                fs::write(fixture.path.join("repository.redb"), &fixture.older).unwrap();
            }
            let before = snapshot(&fixture.path);
            let prepared = Repository::prepare_storage_recovery(
                &fixture.path,
                PreparedRecoveryLimits::default(),
            )
            .unwrap();
            assert_eq!(prepared.summary().actual, state);
            assert_eq!(prepared.summary().prior_floor, fixture.prior.id().unwrap());
            assert_eq!(
                prepared.summary().proposed_floor,
                fixture.next.id().unwrap()
            );
            assert_eq!(
                prepared.prior_repository().unwrap().head("main").unwrap(),
                None
            );
            assert_eq!(
                prepared.proposed_repository().head("main").unwrap(),
                Some(fixture.revision)
            );
            assert!(matches!(
                prepared
                    .proposed_repository()
                    .create_branch("forbidden", None),
                Err(Error::LegacyStorageReadOnly)
            ));
            assert!(matches!(
                prepared.proposed_repository().commit(&fixture.request),
                Err(Error::LegacyStorageReadOnly)
            ));
            assert_eq!(snapshot(&fixture.path), before);
            prepared.revalidate_source().unwrap();
        }
    }
    #[test]
    fn explicit_confirmed_publication_preserves_source_and_exact_retries() {
        let fixture = fixture();
        fs::write(fixture.path.join("repository.redb"), &fixture.older).unwrap();
        let before = snapshot(&fixture.path);
        let prepared =
            Repository::prepare_storage_recovery(&fixture.path, PreparedRecoveryLimits::default())
                .unwrap();
        let confirmation = prepared.summary().confirmation;
        let destination = fixture.path.parent().unwrap().join("recovered");
        let (repository, report) = prepared
            .publish_proposed(&destination, confirmation)
            .unwrap();
        assert_eq!(repository.head("main").unwrap(), Some(fixture.revision));
        assert!(repository.commit(&fixture.request).unwrap().replayed);
        assert_eq!(report.snapshot, report.source.proposed_snapshot);
        assert_ne!(report.destination_replica, report.source.replica);
        assert!(!report.authorization_verified && !report.shared_admission);
        assert!(
            destination
                .join(".bimv-storage/prepared-recovery.json")
                .is_file()
        );
        assert_eq!(snapshot(&fixture.path), before);
    }
    #[test]
    fn destination_bound_staging_is_closed_unpublished_and_idempotent() {
        let fixture = fixture();
        let before = snapshot(&fixture.path);
        let target = fixture.path.parent().unwrap().join("staged-target");
        let other = fixture.path.parent().unwrap().join("another-target");
        let mut prepared =
            Repository::prepare_storage_recovery(&fixture.path, PreparedRecoveryLimits::default())
                .unwrap();
        prepared.stage_publication_for(&target).unwrap();
        assert!(!target.exists());
        assert!(!other.exists());
        let ready = prepared.ready.as_ref().unwrap();
        let replica = ready.report.destination_replica;
        let staged = Repository::open(&ready.replica).unwrap();
        assert_eq!(staged.head("main").unwrap(), Some(fixture.revision));
        drop(staged);
        prepared.stage_publication_for(&target).unwrap();
        assert_eq!(
            prepared.ready.as_ref().unwrap().report.destination_replica,
            replica
        );
        assert!(prepared.stage_publication_for(&other).is_err());
        assert!(!target.exists());
        assert_eq!(snapshot(&fixture.path), before);
        let confirmation = prepared.summary().confirmation;
        let (repository, report) = prepared.publish_proposed(&target, confirmation).unwrap();
        assert_eq!(report.destination_replica, replica);
        assert_eq!(repository.head("main").unwrap(), Some(fixture.revision));
        assert!(!other.exists());
        assert_eq!(snapshot(&fixture.path), before);
    }
    #[test]
    fn destination_inside_original_is_rejected_before_creating_private_staging() {
        let fixture = fixture();
        let before = snapshot(&fixture.path);
        let target = fixture.path.join("must-not-appear");
        let mut prepared =
            Repository::prepare_storage_recovery(&fixture.path, PreparedRecoveryLimits::default())
                .unwrap();
        assert!(prepared.stage_publication_for(&target).is_err());
        let confirmation = prepared.summary().confirmation;
        assert!(prepared.publish_proposed(&target, confirmation).is_err());
        assert!(!target.exists());
        assert_eq!(snapshot(&fixture.path), before);
    }
    #[test]
    fn staging_temp_root_cannot_be_inside_source_but_may_contain_it() {
        let fixture = fixture();
        let child = fixture.path.join("caller-temporary-root");
        fs::create_dir(&child).unwrap();
        let canonical_source = fs::canonicalize(&fixture.path).unwrap();
        assert!(staging_root(&canonical_source, &fixture.path).is_err());
        assert!(staging_root(&canonical_source, &child).is_err());
        assert_eq!(
            staging_root(&canonical_source, fixture.path.parent().unwrap()).unwrap(),
            fs::canonicalize(fixture.path.parent().unwrap()).unwrap()
        );
    }
    #[cfg(unix)]
    #[test]
    fn candidate_staging_directories_are_owner_only_on_unix() {
        use std::os::unix::fs::PermissionsExt;
        let fixture = fixture();
        let mut prepared =
            Repository::prepare_storage_recovery(&fixture.path, PreparedRecoveryLimits::default())
                .unwrap();
        assert_eq!(
            fs::metadata(prepared.staging.path())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        let target = fixture
            .path
            .parent()
            .unwrap()
            .join("private-staging-target");
        prepared.stage_publication_for(&target).unwrap();
        assert_eq!(
            fs::metadata(prepared.ready.as_ref().unwrap()._directory.path())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        assert!(!target.exists());
    }
    #[test]
    fn staged_candidate_cannot_be_redirected_or_replace_a_late_destination() {
        let fixture = fixture();
        let target = fixture.path.parent().unwrap().join("staged-target");
        let other = fixture.path.parent().unwrap().join("another-target");
        let mut prepared =
            Repository::prepare_storage_recovery(&fixture.path, PreparedRecoveryLimits::default())
                .unwrap();
        prepared.stage_publication_for(&target).unwrap();
        let confirmation = prepared.summary().confirmation;
        assert!(prepared.publish_proposed(&other, confirmation).is_err());
        assert!(!target.exists() && !other.exists());
        let mut prepared =
            Repository::prepare_storage_recovery(&fixture.path, PreparedRecoveryLimits::default())
                .unwrap();
        prepared.stage_publication_for(&target).unwrap();
        fs::create_dir(&target).unwrap();
        fs::write(target.join("sentinel"), b"must remain").unwrap();
        let confirmation = prepared.summary().confirmation;
        assert!(prepared.publish_proposed(&target, confirmation).is_err());
        assert_eq!(fs::read(target.join("sentinel")).unwrap(), b"must remain");
        assert!(!target.join("repository.redb").exists());
    }
    #[test]
    fn wrong_confirmation_and_changed_source_do_not_publish() {
        let fixture = fixture();
        let destination = fixture.path.parent().unwrap().join("wrong-confirmation");
        let prepared =
            Repository::prepare_storage_recovery(&fixture.path, PreparedRecoveryLimits::default())
                .unwrap();
        assert!(
            prepared
                .publish_proposed(&destination, ContentId::from_bytes([0; 32]))
                .is_err()
        );
        assert!(!destination.exists());
        let prepared =
            Repository::prepare_storage_recovery(&fixture.path, PreparedRecoveryLimits::default())
                .unwrap();
        let confirmation = prepared.summary().confirmation;
        let file = fixture.path.join("repository.redb");
        let mut bytes = fs::read(&file).unwrap();
        let index = bytes.len() - 1;
        bytes[index] ^= 1;
        fs::write(file, bytes).unwrap();
        assert!(prepared.revalidate_source().is_err());
        assert!(
            prepared
                .publish_proposed(&destination, confirmation)
                .is_err()
        );
        assert!(!destination.exists());
    }
    #[test]
    fn valid_but_mixed_native_state_is_not_accepted_from_marker_alone() {
        let fixture = fixture();
        let database = Database::open(fixture.path.join("repository.redb")).unwrap();
        let transaction = database.begin_write().unwrap();
        transaction
            .open_table(REFS)
            .unwrap()
            .insert("main", &[][..])
            .unwrap();
        transaction.commit().unwrap();
        drop(database);
        let before = snapshot(&fixture.path);
        let prepared =
            Repository::prepare_storage_recovery(&fixture.path, PreparedRecoveryLimits::default())
                .unwrap();
        assert_eq!(prepared.summary().actual, PreparedActualState::Unexpected);
        assert_ne!(
            prepared.summary().actual_snapshot,
            Some(prepared.summary().proposed_snapshot)
        );
        let confirmation = prepared.summary().confirmation;
        let destination = fixture.path.parent().unwrap().join("mixed");
        assert!(
            prepared
                .publish_proposed(&destination, confirmation)
                .is_err()
        );
        assert!(!destination.exists());
        assert_eq!(snapshot(&fixture.path), before);
    }
    #[test]
    fn opened_native_with_missing_marker_is_unexpected_not_unavailable() {
        let fixture = fixture();
        let database = Database::open(fixture.path.join("repository.redb")).unwrap();
        let transaction = database.begin_write().unwrap();
        transaction
            .open_table(crate::repository::META)
            .unwrap()
            .remove("storage")
            .unwrap();
        transaction.commit().unwrap();
        drop(database);
        let before = snapshot(&fixture.path);
        let prepared =
            Repository::prepare_storage_recovery(&fixture.path, PreparedRecoveryLimits::default())
                .unwrap();
        assert_eq!(prepared.summary().actual, PreparedActualState::Unexpected);
        let confirmation = prepared.summary().confirmation;
        let destination = fixture.path.parent().unwrap().join("missing-marker");
        assert!(
            prepared
                .publish_proposed(&destination, confirmation)
                .is_err()
        );
        assert!(!destination.exists());
        assert_eq!(snapshot(&fixture.path), before);
    }
    #[test]
    fn equal_logical_snapshots_still_require_the_exact_physical_floor() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("source");
        let repository = Repository::create(&path, ProjectId::from_bytes([71; 16])).unwrap();
        let prior = read_marker(&repository.db.begin_read().unwrap()).unwrap();
        drop(repository);
        let older = fs::read(path.join("repository.redb")).unwrap();
        let repository = Repository::open(&path).unwrap();
        repository.db.begin_write().unwrap().commit().unwrap();
        let next = read_marker(&repository.db.begin_read().unwrap()).unwrap();
        drop(repository);
        prepared_witness(&path, &prior, &next);
        let prepared =
            Repository::prepare_storage_recovery(&path, PreparedRecoveryLimits::default()).unwrap();
        assert_eq!(
            prepared.summary().prior_snapshot,
            Some(prepared.summary().proposed_snapshot)
        );
        assert_eq!(prepared.summary().actual, PreparedActualState::Proposed);
        drop(prepared);
        fs::write(path.join("repository.redb"), older).unwrap();
        let prepared =
            Repository::prepare_storage_recovery(&path, PreparedRecoveryLimits::default()).unwrap();
        assert_eq!(
            prepared.summary().prior_snapshot,
            Some(prepared.summary().proposed_snapshot)
        );
        assert_eq!(prepared.summary().actual, PreparedActualState::Prior);
    }
    #[test]
    fn missing_and_unrepairable_native_images_are_explicitly_unavailable() {
        for missing in [true, false] {
            let fixture = fixture();
            let database = fixture.path.join("repository.redb");
            if missing {
                fs::remove_file(&database).unwrap();
            } else {
                fs::write(&database, b"not a native database").unwrap();
            }
            let before = snapshot(&fixture.path);
            let prepared = Repository::prepare_storage_recovery(
                &fixture.path,
                PreparedRecoveryLimits::default(),
            )
            .unwrap();
            assert_eq!(prepared.summary().actual, PreparedActualState::Unavailable);
            assert!(prepared.summary().reason.is_some());
            assert_eq!(prepared.summary().source_database_digest.is_none(), missing);
            assert_eq!(snapshot(&fixture.path), before);
        }
    }
    #[test]
    fn initialization_prior_is_not_a_fabricated_logical_repository() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("source");
        let repository = Repository::create(&source, ProjectId::from_bytes([61; 16])).unwrap();
        let next = read_marker(&repository.db.begin_read().unwrap()).unwrap();
        drop(repository);
        let (files, _) = GuardFiles::load(&source).unwrap();
        let prior = files.read_floor(next.previous.unwrap()).unwrap();
        prepared_witness(&source, &prior, &next);
        let empty = directory.path().join("empty.redb");
        drop(Database::create(&empty).unwrap());
        fs::copy(empty, source.join("repository.redb")).unwrap();
        let before = snapshot(&source);
        let prepared =
            Repository::prepare_storage_recovery(&source, PreparedRecoveryLimits::default())
                .unwrap();
        assert_eq!(prepared.summary().actual, PreparedActualState::EmptyGenesis);
        assert!(prepared.prior_repository().is_none());
        assert!(prepared.summary().prior_snapshot.is_none());
        assert_eq!(prepared.proposed_repository().head("main").unwrap(), None);
        assert_eq!(snapshot(&source), before);
    }
    #[test]
    fn physical_copy_and_combined_replay_budgets_fail_closed() {
        let fixture = fixture();
        let before = snapshot(&fixture.path);
        for limits in [
            PreparedRecoveryLimits {
                max_database_bytes: 1,
                ..Default::default()
            },
            PreparedRecoveryLimits {
                recovery: RecoveryLimits {
                    max_floors: 1,
                    ..Default::default()
                },
                ..Default::default()
            },
            PreparedRecoveryLimits {
                recovery: RecoveryLimits {
                    max_redo_bytes: 1,
                    ..Default::default()
                },
                ..Default::default()
            },
        ] {
            assert!(matches!(
                Repository::prepare_storage_recovery(&fixture.path, limits),
                Err(Error::Limit(_))
            ));
        }
        assert_eq!(snapshot(&fixture.path), before);
    }
    #[test]
    fn oversized_source_is_refused_before_replaying_retained_history() {
        let fixture = fixture();
        let before = snapshot(&fixture.path);
        let limits = PreparedRecoveryLimits {
            max_database_bytes: 1,
            recovery: RecoveryLimits {
                max_redo_bytes: 0,
                ..RecoveryLimits::default()
            },
        };
        assert!(matches!(
            Repository::prepare_storage_recovery(&fixture.path, limits),
            Err(Error::Limit("prepared recovery native file bytes"))
        ));
        assert_eq!(snapshot(&fixture.path), before);
    }

    #[test]
    fn missing_or_corrupt_retained_evidence_does_not_prepare_candidates() {
        for missing in [true, false] {
            let fixture = fixture();
            let redo = fixture.path.join(".bimv-storage/redo").join(format!(
                "{}.delta",
                fixture.next.delta.as_ref().unwrap().digest
            ));
            if missing {
                fs::remove_file(redo).unwrap();
            } else {
                let mut bytes = fs::read(&redo).unwrap();
                let index = bytes.len() / 2;
                bytes[index] ^= 1;
                fs::write(redo, bytes).unwrap();
            }
            let before = snapshot(&fixture.path);
            assert!(
                Repository::prepare_storage_recovery(
                    &fixture.path,
                    PreparedRecoveryLimits::default()
                )
                .is_err()
            );
            assert_eq!(snapshot(&fixture.path), before);
        }
    }
}
