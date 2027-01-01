// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use crate::blob_hashing::{self, CpuExecution, CpuHashingStats, HashedBlob, MAX_HASH_BATCH_VALUES};
use crate::codec::{self, Reader};
pub(crate) use crate::draft::branch_name;
use crate::native_write::{LoggedTable, NativeDatabase, NativeWrite};
use crate::tree::{self, Objects};
#[cfg(test)]
use crate::{Change, TransactionId};
use crate::{CommitRequest, ContentId, ElementId, Error, Limits, ProjectId, Result};
use redb::{
    Database, Durability, ReadableDatabase, ReadableTable, ReadableTableMetadata, TableDefinition,
};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, OpenOptions},
    ops::Bound::{Excluded, Included, Unbounded},
    path::Path,
    time::{Duration, Instant},
};

mod staged_draft;

pub(crate) use staged_draft::{DraftSpool, StagedChange, StagedChanges, StagedValue};

pub(crate) const META: TableDefinition<&str, &[u8]> = TableDefinition::new("metadata");
pub(crate) const OBJECTS: TableDefinition<&[u8], &[u8]> = TableDefinition::new("objects");
pub(crate) const REFS: TableDefinition<&str, &[u8]> = TableDefinition::new("branches");
pub(crate) const TRANSACTIONS: TableDefinition<&[u8], &[u8]> = TableDefinition::new("transactions");
pub(crate) const FORMAT: &[u8] = b"bimv-local-draft-v1";
pub(crate) const FORMAT_V2: &[u8] = b"bimv-authority-journal-v2";
pub(crate) const FORMAT_V3: &[u8] = b"bimv-signed-realization-v3";
pub(crate) const FORMAT_V4: &[u8] = b"bimv-credential-lifecycle-v4";

fn removable_branch_name(branch: &str) -> Result<()> {
    branch_name(branch)?;
    if matches!(
        branch.split('/').next(),
        Some("received" | "exchange" | "review" | "workflow" | "rebase")
    ) {
        return Err(Error::Invalid(
            "managed branch references require their owning workflow".into(),
        ));
    }
    Ok(())
}

pub const MAX_BRANCH_PAGE_ROWS: u16 = 128;

#[derive(Debug, Serialize)]
pub struct BranchHead {
    pub name: String,
    pub head: Option<ContentId>,
}

#[derive(Debug, Serialize)]
pub struct BranchPage {
    pub branches: Vec<BranchHead>,
    pub next_after: Option<String>,
}

pub(crate) fn read_branch_page(
    after: Option<&str>,
    limit: u16,
    received_only: bool,
    open_refs: impl FnOnce() -> Result<redb::ReadOnlyTable<&'static str, &'static [u8]>>,
) -> Result<BranchPage> {
    const RECEIVED_PREFIX: &str = "received/";
    if !(1..=MAX_BRANCH_PAGE_ROWS).contains(&limit) {
        return Err(Error::Limit("branch page size"));
    }
    if let Some(name) = after {
        branch_name(name)?;
        if received_only && !name.starts_with(RECEIVED_PREFIX) {
            return Err(Error::Invalid("cursor must name a received branch".into()));
        }
    }
    let refs = open_refs()?;
    let mut rows = if received_only {
        // In lexicographic order, '0' follows '/', so this interval
        // contains exactly the names beginning with the received prefix.
        let start = after.map_or(Included(RECEIVED_PREFIX), Excluded);
        refs.range::<&str>((start, Excluded("received0")))?
    } else {
        match after {
            Some(name) => refs.range::<&str>((Excluded(name), Unbounded))?,
            None => refs.iter()?,
        }
    };
    let mut branches = Vec::with_capacity(usize::from(limit));
    for row in rows.by_ref().take(usize::from(limit)) {
        let (key, value) = row?;
        let name = key.value();
        branch_name(name).map_err(|_| Error::Integrity("invalid stored branch name".into()))?;
        branches.push(BranchHead {
            name: name.to_owned(),
            head: read_head(value.value())?,
        });
    }
    let next_after = if rows.next().transpose()?.is_some() {
        branches.last().map(|row| row.name.clone())
    } else {
        None
    };
    Ok(BranchPage {
        branches,
        next_after,
    })
}

/// Declared native format family. This is storage metadata, not trust or shared
/// admission. Reading a supported profile never authenticates its roots.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RepositoryProfile {
    LocalDraft,
    AuthorityJournal,
    SignedRealization,
    CredentialLifecycle,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct WriteStats {
    pub objects_read: u64,
    pub objects_inserted: u64,
    pub bytes_inserted: u64,
    /// In-process independent-value hashing observations; never stored identity data.
    #[serde(default)]
    pub cpu_hashing: CpuHashingStats,
}

/// A local draft receipt has no verified attribution or shared admission claim.
#[derive(Clone, Debug, Serialize)]
pub struct Receipt {
    pub revision: ContentId,
    pub durability: &'static str,
    pub attribution: &'static str,
    pub replayed: bool,
    pub stats: WriteStats,
}

enum ModelAdmission {
    Replay(Receipt),
    Fresh { head: Option<ContentId>, dag: bool },
}

#[derive(Clone, Copy, Default)]
struct ModelWriteOptions<'a> {
    budget: Option<&'a crate::rebase_writer_limits::WriterBudget>,
    staging_limit: Option<u64>,
    deadline: Option<(Instant, Duration)>,
}

pub(crate) use crate::revision::Revision;

struct ReadObjects<T> {
    table: T,
    stats: WriteStats,
}
impl<T: ReadableTable<&'static [u8], &'static [u8]>> Objects for ReadObjects<T> {
    fn get(&mut self, id: ContentId) -> Result<Vec<u8>> {
        self.stats.objects_read += 1;
        let guard = self
            .table
            .get(id.as_bytes().as_slice())?
            .ok_or(Error::Missing(id))?;
        let bytes = guard.value();
        if ContentId::hash(bytes) != id {
            return Err(Error::Integrity(format!("content hash mismatch: {id}")));
        }
        Ok(bytes.to_vec())
    }
    fn put(&mut self, _: &[u8]) -> Result<ContentId> {
        Err(Error::Invalid("read-only object view".into()))
    }
}
struct WriteObjects<'a> {
    table: LoggedTable<'a, &'static [u8]>,
    stats: WriteStats,
    budget: Option<crate::rebase_writer_limits::WriterBudget>,
    staging_limit: Option<u64>,
    staged_bytes: u64,
    deadline: Option<(Instant, Duration)>,
}
impl WriteObjects<'_> {
    fn check_deadline(&self) -> Result<()> {
        if self
            .deadline
            .is_some_and(|(start, duration)| start.elapsed() >= duration)
        {
            return Err(Error::Limit("preview duration"));
        }
        Ok(())
    }

    fn stage_new_object(&mut self, bytes: usize) -> Result<()> {
        self.check_deadline()?;
        if let Some(limit) = self.staging_limit {
            let bytes = u64::try_from(bytes).map_err(|_| Error::Limit("preview staging bytes"))?;
            self.staged_bytes = self
                .staged_bytes
                .checked_add(bytes)
                .filter(|total| *total <= limit)
                .ok_or(Error::Limit("preview staging bytes"))?;
        }
        Ok(())
    }

    /// Only the private hashing module can mint this borrowed-byte proof.
    /// Native lookup, collision comparison, logging and statistics stay here.
    fn put_prehashed_blob(&mut self, blob: &HashedBlob<'_>) -> Result<ContentId> {
        self.check_deadline()?;
        if let Some(budget) = &self.budget {
            budget.delta_work(1)?;
            budget.fetch(0)?;
        }
        let id = blob.id();
        let header = codec::header(codec::BLOB);
        if let Some(old) = self.table.get(id.as_bytes().as_slice())? {
            if let Some(budget) = &self.budget {
                budget.immutable_bytes(old.value().len() as u64)?;
            }
            let old_bytes = old.value();
            if old_bytes.len() != header.len() + blob.value().len()
                || !old_bytes.starts_with(&header)
                || &old_bytes[header.len()..] != blob.value()
            {
                return Err(Error::Integrity(
                    "content collision or storage corruption".into(),
                ));
            }
            return Ok(id);
        }
        let length = header
            .len()
            .checked_add(blob.value().len())
            .ok_or(Error::Limit("parallel BLOB buffer allocation"))?;
        self.stage_new_object(length)?;
        let mut bytes = header;
        bytes
            .try_reserve_exact(blob.value().len())
            .map_err(|_| Error::Limit("parallel BLOB buffer allocation"))?;
        bytes.extend_from_slice(blob.value());
        if let Some(budget) = &self.budget {
            budget.rows(1)?;
            budget.immutable_bytes(bytes.len() as u64)?;
        }
        self.table
            .insert(id.as_bytes().as_slice(), bytes.as_slice())?;
        self.stats.objects_inserted += 1;
        self.stats.bytes_inserted += bytes.len() as u64;
        Ok(id)
    }
}
impl Objects for WriteObjects<'_> {
    fn get(&mut self, id: ContentId) -> Result<Vec<u8>> {
        self.check_deadline()?;
        self.stats.objects_read += 1;
        if let Some(budget) = &self.budget {
            budget.fetch(0)?;
        }
        let guard = self
            .table
            .get(id.as_bytes().as_slice())?
            .ok_or(Error::Missing(id))?;
        let bytes = guard.value();
        if let Some(budget) = &self.budget {
            if bytes.len() > 118 || bytes.get(..4) != Some(&[b'G', b'B', 1, codec::NODE]) {
                return Err(Error::Integrity(
                    "invalid budgeted writer tree object".into(),
                ));
            }
            budget.immutable_bytes(bytes.len() as u64)?;
        }
        if ContentId::hash(bytes) != id {
            return Err(Error::Integrity(format!("content hash mismatch: {id}")));
        }
        Ok(bytes.to_vec())
    }
    fn put(&mut self, bytes: &[u8]) -> Result<ContentId> {
        self.check_deadline()?;
        if let Some(budget) = &self.budget {
            budget.delta_work(1)?;
            budget.fetch(0)?;
        }
        let id = ContentId::hash(bytes);
        if let Some(old) = self.table.get(id.as_bytes().as_slice())? {
            if let Some(budget) = &self.budget {
                budget.immutable_bytes(old.value().len() as u64)?;
            }
            if old.value() != bytes {
                return Err(Error::Integrity(
                    "content collision or storage corruption".into(),
                ));
            }
            return Ok(id);
        }
        if let Some(budget) = &self.budget {
            budget.rows(1)?;
            budget.immutable_bytes(bytes.len() as u64)?;
        }
        self.stage_new_object(bytes.len())?;
        self.table.insert(id.as_bytes().as_slice(), bytes)?;
        self.stats.objects_inserted += 1;
        self.stats.bytes_inserted += bytes.len() as u64;
        Ok(id)
    }
}

/// Decode one already-bounded borrowed revision without a second native lookup.
fn writer_envelope<T: ReadableTable<&'static [u8], &'static [u8]>>(
    table: &T,
    id: ContentId,
    dag: bool,
    budget: Option<&crate::rebase_writer_limits::WriterBudget>,
) -> Result<crate::RevisionEnvelope> {
    let Some(budget) = budget else {
        return crate::merge_store::envelope(table, id, dag);
    };
    budget.fetch(0)?;
    let row = table
        .get(id.as_bytes().as_slice())?
        .ok_or(Error::Missing(id))?;
    let bytes = row.value();
    let bound = match bytes.get(3).copied() {
        Some(codec::REVISION) => crate::revision::MAX_LINEAR_REVISION_BYTES,
        Some(codec::MERGE_REVISION) if dag => crate::revision::MAX_MERGE_REVISION_BYTES,
        _ => {
            return Err(Error::Integrity(
                "unsupported budgeted revision kind".into(),
            ));
        }
    };
    if bytes.len() > bound || ContentId::hash(bytes) != id {
        return Err(Error::Integrity("invalid budgeted writer revision".into()));
    }
    budget.immutable_bytes(bytes.len() as u64)?;
    let revision = crate::RevisionEnvelope::decode(bytes)?;
    budget.model_edges(revision.parents().len() as u64)?;
    Ok(revision)
}

pub struct Repository {
    pub(crate) db: NativeDatabase,
    pub(crate) project: ProjectId,
    pub(crate) limits: Limits,
    pub(crate) cpu_execution: CpuExecution,
    pub(crate) authority_cache: std::sync::Mutex<crate::authority_store::AuthorityCache>,
}

/// Process-local generation token for caches derived from one open repository
/// handle. It is not persistent identity, project identity or authorization.
/// Every native commit makes the token unavailable while writing and changes
/// it when the operation completes.
#[derive(Clone, Debug)]
pub struct RepositoryCacheEpoch {
    scope: std::sync::Arc<()>,
    generation: u64,
}
impl PartialEq for RepositoryCacheEpoch {
    fn eq(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.scope, &other.scope) && self.generation == other.generation
    }
}
impl Eq for RepositoryCacheEpoch {}

pub(crate) fn read_head(bytes: &[u8]) -> Result<Option<ContentId>> {
    match bytes.len() {
        0 => Ok(None),
        32 => Ok(Some(ContentId::from_bytes(
            bytes.try_into().expect("length checked"),
        ))),
        _ => Err(Error::Integrity("invalid branch head".into())),
    }
}
pub(crate) fn sync_directory(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        std::fs::File::open(path)?.sync_all()?;
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

impl Repository {
    /// Create a new repository directory. Existing paths are never initialized or overwritten.
    pub fn create(path: impl AsRef<Path>, project: ProjectId) -> Result<Self> {
        let path = path.as_ref();
        fs::create_dir(path)?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(path.join("repository.redb"))?;
        let mut replica = [0; 16];
        getrandom::fill(&mut replica)
            .map_err(|_| Error::Storage("could not generate storage replica identity".into()))?;
        let genesis = crate::storage_floor::Floor {
            version: 1,
            project,
            replica: crate::NodeId::from_bytes(replica),
            sequence: 0,
            previous: None,
            delta: None,
            logical_profile: String::from_utf8(FORMAT.to_vec()).expect("ASCII format"),
            tables: Vec::new(),
        };
        let files = crate::storage_floor::GuardFiles::bootstrap(path, &genesis)?;
        let db =
            NativeDatabase::initializing(Database::builder().create_file(file)?, files, genesis)?;
        let mut tx = db.begin_write()?;
        tx.set_durability(Durability::Immediate)?;
        {
            let mut meta = tx.open_table(META)?;
            meta.insert("format", FORMAT)?;
            meta.insert("project", project.as_bytes().as_slice())?;
            tx.open_table(OBJECTS)?;
            tx.open_table(TRANSACTIONS)?;
            tx.open_table(REFS)?.insert("main", &[][..])?;
        }
        tx.commit()?;
        let publication: Result<()> = (|| {
            sync_directory(path)?;
            sync_directory(
                path.parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .unwrap_or(Path::new(".")),
            )?;
            Ok(())
        })();
        publication.map_err(|error| {
            Error::StorageUncertain(format!(
                "repository creation publication requires inspection: {error}"
            ))
        })?;
        Ok(Self {
            db,
            project,
            limits: Limits::default(),
            cpu_execution: CpuExecution::default(),
            authority_cache: Default::default(),
        })
    }
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        Self::open_preflighted(path, crate::storage_status::preflight(path)?, false)
    }

    pub(crate) fn open_inventory_handle(path: &Path) -> Result<Self> {
        Self::open_preflighted(
            path,
            crate::storage_status::inventory_preflight(path)?,
            true,
        )
    }

    fn open_preflighted(
        path: &Path,
        preflight: crate::storage_status::OpenCheck,
        inventory: bool,
    ) -> Result<Self> {
        // Read-only preflight has released its native lock. Acquire mutable
        // ownership, then reload independent evidence rather than reuse it.
        let database = Database::open(path.join("repository.redb"))?;
        {
            let tx = database.begin_read()?;
            if inventory {
                if crate::schema::read_verification_profile(&tx)?
                    != crate::schema::Profile::InventoryDraft
                {
                    return Err(Error::HeadChanged);
                }
            } else {
                crate::schema::read_profile(&tx)?;
            }
            let meta = tx.open_table(META)?;
            if meta
                .get("project")?
                .is_none_or(|row| row.value() != preflight.project.as_bytes())
            {
                return Err(Error::StorageQuarantined(
                    "repository project changed after read-only preflight".into(),
                ));
            }
        }
        let db = if preflight.floor.is_some() {
            let (files, witness) = crate::storage_floor::GuardFiles::load(path)
                .map_err(|error| Error::StorageQuarantined(error.to_string()))?;
            NativeDatabase::from_guarded(database, files, witness)?
        } else {
            // Recheck after lock acquisition: a concurrent guarded upgrade must
            // never be mistaken for a writable or unprotected legacy replica.
            let tx = database.begin_read()?;
            crate::schema::read_profile(&tx)?;
            let meta = tx.open_table(META)?;
            let sidecar_absent = match std::fs::symlink_metadata(path.join(".bimv-storage")) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
                Ok(_) => false,
                Err(error) => return Err(Error::StorageQuarantined(error.to_string())),
            };
            if meta.len()? != 2 || meta.get("storage")?.is_some() || !sidecar_absent {
                return Err(Error::StorageQuarantined(
                    "legacy storage changed after read-only preflight".into(),
                ));
            }
            drop(meta);
            drop(tx);
            NativeDatabase::from_legacy(database)
        };
        Ok(Self {
            db,
            project: preflight.project,
            limits: Limits::default(),
            cpu_execution: CpuExecution::default(),
            authority_cache: Default::default(),
        })
    }
    /// CPU policy for this open handle; opening/restoring another handle starts serially.
    pub fn cpu_execution(&self) -> CpuExecution {
        self.cpu_execution
    }
    /// Select bounded independent BLOB hashing. No native format, stored byte,
    /// attribution or request identity changes, and this option is not persisted.
    pub fn set_cpu_execution(&mut self, execution: CpuExecution) {
        self.cpu_execution = execution;
    }

    /// Observe event capability in one healthy pinned schema/project read.
    /// Unknown format markers and incomplete inventories remain refused.
    pub fn supports_ref_events(&self) -> Result<bool> {
        let tx = self.db.begin_read()?;
        let profile = crate::schema::read_profile(&tx)?;
        if tx
            .open_table(META)?
            .get("project")?
            .is_none_or(|row| row.value() != self.project.as_bytes())
        {
            return Err(Error::Integrity(
                "repository project identity changed".into(),
            ));
        }
        Ok(profile.has_ref_events())
    }

    /// Recheck this handle's native storage gate before using cached results.
    ///
    /// Protected replicas require consistent live floor/witness evidence and an
    /// unpoisoned handle. This does not scan complete logical content, establish
    /// freshness beyond retained evidence, authenticate users, or grant writes.
    /// Legacy read-only handles keep their documented weaker storage boundary.
    pub fn check_storage_health(&self) -> Result<()> {
        self.db.check_health()
    }
    /// Validate and read the exact native profile without changing storage.
    pub fn profile(&self) -> Result<RepositoryProfile> {
        let tx = self.db.begin_read()?;
        Ok(match crate::schema::read_profile(&tx)?.base() {
            crate::schema::Profile::Draft => RepositoryProfile::LocalDraft,
            crate::schema::Profile::Journal => RepositoryProfile::AuthorityJournal,
            crate::schema::Profile::Realization => RepositoryProfile::SignedRealization,
            crate::schema::Profile::CredentialLifecycle => RepositoryProfile::CredentialLifecycle,
            _ => unreachable!("base role has no DAG variant"),
        })
    }
    pub fn project(&self) -> ProjectId {
        self.project
    }
    /// Return a process-local token for caches derived from this open handle.
    /// `None` means a native write is in progress. Reopening the same repository
    /// creates a different scope; callers must never persist or treat this as
    /// trusted content evidence.
    pub fn cache_epoch(&self) -> Option<RepositoryCacheEpoch> {
        self.db
            .cache_epoch()
            .map(|(scope, generation)| RepositoryCacheEpoch { scope, generation })
    }
    /// Copy this handle's local-draft admission limits. This is configuration,
    /// not a storage-health, supported-profile or permission check.
    pub fn draft_limits(&self) -> Limits {
        self.limits
    }
    pub fn set_limits(&mut self, limits: Limits) -> Result<()> {
        if limits.max_message_bytes > 4096 {
            return Err(Error::Invalid(
                "message limit exceeds profile maximum".into(),
            ));
        }
        self.limits = limits;
        Ok(())
    }
    pub fn head(&self, branch: &str) -> Result<Option<ContentId>> {
        branch_name(branch)?;
        Self::head_from_read(&self.db.begin_read()?, branch)
    }
    /// Observe the live branch head without waiting for a held storage floor.
    /// Successful reads pass the same storage checks as `head`.
    pub fn try_head(&self, branch: &str) -> Result<Option<ContentId>> {
        branch_name(branch)?;
        Self::head_from_read(&self.db.try_begin_read()?, branch)
    }
    pub(crate) fn head_from_read(
        tx: &redb::ReadTransaction,
        branch: &str,
    ) -> Result<Option<ContentId>> {
        let refs = tx.open_table(REFS)?;
        let value = refs
            .get(branch)?
            .ok_or_else(|| Error::BranchMissing(branch.into()))?;
        read_head(value.value())
    }
    /// Observe a bounded page of live branch references in name order. The
    /// exclusive cursor is a name boundary and may outlive the named ref.
    /// The page checks reference framing without walking revision closure.
    pub fn branch_page(&self, after: Option<&str>, limit: u16) -> Result<BranchPage> {
        self.branch_page_in_scope(after, limit, false, true)
    }
    /// Observe a branch page without waiting if the native storage floor is held.
    /// Successful pages pass the same storage checks as `branch_page`.
    pub fn try_branch_page(&self, after: Option<&str>, limit: u16) -> Result<BranchPage> {
        self.branch_page_in_scope(after, limit, false, false)
    }
    /// Observe a bounded page of live references in the `received/` namespace.
    /// The exclusive cursor must be a valid name in that namespace and may
    /// outlive the named ref. The page checks reference framing only.
    pub fn received_branch_page(&self, after: Option<&str>, limit: u16) -> Result<BranchPage> {
        self.branch_page_in_scope(after, limit, true, true)
    }
    /// Observe received references without waiting for a held storage floor.
    pub fn try_received_branch_page(&self, after: Option<&str>, limit: u16) -> Result<BranchPage> {
        self.branch_page_in_scope(after, limit, true, false)
    }

    fn branch_page_in_scope(
        &self,
        after: Option<&str>,
        limit: u16,
        received_only: bool,
        wait_for_floor: bool,
    ) -> Result<BranchPage> {
        read_branch_page(after, limit, received_only, || {
            let tx = if wait_for_floor {
                self.db.begin_read()?
            } else {
                self.db.try_begin_read()?
            };
            crate::merge_store::project(&tx.open_table(META)?, self)?;
            Ok(tx.open_table(REFS)?)
        })
    }
    pub fn create_branch(&self, branch: &str, from: Option<ContentId>) -> Result<()> {
        self.create_branch_for_capabilities(branch, from, None)
    }

    /// Remove one ordinary LocalDraft branch name after an exact head check.
    /// Immutable revisions, objects and transaction receipts remain retained.
    pub fn delete_branch(&self, branch: &str, expected_head: Option<ContentId>) -> Result<()> {
        self.delete_branch_checked(branch, expected_head, None)
    }

    /// Remove a working branch whose exact head is reachable from another
    /// working branch's exact head. Ancestry follows every merge parent.
    /// Both references are checked atomically before removing the source.
    pub fn delete_merged_branch(
        &self,
        branch: &str,
        expected_head: ContentId,
        target: &str,
        expected_target_head: ContentId,
        limits: crate::revision_graph::GraphLimits,
    ) -> Result<crate::revision_graph::GraphReport> {
        removable_branch_name(branch)?;
        removable_branch_name(target)?;
        if branch == target {
            return Err(Error::Invalid(
                "merge target must be a different working branch".into(),
            ));
        }
        let proof = self.is_ancestor(expected_head, expected_target_head, limits)?;
        if !proof.value {
            return Err(Error::Invalid(
                "the source head is not in the target branch history".into(),
            ));
        }
        self.delete_branch_checked(
            branch,
            Some(expected_head),
            Some((target, expected_target_head)),
        )?;
        Ok(proof.report)
    }

    fn delete_branch_checked(
        &self,
        branch: &str,
        expected_head: Option<ContentId>,
        merged_into: Option<(&str, ContentId)>,
    ) -> Result<()> {
        removable_branch_name(branch)?;
        let mut tx = self.db.begin_write()?;
        tx.set_durability(Durability::Immediate)?;
        let profile = crate::schema::write_profile(&tx)?;
        if profile.base() != crate::schema::Profile::Draft {
            return Err(Error::Invalid(
                "logical branch deletion requires a LocalDraft repository".into(),
            ));
        }
        let mut refs = tx.open_table(REFS)?;
        let current = refs
            .get(branch)?
            .ok_or_else(|| Error::BranchMissing(branch.into()))?;
        if read_head(current.value())? != expected_head {
            return Err(Error::HeadChanged);
        }
        drop(current);
        if let Some((target, expected)) = merged_into {
            let current = refs
                .get(target)?
                .ok_or_else(|| Error::BranchMissing(target.into()))?;
            if read_head(current.value())? != Some(expected) {
                return Err(Error::HeadChanged);
            }
        }
        if refs.remove(branch)?.is_none() {
            return Err(Error::HeadChanged);
        }
        drop(refs);
        tx.commit()?;
        Ok(())
    }

    /// Create a branch only under the observed complete local format.
    pub fn create_branch_in_local_draft_capabilities(
        &self,
        branch: &str,
        from: Option<ContentId>,
        expected: crate::LocalDraftCapabilities,
    ) -> Result<()> {
        self.create_branch_for_capabilities(branch, from, Some(expected))
    }
    fn create_branch_for_capabilities(
        &self,
        branch: &str,
        from: Option<ContentId>,
        expected: Option<crate::LocalDraftCapabilities>,
    ) -> Result<()> {
        branch_name(branch)?;
        let mut tx = self.db.begin_write()?;
        tx.set_durability(Durability::Immediate)?;
        let profile = crate::schema::write_profile(&tx)?;
        if let Some(expected) = expected {
            expected.check(self.project, profile)?;
            let metadata = tx.open_table(META)?;
            if metadata
                .get("project")?
                .is_none_or(|row| row.value() != self.project.as_bytes())
            {
                return Err(Error::Integrity(
                    "repository project identity changed".into(),
                ));
            }
        }
        if profile.has_realizations() {
            return Err(Error::Invalid(
                "signed realization repositories require create_branch_with_identity".into(),
            ));
        }
        if let Some(id) = from {
            let store = ReadObjects {
                table: tx.open_table(OBJECTS)?,
                stats: WriteStats::default(),
            };
            let revision = crate::merge_store::envelope(
                &store.table,
                id,
                crate::schema::write_profile(&tx)?.has_dag(),
            )?;
            if revision.project() != self.project {
                return Err(Error::Integrity("foreign project revision".into()));
            }
        }
        {
            let mut refs = tx.open_table(REFS)?;
            if refs.get(branch)?.is_some() {
                return Err(Error::BranchExists(branch.into()));
            }
            refs.insert(
                branch,
                from.as_ref()
                    .map(|h| h.as_bytes().as_slice())
                    .unwrap_or(&[]),
            )?;
        }
        tx.commit()?;
        Ok(())
    }
    /// Legacy linear-only reader. Use bounded_revision_envelope for complete DAG context.
    pub fn revision(&self, id: ContentId) -> Result<Revision> {
        match self.bounded_revision_envelope(id)? {
            crate::RevisionEnvelope::Linear(revision) => Ok(revision),
            crate::RevisionEnvelope::Merge(_) => Err(Error::Invalid(
                "linear revision reader cannot discard merge parents".into(),
            )),
        }
    }
    pub fn value(&self, revision: ContentId, element: ElementId) -> Result<Option<Vec<u8>>> {
        self.value_with_limit(revision, element, usize::MAX.saturating_sub(4))
    }
    /// Read one opaque record while refusing an oversized stored value before
    /// copying its payload into caller-owned memory.
    pub fn value_with_limit(
        &self,
        revision: ContentId,
        element: ElementId,
        max_value_bytes: usize,
    ) -> Result<Option<Vec<u8>>> {
        let tx = self.db.begin_read()?;
        let profile = crate::schema::read_profile(&tx)?;
        let mut store = crate::record_read::BoundedReadObjects {
            table: tx.open_table(OBJECTS)?,
            max_value_bytes,
        };
        let rev = crate::merge_store::envelope(&store.table, revision, profile.has_dag())?;
        if rev.project() != self.project {
            return Err(Error::Integrity("foreign project revision".into()));
        }
        let Some(id) = tree::get(&mut store, rev.root(), element)? else {
            return Ok(None);
        };
        let bytes = store.get(id)?;
        Reader::new(&bytes, codec::BLOB)?;
        Ok(Some(bytes[4..].to_vec()))
    }
    pub fn blob_id(value: &[u8]) -> ContentId {
        crate::draft::blob_id(value)
    }
    fn fingerprint(&self, request: &CommitRequest) -> Result<ContentId> {
        Ok(ContentId::hash(&crate::draft::request_bytes(
            self.project,
            request,
            self.limits,
        )?))
    }
    /// Atomically save an unattributed local draft with idempotent retry.
    /// A transaction ID is project-scoped and cannot be reused for changed input.
    pub fn commit(&self, request: &CommitRequest) -> Result<Receipt> {
        self.commit_for_profile(request, false, None, None, &[], None)
    }

    /// Preview the exact model-tree transition produced by a draft request.
    /// The request is applied inside a write transaction that is always
    /// dropped without committing. Newly encoded immutable objects are charged
    /// against `max_staging_bytes` before insertion. This performs the same
    /// tree writer and comparison traversal as a later commit/audit, but it is
    /// advisory: callers must still rely on the writer's head/precondition CAS.
    pub fn preview_commit_changes(
        &self,
        request: &CommitRequest,
        limits: tree::ChangeLimits,
        max_staging_bytes: u64,
        max_duration: Duration,
    ) -> Result<tree::ChangeReport> {
        let start = Instant::now();
        let fingerprint = self.fingerprint(request)?;
        let tx = self.db.begin_write()?;
        self.check_draft_writer(&tx, request.transaction, false, None, None)?;
        let profile = crate::schema::write_profile(&tx)?;
        let parent_root = match request.expected_head {
            Some(parent) => {
                let objects = tx.open_table(OBJECTS)?;
                let envelope = crate::merge_store::envelope(&objects, parent, profile.has_dag())?;
                if envelope.project() != self.project {
                    return Err(Error::Integrity("foreign project revision".into()));
                }
                envelope.root()
            }
            None => None,
        };
        let mut shape_budget = tree::EditBudget::default();
        let shape = limits;
        let receipt = self.model_in_transaction_preview(
            &tx,
            request,
            fingerprint,
            &mut shape_budget,
            max_staging_bytes,
            (start, max_duration),
        )?;
        if receipt.replayed {
            return Err(Error::Invalid(
                "cannot preview an already committed draft".into(),
            ));
        }
        let objects = tx.open_table(OBJECTS)?;
        let envelope = crate::merge_store::envelope(&objects, receipt.revision, profile.has_dag())?;
        if envelope.project() != self.project
            || envelope.parents().first().copied() != request.expected_head
        {
            return Err(Error::Integrity("preview revision parent mismatch".into()));
        }
        let mut store = ReadObjects {
            table: objects,
            stats: WriteStats::default(),
        };
        let report = tree::visit_changes_preflight(
            &mut store,
            parent_root,
            envelope.root(),
            shape,
            |_, _| {
                if start.elapsed() >= max_duration {
                    return Err(Error::Limit("preview duration"));
                }
                Ok(())
            },
        )?;
        drop(store);
        drop(tx);
        Ok(report)
    }

    fn model_in_transaction_preview(
        &self,
        tx: &NativeWrite,
        request: &CommitRequest,
        fingerprint: ContentId,
        shape_budget: &mut tree::EditBudget,
        max_staging_bytes: u64,
        deadline: (Instant, Duration),
    ) -> Result<Receipt> {
        self.model_in_transaction_inner(
            tx,
            request.into(),
            fingerprint,
            None,
            shape_budget,
            ModelWriteOptions {
                budget: None,
                staging_limit: Some(max_staging_bytes),
                deadline: Some(deadline),
            },
        )
    }
    /// Save a local draft only while the repository still has the LocalDraft
    /// profile. Check the profile inside the same native writer transaction as
    /// the edit, including retries, so an external upgrade cannot race a prior
    /// read-only profile observation. Canonical request/revision bytes are the
    /// same as commit; this adds no attribution or shared admission.
    pub fn commit_in_local_draft_profile(&self, request: &CommitRequest) -> Result<Receipt> {
        self.commit_for_profile(request, true, None, None, &[], None)
    }
    /// Guard a native session's observed local revision capability inside the
    /// writer, including exact retries. Old request/revision bytes are unchanged.
    pub fn commit_in_local_draft_capability(
        &self,
        request: &CommitRequest,
        expected_merge_dag: bool,
    ) -> Result<Receipt> {
        self.commit_for_profile(request, true, Some(expected_merge_dag), None, &[], None)
    }
    /// Guard every operational format capability in the writer, including exact
    /// retries. The expectation is not an ownership or model-validity proof.
    pub fn commit_in_local_draft_capabilities(
        &self,
        request: &CommitRequest,
        expected: crate::LocalDraftCapabilities,
    ) -> Result<Receipt> {
        self.commit_for_profile(request, true, None, Some(expected), &[], None)
    }
    /// Save a local draft only if each listed reference still has its exact
    /// expected head in the native writer transaction. The guards apply to
    /// fresh writes. An optional process-local epoch also guards observations
    /// made before entering the writer. Exact retries return their retained
    /// receipt after heads advance, with the original request and revision
    /// identities.
    pub fn commit_in_local_draft_with_head_guards(
        &self,
        request: &CommitRequest,
        expected_heads: &[(&str, Option<ContentId>)],
        expected_epoch: Option<&RepositoryCacheEpoch>,
    ) -> Result<Receipt> {
        self.commit_for_profile(request, true, None, None, expected_heads, expected_epoch)
    }

    fn commit_for_profile(
        &self,
        request: &CommitRequest,
        require_local_draft: bool,
        expected_merge_dag: Option<bool>,
        expected_capabilities: Option<crate::LocalDraftCapabilities>,
        expected_heads: &[(&str, Option<ContentId>)],
        expected_epoch: Option<&RepositoryCacheEpoch>,
    ) -> Result<Receipt> {
        let fingerprint = self.fingerprint(request)?;
        let mut tx = self.db.begin_write()?;
        tx.set_durability(Durability::Immediate)?;
        self.check_draft_writer(
            &tx,
            request.transaction,
            require_local_draft,
            expected_merge_dag,
            expected_capabilities,
        )?;
        if !expected_heads.is_empty() || expected_epoch.is_some() {
            let transactions = tx.open_table(TRANSACTIONS)?;
            let retained = transactions
                .get(request.transaction.as_bytes().as_slice())?
                .is_some();
            drop(transactions);
            if !retained {
                if expected_epoch.is_some_and(|epoch| self.cache_epoch().as_ref() != Some(epoch)) {
                    return Err(Error::HeadChanged);
                }
                let refs = tx.open_table(REFS)?;
                for &(branch, expected_head) in expected_heads {
                    branch_name(branch)?;
                    let row = refs
                        .get(branch)?
                        .ok_or_else(|| Error::BranchMissing(branch.into()))?;
                    if read_head(row.value())? != expected_head {
                        return Err(Error::HeadChanged);
                    }
                }
            }
        }
        let mut shape_budget = tree::EditBudget::default();
        let receipt = self.draft_in_transaction(&tx, request, fingerprint, &mut shape_budget)?;
        if !receipt.replayed {
            tx.commit()?;
        }
        Ok(receipt)
    }

    fn check_draft_writer(
        &self,
        tx: &NativeWrite,
        transaction: crate::TransactionId,
        require_local_draft: bool,
        expected_merge_dag: Option<bool>,
        expected_capabilities: Option<crate::LocalDraftCapabilities>,
    ) -> Result<()> {
        let profile = crate::schema::write_profile(tx)?;
        if require_local_draft && profile.base() != crate::schema::Profile::Draft {
            return Err(Error::Invalid(
                "operation requires local draft repository profile".into(),
            ));
        }
        if expected_merge_dag.is_some_and(|expected| expected != profile.has_dag()) {
            return Err(Error::Invalid(
                "native revision capability changed; reopening required".into(),
            ));
        }
        if let Some(expected) = expected_capabilities {
            expected.check(self.project, profile)?;
        }
        if profile.has_realizations()
            && tx
                .open_table(crate::realization_store::REALIZATION_TX)?
                .get(transaction.as_bytes().as_slice())?
                .is_some()
        {
            return Err(Error::Invalid(
                "transaction belongs to a signed realization; use realize_edit for its receipt"
                    .into(),
            ));
        }
        Ok(())
    }

    /// Internal model writer: callers own policy checks, atomic audit effects,
    /// transaction durability, and commit. Share the shape budget across every
    /// draft applied in the same atomic operation. Never returns a published receipt.
    pub(crate) fn draft_in_transaction(
        &self,
        tx: &NativeWrite,
        request: &CommitRequest,
        fingerprint: ContentId,
        shape_budget: &mut tree::EditBudget,
    ) -> Result<Receipt> {
        self.model_in_transaction(tx, request.into(), fingerprint, None, shape_budget)
    }

    pub(crate) fn draft_in_transaction_budgeted(
        &self,
        tx: &NativeWrite,
        request: &CommitRequest,
        fingerprint: ContentId,
        shape_budget: &mut tree::EditBudget,
        budget: &crate::rebase_writer_limits::WriterBudget,
    ) -> Result<Receipt> {
        self.model_in_transaction_inner(
            tx,
            request.into(),
            fingerprint,
            None,
            shape_budget,
            ModelWriteOptions {
                budget: Some(budget),
                staging_limit: None,
                deadline: None,
            },
        )
    }

    pub(crate) fn merge_in_transaction_budgeted(
        &self,
        tx: &NativeWrite,
        request: crate::merge_commit::ModelRequest<'_>,
        fingerprint: ContentId,
        parents: &[ContentId],
        shape: &mut tree::EditBudget,
        budget: &crate::rebase_writer_limits::WriterBudget,
    ) -> Result<Receipt> {
        self.model_in_transaction_inner(
            tx,
            request,
            fingerprint,
            Some(parents),
            shape,
            ModelWriteOptions {
                budget: Some(budget),
                staging_limit: None,
                deadline: None,
            },
        )
    }

    pub(crate) fn model_in_transaction(
        &self,
        tx: &NativeWrite,
        request: crate::merge_commit::ModelRequest<'_>,
        fingerprint: ContentId,
        merge_parents: Option<&[ContentId]>,
        shape_budget: &mut tree::EditBudget,
    ) -> Result<Receipt> {
        self.model_in_transaction_inner(
            tx,
            request,
            fingerprint,
            merge_parents,
            shape_budget,
            ModelWriteOptions::default(),
        )
    }
    fn model_in_transaction_inner(
        &self,
        tx: &NativeWrite,
        request: crate::merge_commit::ModelRequest<'_>,
        fingerprint: ContentId,
        merge_parents: Option<&[ContentId]>,
        shape_budget: &mut tree::EditBudget,
        options: ModelWriteOptions<'_>,
    ) -> Result<Receipt> {
        let (head, dag) = match self.admit_model_write(
            tx,
            request,
            fingerprint,
            merge_parents,
            options.budget,
        )? {
            ModelAdmission::Replay(receipt) => return Ok(receipt),
            ModelAdmission::Fresh { head, dag } => (head, dag),
        };
        let (revision_id, stats) = {
            let mut shape_proofs = tx.shape_context();
            let mut store = WriteObjects {
                table: tx.open_table(OBJECTS)?,
                stats: WriteStats::default(),
                budget: options.budget.cloned(),
                staging_limit: options.staging_limit,
                staged_bytes: 0,
                deadline: options.deadline,
            };
            let mut root = self.model_parent_root(&mut store, head, dag, options.budget)?;
            for change in request.changes {
                if tree::get(&mut store, root, change.element)? != change.expected {
                    return Err(Error::Precondition(change.element.to_string()));
                }
            }
            let mut changes: Vec<_> = request.changes.iter().collect();
            changes.sort_unstable_by_key(|c| c.element);
            let mut entries = Vec::new();
            let empty = root.is_none();
            // Value-only drafts keep the same topology. Coalesce shared paths
            // so the durable transaction stages only their final versions.
            let grouped = !empty
                && changes.len() > 1
                && merge_parents.is_none()
                && options.budget.is_none()
                && options.staging_limit.is_none()
                && options.deadline.is_none()
                && changes
                    .iter()
                    .all(|change| change.expected.is_some() && change.value.is_some());
            for chunk in changes.chunks(MAX_HASH_BATCH_VALUES) {
                // Keep budget ownership and all native state on this thread.
                // Worker metadata is reserved before any parallel allocation.
                let parallel = blob_hashing::batch_eligible(chunk, self.cpu_execution)?;
                let scratch = if parallel {
                    blob_hashing::metadata_scratch(chunk.len())?
                } else {
                    0
                };
                if let Some(budget) = options.budget {
                    budget.checkpoint()?;
                    if scratch != 0 {
                        budget.reserve(scratch)?;
                    }
                }
                let hashed = blob_hashing::prepare_batch(chunk, self.cpu_execution)?;
                if let Some(batch) = &hashed {
                    store.stats.cpu_hashing.merge(batch.stats())?;
                }
                if let Some(budget) = options.budget {
                    budget.checkpoint()?;
                }
                for (index, change) in chunk.iter().enumerate() {
                    let value = match &change.value {
                        None => None,
                        Some(value) => {
                            if let Some(batch) = &hashed {
                                let proof = batch.get(index).ok_or_else(|| {
                                    Error::Integrity(
                                        "private parallel hash is missing its replacement value"
                                            .into(),
                                    )
                                })?;
                                if !std::ptr::eq(proof.value(), value.as_slice()) {
                                    return Err(Error::Integrity(
                                        "private parallel hash belongs to another value".into(),
                                    ));
                                }
                                Some(store.put_prehashed_blob(proof)?)
                            } else {
                                // Preserve the original serial encoding/storage path.
                                let mut bytes = codec::header(codec::BLOB);
                                bytes.extend_from_slice(value);
                                Some(store.put(&bytes)?)
                            }
                        }
                    };
                    if empty || grouped {
                        if let Some(value) = value {
                            entries.push((change.element, value));
                        }
                    } else {
                        root = tree::set_with_proofs(
                            &mut store,
                            root,
                            change.element,
                            value,
                            shape_budget,
                            &mut shape_proofs,
                        )?;
                    }
                }
                drop(hashed);
                if let Some(budget) = options.budget
                    && scratch != 0
                {
                    budget.release(scratch)?;
                }
            }
            if empty {
                root = tree::build_with_proofs(&mut store, &entries, &mut shape_proofs)?;
            } else if grouped {
                root =
                    tree::replace_existing_sorted(&mut store, root, &entries, &mut shape_proofs)?;
            }
            let encoded = match merge_parents {
                None => Revision {
                    project: self.project,
                    transaction: request.transaction,
                    parent: head,
                    root,
                    request: fingerprint,
                    message: request.message.to_owned(),
                }
                .encode(),
                Some(parents) => crate::MergeRevision {
                    project: self.project,
                    transaction: request.transaction,
                    parents: parents.to_vec(),
                    root,
                    request: fingerprint,
                    message: request.message.to_owned(),
                }
                .encode()?,
            };
            (store.put(&encoded)?, store.stats)
        };
        Self::finish_model_write(tx, request, fingerprint, revision_id, stats, options.budget)
    }

    fn model_parent_root(
        &self,
        store: &mut WriteObjects<'_>,
        head: Option<ContentId>,
        dag: bool,
        budget: Option<&crate::rebase_writer_limits::WriterBudget>,
    ) -> Result<Option<ContentId>> {
        Ok(match head {
            None => None,
            Some(id) => {
                store.stats.objects_read += 1;
                let parent = writer_envelope(&store.table, id, dag, budget)?;
                if parent.project() != self.project {
                    return Err(Error::Integrity("foreign project revision".into()));
                }
                parent.root()
            }
        })
    }

    fn admit_model_write(
        &self,
        tx: &NativeWrite,
        request: crate::merge_commit::ModelRequest<'_>,
        fingerprint: ContentId,
        merge_parents: Option<&[ContentId]>,
        budget: Option<&crate::rebase_writer_limits::WriterBudget>,
    ) -> Result<ModelAdmission> {
        if let Some(budget) = budget {
            budget.checkpoint()?;
            budget.rows(
                u64::try_from(request.changes.len())
                    .map_err(|_| Error::Limit("rebase writer changes"))?,
            )?;
            // Format and project metadata, transaction index and optional event
            // namespace lookup are fixed work, charged before native access.
            budget.rows(4)?;
            budget.fetch(0)?;
        }
        let profile = crate::schema::write_profile(tx)?;
        if profile.has_ref_events()
            && let Some(budget) = budget
        {
            budget.fetch(0)?;
        }
        crate::ref_namespace::ensure_model_write(tx, profile, request.transaction)?;
        let dag = profile.has_dag();
        if merge_parents.is_some() && !dag {
            return Err(Error::Invalid(
                "repository has no merge DAG capability".into(),
            ));
        }
        {
            if let Some(budget) = budget {
                budget.fetch(0)?;
            }
            let metadata = tx.open_table(META)?;
            let project = metadata.get("project")?;
            if let (Some(budget), Some(row)) = (budget, project.as_ref()) {
                budget.immutable_bytes(row.value().len() as u64)?;
            }
            if project.is_none_or(|row| row.value() != self.project.as_bytes()) {
                return Err(Error::Integrity(
                    "repository project identity changed".into(),
                ));
            }
        }
        {
            let transactions = tx.open_table(TRANSACTIONS)?;
            if let Some(budget) = budget {
                budget.fetch(0)?;
            }
            if let Some(old) = transactions.get(request.transaction.as_bytes().as_slice())? {
                let bytes = old.value();
                if let Some(budget) = budget {
                    budget.immutable_bytes(bytes.len() as u64)?;
                }
                if bytes.len() != 64 {
                    return Err(Error::Integrity("invalid transaction receipt".into()));
                }
                if &bytes[..32] != fingerprint.as_bytes() {
                    return Err(Error::TransactionReused);
                }
                let id = ContentId::from_bytes(bytes[32..].try_into().expect("length checked"));
                let store = ReadObjects {
                    table: tx.open_table(OBJECTS)?,
                    stats: WriteStats {
                        objects_read: 1,
                        ..Default::default()
                    },
                };
                let revision = writer_envelope(&store.table, id, dag, budget)?;
                if revision.project() != self.project
                    || revision.transaction() != request.transaction
                    || revision.request() != fingerprint
                    || revision.first_parent() != request.expected_head
                    || revision.message() != request.message
                    || revision.is_merge() != merge_parents.is_some()
                    || merge_parents.is_some_and(|parents| revision.parents() != parents)
                {
                    return Err(Error::Integrity(
                        "retry receipt does not match its revision".into(),
                    ));
                }
                return Ok(ModelAdmission::Replay(Receipt {
                    revision: id,
                    durability: "local-durable",
                    attribution: "unattributed-draft",
                    replayed: true,
                    stats: store.stats,
                }));
            }
        }
        let head = {
            if let Some(budget) = budget {
                budget.fetch(0)?;
                budget.rows(1)?;
            }
            let refs = tx.open_table(REFS)?;
            let value = refs
                .get(request.branch)?
                .ok_or_else(|| Error::BranchMissing(request.branch.to_owned()))?;
            if let Some(budget) = budget {
                budget.immutable_bytes(value.value().len() as u64)?;
            }
            read_head(value.value())?
        };
        if head != request.expected_head {
            return Err(Error::HeadChanged);
        }
        Ok(ModelAdmission::Fresh { head, dag })
    }

    fn finish_model_write(
        tx: &NativeWrite,
        request: crate::merge_commit::ModelRequest<'_>,
        fingerprint: ContentId,
        revision_id: ContentId,
        stats: WriteStats,
        budget: Option<&crate::rebase_writer_limits::WriterBudget>,
    ) -> Result<Receipt> {
        if let Some(budget) = budget {
            budget.rows(2)?;
        }
        tx.open_table(REFS)?
            .insert(request.branch, revision_id.as_bytes().as_slice())?;
        let mut receipt = fingerprint.as_bytes().to_vec();
        receipt.extend_from_slice(revision_id.as_bytes());
        tx.open_table(TRANSACTIONS)?.insert(
            request.transaction.as_bytes().as_slice(),
            receipt.as_slice(),
        )?;
        Ok(Receipt {
            revision: revision_id,
            durability: "local-durable",
            attribution: "unattributed-draft",
            replayed: false,
            stats,
        })
    }
}

#[cfg(test)]
mod branch_page_tests {
    use super::*;

    #[test]
    fn received_page_uses_only_the_received_namespace_and_accepts_absent_cursors() {
        let directory = tempfile::tempdir().unwrap();
        let repository = Repository::create(
            directory.path().join("repo"),
            ProjectId::from_bytes([73; 16]),
        )
        .unwrap();
        for name in ["received", "received/a", "received/c", "received0/a"] {
            repository.create_branch(name, None).unwrap();
        }

        let first = repository.try_received_branch_page(None, 1).unwrap();
        assert_eq!(first.branches.len(), 1);
        assert_eq!(first.branches[0].name, "received/a");
        assert_eq!(first.next_after.as_deref(), Some("received/a"));

        let last = repository
            .received_branch_page(Some("received/b"), 1)
            .unwrap();
        assert_eq!(last.branches.len(), 1);
        assert_eq!(last.branches[0].name, "received/c");
        assert_eq!(last.next_after, None);
        assert!(matches!(
            repository.received_branch_page(Some("received0/a"), 1),
            Err(Error::Invalid(_))
        ));
    }
}

#[cfg(test)]
mod crash_tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Write},
        process::{Command, Stdio},
    };

    #[test]
    fn corrupt_content_is_detected_instead_of_returning_wrong_geometry() {
        let t = tempfile::TempDir::new().unwrap();
        let r = Repository::create(t.path().join("repo"), ProjectId::from_bytes([1; 16])).unwrap();
        let element = ElementId::from_bytes([2; 16]);
        let q = CommitRequest {
            branch: "main".into(),
            transaction: TransactionId::from_bytes([3; 16]),
            expected_head: None,
            changes: vec![Change {
                element,
                expected: None,
                value: Some(b"wall".to_vec()),
            }],
            message: "Draft".into(),
        };
        let receipt = r.commit(&q).unwrap();
        let tx = r.db.raw_write_for_test().unwrap();
        tx.open_table(OBJECTS)
            .unwrap()
            .insert(
                Repository::blob_id(b"wall").as_bytes().as_slice(),
                b"corrupt".as_slice(),
            )
            .unwrap();
        tx.commit().unwrap();
        assert!(matches!(
            r.value(receipt.revision, element),
            Err(Error::Integrity(_))
        ));
    }

    #[test]
    fn retry_does_not_acknowledge_a_missing_or_mismatched_revision() {
        for missing in [false, true] {
            let t = tempfile::TempDir::new().unwrap();
            let r =
                Repository::create(t.path().join("repo"), ProjectId::from_bytes([1; 16])).unwrap();
            let first = CommitRequest {
                branch: "main".into(),
                transaction: TransactionId::from_bytes([1; 16]),
                expected_head: None,
                changes: vec![Change {
                    element: ElementId::from_bytes([1; 16]),
                    expected: None,
                    value: Some(b"first".to_vec()),
                }],
                message: "First draft".into(),
            };
            let a = r.commit(&first).unwrap();
            let b = r
                .commit(&CommitRequest {
                    branch: "main".into(),
                    transaction: TransactionId::from_bytes([2; 16]),
                    expected_head: Some(a.revision),
                    changes: vec![Change {
                        element: ElementId::from_bytes([2; 16]),
                        expected: None,
                        value: Some(b"second".to_vec()),
                    }],
                    message: "Second draft".into(),
                })
                .unwrap();
            let revision = r.revision(a.revision).unwrap();
            let mut receipt = revision.request.as_bytes().to_vec();
            receipt.extend_from_slice(if missing {
                &[99; 32]
            } else {
                b.revision.as_bytes()
            });
            let tx = r.db.raw_write_for_test().unwrap();
            tx.open_table(TRANSACTIONS)
                .unwrap()
                .insert(first.transaction.as_bytes().as_slice(), receipt.as_slice())
                .unwrap();
            tx.commit().unwrap();
            assert!(
                r.commit(&first).is_err(),
                "a corrupted retry index cannot acknowledge an unrelated revision"
            );
            assert_eq!(r.head("main").unwrap(), Some(b.revision));
        }
    }

    #[test]
    #[ignore = "subprocess worker invoked by crash recovery tests"]
    fn crash_worker() {
        let Ok(path) = std::env::var("BIMV_TEST_CRASH_PATH") else {
            return;
        };
        let mode = std::env::var("BIMV_TEST_CRASH_MODE").unwrap();
        let r = Repository::open(path).unwrap();
        if mode == "before" {
            let tx = r.db.begin_write().unwrap();
            tx.open_table(REFS)
                .unwrap()
                .insert("main", [9u8; 32].as_slice())
                .unwrap();
            println!("BIMV_READY");
            std::io::stdout().flush().unwrap();
            let mut line = String::new();
            std::io::stdin().read_line(&mut line).unwrap();
            drop(tx);
        } else {
            r.commit(&CommitRequest {
                branch: "main".into(),
                transaction: TransactionId::from_bytes([3; 16]),
                expected_head: None,
                changes: vec![Change {
                    element: ElementId::from_bytes([2; 16]),
                    expected: None,
                    value: Some(b"wall".to_vec()),
                }],
                message: "Draft".into(),
            })
            .unwrap();
            println!("BIMV_READY");
            std::io::stdout().flush().unwrap();
            let mut line = String::new();
            std::io::stdin().read_line(&mut line).unwrap();
        }
    }
    fn kill_at_barrier(mode: &str) -> (tempfile::TempDir, Repository) {
        let t = tempfile::TempDir::new().unwrap();
        let path = t.path().join("repo");
        drop(Repository::create(&path, ProjectId::from_bytes([1; 16])).unwrap());
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "repository::crash_tests::crash_worker",
                "--ignored",
                "--nocapture",
            ])
            .env("BIMV_TEST_CRASH_PATH", &path)
            .env("BIMV_TEST_CRASH_MODE", mode)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let (sender, receiver) = std::sync::mpsc::channel();
        let output = child.stdout.take().unwrap();
        let reader = std::thread::spawn(move || {
            let ready = BufReader::new(output)
                .lines()
                .any(|line| line.is_ok_and(|line| line.trim() == "BIMV_READY"));
            let _ = sender.send(ready);
        });
        if receiver.recv_timeout(std::time::Duration::from_secs(10)) != Ok(true) {
            let _ = child.kill();
            let _ = child.wait();
            let _ = reader.join();
            panic!("crash worker did not reach barrier");
        }
        reader.join().unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(matches!(
            Repository::open(&path),
            Err(Error::StorageQuarantined(_))
        ));
        let (recovered, report) = Repository::recover_completed_storage(
            &path,
            t.path().join("recovered"),
            crate::RecoveryLimits::default(),
        )
        .unwrap();
        assert!(report.replayed_floors > 0);
        assert!(matches!(
            Repository::open(&path),
            Err(Error::StorageQuarantined(_))
        ));
        (t, recovered)
    }
    #[test]
    fn killed_before_commit_retains_the_previous_head() {
        let (_t, r) = kill_at_barrier("before");
        assert_eq!(r.head("main").unwrap(), None);
    }
    #[test]
    fn killed_after_durable_commit_retains_revision_and_retry_identity() {
        let (_t, r) = kill_at_barrier("after");
        let head = r.head("main").unwrap().unwrap();
        assert_eq!(
            r.value(head, ElementId::from_bytes([2; 16])).unwrap(),
            Some(b"wall".to_vec())
        );
        let retry = r
            .commit(&CommitRequest {
                branch: "main".into(),
                transaction: TransactionId::from_bytes([3; 16]),
                expected_head: None,
                changes: vec![Change {
                    element: ElementId::from_bytes([2; 16]),
                    expected: None,
                    value: Some(b"wall".to_vec()),
                }],
                message: "Draft".into(),
            })
            .unwrap();
        assert!(retry.replayed);
        assert_eq!(retry.revision, head);
    }
}

#[cfg(test)]
mod io_failure_tests {
    use super::*;
    use redb::{StorageBackend, backends::InMemoryBackend};
    use std::{
        io,
        sync::{
            Arc,
            atomic::{AtomicU8, AtomicUsize, Ordering},
        },
    };

    #[derive(Debug)]
    struct FailingBackend {
        inner: InMemoryBackend,
        mode: Arc<AtomicU8>,
        failures: Arc<AtomicUsize>,
    }
    impl FailingBackend {
        fn check(&self, mode: u8) -> io::Result<()> {
            if self.mode.load(Ordering::SeqCst) == mode {
                self.failures.fetch_add(1, Ordering::SeqCst);
                if mode == 1 {
                    return Err(io::Error::new(
                        io::ErrorKind::StorageFull,
                        "injected capacity failure",
                    ));
                }
                return Err(io::Error::other("injected flush failure"));
            }
            Ok(())
        }
    }
    impl StorageBackend for FailingBackend {
        fn len(&self) -> io::Result<u64> {
            self.inner.len()
        }
        fn read(&self, offset: u64, out: &mut [u8]) -> io::Result<()> {
            self.inner.read(offset, out)
        }
        fn set_len(&self, len: u64) -> io::Result<()> {
            self.check(1)?;
            self.inner.set_len(len)
        }
        fn write(&self, offset: u64, bytes: &[u8]) -> io::Result<()> {
            self.check(1)?;
            self.inner.write(offset, bytes)
        }
        fn sync_data(&self) -> io::Result<()> {
            self.check(2)?;
            self.inner.sync_data()
        }
    }
    fn injected_repository() -> (Repository, Arc<AtomicU8>, Arc<AtomicUsize>) {
        let control = Arc::new(AtomicU8::new(0));
        let failures = Arc::new(AtomicUsize::new(0));
        let db = Database::builder()
            .create_with_backend(FailingBackend {
                inner: InMemoryBackend::new(),
                mode: control.clone(),
                failures: failures.clone(),
            })
            .unwrap();
        let tx = db.begin_write().unwrap();
        tx.open_table(META)
            .unwrap()
            .insert("format", FORMAT)
            .unwrap();
        tx.open_table(META)
            .unwrap()
            .insert(
                "project",
                ProjectId::from_bytes([1; 16]).as_bytes().as_slice(),
            )
            .unwrap();
        tx.open_table(OBJECTS).unwrap();
        tx.open_table(TRANSACTIONS).unwrap();
        tx.open_table(REFS)
            .unwrap()
            .insert("main", &[][..])
            .unwrap();
        tx.commit().unwrap();
        // This backend is deliberately synthetic and is never exposed by the public API.
        let repo = Repository {
            db: NativeDatabase::from_database(db),
            project: ProjectId::from_bytes([1; 16]),
            limits: Limits::default(),
            cpu_execution: CpuExecution::default(),
            authority_cache: Default::default(),
        };
        (repo, control, failures)
    }
    fn fails_without_receipt(mode: u8) {
        let (repo, control, failures) = injected_repository();
        control.store(mode, Ordering::SeqCst);
        let result = repo.commit(&CommitRequest {
            branch: "main".into(),
            transaction: TransactionId::from_bytes([2; 16]),
            expected_head: None,
            changes: vec![Change {
                element: ElementId::from_bytes([3; 16]),
                expected: None,
                value: Some(b"wall".to_vec()),
            }],
            message: "Draft".into(),
        });
        control.store(0, Ordering::SeqCst);
        assert!(
            result.is_err(),
            "I/O failure must not produce a local-durable receipt"
        );
        assert!(
            failures.load(Ordering::SeqCst) > 0,
            "the intended fault was not exercised"
        );
    }
    #[test]
    fn capacity_error_is_not_a_durable_acknowledgment() {
        fails_without_receipt(1);
    }
    #[test]
    fn sync_error_is_not_a_durable_acknowledgment() {
        fails_without_receipt(2);
    }
    fn journal_fails_without_acknowledgment(mode: u8) {
        use crate::identity::{
            action::{ActionBody, Operation, SigningIntent, sign_action},
            crypto::{MemorySigner, Signer},
            policy::{ControlChange, Permission, PolicyState, Subject, TrustAnchor},
        };
        use crate::{ActionId, DomainId, NodeId, SessionId, UserId};
        for operation in ["upgrade", "register", "control", "proposal", "batch"] {
            let (repo, control, failures) = injected_repository();
            let mut root = MemorySigner::from_seed([2; 32]);
            let mut user = MemorySigner::from_seed([3; 32]);
            let anchor = TrustAnchor::new(
                repo.project(),
                DomainId::from_bytes([4; 16]),
                root.public_key(),
            );
            let mut policy = PolicyState::new(anchor.clone());
            let change = ControlChange::Enroll {
                subject: Subject::User(UserId::from_bytes([5; 16])),
                public_key: user.public_key(),
                permissions: vec![Permission::Comment],
            };
            let digest = policy
                .prepare_control(change.clone(), root.public_key().credential_id())
                .digest()
                .unwrap();
            let record = policy.create_control(change, &mut root, digest).unwrap();
            if operation != "upgrade" {
                repo.enable_authority_journal().unwrap();
            }
            if matches!(operation, "control" | "proposal" | "batch") {
                repo.register_authority(anchor.clone()).unwrap();
            }
            if matches!(operation, "proposal" | "batch") {
                repo.append_control(&anchor, policy.head(), record.clone())
                    .unwrap();
            }
            policy.apply(record.clone()).unwrap();
            let action = sign_action(
                ActionBody {
                    version: 1,
                    profile: 1,
                    project: repo.project(),
                    domain: anchor.domain(),
                    id: ActionId::from_bytes([6; 16]),
                    actor: Subject::User(UserId::from_bytes([5; 16])),
                    credential: user.public_key().credential_id(),
                    node: NodeId::from_bytes([7; 16]),
                    session: SessionId::from_bytes([8; 16]),
                    policy: policy.head(),
                    claimed_timestamp: None,
                    sources: vec![],
                    operation: Operation::Comment {
                        content_root: ContentId::hash(b"body"),
                        anchor_root: ContentId::hash(b"anchor"),
                    },
                },
                &mut user,
                SigningIntent::Routine,
            )
            .unwrap();
            control.store(mode, Ordering::SeqCst);
            let acknowledged = match operation {
                "upgrade" => repo.enable_authority_journal().is_ok(),
                "register" => repo.register_authority(anchor.clone()).is_ok(),
                "control" => repo.append_control(&anchor, anchor.head(), record).is_ok(),
                "proposal" => repo.retain_action(&anchor, action).is_ok(),
                "batch" => repo.retain_actions(&anchor, vec![action]).is_ok(),
                _ => unreachable!(),
            };
            control.store(0, Ordering::SeqCst);
            assert!(
                !acknowledged,
                "{operation} emitted a durable acknowledgment after injected failure {mode}"
            );
            assert!(
                failures.load(Ordering::SeqCst) > 0,
                "{operation} did not exercise its intended persistence fault"
            );
        }
    }
    #[test]
    fn journal_capacity_failures_never_acknowledge_durable_evidence() {
        journal_fails_without_acknowledgment(1);
    }
    #[test]
    fn journal_sync_failures_never_acknowledge_durable_evidence() {
        journal_fails_without_acknowledgment(2);
    }
    fn signed_fixture() -> (
        Repository,
        Arc<AtomicU8>,
        Arc<AtomicUsize>,
        crate::identity::policy::TrustAnchor,
        crate::identity::policy::PolicyState,
        crate::SignedEditRequest,
        crate::BranchBinding,
    ) {
        use crate::identity::{
            action::{ActionBody, Operation, SigningIntent, sign_action},
            crypto::{MemorySigner, Signer},
            policy::{ControlChange, Permission, PolicyState, Subject, TrustAnchor},
        };
        use crate::{ActionId, BranchBinding, BranchId, DomainId, NodeId, SessionId, UserId};
        let (repo, control, failures) = injected_repository();
        repo.enable_authority_journal().unwrap();
        let mut root = MemorySigner::from_seed([2; 32]);
        let mut user = MemorySigner::from_seed([3; 32]);
        let anchor = TrustAnchor::new(
            repo.project(),
            DomainId::from_bytes([4; 16]),
            root.public_key(),
        );
        repo.register_authority(anchor.clone()).unwrap();
        let mut policy = PolicyState::new(anchor.clone());
        let change = ControlChange::Enroll {
            subject: Subject::User(UserId::from_bytes([5; 16])),
            public_key: user.public_key(),
            permissions: vec![Permission::Edit],
        };
        let digest = policy
            .prepare_control(change.clone(), root.public_key().credential_id())
            .digest()
            .unwrap();
        let record = policy.create_control(change, &mut root, digest).unwrap();
        repo.append_control(&anchor, policy.head(), record.clone())
            .unwrap();
        policy.apply(record).unwrap();
        let binding = BranchBinding {
            name: "main".into(),
            branch: BranchId::from_bytes([6; 16]),
            domain: anchor.domain(),
        };
        let package = crate::edit::EditPackage {
            project: repo.project(),
            branch: binding.branch,
            request: CommitRequest {
                branch: "main".into(),
                transaction: TransactionId::from_bytes([7; 16]),
                expected_head: None,
                message: "Signed durability probe".into(),
                changes: vec![Change {
                    element: ElementId::from_bytes([8; 16]),
                    expected: None,
                    value: Some(b"wall".to_vec()),
                }],
            },
            reads: vec![crate::edit::ReadExpectation {
                element: ElementId::from_bytes([8; 16]),
                expected: None,
            }],
            resources: vec![crate::edit::Resource {
                kind: crate::edit::ResourceKind::Blob,
                bytes: b"retained fixture resource".to_vec(),
                dependencies: vec![],
            }],
        };
        let action = sign_action(
            ActionBody {
                version: 1,
                profile: 1,
                project: repo.project(),
                domain: anchor.domain(),
                id: ActionId::from_bytes([9; 16]),
                actor: Subject::User(UserId::from_bytes([5; 16])),
                credential: user.public_key().credential_id(),
                node: NodeId::from_bytes([10; 16]),
                session: SessionId::from_bytes([11; 16]),
                policy: policy.head(),
                claimed_timestamp: None,
                sources: vec![],
                operation: Operation::Edit(package.edit_intent(Limits::default()).unwrap()),
            },
            &mut user,
            SigningIntent::Routine,
        )
        .unwrap();
        (
            repo,
            control,
            failures,
            anchor,
            policy,
            crate::SignedEditRequest { action, package },
            binding,
        )
    }
    fn signed_failure(mode: u8) {
        for operation in ["upgrade", "branch", "realize"] {
            let (repo, control, failures, anchor, policy, request, binding) = signed_fixture();
            if operation != "upgrade" {
                repo.enable_signed_realization(std::slice::from_ref(&binding))
                    .unwrap();
            }
            control.store(mode, Ordering::SeqCst);
            let acknowledged = match operation {
                "upgrade" => repo.enable_signed_realization(&[binding]).is_ok(),
                "branch" => repo
                    .create_branch_with_identity(
                        crate::BranchBinding {
                            name: "variant".into(),
                            branch: crate::BranchId::from_bytes([90; 16]),
                            domain: anchor.domain(),
                        },
                        None,
                    )
                    .is_ok(),
                "realize" => repo
                    .realize_edit(
                        crate::RealizationContext {
                            anchor: &anchor,
                            remembered_policy: Some(policy.head()),
                            expected_policy: policy.head(),
                        },
                        &request,
                    )
                    .is_ok(),
                _ => unreachable!(),
            };
            control.store(0, Ordering::SeqCst);
            assert!(
                !acknowledged,
                "{operation} acknowledged injected failure mode {mode}"
            );
            assert!(
                failures.load(Ordering::SeqCst) > 0,
                "{operation} never reached its intended persistence fault"
            );
        }
    }
    #[test]
    fn signed_capacity_failure_never_acknowledges_realization_or_migration() {
        signed_failure(1);
    }
    #[test]
    fn signed_sync_failure_never_acknowledges_realization_or_migration() {
        signed_failure(2);
    }
    #[test]
    fn signed_exact_retry_does_not_require_another_write_or_flush() {
        for mode in [1, 2] {
            let (repo, control, failures, anchor, policy, request, binding) = signed_fixture();
            repo.enable_signed_realization(&[binding]).unwrap();
            let context = || crate::RealizationContext {
                anchor: &anchor,
                remembered_policy: Some(policy.head()),
                expected_policy: policy.head(),
            };
            let first = repo.realize_edit(context(), &request).unwrap();
            control.store(mode, Ordering::SeqCst);
            let retry = repo.realize_edit(context(), &request);
            control.store(0, Ordering::SeqCst);
            let retry = retry.unwrap();
            assert!(retry.replayed);
            assert_eq!(retry.revision, first.revision);
            assert_eq!(failures.load(Ordering::SeqCst), 0);
        }
    }

    fn credential_failure(mode: u8) {
        use crate::identity::{
            crypto::{MemorySigner, Signer},
            enrollment::{
                ENROLLMENT_PROFILE, EnrollmentCeremony, EnrollmentChallenge, EnrollmentPurpose,
                SignedEnrollmentChallenge,
            },
            policy::{ControlChange, Permission, PolicyState, Subject, TrustAnchor},
        };
        use crate::{DomainId, EnrollmentId, NodeId, UserId};
        for operation in ["upgrade", "register", "enroll", "rotate", "recover"] {
            let (repo, faults, failures, anchor, mut policy, _, binding) = signed_fixture();
            repo.enable_signed_realization(&[binding]).unwrap();
            let mut root = MemorySigner::from_seed([2; 32]);
            let change = ControlChange::RequireCredentialProofs;
            let digest = policy
                .prepare_control(change.clone(), root.public_key().credential_id())
                .digest()
                .unwrap();
            let activation = policy.create_control(change, &mut root, digest).unwrap();
            if operation != "upgrade" {
                repo.enable_credential_lifecycle(std::slice::from_ref(&activation))
                    .unwrap();
                policy.apply(activation.clone()).unwrap();
            }
            let mut old = MemorySigner::from_seed([3; 32]);
            if operation == "recover" {
                let change = ControlChange::Revoke {
                    credential: old.public_key().credential_id(),
                };
                let digest = policy
                    .prepare_control(change.clone(), root.public_key().credential_id())
                    .digest()
                    .unwrap();
                let revoke = policy.create_control(change, &mut root, digest).unwrap();
                repo.append_control(&anchor, policy.head(), revoke.clone())
                    .unwrap();
                policy.apply(revoke).unwrap();
            }
            let mut new_key = MemorySigner::from_seed([40; 32]);
            let purpose = match operation {
                "rotate" => EnrollmentPurpose::Rotation {
                    previous: old.public_key().credential_id(),
                },
                "recover" => EnrollmentPurpose::Recovery {
                    previous: old.public_key().credential_id(),
                },
                _ => EnrollmentPurpose::FirstEnrollment,
            };
            let body = EnrollmentChallenge {
                profile: ENROLLMENT_PROFILE,
                project: anchor.project(),
                domain: anchor.domain(),
                anchor: anchor.head(),
                policy: policy.head(),
                id: EnrollmentId::from_bytes([41; 16]),
                subject: Subject::User(UserId::from_bytes(
                    [if operation == "enroll" { 42 } else { 5 }; 16],
                )),
                public_key: new_key.public_key(),
                device: NodeId::from_bytes([43; 16]),
                permissions: vec![Permission::Edit],
                purpose,
                issuer: root.public_key().credential_id(),
            };
            let digest = body.digest().unwrap();
            let challenge = SignedEnrollmentChallenge::sign(body, &mut root, digest).unwrap();
            let endorser = if operation == "rotate" {
                Some(&mut old as &mut dyn Signer)
            } else {
                None
            };
            let ceremony = EnrollmentCeremony::sign(challenge, &mut new_key, endorser).unwrap();
            let change = ControlChange::CredentialLifecycle {
                ceremony: Box::new(ceremony),
            };
            let digest = policy
                .prepare_control(change.clone(), root.public_key().credential_id())
                .digest()
                .unwrap();
            let enrollment = policy.create_control(change, &mut root, digest).unwrap();
            let mut second_root = MemorySigner::from_seed([44; 32]);
            let second_anchor = TrustAnchor::new(
                anchor.project(),
                DomainId::from_bytes([45; 16]),
                second_root.public_key(),
            );
            let second_policy = PolicyState::new(second_anchor.clone());
            let change = ControlChange::RequireCredentialProofs;
            let digest = second_policy
                .prepare_control(change.clone(), second_root.public_key().credential_id())
                .digest()
                .unwrap();
            let second_activation = second_policy
                .create_control(change, &mut second_root, digest)
                .unwrap();
            faults.store(mode, Ordering::SeqCst);
            let acknowledged = match operation {
                "upgrade" => repo.enable_credential_lifecycle(&[activation]).is_ok(),
                "register" => repo
                    .register_lifecycle_authority(second_anchor, second_activation)
                    .is_ok(),
                "enroll" | "rotate" | "recover" => repo
                    .append_control(&anchor, policy.head(), enrollment)
                    .is_ok(),
                _ => unreachable!(),
            };
            faults.store(0, Ordering::SeqCst);
            assert!(
                !acknowledged,
                "{operation} acknowledged credential failure mode {mode}"
            );
            assert!(
                failures.load(Ordering::SeqCst) > 0,
                "{operation} did not reach its intended persistence fault"
            );
        }
    }

    #[test]
    fn lifecycle_capacity_failure_never_acknowledges_migration_registration_or_credentials() {
        credential_failure(1);
    }
    #[test]
    fn lifecycle_sync_failure_never_acknowledges_migration_registration_or_credentials() {
        credential_failure(2);
    }
}

#[cfg(test)]
mod mutation_boundary_tests {
    use super::*;
    use crate::{Change, IncomingRef, MaintenanceLimits};

    fn request(branch: &str, n: u8, head: Option<ContentId>, value: &[u8]) -> CommitRequest {
        CommitRequest {
            branch: branch.into(),
            transaction: TransactionId::from_bytes([n; 16]),
            expected_head: head,
            changes: vec![Change {
                element: crate::ElementId::from_bytes([n; 16]),
                expected: None,
                value: Some(value.to_vec()),
            }],
            message: "Mutation boundary coverage".into(),
        }
    }
    #[test]
    fn initial_draft_pair_and_complete_intake_share_one_recording_boundary() {
        let temp = tempfile::tempdir().unwrap();
        let project = ProjectId::from_bytes([118; 16]);
        let source = Repository::create(temp.path().join("source"), project).unwrap();
        let initial = source.db.last_capture().unwrap();
        assert_eq!(source.db.capture_count(), 1);
        assert_eq!(initial.creates, 4);
        assert_eq!(initial.sets, 3);
        let first_request = request("main", 1, None, b"first");
        let first = source.commit(&first_request).unwrap();
        assert_eq!(source.db.capture_count(), 2);
        assert!(source.db.last_capture().unwrap().sets >= 5);
        source.commit(&first_request).unwrap();
        assert_eq!(source.db.capture_count(), 2);
        source.create_branch("review", None).unwrap();
        assert_eq!(source.db.capture_count(), 3);
        let left_request = request("main", 2, Some(first.revision), b"model pair");
        let (left, right) = source
            .commit_pair(&left_request, |_| {
                Ok(request("review", 3, None, b"paired review"))
            })
            .unwrap();
        assert_eq!(source.db.capture_count(), 4);
        assert!(source.db.last_capture().unwrap().sets >= 10);
        assert_eq!(
            source
                .value(left.revision, crate::ElementId::from_bytes([2; 16]))
                .unwrap(),
            Some(b"model pair".to_vec())
        );
        assert_eq!(
            source
                .value(right.revision, crate::ElementId::from_bytes([3; 16]))
                .unwrap(),
            Some(b"paired review".to_vec())
        );
        let (replayed_left, replayed_right) = source
            .commit_pair(&left_request, |_| {
                Ok(request("review", 3, None, b"paired review"))
            })
            .unwrap();
        assert!(replayed_left.replayed && replayed_right.replayed);
        assert_eq!(source.db.capture_count(), 4);
        let mut target = Repository::create(temp.path().join("target"), project).unwrap();
        let owned = target
            .commit(&request("main", 9, None, b"owned model"))
            .unwrap();
        let before = target.db.capture_count();
        let incoming = [IncomingRef {
            alias: "received-proof".into(),
            head: Some(left.revision),
        }];
        let joined = target
            .intake_local_draft(&source, &incoming, None, MaintenanceLimits::default())
            .unwrap();
        assert!(joined.objects_inserted > 0 && joined.transactions_inserted > 0);
        assert_eq!(target.db.capture_count(), before + 1);
        assert!(target.db.last_capture().unwrap().sets > 0);
        assert_eq!(target.head("main").unwrap(), Some(owned.revision));
        assert_eq!(
            target
                .value(first.revision, crate::ElementId::from_bytes([1; 16]))
                .unwrap(),
            Some(b"first".to_vec())
        );
        assert_eq!(
            target
                .value(right.revision, crate::ElementId::from_bytes([3; 16]))
                .unwrap(),
            Some(b"paired review".to_vec())
        );
        let repeated = target
            .intake_local_draft(&source, &incoming, None, MaintenanceLimits::default())
            .unwrap();
        assert_eq!(repeated.objects_inserted, 0);
        assert_eq!(repeated.transactions_inserted, 0);
        assert_eq!(target.db.capture_count(), before + 1);
    }
}

#[cfg(test)]
mod budgeted_writer_tests {
    use super::*;
    use crate::{MaintenanceLimits, RebaseAuditLimits, rebase_writer_limits::WriterBudget};
    use std::time::Instant;

    #[test]
    fn shared_writer_quota_refuses_before_native_edits_and_allows_exact_retry() {
        let directory = tempfile::tempdir().unwrap();
        let repository = Repository::create(
            directory.path().join("repo"),
            ProjectId::from_bytes([73; 16]),
        )
        .unwrap();
        let request = CommitRequest {
            branch: "main".into(),
            transaction: TransactionId::from_bytes([74; 16]),
            expected_head: None,
            changes: vec![Change {
                element: ElementId::from_bytes([75; 16]),
                expected: None,
                value: Some(b"budgeted payload".to_vec()),
            }],
            message: "Budgeted guarded writer primitive".into(),
        };
        let fingerprint = repository.fingerprint(&request).unwrap();
        let limits = crate::MaintenanceLimits {
            rebase_audit: RebaseAuditLimits {
                max_immutable_fetches: 0,
                ..Default::default()
            },
            ..Default::default()
        };
        let budget = WriterBudget::new(limits, Instant::now()).unwrap();
        let write = repository.db.begin_write().unwrap();
        assert!(matches!(
            repository.draft_in_transaction_budgeted(
                &write,
                &request,
                fingerprint,
                &mut tree::EditBudget::default(),
                &budget
            ),
            Err(Error::Limit(_))
        ));
        drop(write);
        assert_eq!(repository.head("main").unwrap(), None);
        let budget = WriterBudget::new(MaintenanceLimits::default(), Instant::now()).unwrap();
        let write = repository.db.begin_write().unwrap();
        let receipt = repository
            .draft_in_transaction_budgeted(
                &write,
                &request,
                fingerprint,
                &mut tree::EditBudget::default(),
                &budget,
            )
            .unwrap();
        assert!(!receipt.replayed);
        let report = budget.finish().unwrap();
        assert!(report.immutable_fetches >= 5);
        assert!(report.row_work >= request.changes.len() as u64);
        assert!(report.delta_work > 0);
        write.commit().unwrap();
        let budget = WriterBudget::new(MaintenanceLimits::default(), Instant::now()).unwrap();
        let write = repository.db.begin_write().unwrap();
        let replay = repository
            .draft_in_transaction_budgeted(
                &write,
                &request,
                fingerprint,
                &mut tree::EditBudget::default(),
                &budget,
            )
            .unwrap();
        assert!(replay.replayed);
        assert_eq!(replay.revision, receipt.revision);
        assert!(budget.finish().unwrap().immutable_fetches > 0);
        drop(write);
        assert_eq!(repository.head("main").unwrap(), Some(receipt.revision));
    }
}
