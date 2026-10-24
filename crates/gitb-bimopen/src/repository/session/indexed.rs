// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Private native-delta maintenance of a recognized-reference reverse index.
//!
//! Opening derives the index during the native session's complete pinned
//! validation of the same immutable revision. Later
//! preparations inspect only their validated declared delta and affected index
//! neighborhoods. The index is diagnostic, not a native or semantic writer proof.
//! There is no mutable escape to the contained session and no comparison,
//! rebase or implicit following/adoption API on this initial indexed facade.
use super::{
    Association, BaselineSummary, BatchReceipt, BatchWork, NativeBatch, NativeEditSession,
    OpenObserver, PendingLease, PendingUsage, PreparedNativeBatch, RecordPreview, SessionLimits,
    ValidatedRevision, add,
};
use crate::{
    Error, RecordKey, Result,
    reference_index::{
        IndexBuilder, IndexChange, IndexLimits, IndexWork, PreparedIndex, ReferenceIndex,
    },
    references::ReferenceSource,
};
use gitb_core::{ContentId, Repository, TransactionId};
use std::{cell::RefCell, mem::size_of, sync::Arc};

#[derive(Clone, Copy, Debug, Default)]
pub struct IndexedSessionLimits {
    /// Native adapter caps are intersected with index.references.adapter at
    /// opening; neither configured family silently widens the other.
    pub session: SessionLimits,
    pub index: IndexLimits,
}

/// An actual native prepared request and its precomputed index update. No
/// public constructor, Clone, imported proof or mutable patch is available.
/// Both RAII reservations remain held across borrowed exact retries.
pub struct PreparedIndexedBatch {
    native: PreparedNativeBatch,
    association: Arc<Association>,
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
        let lease = self.session.ledger.reserve(reservation)?;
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
            association: Arc::clone(&self.session.association),
            native,
            patch: RefCell::new(Some(patch)),
            work,
            _lease: lease,
        })
    }
    pub fn commit(&mut self, prepared: &PreparedIndexedBatch) -> Result<BatchReceipt> {
        self.ready()?;
        if !Arc::ptr_eq(&self.session.association, &prepared.association) {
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
        if prepared.base == self.session.current && patch.is_none() {
            return Err(Error::Invalid("indexed operation patch already consumed"));
        }
        // The inner native operation checks exact retained success BEFORE its
        // cursor/head guard. A previous success can therefore replay after later
        // index advances without consuming an old patch or rewinding roots.
        let result = self.session.commit(&prepared.native)?;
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
}
