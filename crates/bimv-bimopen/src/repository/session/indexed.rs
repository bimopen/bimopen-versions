// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Private native-delta maintenance of a recognized-reference reverse index.
//!
//! Opening derives the index during the native session's complete pinned
//! validation of the same immutable revision. Later
//! preparations inspect only their validated declared delta and affected index
//! neighborhoods. The index is diagnostic, not a native or semantic writer proof.
//! Explicit Saved-only comparison/adoption stages the complete diagnostic
//! delta before advancing either private cursor. There is no mutable inner
//! escape, rebase integration, implicit following, or automatic publication.
#[cfg(test)]
mod tests;

use super::comparison::{
    AdoptionReport, ComparisonLimits, ComparisonWork, PreparedNativeComparison, RawRecordChange,
};
use super::journal::{
    JournalLimits, JournalPlan, JournaledBatchReceipt, PreparedJournal, VerifiedJournalIntent,
};
use super::owner_error;
use super::{
    Association, BaselineSummary, BatchReceipt, BatchWork, NativeBatch, NativeEditSession,
    OpenObserver, PendingLease, PendingUsage, PreparedNativeBatch, RecordPreview, SessionLimits,
    ValidatedRevision, add,
};
use crate::{
    Error, RecordKey, Result,
    compare::{DiffReport, NativeState},
    reference_index::{
        IndexBuilder, IndexChange, IndexLimits, IndexWork, PreparedIndex, ReferenceIndex,
    },
    references::ReferenceSource,
};
use bimv_core::{ContentId, Repository, TransactionId};
use std::{cell::RefCell, mem::size_of};

#[derive(Clone, Copy, Debug, Default)]
pub struct IndexedSessionLimits {
    /// Native adapter caps are intersected with index.references.adapter at
    /// opening; neither configured family silently widens the other.
    pub session: SessionLimits,
    pub index: IndexLimits,
}

/// Comparison staging and index staging share the native pending ledger.
/// The explicit smaller comparison default leaves room for the existing index
/// update reservation under the unchanged 128 MiB default pending allowance.
#[derive(Clone, Copy, Debug)]
pub struct IndexedComparisonLimits {
    pub comparison: ComparisonLimits,
}
impl Default for IndexedComparisonLimits {
    fn default() -> Self {
        Self {
            comparison: ComparisonLimits {
                max_staged_bytes: 32 << 20,
                ..ComparisonLimits::default()
            },
        }
    }
}

/// Complete private native comparison and a derived staged index transition.
/// Display samples never replace the full raw delta. No imported report,
/// constructor, Clone or mutable derived-root access is exposed.
pub struct PreparedIndexedComparison {
    native: PreparedNativeComparison,
    association: Association,
    base: BaselineSummary,
    patch: RefCell<Option<PreparedIndex>>,
    work: IndexWork,
    _lease: PendingLease,
}
impl PreparedIndexedComparison {
    pub fn raw_events(&self) -> &[RawRecordChange] {
        self.native.raw_events()
    }
    pub fn report(&self) -> &DiffReport {
        self.native.report()
    }
    pub fn native_work(&self) -> ComparisonWork {
        self.native.work()
    }
    pub fn index_work(&self) -> IndexWork {
        self.work
    }
    pub fn target(&self) -> BaselineSummary {
        self.native.target()
    }
}
impl std::fmt::Debug for PreparedIndexedComparison {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreparedIndexedComparison")
            .field("base", &self.base.revision)
            .field("target", &self.target().revision)
            .field("raw_events", &self.raw_events().len())
            .finish_non_exhaustive()
    }
}

/// An actual native prepared request and its precomputed index update. No
/// public constructor, Clone, imported proof or mutable patch is available.
/// Both RAII reservations remain held across borrowed exact retries.
pub struct PreparedIndexedBatch {
    native: PreparedNativeBatch,
    association: Association,
    base: BaselineSummary,
    patch: RefCell<Option<PreparedIndex>>,
    work: IndexWork,
    _lease: PendingLease,
}
impl PreparedIndexedBatch {
    pub fn transaction(&self) -> TransactionId {
        self.native.transaction()
    }
    pub fn expected_head(&self) -> ContentId {
        self.native.expected_head()
    }
    pub fn declared_records(&self) -> usize {
        self.native.declared_records()
    }
    pub fn work(&self) -> BatchWork {
        self.native.work()
    }
    pub fn index_work(&self) -> IndexWork {
        self.work
    }
}
impl std::fmt::Debug for PreparedIndexedBatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreparedIndexedBatch")
            .field("transaction", &self.transaction())
            .field("expected_head", &self.base.revision)
            .field("declared_records", &self.declared_records())
            .finish_non_exhaustive()
    }
}

/// Owns the native cursor and its corresponding recognized-reference roots.
/// Read-only index access checks storage health and exact captured format; it
/// does not promise continuous selected-head freshness or complete references.
pub struct IndexedNativeSession<'repo> {
    session: NativeEditSession<'repo>,
    index: ReferenceIndex,
    indexed_revision: ContentId,
    limits: IndexedSessionLimits,
}
/// The native validator completes before this owner's first error is exposed.
/// In particular, outer format/version and clean-Saved diagnostics must not be
/// replaced by an earlier reference-parser or index-allocation refusal.
pub(super) struct IndexOpenObserver {
    pub(super) builder: Option<IndexBuilder>,
    pub(super) failure: Option<Error>,
}
impl IndexOpenObserver {
    pub(super) fn new(limits: IndexLimits) -> Self {
        match IndexBuilder::new(limits) {
            Ok(builder) => Self {
                builder: Some(builder),
                failure: None,
            },
            Err(error) => Self {
                builder: None,
                failure: Some(error),
            },
        }
    }
}
impl OpenObserver for IndexOpenObserver {
    type Output = ReferenceIndex;
    fn observe(&mut self, key: &RecordKey, raw: &[u8]) {
        if self.failure.is_some() {
            return;
        }
        if let Err(error) = self
            .builder
            .as_mut()
            .expect("successful index initialization")
            .observe(key, raw)
        {
            self.failure = Some(error);
            // No later callback can parse, allocate, or retain provisional facts
            // after this owner failed; native validation still completes.
            self.builder = None;
        }
    }
    fn finish(self, validated: &ValidatedRevision) -> Result<Self::Output> {
        // This was previously the native session's ready/clean check before
        // IndexBuilder::new. Keep it ahead of deferred index errors.
        if !validated.counts.clean.is_clean() {
            return Err(Error::Invalid(
                "native rebase requires clean saved snapshots",
            ));
        }
        if let Some(error) = self.failure {
            return Err(error);
        }
        let index = self
            .builder
            .expect("successful index initialization")
            .finish(ReferenceSource::Revision {
                project: validated.project,
                revision: validated.revision,
            })?;
        if index.summary().records != validated.counts.records {
            return Err(Error::Invalid("reference index baseline context"));
        }
        Ok(index)
    }
}

impl<'repo> IndexedNativeSession<'repo> {
    pub fn open(
        repository: &'repo Repository,
        branch: String,
        revision: ContentId,
        mut limits: IndexedSessionLimits,
    ) -> Result<Self> {
        let native = limits.session.adapter;
        let indexed = limits.index.references.adapter;
        let effective = crate::AdapterLimits {
            max_records: native.max_records.min(indexed.max_records),
            max_record_bytes: native.max_record_bytes.min(indexed.max_record_bytes),
            max_total_bytes: native.max_total_bytes.min(indexed.max_total_bytes),
            max_key_bytes: native.max_key_bytes.min(indexed.max_key_bytes),
            max_file_bytes: native.max_file_bytes.min(indexed.max_file_bytes),
        };
        limits.session.adapter = effective;
        limits.index.references.adapter = effective;
        let (session, index) = NativeEditSession::open_observed(
            repository,
            branch,
            revision,
            limits.session,
            || Ok(()),
            || IndexOpenObserver::new(limits.index),
        )?;
        Ok(Self {
            session,
            index,
            indexed_revision: revision,
            limits,
        })
    }
    fn ready(&self) -> Result<()> {
        self.session.check_rebase_ready()?;
        if self.indexed_revision != self.session.current.revision {
            self.session.retire_rebase();
            return Err(Error::Invalid("reference index native cursor mismatch"));
        }
        Ok(())
    }
    /// Last validated cached native revision. This is not a fresh head read.
    pub fn baseline(&self) -> BaselineSummary {
        self.session.baseline()
    }
    pub fn pending(&self) -> Result<PendingUsage> {
        self.session.pending()
    }
    pub fn read_record(&self, key: &RecordKey, max_bytes: usize) -> Result<Option<RecordPreview>> {
        self.ready()?;
        self.session.read_record(key, max_bytes)
    }
    /// Borrowed diagnostic queries only. No mutable access, publication proof or
    /// caller-supplied index can replace the privately derived index roots.
    pub fn index(&self) -> Result<&ReferenceIndex> {
        self.ready()?;
        Ok(&self.index)
    }
    /// Prepare a complete Saved-only native delta and its diagnostic index
    /// update. The target need not be the selected head until explicit adoption.
    /// Unknown depth or any quota failure refuses without a hidden full scan.
    pub fn prepare_comparison(
        &self,
        target: ContentId,
        limits: IndexedComparisonLimits,
    ) -> Result<PreparedIndexedComparison> {
        self.ready()?;
        let native =
            self.session
                .prepare_comparison(target, NativeState::Saved, limits.comparison)?;
        // Saved selects comparison semantics, not cleanliness. Retain the
        // private complete-target evidence; a public report cannot prove this.
        if !native.target_evidence.clean.is_clean() {
            return Err(Error::Invalid(
                "indexed references require clean saved snapshots",
            ));
        }
        let metadata = native
            .raw_events()
            .len()
            .checked_mul(size_of::<IndexChange<'_>>())
            .ok_or(Error::Limit("indexed native comparison bytes"))?;
        let reservation = add(
            add(
                size_of::<PreparedIndexedComparison>(),
                metadata,
                "indexed native comparison bytes",
            )?,
            self.limits.index.max_update_bytes,
            "indexed native comparison bytes",
        )?;
        // The native comparison already owns its full staging lease. Reserve
        // the additional index allowance before copying even borrowed metadata.
        let lease = self
            .session
            .owner
            .reserve(reservation)
            .map_err(owner_error)?;
        let mut changes = Vec::new();
        changes
            .try_reserve_exact(native.raw_events().len())
            .map_err(|_| Error::Limit("indexed native comparison allocation"))?;
        for event in native.raw_events() {
            changes.push(IndexChange {
                key: &event.key,
                replacement: event.after.as_ref().map(|value| value.raw()),
            });
        }
        let patch = self.index.prepare(&changes)?;
        if patch.staged_bytes() > self.limits.index.max_update_bytes {
            return Err(Error::Limit("indexed native comparison bytes"));
        }
        drop(changes);
        self.ready()?;
        let work = patch.work();
        Ok(PreparedIndexedComparison {
            native,
            association: self.session.owner.association(),
            base: self.session.current,
            patch: RefCell::new(Some(patch)),
            work,
            _lease: lease,
        })
    }
    /// Explicitly acknowledge the privately staged target. The native owner
    /// checks exact base/evidence and observes the selected branch head. That
    /// observation is not continuous freshness or model publication.
    /// Every successful token is consumed, even for an equal-revision target;
    /// repeated adoption is refused rather than promised idempotent.
    pub fn adopt_comparison(
        &mut self,
        prepared: &PreparedIndexedComparison,
    ) -> Result<AdoptionReport> {
        self.ready()?;
        if !self
            .session
            .owner
            .association()
            .same_as(&prepared.association)
        {
            return Err(Error::Invalid(
                "indexed comparison belongs to another native session",
            ));
        }
        let mut patch = prepared
            .patch
            .try_borrow_mut()
            .map_err(|_| Error::Invalid("indexed comparison is already borrowed"))?;
        if patch.is_none() {
            return Err(Error::Invalid("indexed comparison patch already consumed"));
        }
        if prepared.base != self.session.current || self.indexed_revision != prepared.base.revision
        {
            return Err(bimv_core::Error::HeadChanged.into());
        }
        let result = self.session.adopt_comparison(&prepared.native)?;
        // All fallible guards precede the native cursor change. The complete
        // staged index is consumed on EVERY success, including no-op adoption.
        let staged = patch
            .take()
            .expect("checked indexed comparison owns its patch");
        self.index.adopt(
            staged,
            ReferenceSource::Revision {
                project: self.session.current.project,
                revision: result.target_revision,
            },
        );
        self.indexed_revision = result.target_revision;
        Ok(result)
    }
    pub fn prepare(&self, batch: NativeBatch) -> Result<PreparedIndexedBatch> {
        self.ready()?;
        let metadata = batch
            .changes
            .len()
            .checked_mul(size_of::<IndexChange<'_>>())
            .ok_or(Error::Limit("indexed native update bytes"))?;
        let reservation = add(
            add(
                size_of::<PreparedIndexedBatch>(),
                metadata,
                "indexed native update bytes",
            )?,
            self.limits.index.max_update_bytes,
            "indexed native update bytes",
        )?;
        // Reserve the entire declared index-work allowance before native or
        // reference parsing. Failure/dropped preparation releases both leases.
        let lease = self
            .session
            .owner
            .reserve(reservation)
            .map_err(owner_error)?;
        let (native, patch) = self.session.prepare_observed(batch, |changes| {
            let mut borrowed = Vec::new();
            borrowed
                .try_reserve_exact(changes.len())
                .map_err(|_| Error::Limit("indexed native change allocation"))?;
            for change in changes {
                borrowed.push(IndexChange {
                    key: &change.key,
                    replacement: change.replacement.as_deref(),
                });
            }
            self.index.prepare(&borrowed)
        })?;
        if !native.next_clean.is_clean() {
            return Err(Error::Invalid(
                "indexed references require clean saved snapshots",
            ));
        }
        if patch.staged_bytes() > self.limits.index.max_update_bytes {
            return Err(Error::Limit("indexed native update bytes"));
        }
        self.ready()?;
        let work = patch.work();
        Ok(PreparedIndexedBatch {
            base: native.base,
            association: self.session.owner.association(),
            native,
            patch: RefCell::new(Some(patch)),
            work,
            _lease: lease,
        })
    }
    /// Verify an exact historical batch without a fresh write or index change.
    /// Consumed index patches remain eligible for retained verification; this
    /// method never borrows, consumes or restores their derived roots.
    /// `None` is observed absence, not a reservation or cancellation permission.
    /// The returned session revision remains this owner's cached cursor, and
    /// preparation counters do not describe total lookup/replay work.
    pub fn retained_receipt(
        &self,
        prepared: &PreparedIndexedBatch,
    ) -> Result<Option<BatchReceipt>> {
        self.ready()?;
        if !self
            .session
            .owner
            .association()
            .same_as(&prepared.association)
        {
            return Err(Error::Invalid(
                "indexed operation belongs to another native session",
            ));
        }
        self.session.retained_receipt(&prepared.native)
    }
    pub fn commit(&mut self, prepared: &PreparedIndexedBatch) -> Result<BatchReceipt> {
        self.ready()?;
        if !self
            .session
            .owner
            .association()
            .same_as(&prepared.association)
        {
            return Err(Error::Invalid(
                "indexed operation belongs to another native session",
            ));
        }
        // Acquire/check mutable patch ownership before any possible writer ACK.
        // The slot is never borrowed outside this private implementation.
        let mut patch = prepared
            .patch
            .try_borrow_mut()
            .map_err(|_| Error::Invalid("indexed operation is already borrowed"))?;
        // Exact retained success precedes the fresh-patch guard as well as the
        // native cursor/head guard. Explicit adoption can return to this old
        // base after the operation succeeded; its historical ACK still replays.
        let result = self.session.commit_observed(&prepared.native, || {
            if patch.is_none() {
                return Err(Error::Invalid("indexed operation patch already consumed"));
            }
            Ok(())
        })?;
        if !result.receipt.replayed {
            let staged = patch
                .take()
                .expect("fresh checked indexed operation owns its patch");
            self.index.adopt(
                staged,
                ReferenceSource::Revision {
                    project: self.session.current.project,
                    revision: result.receipt.revision,
                },
            );
            self.indexed_revision = result.receipt.revision;
        }
        Ok(result)
    }

    /// Stage a bounded journal template for this exact private native delta.
    /// The original raw batch is retained canonically for later reconstruction;
    /// supplying it does not replace native validation or private ownership.
    pub fn prepare_journal(
        &self,
        prepared: &PreparedIndexedBatch,
        batch: &NativeBatch,
        plan: JournalPlan,
        limits: JournalLimits,
    ) -> Result<PreparedJournal> {
        self.ready()?;
        self.journal_owner(prepared)?;
        self.session
            .prepare_journal(&prepared.native, batch, plan, limits)
    }

    /// Verify an already retained intent without creating a missing one.
    /// The returned private token owns a fixed pending reservation; dropping it
    /// releases that reservation. Neither index nor native cursor advances.
    pub fn retained_journal_intent(
        &self,
        prepared: &PreparedIndexedBatch,
        journal: &PreparedJournal,
    ) -> Result<Option<VerifiedJournalIntent>> {
        self.ready()?;
        self.journal_owner(prepared)?;
        self.session
            .retained_journal_intent(&prepared.native, journal)
    }

    /// Persist the exact intent before model publication. This does not consume
    /// the prepared index, change either cursor, or acknowledge editor edits.
    pub fn admit_journal(
        &self,
        prepared: &PreparedIndexedBatch,
        journal: &PreparedJournal,
    ) -> Result<VerifiedJournalIntent> {
        self.ready()?;
        self.journal_owner(prepared)?;
        self.session.admit_journal(&prepared.native, journal)
    }

    /// Verify both retained local facts without publishing or adopting state.
    /// Consumed patches remain eligible. Observed absence reserves no IDs and
    /// does not authorize cancellation or clearing a newer dirty generation.
    pub fn retained_journal_receipt(
        &self,
        prepared: &PreparedIndexedBatch,
        journal: &PreparedJournal,
        intent: &VerifiedJournalIntent,
    ) -> Result<Option<JournaledBatchReceipt>> {
        self.ready()?;
        self.journal_owner(prepared)?;
        self.session
            .retained_journal_receipt(&prepared.native, journal, intent)
    }

    /// Publish model and journal outcome atomically, then adopt the already
    /// staged index only on a genuinely fresh durable pair acknowledgment.
    /// Historical correspondence proves neither editor consumption nor that
    /// independently retained requests originally shared one transaction.
    pub fn commit_with_journal(
        &mut self,
        prepared: &PreparedIndexedBatch,
        journal: &PreparedJournal,
        intent: &VerifiedJournalIntent,
    ) -> Result<JournaledBatchReceipt> {
        self.ready()?;
        self.journal_owner(prepared)?;
        let mut patch = prepared
            .patch
            .try_borrow_mut()
            .map_err(|_| Error::Invalid("indexed operation is already borrowed"))?;
        let result =
            self.session
                .commit_with_journal_observed(&prepared.native, journal, intent, || {
                    if patch.is_none() {
                        return Err(Error::Invalid("indexed operation patch already consumed"));
                    }
                    Ok(())
                })?;
        if !result.model.receipt.replayed {
            let staged = patch
                .take()
                .expect("fresh checked indexed journal operation owns its patch");
            self.index.adopt(
                staged,
                ReferenceSource::Revision {
                    project: self.session.current.project,
                    revision: result.model.receipt.revision,
                },
            );
            self.indexed_revision = result.model.receipt.revision;
        }
        Ok(result)
    }

    fn journal_owner(&self, prepared: &PreparedIndexedBatch) -> Result<()> {
        if !self
            .session
            .owner
            .association()
            .same_as(&prepared.association)
        {
            return Err(Error::Invalid(
                "indexed operation belongs to another native session",
            ));
        }
        Ok(())
    }
}
