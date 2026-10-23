// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Experimental local-draft sessions over the unchanged native projection v1.
//!
//! Opening performs one complete bounded baseline validation; prepared batches
//! then check declared record deltas and final native placement. This unsigned
//! profile provides no semantic identity or validation, editor feed/following,
//! authentication, shared admission, or automatic native codec conversion.
use super::{encoded, import_limits, load_snapshot, read_limits};
use crate::{AdapterLimits, Error, RecordKey, Result, check_element, msgpack};
use gitb_core::{
    Change, CommitRequest, ContentId, ProjectId, Receipt, Repository, RepositoryProfile,
    TransactionId,
};
use serde::Serialize;
use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
    mem::size_of,
    sync::{Arc, Mutex},
};

pub const PROJECTION: u32 = 1;
pub const NATIVE_VERSION: u32 = 2;

#[derive(Clone, Copy, Debug)]
pub struct SessionLimits {
    pub adapter: AdapterLimits,
    pub max_batch_changes: usize,
    /// Raw keys, replacements, branch and message of one declared batch.
    pub max_batch_bytes: usize,
    /// Encoded prior envelopes copied by point probes during preparation.
    pub max_preimage_bytes: usize,
    pub max_point_reads: usize,
    pub max_pending_batches: usize,
    /// Retained canonical payloads plus fixed request/summary metadata.
    /// Allocator slack, caller inputs, previews and caches are separate.
    pub max_pending_bytes: usize,
}
impl Default for SessionLimits {
    fn default() -> Self {
        Self {
            adapter: AdapterLimits::default(),
            max_batch_changes: 10_000,
            max_batch_bytes: 16 << 20,
            max_preimage_bytes: 32 << 20,
            max_point_reads: 30_000,
            max_pending_batches: 32,
            max_pending_bytes: 128 << 20,
        }
    }
}
#[derive(Debug)]
pub struct NativeRecordChange {
    pub key: RecordKey,
    /// Core BLOB commitment of the exact existing projected envelope.
    pub expected_record: Option<ContentId>,
    /// None deletes; Some(empty) retains a present empty native value.
    pub replacement: Option<Vec<u8>>,
}
#[derive(Debug)]
pub struct NativeBatch {
    pub projection: u32,
    pub native_version: u32,
    pub project: ProjectId,
    pub branch: String,
    pub expected_head: ContentId,
    pub transaction: TransactionId,
    pub message: String,
    pub changes: Vec<NativeRecordChange>,
}
#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
pub struct BaselineSummary {
    pub project: ProjectId,
    pub revision: ContentId,
    pub records: usize,
    /// Raw native key + value bytes, excluding the projection manifest.
    pub bytes: usize,
    /// Conservative maxima do not decrease after deleting a previous maximum.
    pub max_key_bytes_upper_bound: usize,
    pub max_record_bytes_upper_bound: usize,
}
#[derive(Clone, Copy, Debug, Default, Serialize, PartialEq, Eq)]
pub struct BatchWork {
    pub point_reads: usize,
    pub preimage_bytes: usize,
    pub replacement_bytes: usize,
}
#[derive(Clone, Copy, Debug, Default, Serialize, PartialEq, Eq)]
pub struct PendingUsage {
    pub batches: usize,
    pub bytes: usize,
}
#[derive(Debug, Serialize)]
pub struct BatchReceipt {
    pub receipt: Receipt,
    pub session_revision: ContentId,
    pub declared_records: usize,
    pub changed_records: usize,
    pub work: BatchWork,
}
pub struct RecordPreview {
    pub expected_record: ContentId,
    pub value: Vec<u8>,
}
impl std::fmt::Debug for RecordPreview {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RecordPreview")
            .field("expected_record", &self.expected_record)
            .field("value_bytes", &self.value.len())
            .finish()
    }
}

struct Association;
struct PendingLedger {
    usage: Mutex<PendingUsage>,
    max_batches: usize,
    max_bytes: usize,
}
struct PendingLease {
    ledger: Arc<PendingLedger>,
    bytes: usize,
}
impl PendingLedger {
    fn reserve(self: &Arc<Self>, bytes: usize) -> Result<PendingLease> {
        let mut usage = self
            .usage
            .lock()
            .map_err(|_| Error::Invalid("pending ledger poisoned"))?;
        let batches = add(usage.batches, 1, "pending batch count")?;
        let total = add(usage.bytes, bytes, "pending batch bytes")?;
        if batches > self.max_batches || total > self.max_bytes {
            return Err(Error::Limit("outstanding native batches"));
        }
        *usage = PendingUsage {
            batches,
            bytes: total,
        };
        Ok(PendingLease {
            ledger: Arc::clone(self),
            bytes,
        })
    }
}
impl Drop for PendingLease {
    fn drop(&mut self) {
        // The private ledger is never reset by the public API. Even poison must
        // not leak this reservation; future preparations still reject poison.
        let mut usage = self
            .ledger
            .usage
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        usage.batches = usage.batches.saturating_sub(1);
        usage.bytes = usage.bytes.saturating_sub(self.bytes);
    }
}

/// Opaque in-process operation: no Clone, Deserialize or public constructor.
/// Its RAII reservation remains charged across every borrowed retry.
pub struct PreparedNativeBatch {
    association: Arc<Association>,
    _lease: PendingLease,
    request: CommitRequest,
    base: BaselineSummary,
    next: BaselineSummary,
    work: BatchWork,
    changed_records: usize,
}
impl std::fmt::Debug for PreparedNativeBatch {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PreparedNativeBatch")
            .field("transaction", &self.request.transaction)
            .field("expected_head", &self.base.revision)
            .field("declared_records", &self.request.changes.len())
            .finish_non_exhaustive()
    }
}
impl PreparedNativeBatch {
    pub fn transaction(&self) -> TransactionId {
        self.request.transaction
    }
    pub fn expected_head(&self) -> ContentId {
        self.base.revision
    }
    pub fn declared_records(&self) -> usize {
        self.request.changes.len()
    }
    pub fn work(&self) -> BatchWork {
        self.work
    }
}

/// Borrows one selected repository handle; no generic accessor is exposed.
/// No native read transaction survives an individual method call.
pub struct NativeEditSession<'repo> {
    repository: &'repo mut Repository,
    branch: String,
    current: BaselineSummary,
    association: Arc<Association>,
    ledger: Arc<PendingLedger>,
    limits: SessionLimits,
    core_limits: gitb_core::Limits,
    invalidated: Cell<bool>,
}
struct PriorRecord {
    commitment: ContentId,
    envelope: Vec<u8>,
    prefix: usize,
}
impl PriorRecord {
    fn raw(&self) -> &[u8] {
        &self.envelope[self.prefix..]
    }
}
type PriorCache = BTreeMap<RecordKey, Option<PriorRecord>>;

fn add(left: usize, right: usize, label: &'static str) -> Result<usize> {
    left.checked_add(right).ok_or(Error::Limit(label))
}
fn fatal_core_error(error: &gitb_core::Error) -> bool {
    !matches!(
        error,
        gitb_core::Error::HeadChanged
            | gitb_core::Error::Precondition(_)
            | gitb_core::Error::TransactionReused
            | gitb_core::Error::Limit(_)
            | gitb_core::Error::LegacyStorageReadOnly
    )
}
fn validate_key(key: &RecordKey, limits: AdapterLimits) -> Result<()> {
    if key.key_len() > limits.max_key_bytes {
        return Err(Error::Limit("native key bytes"));
    }
    Ok(())
}
fn validate_replacement(
    key: &RecordKey,
    value: Option<&[u8]>,
    limits: AdapterLimits,
) -> Result<()> {
    validate_key(key, limits)?;
    if value.is_some_and(|bytes| bytes.len() > limits.max_record_bytes) {
        return Err(Error::Limit("native record bytes"));
    }
    match (key, value) {
        (RecordKey::Meta(name), Some(value)) if name == "format" => {
            if value != b"bimopen" {
                return Err(Error::Invalid("native format marker"));
            }
        }
        (RecordKey::Meta(name), Some(value)) if name == "version" => {
            if value != NATIVE_VERSION.to_le_bytes() {
                return Err(Error::Invalid("incremental native codec change"));
            }
        }
        (RecordKey::Meta(name), Some(value)) if name == "header" || name == "journal_header" => {
            msgpack::validate_map(value)?
        }
        (RecordKey::Meta(name), None)
            if matches!(name.as_str(), "format" | "version" | "header") =>
        {
            return Err(Error::Invalid("delete mandatory native metadata"));
        }
        (RecordKey::Element(id) | RecordKey::Type(id) | RecordKey::View(id), Some(value)) => {
            check_element(value, *id)?;
        }
        (RecordKey::Journal(id), Some(value)) if !value.is_empty() => {
            check_element(value, *id)?;
        }
        _ => {}
    }
    Ok(())
}
fn core_limits(limits: SessionLimits) -> Result<gitb_core::Limits> {
    // Use the existing adapter cap for one projected envelope. The whole-batch
    // allowance includes projection framing without widening raw input quotas.
    let existing = import_limits(limits.adapter)?;
    let overhead = limits
        .max_batch_changes
        .checked_mul(10)
        .ok_or(Error::Limit("native batch framing"))?;
    Ok(gitb_core::Limits {
        max_changes: limits.max_batch_changes,
        max_value_bytes: existing.max_value_bytes,
        max_commit_bytes: add(limits.max_batch_bytes, overhead, "native batch framing")?,
        max_message_bytes: 4096,
    })
}

impl<'repo> NativeEditSession<'repo> {
    /// Full bounded baseline validation happens once here. Historical baselines
    /// are permitted for exact retry; their current branch head may be newer.
    pub fn open(
        repository: &'repo mut Repository,
        branch: String,
        revision: ContentId,
        limits: SessionLimits,
    ) -> Result<Self> {
        repository.check_storage_health()?;
        if repository.profile()? != RepositoryProfile::LocalDraft {
            return Err(Error::Invalid(
                "native sessions require local draft profile",
            ));
        }
        repository.head(&branch)?;
        if limits.max_batch_changes == 0
            || limits.max_batch_bytes == 0
            || limits.max_point_reads == 0
        {
            return Err(Error::Invalid("zero native session work limit"));
        }
        let snapshot = load_snapshot(repository, revision, limits.adapter)?;
        let mut current = BaselineSummary {
            project: repository.project(),
            revision,
            records: snapshot.records.len(),
            bytes: 0,
            max_key_bytes_upper_bound: 0,
            max_record_bytes_upper_bound: 0,
        };
        for (key, value) in &snapshot.records {
            current.bytes = add(
                current.bytes,
                add(key.key_len(), value.len(), "native baseline bytes")?,
                "native baseline bytes",
            )?;
            current.max_key_bytes_upper_bound =
                current.max_key_bytes_upper_bound.max(key.key_len());
            current.max_record_bytes_upper_bound =
                current.max_record_bytes_upper_bound.max(value.len());
        }
        drop(snapshot);
        let core_limits = core_limits(limits)?;
        repository.set_limits(core_limits)?;
        Ok(Self {
            repository,
            branch,
            current,
            association: Arc::new(Association),
            ledger: Arc::new(PendingLedger {
                usage: Mutex::new(PendingUsage::default()),
                max_batches: limits.max_pending_batches,
                max_bytes: limits.max_pending_bytes,
            }),
            limits,
            core_limits,
            invalidated: Cell::new(false),
        })
    }
    /// Last successfully validated cached revision, not the current branch head
    /// or a freshness/health check. This report remains available after session
    /// invalidation; copying its public fields cannot mint a valid baseline.
    pub fn baseline(&self) -> BaselineSummary {
        self.current
    }
    pub fn pending(&self) -> Result<PendingUsage> {
        self.ledger
            .usage
            .lock()
            .map(|usage| *usage)
            .map_err(|_| Error::Invalid("pending ledger poisoned"))
    }
    fn ready(&self) -> Result<()> {
        if let Err(error) = self.repository.check_storage_health() {
            self.invalidated.set(true);
            return Err(error.into());
        }
        if self.invalidated.get() {
            return Err(Error::Invalid("native session requires verified reopening"));
        }
        Ok(())
    }
    fn read_prior(
        &self,
        revision: ContentId,
        key: &RecordKey,
        max_bytes: usize,
    ) -> Result<Option<PriorRecord>> {
        validate_key(key, self.limits.adapter)?;
        let (id, prefix) = encoded(key, &[])?;
        let result = self.repository.value_bounded(revision, id, max_bytes);
        let envelope = match result {
            Ok(None) => return Ok(None),
            Ok(Some(value)) => value,
            Err(error) => {
                if fatal_core_error(&error) {
                    self.invalidated.set(true);
                }
                return Err(error.into());
            }
        };
        if !envelope.starts_with(&prefix) {
            // The requested NEW native key may collide with a different
            // valid baseline key. Reject this operation; prefix mismatch alone
            // does not prove corruption of the previously validated baseline.
            return Err(Error::Invalid(
                "projected native key collision or foreign envelope",
            ));
        }
        Ok(Some(PriorRecord {
            commitment: Repository::blob_id(&envelope),
            prefix: prefix.len(),
            envelope,
        }))
    }
    /// Bounded owned raw bytes plus the exact core preimage commitment. Output
    /// allocations belong to the caller, not the outstanding-operation ledger.
    pub fn read_record(&self, key: &RecordKey, max_bytes: usize) -> Result<Option<RecordPreview>> {
        self.ready()?;
        validate_key(key, self.limits.adapter)?;
        let prefix = encoded(key, &[])?.1.len();
        let cap = add(
            prefix,
            max_bytes.min(self.limits.adapter.max_record_bytes),
            "native preview bytes",
        )?;
        self.read_prior(self.current.revision, key, cap)?
            .map(|record| {
                Ok(RecordPreview {
                    expected_record: record.commitment,
                    value: record.raw().to_vec(),
                })
            })
            .transpose()
    }
    fn cached<'cache>(
        &self,
        cache: &'cache mut PriorCache,
        key: &RecordKey,
        work: &mut BatchWork,
    ) -> Result<&'cache Option<PriorRecord>> {
        if !cache.contains_key(key) {
            if work.point_reads >= self.limits.max_point_reads {
                return Err(Error::Limit("native point reads"));
            }
            work.point_reads += 1;
            let remaining = self
                .limits
                .max_preimage_bytes
                .saturating_sub(work.preimage_bytes);
            let cap = remaining.min(read_limits(self.limits.adapter)?.max_value_bytes);
            let record = self.read_prior(self.current.revision, key, cap)?;
            if let Some(record) = &record {
                work.preimage_bytes = add(
                    work.preimage_bytes,
                    record.envelope.len(),
                    "native preimage bytes",
                )?;
            }
            cache.insert(key.clone(), record);
        }
        Ok(cache.get(key).expect("inserted prior lookup"))
    }
    pub fn prepare(&self, batch: NativeBatch) -> Result<PreparedNativeBatch> {
        self.ready()?;
        if batch.projection != PROJECTION
            || batch.native_version != NATIVE_VERSION
            || batch.project != self.current.project
            || batch.branch != self.branch
            || batch.expected_head != self.current.revision
        {
            return Err(Error::Invalid("native batch baseline/profile context"));
        }
        if batch.changes.is_empty() {
            return Err(Error::Invalid("empty native batch"));
        }
        if batch.changes.len() > self.limits.max_batch_changes {
            return Err(Error::Limit("native batch changes"));
        }
        if batch.message.len() > 4096 {
            return Err(Error::Limit("native batch message"));
        }
        // Cheap complete preflight BEFORE parsing any replacement, copying a
        // key, encoding an envelope or reserving a staging collection.
        let mut input_bytes = add(
            batch.branch.len(),
            batch.message.len(),
            "native batch bytes",
        )?;
        let mut reservation = add(
            size_of::<PreparedNativeBatch>(),
            input_bytes,
            "prepared bytes",
        )?;
        if input_bytes > self.limits.max_batch_bytes {
            return Err(Error::Limit("native batch bytes"));
        }
        for change in &batch.changes {
            validate_key(&change.key, self.limits.adapter)?;
            input_bytes = add(input_bytes, change.key.key_len(), "native batch bytes")?;
            reservation = add(reservation, size_of::<Change>(), "prepared bytes")?;
            if let Some(value) = &change.replacement {
                if value.len() > self.limits.adapter.max_record_bytes {
                    return Err(Error::Limit("native record bytes"));
                }
                input_bytes = add(input_bytes, value.len(), "native batch bytes")?;
                let framing = super::RECORD.len() + 4 + 1;
                let envelope = add(
                    add(change.key.key_len(), framing, "prepared bytes")?,
                    value.len(),
                    "prepared bytes",
                )?;
                reservation = add(reservation, envelope, "prepared bytes")?;
            }
            if input_bytes > self.limits.max_batch_bytes {
                return Err(Error::Limit("native batch bytes"));
            }
        }
        let lease = self.ledger.reserve(reservation)?;
        let mut keys = BTreeMap::new();
        let mut projected = BTreeSet::new();
        let mut touched = BTreeSet::new();
        for (position, change) in batch.changes.iter().enumerate() {
            validate_replacement(
                &change.key,
                change.replacement.as_deref(),
                self.limits.adapter,
            )?;
            if keys.insert(change.key.clone(), position).is_some() {
                return Err(Error::Invalid("duplicate native batch key"));
            }
            let (id, _) = encoded(&change.key, &[])?;
            if !projected.insert(id) {
                return Err(Error::Invalid("native projection identity collision"));
            }
            if let RecordKey::Element(id) | RecordKey::Type(id) | RecordKey::View(id) = change.key {
                touched.insert(id);
            }
        }
        let mut cache = PriorCache::new();
        let mut work = BatchWork::default();
        let mut next = self.current;
        let mut request_changes = Vec::with_capacity(batch.changes.len());
        let mut changed_records = 0usize;
        for change in &batch.changes {
            let prior = self.cached(&mut cache, &change.key, &mut work)?;
            if prior.as_ref().map(|record| record.commitment) != change.expected_record {
                return Err(gitb_core::Error::Precondition("native record preimage".into()).into());
            }
            if let Some(prior) = prior {
                next.records = next
                    .records
                    .checked_sub(1)
                    .ok_or(Error::Invalid("baseline count underflow"))?;
                let old_bytes = add(
                    change.key.key_len(),
                    prior.raw().len(),
                    "native total bytes",
                )?;
                next.bytes = next
                    .bytes
                    .checked_sub(old_bytes)
                    .ok_or(Error::Invalid("baseline byte underflow"))?;
            }
            let (element, value) = if let Some(value) = &change.replacement {
                next.records = add(next.records, 1, "native record count")?;
                next.bytes = add(
                    next.bytes,
                    add(change.key.key_len(), value.len(), "native total bytes")?,
                    "native total bytes",
                )?;
                next.max_key_bytes_upper_bound =
                    next.max_key_bytes_upper_bound.max(change.key.key_len());
                next.max_record_bytes_upper_bound =
                    next.max_record_bytes_upper_bound.max(value.len());
                work.replacement_bytes = add(
                    work.replacement_bytes,
                    value.len(),
                    "native replacement bytes",
                )?;
                let (id, value) = encoded(&change.key, value)?;
                (id, Some(value))
            } else {
                (encoded(&change.key, &[])?.0, None)
            };
            if prior.as_ref().map(|record| record.envelope.as_slice()) != value.as_deref() {
                changed_records += 1;
            }
            request_changes.push(Change {
                element,
                expected: change.expected_record,
                value,
            });
        }
        if next.records > self.limits.adapter.max_records
            || next.bytes > self.limits.adapter.max_total_bytes
        {
            return Err(Error::Limit("final native snapshot totals"));
        }
        // Check the final overlay, not temporary order-dependent placements.
        for id in touched {
            let mut present = 0;
            for key in [
                RecordKey::Element(id),
                RecordKey::Type(id),
                RecordKey::View(id),
            ] {
                let exists = if let Some(position) = keys.get(&key) {
                    batch.changes[*position].replacement.is_some()
                } else {
                    self.cached(&mut cache, &key, &mut work)?.is_some()
                };
                if exists {
                    present += 1;
                }
            }
            if present > 1 {
                return Err(Error::Invalid("duplicate final native element identity"));
            }
        }
        request_changes.sort_unstable_by_key(|change| change.element);
        let request = CommitRequest {
            branch: batch.branch.into_boxed_str().into_string(),
            transaction: batch.transaction,
            expected_head: Some(batch.expected_head),
            changes: request_changes,
            message: batch.message.into_boxed_str().into_string(),
        };
        // Same canonical profile-1 request encoder and limits as the writer.
        gitb_core::draft::request_bytes(self.current.project, &request, self.core_limits)?;
        Ok(PreparedNativeBatch {
            association: Arc::clone(&self.association),
            _lease: lease,
            request,
            base: self.current,
            next,
            work,
            changed_records,
        })
    }
    pub fn commit(&mut self, prepared: &PreparedNativeBatch) -> Result<BatchReceipt> {
        self.ready()?;
        if !Arc::ptr_eq(&self.association, &prepared.association) {
            return Err(Error::Invalid(
                "prepared operation belongs to another native session",
            ));
        }
        // Exact retained success is checked BEFORE a current-cursor/head guard.
        let retained = match self.repository.retained_draft_receipt(&prepared.request) {
            Ok(receipt) => receipt,
            Err(error) => {
                if fatal_core_error(&error) {
                    self.invalidated.set(true);
                }
                return Err(error.into());
            }
        };
        if let Some(receipt) = retained {
            if let Err(error) = self.repository.verify_draft_revision(
                receipt.revision,
                &prepared.request,
                self.core_limits,
            ) {
                self.invalidated.set(true);
                return Err(error.into());
            }
            return Ok(BatchReceipt {
                receipt,
                session_revision: self.current.revision,
                declared_records: prepared.request.changes.len(),
                changed_records: prepared.changed_records,
                work: prepared.work,
            });
        }
        if prepared.base != self.current {
            return Err(gitb_core::Error::HeadChanged.into());
        }
        let receipt = match self.repository.commit(&prepared.request) {
            Ok(receipt) => receipt,
            Err(error) => {
                if fatal_core_error(&error) {
                    self.invalidated.set(true);
                }
                return Err(error.into());
            }
        };
        // A concurrent exact retention between lookup and writer may return a
        // replay. It applied no new state but needs exact transition checking.
        if receipt.replayed
            && let Err(error) = self.repository.verify_draft_revision(
                receipt.revision,
                &prepared.request,
                self.core_limits,
            )
        {
            self.invalidated.set(true);
            return Err(error.into());
        }
        // No fallible post-commit I/O or allocation on NEW success: core success acknowledges
        // this exact prechecked request. A replay must never rewind the cursor.
        if !receipt.replayed {
            self.current = prepared.next;
            self.current.revision = receipt.revision;
        }
        Ok(BatchReceipt {
            receipt,
            session_revision: self.current.revision,
            declared_records: prepared.request.changes.len(),
            changed_records: prepared.changed_records,
            work: prepared.work,
        })
    }
}
