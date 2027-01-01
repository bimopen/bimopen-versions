// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Whole-chunk resume over an exclusively owned private local cache. Cache
//! checkpoints are transport observations, never native admission proofs.
#[path = "receiver_cache.rs"]
pub(super) mod cache;
use super::{Deadline, Limits, Manifest, TransferImportReport, check_cancelled};
use crate::{BundleReport, ExchangeLimits, ImportRequest};
use bimv_core::adapter::{Cancellation, NeverCancelled};
use bimv_core::{ContentId, DeltaImport, Error, MaintenanceLimits, ProjectId, Repository, Result};
use cache::{CacheOwner, directory, open_file, regular, sync_directory};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, BufReader, Cursor, Read, Seek, Write},
    path::{Path, PathBuf},
    time::Instant,
};
const BLOCK: usize = 64 * 1024;

/// A verified cache observation with a bounded page of missing chunk indices.
pub struct MissingPage {
    pub total_missing: usize,
    pub indices: Vec<usize>,
    pub next_after: Option<usize>,
}

pub struct Receiver {
    owner: CacheOwner,
    transfer: PathBuf,
    manifest: Manifest,
    id: ContentId,
}

/// A privately checked delta file. Holding it does not admit a revision.
/// Publication applies the native checks using the original budget and the
/// retained file handle, even after the receiver releases the cache lock.
pub struct PreparedDelta {
    file: fs::File,
    project: ProjectId,
    head: ContentId,
    checksum: ContentId,
    maintenance: MaintenanceLimits,
    wire: MaintenanceLimits,
    prepared_at: Instant,
}

impl PreparedDelta {
    pub fn head(&self) -> ContentId {
        self.head
    }

    pub fn publish(
        self,
        target: &Repository,
    ) -> std::result::Result<DeltaImport, DeltaPublishError> {
        if target.project() != self.project {
            return Err(DeltaPublishError::Artifact(invalid(
                "delta transfer project mismatch",
            )));
        }
        let elapsed = self.prepared_at.elapsed();
        let remaining = |maintenance| {
            crate::bundle::remaining_after(
                ExchangeLimits {
                    maintenance,
                    ..ExchangeLimits::default()
                },
                elapsed,
            )
            .map_err(DeltaPublishError::Artifact)
        };
        let maintenance = remaining(self.maintenance)?;
        let wire = remaining(self.wire)?;
        target
            .import_local_delta_with_wire_limits(
                &mut BufReader::new(self.file),
                Some(self.checksum),
                maintenance,
                wire,
            )
            .map_err(DeltaPublishError::Native)
    }
}

struct FixedBlocks<'a> {
    receiver: &'a Receiver,
    next: usize,
    block: Cursor<Vec<u8>>,
}

impl Read for FixedBlocks<'_> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if output.is_empty() {
            return Ok(0);
        }
        let receiver = self.receiver;
        receiver.owner.deadline.check().map_err(io::Error::other)?;
        if self.block.position() == self.block.get_ref().len() as u64 {
            let Some(chunk) = receiver.manifest.chunks.get(self.next) else {
                return Ok(0);
            };
            let path = receiver.chunk_path(self.next).map_err(io::Error::other)?;
            let bytes = cache::read_bounded(&path, chunk.length as usize, receiver.owner.deadline)
                .map_err(io::Error::other)?;
            if bytes.len() as u64 != chunk.length || ContentId::hash(&bytes) != chunk.hash {
                return Err(io::Error::other(
                    "cached transfer block differs from the manifest",
                ));
            }
            self.block = Cursor::new(bytes);
            self.next += 1;
        }
        self.block.read(output)
    }
}

/// Separate artifact rejection from a failure returned by the native owner.
#[derive(Debug)]
pub enum TransferPublishError {
    Artifact(Error),
    Native(Error),
}

/// Compatibility name for the classified model-delta publisher.
pub type DeltaPublishError = TransferPublishError;

fn invalid(message: &str) -> Error {
    Error::Invalid(message.into())
}
fn temporary(path: &Path) -> Result<tempfile::NamedTempFile> {
    let file = cache::options(true).create_new(true).open(path)?;
    Ok(tempfile::NamedTempFile::from_parts(
        file,
        tempfile::TempPath::try_from_path(path)?,
    ))
}
fn persist(path: &Path, partial: &Path, bytes: &[u8], deadline: Deadline) -> Result<bool> {
    deadline.check()?;
    if regular(path)?.is_some() {
        return Ok(false);
    }
    let parent = path
        .parent()
        .ok_or_else(|| invalid("missing transfer file parent"))?;
    directory(parent)?;
    let mut temp = temporary(partial)?;
    for block in bytes.chunks(BLOCK) {
        deadline.check()?;
        temp.write_all(block)?;
    }
    temp.as_file().sync_all()?;
    deadline.check()?;
    match temp.persist_noclobber(path) {
        Ok(file) => {
            file.sync_all()?;
            sync_directory(parent)?;
            deadline.check()?;
            Ok(true)
        }
        Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {
            regular(path)?;
            Ok(false)
        }
        Err(error) => Err(error.error.into()),
    }
}
impl Receiver {
    /// Explicit initialization/resumption may create private cache state and
    /// discard only the reserved, bounded unpublished temporary names. The
    /// canonical cache root must be under trusted account-private ancestry;
    /// portable checks do not protect against a hostile same-account mutator.
    pub fn open(root: &Path, manifest: Manifest, limits: Limits) -> Result<Self> {
        let deadline = Deadline::new(limits.max_duration);
        manifest.validate(Limits {
            max_duration: deadline.remaining()?,
            ..limits
        })?;
        let id = manifest.id(Limits {
            max_duration: deadline.remaining()?,
            ..limits
        })?;
        let mut owner = CacheOwner::open(root, true, limits, deadline, None)?;
        let transfer = owner.initialize_transfer(id)?;
        let encoded = manifest.encode(owner.remaining_limits()?)?;
        let checkpoint = transfer.join("manifest.bin");
        persist(
            &checkpoint,
            &transfer.join(".manifest.partial"),
            &encoded,
            deadline,
        )?;
        let actual = cache::read_bounded(&checkpoint, limits.max_manifest_bytes, deadline)?;
        if actual != encoded {
            return Err(Error::Integrity(
                "retained manifest differs from transfer".into(),
            ));
        }
        // Retained checkpoints receive the same durable acknowledgment path.
        open_file(&checkpoint, true)?.sync_all()?;
        sync_directory(&transfer)?;
        deadline.check()?;
        Ok(Self {
            owner,
            transfer,
            manifest,
            id,
        })
    }
    /// Strict status opener: no creation, temporary cleanup, checkpoint repair,
    /// data synchronization or native publication. Acquiring an existing OS
    /// lock does not write a lock marker or modify cache file contents.
    pub fn open_existing(root: &Path, id: ContentId, limits: Limits) -> Result<Self> {
        let deadline = Deadline::new(limits.max_duration);
        let owner = CacheOwner::open(root, false, limits, deadline, None)?;
        let transfer = owner.transfer_path(id);
        directory(&transfer)?;
        let encoded = cache::read_bounded(
            &transfer.join("manifest.bin"),
            limits.max_manifest_bytes,
            deadline,
        )?;
        let manifest = Manifest::decode(&encoded, owner.remaining_limits()?)?;
        if manifest.id(owner.remaining_limits()?)? != id {
            return Err(Error::Integrity(
                "retained transfer identity mismatch".into(),
            ));
        }
        deadline.check()?;
        Ok(Self {
            owner,
            transfer,
            manifest,
            id,
        })
    }
    /// Explicit mutating resume of a known transfer. Its exact retained
    /// manifest is required before bounded cleanup of owned unpublished temps;
    /// no unknown transfer, checkpoint or lock is created by this constructor.
    pub fn resume_existing(root: &Path, id: ContentId, limits: Limits) -> Result<Self> {
        let deadline = Deadline::new(limits.max_duration);
        let owner = CacheOwner::open(root, false, limits, deadline, Some(id))?;
        let transfer = owner.transfer_path(id);
        let encoded = cache::read_bounded(
            &transfer.join("manifest.bin"),
            limits.max_manifest_bytes,
            deadline,
        )?;
        let manifest = Manifest::decode(&encoded, owner.remaining_limits()?)?;
        if manifest.id(owner.remaining_limits()?)? != id {
            return Err(Error::Integrity(
                "retained transfer identity mismatch".into(),
            ));
        }
        deadline.check()?;
        Ok(Self {
            owner,
            transfer,
            manifest,
            id,
        })
    }
    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }
    /// Read the committed local delta selection for an exact transfer retry.
    pub fn retained_delta_selection(&self) -> Result<bimv_core::DeltaSelection> {
        if !self.manifest.is_delta() {
            return Err(invalid("expected a retained delta transfer"));
        }
        let bytes = cache::read_bounded(
            &self.chunk_path(0)?,
            bimv_core::DELTA_HEADER_BYTES,
            self.owner.deadline,
        )?;
        let prefix = bytes
            .try_into()
            .map_err(|_| invalid("invalid retained delta prefix length"))?;
        super::stream::check_delta_prefix(&self.manifest, &prefix)
    }

    /// Read one scene carrier out of the verified cache, keeping at most one
    /// fixed-size block and without materializing another complete carrier.
    /// The caller validates the domain framing and publishes only after EOF.
    pub fn scene_blocks(&self) -> Result<impl Read + '_> {
        if !self.manifest.is_scene_set() {
            return Err(invalid("expected a retained scene set transfer"));
        }
        Ok(FixedBlocks {
            receiver: self,
            next: 0,
            block: Cursor::new(Vec::new()),
        })
    }

    /// Stream a retained inventory pack, checking each cached block on read.
    /// The caller validates pack framing and inventory closure independently.
    pub fn inventory_pack_blocks(&self) -> Result<impl Read + '_> {
        if !self.manifest.is_inventory_pack() {
            return Err(invalid("expected a retained inventory pack transfer"));
        }
        Ok(FixedBlocks {
            receiver: self,
            next: 0,
            block: Cursor::new(Vec::new()),
        })
    }

    pub fn id(&self) -> ContentId {
        self.id
    }
    fn chunk_path(&self, index: usize) -> Result<PathBuf> {
        let chunk = self
            .manifest
            .chunks
            .get(index)
            .ok_or_else(|| invalid("chunk index out of range"))?;
        Ok(self.owner.root.join("chunks").join(chunk.hash.to_string()))
    }
    fn verify_chunk(&self, index: usize) -> Result<bool> {
        self.owner.deadline.check()?;
        let chunk = self
            .manifest
            .chunks
            .get(index)
            .ok_or_else(|| invalid("chunk index out of range"))?;
        let path = self.chunk_path(index)?;
        let Some(length) = regular(&path)? else {
            return Ok(false);
        };
        if length != chunk.length {
            return Err(Error::Integrity("cached chunk length mismatch".into()));
        }
        cache::hash_regular_chunk(&path, chunk.length, chunk.hash, self.owner.deadline)?;
        Ok(true)
    }
    /// Check whether every chunk is present at its declared length without
    /// reading payload bytes. This is a scheduling hint only; verification
    /// and publication must still read and validate the complete artifact.
    pub fn has_all_chunk_lengths(&self) -> Result<bool> {
        for (index, chunk) in self.manifest.chunks.iter().enumerate() {
            self.owner.deadline.check()?;
            match regular(&self.chunk_path(index)?)? {
                Some(length) if length == chunk.length => {}
                Some(_) => return Err(Error::Integrity("cached chunk length mismatch".into())),
                None => return Ok(false),
            }
        }
        self.owner.deadline.check()?;
        Ok(true)
    }

    pub fn missing(&self) -> Result<Vec<usize>> {
        Ok(self.missing_page(None, usize::MAX)?.indices)
    }

    /// Check all retained chunks, but keep at most `limit` indices strictly
    /// after the cursor. A zero limit checks and counts without allocating.
    pub fn missing_page(&self, after: Option<usize>, limit: usize) -> Result<MissingPage> {
        self.owner.deadline.check()?;
        let total_chunks = self.manifest.chunks.len();
        let start = after.map_or(0, |index| index.saturating_add(1));
        let mut indices = Vec::new();
        indices
            .try_reserve_exact(limit.min(total_chunks.saturating_sub(start)))
            .map_err(|_| Error::Limit("missing inventory allocation"))?;
        let mut total_missing = 0;
        let mut next_after = None;
        for index in 0..total_chunks {
            if !self.verify_chunk(index)? {
                total_missing += 1;
                if index >= start {
                    if indices.len() < limit {
                        indices.push(index);
                    } else {
                        next_after = indices.last().copied();
                    }
                }
            }
        }
        self.owner.deadline.check()?;
        Ok(MissingPage {
            total_missing,
            indices,
            next_after,
        })
    }
    /// Hash, quota-reserve and durably retain one complete chunk. A duplicate
    /// is rehashed and synchronized before acknowledgment. Cache byte limits
    /// cover retained chunks; per-transfer manifest/assembly and one bounded
    /// private temporary are separate limits, not physical disk reservation.
    pub fn receive_chunk(&mut self, index: usize, bytes: &[u8]) -> Result<bool> {
        self.owner.deadline.check()?;
        let chunk = self
            .manifest
            .chunks
            .get(index)
            .ok_or_else(|| invalid("chunk index out of range"))?;
        let length = chunk.length;
        let hash = chunk.hash;
        if bytes.len() as u64 != length {
            return Err(Error::Integrity("received chunk length mismatch".into()));
        }
        let mut actual = Sha256::new();
        for block in bytes.chunks(BLOCK) {
            self.owner.deadline.check()?;
            actual.update(block);
        }
        if ContentId::from_bytes(actual.finalize().into()) != hash {
            return Err(Error::Integrity("received chunk hash mismatch".into()));
        }
        let path = self.chunk_path(index)?;
        if self.verify_chunk(index)? {
            open_file(&path, true)?.sync_all()?;
            sync_directory(path.parent().expect("private cache chunk parent"))?;
            self.owner.deadline.check()?;
            return Ok(false);
        }
        self.owner.reserve_chunk(length)?;
        let partial = self
            .owner
            .root
            .join("chunks")
            .join(format!(".chunk-{hash}.partial"));
        let result = persist(&path, &partial, bytes, self.owner.deadline);
        match result {
            Ok(fresh) => {
                // Even unexpected concurrent appearance retains the new
                // reservation conservatively; ordinary duplicates returned
                // above before reserving. Never undercount an unseen file.
                // Keep reservation if publication happened but verification or
                // synchronization failed: a retry/reopen must not undercount.
                if !self.verify_chunk(index)? {
                    return Err(Error::Integrity("published cache chunk disappeared".into()));
                }
                open_file(&path, true)?.sync_all()?;
                sync_directory(path.parent().expect("private cache chunk parent"))?;
                self.owner.deadline.check()?;
                Ok(fresh)
            }
            Err(error) => {
                // A failure can occur after publication. Only an observed
                // absent final AND temporary permit releasing its reservation.
                if matches!(regular(&path), Ok(None)) && matches!(regular(&partial), Ok(None)) {
                    self.owner.release_chunk(length);
                }
                Err(error)
            }
        }
    }
    fn verify_assembled(&self, path: &Path, cancellation: &dyn Cancellation) -> Result<()> {
        check_cancelled(cancellation)?;
        self.owner.deadline.check()?;
        if regular(path)? != Some(self.manifest.total_bytes) {
            return Err(Error::Integrity("assembled length mismatch".into()));
        }
        let mut file = open_file(path, false)?;
        let mut buffer = [0; BLOCK];
        for chunk in &self.manifest.chunks {
            check_cancelled(cancellation)?;
            self.owner.deadline.check()?;
            let mut left = chunk.length;
            let mut hash = Sha256::new();
            while left > 0 {
                check_cancelled(cancellation)?;
                self.owner.deadline.check()?;
                let count = usize::try_from(left.min(BLOCK as u64)).expect("bounded buffer");
                file.read_exact(&mut buffer[..count])?;
                hash.update(&buffer[..count]);
                left -= count as u64;
            }
            if ContentId::from_bytes(hash.finalize().into()) != chunk.hash {
                return Err(Error::Integrity("assembled chunk hash mismatch".into()));
            }
        }
        let mut extra = [0];
        if file.read(&mut extra)? != 0 {
            return Err(Error::Integrity("assembled trailing bytes".into()));
        }
        check_cancelled(cancellation)?;
        self.owner.deadline.check()
    }
    pub fn reconstruct(&mut self) -> Result<PathBuf> {
        self.reconstruct_cancellable(&NeverCancelled)
    }

    fn reconstruct_cancellable(&mut self, cancellation: &dyn Cancellation) -> Result<PathBuf> {
        check_cancelled(cancellation)?;
        self.owner.deadline.check()?;
        directory(&self.transfer)?;
        let path = self.transfer.join("assembled.bundle");
        if regular(&path)?.is_some() {
            self.verify_assembled(&path, cancellation)?;
            open_file(&path, true)?.sync_all()?;
            sync_directory(&self.transfer)?;
            check_cancelled(cancellation)?;
            self.owner.deadline.check()?;
            return Ok(path);
        }
        // Reject incomplete caches before writing a potentially large
        // assembly. Verify the copied bytes on disk below, before publishing.
        for (index, chunk) in self.manifest.chunks.iter().enumerate() {
            check_cancelled(cancellation)?;
            self.owner.deadline.check()?;
            match regular(&self.chunk_path(index)?)? {
                None => return Err(invalid("transfer is incomplete")),
                Some(length) if length != chunk.length => {
                    return Err(Error::Integrity("cached chunk length mismatch".into()));
                }
                Some(_) => {}
            }
        }
        let mut temp = temporary(&self.transfer.join(".assembled.partial"))?;
        let mut buffer = [0u8; BLOCK];
        for index in 0..self.manifest.chunks.len() {
            check_cancelled(cancellation)?;
            self.owner.deadline.check()?;
            let length = self.manifest.chunks[index].length;
            let mut input = open_file(&self.chunk_path(index)?, false)?;
            let mut left = length;
            while left > 0 {
                check_cancelled(cancellation)?;
                self.owner.deadline.check()?;
                let count = usize::try_from(left.min(BLOCK as u64)).expect("bounded copy");
                input.read_exact(&mut buffer[..count])?;
                temp.write_all(&buffer[..count])?;
                left -= count as u64;
            }
            let mut extra = [0];
            if input.read(&mut extra)? != 0 {
                return Err(Error::Integrity("chunk grew during assembly".into()));
            }
        }
        temp.as_file().sync_all()?;
        self.verify_assembled(temp.path(), cancellation)?;
        match temp.persist_noclobber(&path) {
            Ok(file) => {
                file.sync_all()?;
                sync_directory(&self.transfer)?;
            }
            Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {
                self.verify_assembled(&path, cancellation)?;
                open_file(&path, true)?.sync_all()?;
                sync_directory(&self.transfer)?;
            }
            Err(error) => return Err(error.error.into()),
        }
        check_cancelled(cancellation)?;
        self.owner.deadline.check()?;
        Ok(path)
    }
    fn native_limits(
        &self,
        exchange: ExchangeLimits,
        elapsed: std::time::Duration,
    ) -> Result<ExchangeLimits> {
        self.owner.deadline.check()?;
        let mut exchange = ExchangeLimits {
            maintenance: crate::bundle::remaining_after(exchange, elapsed)?,
            ..exchange
        };
        exchange = super::bounded_exchange(
            exchange,
            self.owner.remaining_limits()?,
            std::time::Duration::ZERO,
        )?;
        Ok(exchange)
    }
    fn verify_inner(
        &mut self,
        staging: &Path,
        exchange: ExchangeLimits,
        started: Instant,
    ) -> Result<BundleReport> {
        if self.manifest.is_delta() {
            return Err(invalid("delta transfer requires delta import"));
        }
        if self.manifest.is_event() {
            return Err(invalid("reference event transfer requires event import"));
        }
        if self.manifest.is_replica() {
            return Err(invalid(
                "replica transfer requires restore into a new repository",
            ));
        }
        self.owner.deadline.check()?;
        if self.manifest.is_scene_set() {
            return Err(invalid("scene set transfer requires scene unpacking"));
        }
        if self.manifest.is_inventory_pack() {
            return Err(invalid(
                "experimental inventory pack has no native publication route",
            ));
        }
        // Native staging requires a real directory, under the caller's trusted
        // private staging policy. It is independent of the cache namespace.
        let metadata = fs::symlink_metadata(staging)?;
        if !metadata.is_dir() || metadata.file_type().is_symlink() {
            return Err(invalid("native transfer staging must be a real directory"));
        }
        let path = self.reconstruct()?;
        let native = self.native_limits(exchange, started.elapsed())?;
        let (actual, report) = super::manifest::build_manifest_report(
            &path,
            staging,
            self.owner.remaining_limits()?,
            native,
        )?;
        if actual != self.manifest {
            return Err(Error::Integrity(
                "verified archive inventory differs from manifest".into(),
            ));
        }
        self.owner.deadline.check()?;
        Ok(report)
    }
    pub fn verify(&mut self, staging: &Path, exchange: ExchangeLimits) -> Result<BundleReport> {
        self.verify_inner(staging, exchange, Instant::now())
    }
    pub fn publish(
        &mut self,
        target: &mut Repository,
        staging: &Path,
        input: &ImportRequest,
        exchange: ExchangeLimits,
    ) -> Result<TransferImportReport> {
        let started = Instant::now();
        self.owner.deadline.check()?;
        if input.expected_bundle != Some(self.manifest.checksum) {
            return Err(invalid("publication requires exact manifest checksum"));
        }
        let verification = self.verify_inner(staging, exchange, started)?;
        let mut remaining = self.native_limits(exchange, started.elapsed())?;
        remaining.maintenance.rebase_audit = crate::bundle::subtract_audit(
            remaining.maintenance.rebase_audit,
            verification.ref_event_audit,
        )?;
        // The returned public report is never accepted as a proof. Actual import
        // still performs complete pinned source/target/closure and writer guards.
        let import = crate::import(
            target,
            &self.transfer.join("assembled.bundle"),
            staging,
            input,
            remaining,
        )?;
        // Native fresh ACK is followed only by moving already-owned reports.
        Ok(TransferImportReport {
            verification,
            import,
        })
    }

    /// Restore a complete project checkpoint into a new physical repository.
    /// The cache's chunk hashes complement the native project and snapshot guards.
    pub fn restore_replica(
        &mut self,
        destination: &Path,
        project: bimv_core::ProjectId,
        expected_snapshot: Option<ContentId>,
        exchange: ExchangeLimits,
    ) -> Result<bimv_core::BackupReport> {
        let start = Instant::now();
        if !self.manifest.is_replica()
            || self.manifest.project != project
            || expected_snapshot.is_some_and(|snapshot| snapshot != self.manifest.backup_snapshot)
        {
            return Err(invalid(
                "replica restore requires the declared project and checkpoint",
            ));
        }
        let parent = destination
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or(Path::new("."))
            .canonicalize()?;
        if parent.starts_with(&self.owner.root) {
            return Err(invalid(
                "replica destination must be outside the transfer cache",
            ));
        }
        let path = self.reconstruct()?;
        let native = super::manifest::replica_native_limits(
            exchange,
            self.owner.remaining_limits()?,
            start.elapsed(),
        )?;
        let (_repo, report) = Repository::restore_draft_backup(
            &path,
            destination,
            project,
            self.manifest.backup_snapshot,
            native,
        )?;
        Ok(report)
    }

    /// Publish an exact reconstructed delta through the native selected-closure
    /// verifier. Model branches are left in place; the retained result is a
    /// received reference. The transfer budget covers the artifact separately
    /// from the native budget needed to verify the target's existing base.
    pub fn publish_delta(
        &mut self,
        target: &Repository,
        expected_checksum: ContentId,
        exchange: ExchangeLimits,
    ) -> Result<DeltaImport> {
        self.publish_delta_classified(target, expected_checksum, exchange)
            .map_err(|failure| match failure {
                DeltaPublishError::Artifact(error) | DeltaPublishError::Native(error) => error,
            })
    }

    /// Verify and publish a delta while identifying whether failure occurred
    /// before the repository was asked to admit the artifact.
    pub fn publish_delta_classified(
        &mut self,
        target: &Repository,
        expected_checksum: ContentId,
        exchange: ExchangeLimits,
    ) -> std::result::Result<DeltaImport, DeltaPublishError> {
        self.prepare_delta(target.project(), expected_checksum, exchange)
            .map_err(DeltaPublishError::Artifact)?
            .publish(target)
    }

    /// Check cached bytes and framing without opening or modifying a repository.
    /// Drop the receiver to release its cache lock while retaining the checked file.
    pub fn prepare_delta(
        &mut self,
        project: ProjectId,
        expected_checksum: ContentId,
        exchange: ExchangeLimits,
    ) -> Result<PreparedDelta> {
        self.prepare_delta_cancellable(project, expected_checksum, exchange, &NeverCancelled)
    }

    /// Check for cancellation between assembly and verification blocks.
    pub fn prepare_delta_cancellable(
        &mut self,
        project: ProjectId,
        expected_checksum: ContentId,
        exchange: ExchangeLimits,
        cancellation: &dyn Cancellation,
    ) -> Result<PreparedDelta> {
        check_cancelled(cancellation)?;
        let started = Instant::now();
        self.owner.deadline.check()?;
        if !self.manifest.is_delta() || self.manifest.checksum != expected_checksum {
            return Err(invalid(
                "delta publication requires an exact delta manifest checksum",
            ));
        }
        if self.manifest.project != project {
            return Err(invalid("delta transfer project mismatch"));
        }
        let path = self.reconstruct_cancellable(cancellation)?;
        let native_remaining = |elapsed| -> Result<ExchangeLimits> {
            Ok(ExchangeLimits {
                maintenance: crate::bundle::remaining_after(exchange, elapsed)?,
                ..exchange
            })
        };
        let mut file = open_file(&path, false)?;
        let (actual, _) = super::manifest::delta_manifest_from_file_cancellable(
            &mut file,
            self.owner.remaining_limits()?,
            native_remaining(started.elapsed())?,
            cancellation,
        )?;
        if actual != self.manifest {
            return Err(Error::Integrity(
                "verified delta inventory differs from manifest".into(),
            ));
        }
        check_cancelled(cancellation)?;
        file.rewind()?;
        let prepared_at = Instant::now();
        let transfer = self.owner.remaining_limits()?;
        let native = native_remaining(started.elapsed())?;
        let wire = super::manifest::delta_wire_limits(native, transfer)?;
        let mut maintenance = native.maintenance;
        maintenance.max_duration = maintenance.max_duration.min(transfer.max_duration);
        maintenance.max_scratch_bytes = maintenance
            .max_scratch_bytes
            .min(transfer.max_scratch_bytes as u64);
        Ok(PreparedDelta {
            file,
            project,
            head: self.manifest.backup_snapshot,
            checksum: expected_checksum,
            maintenance,
            wire,
            prepared_at,
        })
    }

    /// Verify a completed event transfer and atomically retain the selected
    /// event and its dependencies. Transfer limits bound the wire artifact.
    /// Native limits separately bound verification of any larger local bases.
    pub fn publish_event(
        &mut self,
        target: &Repository,
        staging: &Path,
        expected_checksum: ContentId,
        expected_event: ContentId,
        exchange: ExchangeLimits,
    ) -> Result<bimv_core::RefEventImportReport> {
        self.publish_event_classified(target, staging, expected_checksum, expected_event, exchange)
            .map_err(|failure| match failure {
                TransferPublishError::Artifact(error) | TransferPublishError::Native(error) => {
                    error
                }
            })
    }

    /// Retain the selected event and distinguish cache rejection from a
    /// failure reported by the native repository.
    pub fn publish_event_classified(
        &mut self,
        target: &Repository,
        staging: &Path,
        expected_checksum: ContentId,
        expected_event: ContentId,
        exchange: ExchangeLimits,
    ) -> std::result::Result<bimv_core::RefEventImportReport, TransferPublishError> {
        let (path, kind, maintenance) = self
            .checked_event_input(
                target.project(),
                expected_checksum,
                expected_event,
                exchange,
            )
            .map_err(TransferPublishError::Artifact)?;
        match kind {
            bimv_core::RefEventArtifactKind::Complete => target.import_ref_event_capsule(
                &path,
                staging,
                expected_checksum,
                expected_event,
                maintenance,
            ),
            bimv_core::RefEventArtifactKind::Thin => target
                .import_ref_event_delta(
                    &path,
                    staging,
                    expected_checksum,
                    expected_event,
                    maintenance,
                )
                .map(|(_, report)| report),
        }
        .map_err(TransferPublishError::Native)
    }

    fn checked_event_input(
        &mut self,
        project: ProjectId,
        expected_checksum: ContentId,
        expected_event: ContentId,
        exchange: ExchangeLimits,
    ) -> Result<(PathBuf, bimv_core::RefEventArtifactKind, MaintenanceLimits)> {
        let started = Instant::now();
        self.owner.deadline.check()?;
        if !self.manifest.is_event()
            || self.manifest.checksum != expected_checksum
            || self.manifest.backup_snapshot != expected_event
        {
            return Err(invalid(
                "publication requires an exact reference event manifest and checksum",
            ));
        }
        if self.manifest.project != project {
            return Err(invalid("reference event transfer project mismatch"));
        }
        let path = self.reconstruct()?;
        let native = ExchangeLimits {
            maintenance: crate::bundle::remaining_after(exchange, started.elapsed())?,
            ..exchange
        };
        let (actual, artifact) =
            super::build_event_manifest(&path, self.owner.remaining_limits()?, native)?;
        if actual != self.manifest {
            return Err(Error::Integrity(
                "verified event inventory differs from manifest".into(),
            ));
        }
        let remaining = self.owner.remaining_limits()?;
        let mut maintenance = crate::bundle::remaining_after(exchange, started.elapsed())?;
        maintenance.max_duration = maintenance.max_duration.min(remaining.max_duration);
        maintenance.max_scratch_bytes = maintenance
            .max_scratch_bytes
            .min(remaining.max_scratch_bytes as u64);
        maintenance.rebase_audit.max_scratch_bytes = maintenance
            .rebase_audit
            .max_scratch_bytes
            .min(remaining.max_scratch_bytes as u64);
        Ok((path, artifact.kind, maintenance))
    }
}
