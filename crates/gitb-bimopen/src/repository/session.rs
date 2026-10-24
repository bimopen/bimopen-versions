// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Experimental local-draft sessions over the unchanged native projection v1.
//!
//! Opening performs one complete bounded baseline validation; prepared batches
//! then check declared record deltas and final native placement. This unsigned
//! profile provides no semantic identity or validation, editor feed/following,
//! authentication, shared admission, or automatic native codec conversion.
pub mod comparison;
pub mod indexed;
pub mod integration;
pub mod journal;
pub(crate) mod rebase_index;

#[cfg(test)]
mod journal_pair_tests;
#[cfg(test)]
mod opening_tests;
#[cfg(test)]
mod receipt_tests;

#[cfg(test)]
use super::validate_snapshot;
use super::{ValidatedRevision, encoded, import_limits, read_limits, visit_snapshot};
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
pub(crate) struct PendingLease {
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

/// Private observations bound to the session's actual current revision. Native
/// baselines include a manifest, so Unknown is distinct from an empty-tree depth.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DepthEvidence {
    ObservedExact(usize),
    PreservedUpperBound(usize),
    // No active baseline currently originates without a bound: complete open
    // observes it and every fresh checked writer ACK preserves a bound. This
    // seam proves refusal for a future unproven internal origin in unit tests.
    #[cfg(test)]
    Unknown,
}
impl DepthEvidence {
    fn bound(self) -> Option<usize> {
        match self {
            Self::ObservedExact(depth) | Self::PreservedUpperBound(depth) => Some(depth),
            #[cfg(test)]
            Self::Unknown => None,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShapeEffect {
    PreserveDepth,
    DeriveWriterBound,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RevisionEvidence {
    revision: ContentId,
    /// Populated by complete validation or a completed private native delta
    /// proof for this exact immutable revision.
    /// A fresh ACK clears it: current core Receipt does not contain the new root.
    root: Option<ContentId>,
    depth: DepthEvidence,
    clean: crate::validation::CleanState,
}
impl RevisionEvidence {
    fn advance(&mut self, revision: ContentId, effect: ShapeEffect) {
        let _old_root = self.root.take();
        self.revision = revision;
        if matches!(effect, ShapeEffect::DeriveWriterBound) {
            // This is derived only after a genuinely fresh guarded ACK of a
            // checked request against this exact valid private baseline. The
            // writer preserves MAX_DEPTH; the actual new root stays unobserved.
            self.depth = DepthEvidence::PreservedUpperBound(gitb_core::tree::MAX_DEPTH);
        }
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
    next_clean: crate::validation::CleanState,
    shape_effect: ShapeEffect,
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
    repository: &'repo Repository,
    capabilities: gitb_core::LocalDraftCapabilities,
    branch: String,
    current: BaselineSummary,
    evidence: RevisionEvidence,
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
fn core_limits(limits: SessionLimits, configured: gitb_core::Limits) -> Result<gitb_core::Limits> {
    // Use the existing adapter cap for one projected envelope. The whole-batch
    // allowance includes projection framing without widening raw input quotas.
    // Existing handle configuration remains unchanged and can further restrict
    // admission; the live shared borrow prevents mutable reconfiguration.
    let existing = import_limits(limits.adapter)?;
    let overhead = limits
        .max_batch_changes
        .checked_mul(10)
        .ok_or(Error::Limit("native batch framing"))?;
    Ok(gitb_core::Limits {
        max_changes: limits.max_batch_changes.min(configured.max_changes),
        max_value_bytes: existing.max_value_bytes.min(configured.max_value_bytes),
        max_commit_bytes: add(limits.max_batch_bytes, overhead, "native batch framing")?
            .min(configured.max_commit_bytes),
        max_message_bytes: 4096.min(configured.max_message_bytes),
    })
}

/// A private opening owner may retain bounded derived facts from the same
/// complete native walk. Its observations are provisional. Fallible owner work
/// must retain its first error and stop admitting further facts until `finish`,
/// so native validation and capability checks retain their established priority.
trait OpenObserver {
    type Output;
    fn observe(&mut self, key: &RecordKey, raw: &[u8]);
    fn finish(self, validated: &ValidatedRevision) -> Result<Self::Output>;
}
impl OpenObserver for () {
    type Output = ();
    fn observe(&mut self, _: &RecordKey, _: &[u8]) {}
    fn finish(self, _: &ValidatedRevision) -> Result<Self::Output> {
        Ok(())
    }
}

impl<'repo> NativeEditSession<'repo> {
    /// Full bounded baseline validation happens once here. Historical baselines
    /// are permitted for exact retry; their current branch head may be newer.
    /// Shared repository ownership permits explicit external publication and
    /// multiple sessions. Existing writer limits are intersected, never widened.
    /// A storage-profile upgrade retires the session; fresh writes also guard
    /// LocalDraft atomically inside the core writer transaction.
    pub fn open(
        repository: &'repo Repository,
        branch: String,
        revision: ContentId,
        limits: SessionLimits,
    ) -> Result<Self> {
        Self::open_with_capture_observer(repository, branch, revision, limits, || Ok(()))
    }
    // The production observer is empty. This private seam makes capture/walk
    // ordering deterministic in tests, without exposing a host callback API.
    fn open_with_capture_observer(
        repository: &'repo Repository,
        branch: String,
        revision: ContentId,
        limits: SessionLimits,
        after_capture: impl FnOnce() -> Result<()>,
    ) -> Result<Self> {
        Self::open_observed(repository, branch, revision, limits, after_capture, || ())
            .map(|(session, ())| session)
    }
    /// Complete native evidence and any derived owner are published together.
    /// Raw slices borrow only the current pinned traversal callback. No public
    /// summary, host callback or externally constructed validation proof enters.
    fn open_observed<O: OpenObserver>(
        repository: &'repo Repository,
        branch: String,
        revision: ContentId,
        limits: SessionLimits,
        after_capture: impl FnOnce() -> Result<()>,
        observer_factory: impl FnOnce() -> O,
    ) -> Result<(Self, O::Output)> {
        repository.check_storage_health()?;
        if repository.profile()? != RepositoryProfile::LocalDraft {
            return Err(Error::Invalid(
                "native sessions require local draft profile",
            ));
        }
        let capabilities = repository.local_draft_capabilities()?;
        repository.head(&branch)?;
        if limits.max_batch_changes == 0
            || limits.max_batch_bytes == 0
            || limits.max_point_reads == 0
        {
            return Err(Error::Invalid("zero native session work limit"));
        }
        after_capture()?;
        let mut observer = observer_factory();
        let validated = visit_snapshot(repository, revision, limits.adapter, |key, raw| {
            observer.observe(&key, raw);
            Ok(())
        })?;
        repository.check_local_draft_capabilities(capabilities)?;
        let counts = validated.counts;
        let current = BaselineSummary {
            project: validated.project,
            revision: validated.revision,
            records: counts.records,
            bytes: counts.bytes,
            max_key_bytes_upper_bound: counts.max_key_bytes,
            max_record_bytes_upper_bound: counts.max_record_bytes,
        };
        let core_limits = core_limits(limits, repository.draft_limits())?;
        // Preserve the indexed owner's former ready/clean gate after complete
        // native validation and writer-limit intersection, before owner errors.
        repository.check_local_draft_capabilities(capabilities)?;
        let observed = observer.finish(&validated)?;
        // Sorting/building derived facts can take time. Recheck the exact
        // captured format and health before either completed owner escapes.
        repository.check_local_draft_capabilities(capabilities)?;
        Ok((
            Self {
                repository,
                capabilities,
                branch,
                current,
                evidence: RevisionEvidence {
                    revision: validated.revision,
                    root: Some(validated.root),
                    depth: DepthEvidence::ObservedExact(validated.max_depth),
                    clean: counts.clean,
                },
                association: Arc::new(Association),
                ledger: Arc::new(PendingLedger {
                    usage: Mutex::new(PendingUsage::default()),
                    max_batches: limits.max_pending_batches,
                    max_bytes: limits.max_pending_bytes,
                }),
                limits,
                core_limits,
                invalidated: Cell::new(false),
            },
            observed,
        ))
    }
    /// Last successfully validated cached revision, not the current branch head
    /// or a freshness/health check. This report remains available after session
    /// invalidation; copying its public fields cannot mint a valid baseline.
    pub fn baseline(&self) -> BaselineSummary {
        self.current
    }
    /// Format expectation only; private model/session evidence remains separate.
    pub(crate) fn capabilities(&self) -> gitb_core::LocalDraftCapabilities {
        self.capabilities
    }
    /// Rebase-owned bytes participate in the same per-session outstanding
    /// count/byte ledger as native batches, comparisons and candidate leases.
    pub(crate) fn reserve_rebase_bytes(&self, bytes: usize) -> Result<PendingLease> {
        self.ready()?;
        self.ledger.reserve(bytes)
    }
    pub(crate) fn check_rebase_ready(&self) -> Result<()> {
        self.ready()?;
        if !self.evidence.clean.is_clean() {
            return Err(Error::Invalid(
                "native rebase requires clean saved snapshots",
            ));
        }
        Ok(())
    }
    /// Explicitly revalidate a historical original parent without escaping this
    /// facade's shared outstanding-operation limits or captured exact format.
    /// This is a complete cold baseline scan, not a delta-only historical retry.
    pub(crate) fn open_rebase_history(
        &self,
        revision: ContentId,
    ) -> Result<NativeEditSession<'repo>> {
        self.check_rebase_ready()?;
        let mut historical =
            Self::open(self.repository, self.branch.clone(), revision, self.limits)?;
        self.check_rebase_ready()?;
        historical.capabilities = self.capabilities;
        historical.ledger = Arc::clone(&self.ledger);
        historical.check_rebase_ready()?;
        Ok(historical)
    }
    pub(crate) fn retire_rebase(&self) {
        self.invalidated.set(true);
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
        match self.repository.profile() {
            Ok(RepositoryProfile::LocalDraft) => {}
            Ok(_) => {
                self.invalidated.set(true);
                return Err(Error::Invalid(
                    "native session profile changed; reopening required",
                ));
            }
            Err(error) => {
                self.invalidated.set(true);
                return Err(error.into());
            }
        }
        if let Err(error) = self
            .repository
            .check_local_draft_capabilities(self.capabilities)
        {
            self.invalidated.set(true);
            return Err(error.into());
        }
        if self.evidence.revision != self.current.revision
            || self
                .evidence
                .depth
                .bound()
                .is_some_and(|depth| depth > gitb_core::tree::MAX_DEPTH)
        {
            self.invalidated.set(true);
            return Err(Error::Invalid("native session evidence context mismatch"));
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
        self.prepare_observed(batch, |_| Ok(()))
            .map(|(prepared, ())| prepared)
    }
    /// Only private owners can inspect the original raw delta after all native
    /// admission checks have succeeded. Borrowed deletion keys cannot be
    /// reconstructed from their one-way projected identifiers afterward.
    fn prepare_observed<T>(
        &self,
        batch: NativeBatch,
        observe: impl FnOnce(&[NativeRecordChange]) -> Result<T>,
    ) -> Result<(PreparedNativeBatch, T)> {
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
        let mut next_clean = self.evidence.clean;
        let mut request_changes = Vec::with_capacity(batch.changes.len());
        let mut changed_records = 0usize;
        let mut shape_effect = ShapeEffect::PreserveDepth;
        for change in &batch.changes {
            let prior = self.cached(&mut cache, &change.key, &mut work)?;
            if prior.as_ref().map(|record| record.commitment) != change.expected_record {
                return Err(gitb_core::Error::Precondition("native record preimage".into()).into());
            }
            next_clean.transition(&change.key, prior.is_some(), change.replacement.is_some())?;
            // The prior was actually read and its exact caller precondition
            // checked above. Public Some expectations alone are not evidence.
            if prior.is_some() != change.replacement.is_some() {
                shape_effect = ShapeEffect::DeriveWriterBound;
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
        let prepared = PreparedNativeBatch {
            association: Arc::clone(&self.association),
            _lease: lease,
            request,
            base: self.current,
            next,
            next_clean,
            shape_effect,
            work,
            changed_records,
        };
        let observed = observe(&batch.changes)?;
        Ok((prepared, observed))
    }
    /// Look up an exact completed batch without publishing a missing operation.
    /// The batch must belong to this in-process session; reopening requires
    /// preparing its original input at the original immutable base again.
    /// Current branch heads and the cached cursor do not constrain a retained
    /// result, and neither cursor nor evidence is advanced by this method.
    ///
    /// A matching receipt is independently checked against the exact request,
    /// preconditions and reconstructed result. Untouched inherited closure is
    /// covered by the privately validated baseline, not rescanned here. Both a
    /// hit and a miss finish with a health/full-format check. Returned work is
    /// the original batch preparation work, not total lookup/replay work.
    pub fn retained_receipt(&self, prepared: &PreparedNativeBatch) -> Result<Option<BatchReceipt>> {
        self.ready()?;
        if !Arc::ptr_eq(&self.association, &prepared.association) {
            return Err(Error::Invalid(
                "prepared operation belongs to another native session",
            ));
        }
        let retained = match self
            .repository
            .retained_draft_receipt_capabilities(&prepared.request, self.capabilities)
        {
            Ok(receipt) => receipt,
            Err(error) => {
                if fatal_core_error(&error) {
                    self.invalidated.set(true);
                }
                return Err(error.into());
            }
        };
        let result = if let Some(receipt) = retained {
            if let Err(error) = self.repository.verify_draft_revision(
                receipt.revision,
                &prepared.request,
                self.core_limits,
            ) {
                self.invalidated.set(true);
                return Err(error.into());
            }
            Some(BatchReceipt {
                receipt,
                session_revision: self.current.revision,
                declared_records: prepared.request.changes.len(),
                changed_records: prepared.changed_records,
                work: prepared.work,
            })
        } else {
            None
        };
        self.ready()?;
        Ok(result)
    }
    /// Verify an already retained model and its exact journal outcome without
    /// publishing a missing operation. Both transitions are checked against
    /// private preparation; two historical receipts do not prove pair origin.
    /// Neither the native cursor nor derived evidence is advanced by this read.
    /// A model-only result is refused rather than silently completing a pair.
    pub fn retained_journal_receipt(
        &self,
        prepared: &PreparedNativeBatch,
        journal: &journal::PreparedJournal,
        intent: &journal::VerifiedJournalIntent,
    ) -> Result<Option<journal::JournaledBatchReceipt>> {
        self.ready()?;
        journal::validate_binding(self, prepared, journal, intent)?;
        let Some(model) = self.retained_receipt(prepared)? else {
            // A miss is an observation, never a transaction reservation or a
            // cancellation grant. The guarded pair handles any later race.
            self.ready()?;
            return Ok(None);
        };
        let completion = journal::completion_request(journal, intent, model.receipt.revision)?;
        let retained = match self
            .repository
            .retained_draft_receipt_capabilities(&completion, self.capabilities)
        {
            Ok(receipt) => receipt,
            Err(error) => {
                if fatal_core_error(&error) {
                    self.invalidated.set(true);
                }
                return Err(error.into());
            }
        };
        let Some(recorded) = retained else {
            self.ready()?;
            return Err(Error::Invalid(
                "native model retained without its exact journal outcome",
            ));
        };
        if let Err(error) = self.repository.verify_draft_revision(
            recorded.revision,
            &completion,
            self.repository.draft_limits(),
        ) {
            self.invalidated.set(true);
            return Err(error.into());
        }
        self.ready()?;
        Ok(Some(journal::JournaledBatchReceipt {
            model,
            journal: recorded,
            intent_revision: intent.intent_revision(),
            consumer: intent.consumer(),
            generation: intent.generation(),
        }))
    }
    /// Publish the privately prepared native operation and exact journal
    /// outcome in one capability-guarded local transaction. Historical success
    /// verifies both facts and preserves the current cursor. Fresh success
    /// advances private native evidence only after the genuine paired ACK.
    pub fn commit_with_journal(
        &mut self,
        prepared: &PreparedNativeBatch,
        journal: &journal::PreparedJournal,
        intent: &journal::VerifiedJournalIntent,
    ) -> Result<journal::JournaledBatchReceipt> {
        self.commit_with_journal_observed(prepared, journal, intent, || Ok(()))
    }
    /// Derived owners check already-staged patch availability only on a fresh
    /// path. The callback cannot replace the private model or journal request.
    fn commit_with_journal_observed(
        &mut self,
        prepared: &PreparedNativeBatch,
        journal: &journal::PreparedJournal,
        intent: &journal::VerifiedJournalIntent,
        before_fresh: impl FnOnce() -> Result<()>,
    ) -> Result<journal::JournaledBatchReceipt> {
        // A consumed derived patch or a later cursor must not hide an exact
        // historical outcome. A model-only hit is an error, not a fresh path.
        if let Some(receipt) = self.retained_journal_receipt(prepared, journal, intent)? {
            return Ok(receipt);
        }
        if prepared.base != self.current {
            return Err(gitb_core::Error::HeadChanged.into());
        }
        // Both request containers and their payloads are covered by the
        // journal's shared pending reservation before either can allocate.
        // Inside the writer only the fixed final CID slot is overwritten.
        let placeholder = ContentId::from_bytes([0; 32]);
        let mut completion = journal::completion_request(journal, intent, placeholder)?;
        let mut verification = journal::completion_request(journal, intent, placeholder)?;
        let intent_revision = intent.intent_revision();
        let consumer = intent.consumer();
        let generation = intent.generation();
        before_fresh()?;
        let (model, recorded) = match self.repository.commit_pair_in_local_draft_capabilities(
            &prepared.request,
            self.capabilities,
            move |revision| {
                journal::stamp_model(&mut completion, revision);
                Ok(completion)
            },
        ) {
            Ok(receipts) => receipts,
            Err(error) => {
                if fatal_core_error(&error) {
                    self.invalidated.set(true);
                }
                return Err(error.into());
            }
        };
        if model.replayed {
            // Another writer may have retained both exact requests after our
            // miss. The core applied no new state, so fallible proof checks are
            // safe here and cannot turn a fresh ACK into an apparent failure.
            if let Err(error) = self.repository.verify_draft_revision(
                model.revision,
                &prepared.request,
                self.core_limits,
            ) {
                self.invalidated.set(true);
                return Err(error.into());
            }
            journal::stamp_model(&mut verification, model.revision);
            if let Err(error) = self.repository.verify_draft_revision(
                recorded.revision,
                &verification,
                self.repository.draft_limits(),
            ) {
                self.invalidated.set(true);
                return Err(error.into());
            }
            self.ready()?;
        } else {
            // Core guarantees both fresh or both historical. Nothing below a
            // fresh durable ACK reads storage, allocates, or performs a guard.
            self.current = prepared.next;
            self.current.revision = model.revision;
            self.evidence.advance(model.revision, prepared.shape_effect);
            self.evidence.clean = prepared.next_clean;
        }
        Ok(journal::JournaledBatchReceipt {
            model: BatchReceipt {
                receipt: model,
                session_revision: self.current.revision,
                declared_records: prepared.request.changes.len(),
                changed_records: prepared.changed_records,
                work: prepared.work,
            },
            journal: recorded,
            intent_revision,
            consumer,
            generation,
        })
    }
    pub fn commit(&mut self, prepared: &PreparedNativeBatch) -> Result<BatchReceipt> {
        self.commit_observed(prepared, || Ok(()))
    }
    /// Private owners may require already-staged derived state before a fresh
    /// writer call. Exact retained success and transition verification precede
    /// this callback, so consumption of derived state cannot hide an old ACK.
    fn commit_observed(
        &mut self,
        prepared: &PreparedNativeBatch,
        before_fresh: impl FnOnce() -> Result<()>,
    ) -> Result<BatchReceipt> {
        // Exact retained success is checked BEFORE a current-cursor/head guard
        // or the private fresh-write callback. A miss leaves publication to
        // the guarded fresh path below; the lookup itself performs no write.
        if let Some(receipt) = self.retained_receipt(prepared)? {
            return Ok(receipt);
        }
        if prepared.base != self.current {
            return Err(gitb_core::Error::HeadChanged.into());
        }
        before_fresh()?;
        let receipt = match self
            .repository
            .commit_in_local_draft_capabilities(&prepared.request, self.capabilities)
        {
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
            self.evidence
                .advance(receipt.revision, prepared.shape_effect);
            self.evidence.clean = prepared.next_clean;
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

#[cfg(test)]
mod depth_evidence_tests {
    use super::*;
    use crate::{
        NativeSnapshot,
        repository::{ImportRequest, import_snapshot, load_snapshot},
    };

    fn element(id: u8, marker: u8) -> Vec<u8> {
        vec![1, 0x82, 0xa2, b'i', b'd', id, 0xa1, b'x', marker]
    }
    fn snapshot() -> NativeSnapshot {
        NativeSnapshot {
            records: [
                (RecordKey::Meta("format".into()), b"bimopen".to_vec()),
                (
                    RecordKey::Meta("version".into()),
                    2u32.to_le_bytes().to_vec(),
                ),
                (RecordKey::Meta("header".into()), vec![0x80]),
                (RecordKey::Meta("extension".into()), vec![0, 255]),
                (RecordKey::Element(7), element(7, 1)),
                (RecordKey::Type(8), element(8, 2)),
                (RecordKey::View(9), element(9, 3)),
                (RecordKey::Blob(vec![0, 255]), vec![0xff, 0, 0xc1]),
                (RecordKey::Family(10), vec![0xc1, 128]),
                (RecordKey::Journal(7), vec![]),
            ]
            .into(),
        }
    }
    fn fixture() -> (tempfile::TempDir, Repository, ContentId, NativeSnapshot) {
        let directory = tempfile::tempdir().unwrap();
        let mut repository = Repository::create(
            directory.path().join("repo"),
            ProjectId::from_bytes([83; 16]),
        )
        .unwrap();
        let snapshot = snapshot();
        let revision = import_snapshot(
            &mut repository,
            &snapshot,
            &ImportRequest {
                branch: "main".into(),
                transaction: TransactionId::from_bytes([1; 16]),
                expected_head: None,
                message: "Complete evidence fixture".into(),
            },
            AdapterLimits::default(),
        )
        .unwrap()
        .revision
        .unwrap();
        (directory, repository, revision, snapshot)
    }
    fn batch(
        session: &NativeEditSession<'_>,
        transaction: u8,
        changes: Vec<NativeRecordChange>,
    ) -> NativeBatch {
        NativeBatch {
            projection: PROJECTION,
            native_version: NATIVE_VERSION,
            project: session.baseline().project,
            branch: "main".into(),
            expected_head: session.baseline().revision,
            transaction: TransactionId::from_bytes([transaction; 16]),
            message: format!("Depth evidence batch {transaction}"),
            changes,
        }
    }
    fn change(
        session: &NativeEditSession<'_>,
        key: RecordKey,
        replacement: Option<Vec<u8>>,
    ) -> NativeRecordChange {
        NativeRecordChange {
            expected_record: session
                .read_record(&key, 1 << 20)
                .unwrap()
                .map(|value| value.expected_record),
            key,
            replacement,
        }
    }
    #[test]
    fn complete_native_validation_binds_counts_root_and_observed_depth() {
        let (_directory, repository, revision, snapshot) = fixture();
        let validated = validate_snapshot(&repository, revision, AdapterLimits::default()).unwrap();
        let decoded = repository.bounded_revision(revision).unwrap();
        let report = repository
            .visit_records(
                revision,
                read_limits(AdapterLimits::default()).unwrap(),
                |_, _| Ok(()),
            )
            .unwrap();
        assert_eq!(validated.project, repository.project());
        assert_eq!(validated.revision, revision);
        assert_eq!(Some(validated.root), decoded.root);
        assert_eq!(Some(validated.max_depth), report.max_depth);
        assert_eq!(validated.counts.records + 1, report.records);
        assert_eq!(validated.counts.records, snapshot.records.len());
        assert_eq!(
            load_snapshot(&repository, revision, AdapterLimits::default()).unwrap(),
            snapshot
        );
        let session = NativeEditSession::open(
            &repository,
            "main".into(),
            revision,
            SessionLimits::default(),
        )
        .unwrap();
        assert_eq!(
            session.evidence,
            RevisionEvidence {
                revision,
                root: Some(validated.root),
                depth: DepthEvidence::ObservedExact(validated.max_depth),
                clean: validated.counts.clean
            }
        );
    }
    #[test]
    fn value_only_ack_preserves_known_depth_but_clears_the_old_root() {
        let (_directory, repository, revision, mut expected) = fixture();
        let mut session = NativeEditSession::open(
            &repository,
            "main".into(),
            revision,
            SessionLimits::default(),
        )
        .unwrap();
        let initial = session.evidence;
        let key = RecordKey::Meta("extension".into());
        let replacement = vec![9, 0, 255];
        let request = session
            .prepare(batch(
                &session,
                2,
                vec![change(&session, key.clone(), Some(replacement.clone()))],
            ))
            .unwrap();
        assert_eq!(request.shape_effect, ShapeEffect::PreserveDepth);
        let receipt = session.commit(&request).unwrap();
        assert_eq!(session.evidence.depth, initial.depth);
        assert_eq!(session.evidence.revision, receipt.receipt.revision);
        assert_eq!(session.evidence.root, None);
        let actual_root = session
            .repository
            .bounded_revision(receipt.receipt.revision)
            .unwrap()
            .root;
        assert_ne!(
            actual_root, initial.root,
            "same topology does not imply the old content root"
        );
        let observed = session
            .repository
            .visit_records(
                receipt.receipt.revision,
                read_limits(AdapterLimits::default()).unwrap(),
                |_, _| Ok(()),
            )
            .unwrap();
        assert_eq!(
            session.evidence.depth,
            DepthEvidence::ObservedExact(observed.max_depth.unwrap())
        );
        expected.records.insert(key, replacement);
        assert_eq!(
            load_snapshot(
                session.repository,
                receipt.receipt.revision,
                AdapterLimits::default()
            )
            .unwrap(),
            expected
        );
    }
    #[test]
    fn structural_ack_derives_conservative_bound_and_value_successor_preserves_its_kind() {
        let (_directory, repository, revision, mut expected) = fixture();
        let mut session = NativeEditSession::open(
            &repository,
            "main".into(),
            revision,
            SessionLimits::default(),
        )
        .unwrap();
        let key = RecordKey::Meta("new extension".into());
        let insertion = session
            .prepare(batch(
                &session,
                2,
                vec![change(&session, key.clone(), Some(vec![1]))],
            ))
            .unwrap();
        assert_eq!(insertion.shape_effect, ShapeEffect::DeriveWriterBound);
        session.commit(&insertion).unwrap();
        assert_eq!(
            session.evidence.depth,
            DepthEvidence::PreservedUpperBound(gitb_core::tree::MAX_DEPTH)
        );
        assert_eq!(session.evidence.root, None);
        let value = session
            .prepare(batch(
                &session,
                3,
                vec![change(&session, key.clone(), Some(vec![2]))],
            ))
            .unwrap();
        assert_eq!(value.shape_effect, ShapeEffect::PreserveDepth);
        let latest = session.commit(&value).unwrap().receipt.revision;
        assert_eq!(
            session.evidence.depth,
            DepthEvidence::PreservedUpperBound(gitb_core::tree::MAX_DEPTH)
        );
        expected.records.insert(key, vec![2]);
        assert_eq!(
            load_snapshot(session.repository, latest, AdapterLimits::default()).unwrap(),
            expected
        );
        drop(session);
        let observed = repository
            .visit_records(
                latest,
                read_limits(AdapterLimits::default()).unwrap(),
                |_, _| Ok(()),
            )
            .unwrap();
        let reopened =
            NativeEditSession::open(&repository, "main".into(), latest, SessionLimits::default())
                .unwrap();
        assert_eq!(
            reopened.evidence.depth,
            DepthEvidence::ObservedExact(observed.max_depth.unwrap())
        );
        assert_eq!(
            reopened.evidence.root,
            reopened.repository.bounded_revision(latest).unwrap().root
        );
    }
    #[test]
    fn absent_delete_and_present_equal_value_are_topology_neutral() {
        let (_directory, repository, revision, snapshot) = fixture();
        let mut session = NativeEditSession::open(
            &repository,
            "main".into(),
            revision,
            SessionLimits::default(),
        )
        .unwrap();
        let initial = session.evidence;
        let key = RecordKey::Meta("extension".into());
        let request = session
            .prepare(batch(
                &session,
                2,
                vec![
                    change(&session, RecordKey::Meta("missing".into()), None),
                    change(&session, key.clone(), Some(snapshot.records[&key].clone())),
                ],
            ))
            .unwrap();
        assert_eq!(request.shape_effect, ShapeEffect::PreserveDepth);
        let receipt = session.commit(&request).unwrap();
        assert_eq!(session.evidence.depth, initial.depth);
        assert_eq!(session.evidence.root, None);
        assert_eq!(
            session
                .repository
                .bounded_revision(receipt.receipt.revision)
                .unwrap()
                .root,
            initial.root
        );
    }
    #[test]
    fn unchanged_numeric_identity_namespace_move_is_structural() {
        let (_directory, repository, revision, mut snapshot) = fixture();
        let mut session = NativeEditSession::open(
            &repository,
            "main".into(),
            revision,
            SessionLimits::default(),
        )
        .unwrap();
        let request = session
            .prepare(batch(
                &session,
                2,
                vec![
                    change(
                        &session,
                        RecordKey::Type(7),
                        Some(snapshot.records[&RecordKey::Element(7)].clone()),
                    ),
                    change(&session, RecordKey::Element(7), None),
                ],
            ))
            .unwrap();
        assert_eq!(request.shape_effect, ShapeEffect::DeriveWriterBound);
        let latest = session.commit(&request).unwrap().receipt.revision;
        assert_eq!(
            session.evidence.depth,
            DepthEvidence::PreservedUpperBound(gitb_core::tree::MAX_DEPTH)
        );
        let raw = snapshot.records.remove(&RecordKey::Element(7)).unwrap();
        snapshot.records.insert(RecordKey::Type(7), raw);
        assert_eq!(session.baseline().records, snapshot.records.len());
        assert_eq!(
            load_snapshot(session.repository, latest, AdapterLimits::default()).unwrap(),
            snapshot
        );
    }
    #[test]
    fn exact_historical_retry_does_not_rewind_conservative_current_evidence() {
        let (_directory, repository, revision, _) = fixture();
        let mut session = NativeEditSession::open(
            &repository,
            "main".into(),
            revision,
            SessionLimits::default(),
        )
        .unwrap();
        let old = session
            .prepare(batch(
                &session,
                2,
                vec![change(
                    &session,
                    RecordKey::Meta("extension".into()),
                    Some(vec![2]),
                )],
            ))
            .unwrap();
        let original = session.commit(&old).unwrap().receipt.revision;
        let next = session
            .prepare(batch(
                &session,
                3,
                vec![change(
                    &session,
                    RecordKey::Meta("new extension".into()),
                    Some(vec![3]),
                )],
            ))
            .unwrap();
        session.commit(&next).unwrap();
        let summary = session.baseline();
        let evidence = session.evidence;
        assert_eq!(
            evidence.depth,
            DepthEvidence::PreservedUpperBound(gitb_core::tree::MAX_DEPTH)
        );
        let retry = session.commit(&old).unwrap();
        assert!(retry.receipt.replayed);
        assert_eq!(retry.receipt.revision, original);
        assert_eq!(session.baseline(), summary);
        assert_eq!(session.evidence, evidence);
    }
    #[test]
    fn precondition_and_stale_refusal_keep_existing_evidence() {
        let (_directory, repository, revision, _) = fixture();
        let mut session = NativeEditSession::open(
            &repository,
            "main".into(),
            revision,
            SessionLimits::default(),
        )
        .unwrap();
        let initial = session.evidence;
        let mut bad = change(&session, RecordKey::Meta("extension".into()), Some(vec![2]));
        bad.expected_record = Some(ContentId::hash(b"unrelated public claim"));
        assert!(session.prepare(batch(&session, 2, vec![bad])).is_err());
        assert_eq!(session.evidence, initial);
        assert_eq!(session.pending().unwrap().batches, 0);
        let first = session
            .prepare(batch(
                &session,
                3,
                vec![change(
                    &session,
                    RecordKey::Meta("extension".into()),
                    Some(vec![3]),
                )],
            ))
            .unwrap();
        let stale = session
            .prepare(batch(
                &session,
                4,
                vec![change(
                    &session,
                    RecordKey::Meta("extension".into()),
                    Some(vec![4]),
                )],
            ))
            .unwrap();
        session.commit(&first).unwrap();
        let evidence = session.evidence;
        assert!(matches!(
            session.commit(&stale),
            Err(Error::Core(gitb_core::Error::HeadChanged))
        ));
        assert_eq!(session.evidence, evidence);
    }
    #[test]
    fn storage_failure_retires_session_without_minting_or_rewinding_evidence() {
        let (directory, repository, revision, _) = fixture();
        let mut session = NativeEditSession::open(
            &repository,
            "main".into(),
            revision,
            SessionLimits::default(),
        )
        .unwrap();
        let prepared = session
            .prepare(batch(
                &session,
                2,
                vec![change(
                    &session,
                    RecordKey::Meta("extension".into()),
                    Some(vec![2]),
                )],
            ))
            .unwrap();
        let evidence = session.evidence;
        std::fs::remove_file(directory.path().join("repo/.gitb-storage/witness.json")).unwrap();
        assert!(session.commit(&prepared).is_err());
        assert!(session.invalidated.get());
        assert_eq!(
            session.evidence, evidence,
            "retained observations are descriptive, not active eligibility"
        );
        assert!(session.prepare(batch(&session, 3, vec![])).is_err());
    }
    #[test]
    fn profile_upgrade_during_real_baseline_open_cannot_mint_a_new_session() {
        let (directory, repository, revision, _) = fixture();
        let mut upgraded = None;
        let opened = NativeEditSession::open_with_capture_observer(
            &repository,
            "main".into(),
            revision,
            SessionLimits::default(),
            || {
                repository
                    .upgrade_merge_dag(gitb_core::MaintenanceLimits::default())
                    .unwrap();
                let mut archive = Vec::new();
                repository
                    .write_backup(&mut archive, gitb_core::MaintenanceLimits::default())
                    .unwrap();
                let witness =
                    std::fs::read(directory.path().join("repo/.gitb-storage/witness.json"))
                        .unwrap();
                upgraded = Some((archive, witness));
                Ok(())
            },
        );
        let error = match opened {
            Ok(_) => panic!("a changed format must retire opening evidence"),
            Err(error) => error,
        };
        assert!(error.to_string().contains("capability changed"), "{error}");
        let mut archive = Vec::new();
        repository
            .write_backup(&mut archive, gitb_core::MaintenanceLimits::default())
            .unwrap();
        let witness =
            std::fs::read(directory.path().join("repo/.gitb-storage/witness.json")).unwrap();
        assert_eq!(Some((archive, witness)), upgraded);
        let reopened = NativeEditSession::open(
            &repository,
            "main".into(),
            revision,
            SessionLimits::default(),
        )
        .unwrap();
        assert_eq!(reopened.baseline().revision, revision);
    }
}
