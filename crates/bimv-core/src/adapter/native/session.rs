// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Advancing generic-record sessions using the shared native owner services.
use super::{NativeRecordSnapshot, SnapshotSummary, add, envelope_len, prepare_batch_checked};
use crate::{
    CommitRequest, ContentId, Error, Receipt, Repository, Result,
    adapter::{
        AdapterDeclaration, OperationContext, RecordBatch,
        session::{
            SessionAssociation, SessionLease, SessionOwner, SessionPendingLimits,
            SessionPendingUsage,
        },
    },
};
use std::mem::size_of;

mod pair;
pub use pair::{PreparedRecordPair, RecordPairReceipt};
mod merge;
pub(crate) use merge::RecordMergeResolutionRef;
pub use merge::{
    PreparedRecordMergeCandidate, PreparedRecordMergePair, RecordMergeCandidateLimits,
    RecordMergeContext, RecordMergeLimits, RecordMergePairReceipt, RecordMergePlan,
    RecordMergeRequest, RecordMergeResolution, RecordMergeResolutionChoice, RecordMergeRowRef,
    RecordMergeSummary,
};

/// An exact prepared request bound to one live session. No public constructor,
/// mutable request access, Clone or Deserialize can mint preparation evidence.
/// Its retention lease survives fresh contexts, retries and owner destruction.
pub struct PreparedRecordBatch {
    association: SessionAssociation,
    _lease: SessionLease,
    request: CommitRequest,
    base: ContentId,
    next: SnapshotSummary,
    retained_bytes: usize,
}

#[cfg(test)]
mod tests;
impl PreparedRecordBatch {
    pub fn base_revision(&self) -> ContentId {
        self.base
    }
    pub fn resulting_summary(&self) -> SnapshotSummary {
        self.next
    }
    /// Conservative logical retained-buffer allowance, not allocator RSS.
    pub fn retained_bytes(&self) -> usize {
        self.retained_bytes
    }
}

#[derive(Debug)]
pub struct RecordBatchReceipt {
    pub receipt: Receipt,
    /// Current session state, which a historical retry must never rewind.
    pub session_revision: ContentId,
    pub session_summary: SnapshotSummary,
    pub declared_records: usize,
    pub semantically_validated: bool,
}

/// A complete checked baseline followed by bounded point-read preparations.
/// The snapshot is the sole current revision/summary; no parallel cursor is
/// maintained by the shared owner. Declaration changes require a fresh session.
/// Application validation and editor consumption remain host responsibilities.
pub struct RecordEditSession<'repo> {
    owner: SessionOwner<'repo>,
    current: NativeRecordSnapshot<'repo>,
}
impl<'repo> RecordEditSession<'repo> {
    pub fn open(
        repository: &'repo Repository,
        branch: String,
        revision: ContentId,
        pending: SessionPendingLimits,
        cx: &mut OperationContext<'_>,
    ) -> Result<Self> {
        Self::open_with_progress(repository, branch, revision, pending, cx, |_| {})
    }

    fn open_with_progress(
        repository: &'repo Repository,
        branch: String,
        revision: ContentId,
        pending: SessionPendingLimits,
        cx: &mut OperationContext<'_>,
        progress: impl FnMut(usize),
    ) -> Result<Self> {
        cx.check()?;
        let owner = SessionOwner::capture(repository, branch, pending)?;
        let current = NativeRecordSnapshot::open_with_progress(repository, revision, cx, progress)?;
        owner.ready()?;
        if current.capabilities != owner.capabilities() {
            return Err(Error::Invalid(
                "adapter session opening format changed".into(),
            ));
        }
        cx.check()?;
        Ok(Self { owner, current })
    }
    /// Open an edit session only if its revision is still the branch head
    /// after the full baseline check. Later writes still guard the exact head.
    pub fn open_head(
        repository: &'repo Repository,
        branch: String,
        revision: ContentId,
        pending: SessionPendingLimits,
        cx: &mut OperationContext<'_>,
    ) -> Result<Self> {
        Self::open_head_with_progress(repository, branch, revision, pending, cx, |_| {})
    }

    /// Report the number of decoded records at cooperative checkpoints.
    /// Observations are provisional until opening succeeds. The callback
    /// runs inside the pinned read and should return without blocking.
    pub fn open_head_with_progress(
        repository: &'repo Repository,
        branch: String,
        revision: ContentId,
        pending: SessionPendingLimits,
        cx: &mut OperationContext<'_>,
        progress: impl FnMut(usize),
    ) -> Result<Self> {
        if repository.head(&branch)? != Some(revision) {
            return Err(Error::HeadChanged);
        }
        let session =
            Self::open_with_progress(repository, branch, revision, pending, cx, progress)?;
        if repository.head(session.owner.branch())? != Some(revision) {
            return Err(Error::HeadChanged);
        }
        Ok(session)
    }

    /// Open the exact merge model and both comparison endpoints in one
    /// pinned read. The return order is (ours session, base, theirs).
    pub fn open_merge(
        repository: &'repo Repository,
        branch: String,
        context: RecordMergeContext,
        pending: SessionPendingLimits,
        cx: &mut OperationContext<'_>,
    ) -> Result<(
        Self,
        NativeRecordSnapshot<'repo>,
        NativeRecordSnapshot<'repo>,
    )> {
        cx.check()?;
        let owner = SessionOwner::capture(repository, branch, pending)?;
        let [base, current, theirs] = super::multi::open(
            repository,
            context.project,
            [context.base, context.ours, context.theirs],
            Some(context.declaration),
            owner.capabilities(),
            cx,
        )?;
        owner.ready()?;
        cx.check()?;
        Ok((Self { owner, current }, base, theirs))
    }

    pub fn revision(&self) -> ContentId {
        self.current.revision
    }
    pub fn summary(&self) -> SnapshotSummary {
        self.current.summary
    }
    pub fn declaration(&self) -> &AdapterDeclaration {
        &self.current.declaration
    }
    pub fn declaration_id(&self) -> ContentId {
        self.current.declaration_id
    }
    /// Borrowed read-only current source. Enumeration is still a complete
    /// traversal; incremental preparation below uses only bounded point reads.
    pub fn snapshot(&self) -> &NativeRecordSnapshot<'repo> {
        &self.current
    }
    pub fn pending(&self) -> Result<SessionPendingUsage> {
        self.owner.pending()
    }
    pub fn is_retired(&self) -> bool {
        self.owner.is_retired()
    }
    pub fn prepare(
        &self,
        batch: &RecordBatch,
        cx: &mut OperationContext<'_>,
    ) -> Result<PreparedRecordBatch> {
        self.owner.ready()?;
        cx.check()?;
        if batch.branch != self.owner.branch() {
            return Err(Error::Invalid(
                "adapter batch belongs to another session branch".into(),
            ));
        }
        // Reserve before envelope/key/message copies. This conservatively
        // covers the transient map plus the retained vector and opaque owner.
        // Preparation's operation staging is separate from lifetime retention.
        let mut retained_bytes = add(size_of::<PreparedRecordBatch>(), batch.branch.len())?;
        retained_bytes = add(retained_bytes, batch.message.len())?;
        if batch.changes.is_empty() || batch.changes.len() > self.current.core_limits.max_changes {
            return Err(Error::Limit("adapter batch changes"));
        }
        for change in &batch.changes {
            cx.charge_work(1)?;
            retained_bytes = add(
                retained_bytes,
                2 * size_of::<crate::Change>() + size_of::<crate::ElementId>() + 64,
            )?;
            if let Some(value) = &change.value {
                retained_bytes = add(
                    retained_bytes,
                    envelope_len(
                        change.address.namespace.len(),
                        change.address.key.len(),
                        value.len(),
                    )?,
                )?;
            }
        }
        let lease = self.owner.reserve(retained_bytes)?;
        let scope = cx.scope();
        let initial_staging = cx.work().staging_bytes;
        let result = prepare_batch_checked(&self.current, batch, cx);
        // Accounting cleanup does not consult cancellation or the deadline.
        // The operation's cumulative work remains charged. The private lease
        // replaces only the ownership of retained request buffers.
        let released = if cx.same_scope(&scope) {
            cx.release_staging(cx.work().staging_bytes - initial_staging)
        } else {
            Err(Error::Invalid(
                "adapter session preparation context changed".into(),
            ))
        };
        if matches!(
            &result,
            Err(Error::Io(_)
                | Error::Storage(_)
                | Error::StorageQuarantined(_)
                | Error::StorageUncertain(_)
                | Error::Integrity(_)
                | Error::Missing(_))
        ) {
            self.owner.retire();
        }
        let ready = self.owner.ready();
        let (request, next) = result?;
        released?;
        ready?;
        cx.check()?;
        Ok(PreparedRecordBatch {
            association: self.owner.association(),
            _lease: lease,
            request,
            base: self.current.revision,
            next,
            retained_bytes,
        })
    }
    fn check_prepared(&self, prepared: &PreparedRecordBatch) -> Result<()> {
        self.owner.ready()?;
        if !self.owner.matches(&prepared.association) {
            return Err(Error::Invalid(
                "prepared operation belongs to another adapter session".into(),
            ));
        }
        Ok(())
    }
    fn report(&self, prepared: &PreparedRecordBatch, receipt: Receipt) -> RecordBatchReceipt {
        RecordBatchReceipt {
            receipt,
            session_revision: self.current.revision,
            session_summary: self.current.summary,
            declared_records: prepared.request.changes.len(),
            semantically_validated: false,
        }
    }
    /// A hit returns the original verified outcome with the current cursor.
    /// This never publishes a miss, adopts a historical cursor or drops leases.
    pub fn retained_receipt(
        &self,
        prepared: &PreparedRecordBatch,
    ) -> Result<Option<RecordBatchReceipt>> {
        self.check_prepared(prepared)?;
        Ok(self
            .owner
            .retained_request(&prepared.request)?
            .map(|receipt| self.report(prepared, receipt)))
    }
    /// Publish explicit caller intent after cancellable preparation is complete.
    /// Storage work uses the captured repository's bounded writer/verifier
    /// limits. This atomic boundary has no adapter callback or operation-clock
    /// preemption; cancellation cannot turn a fresh durable ACK into failure.
    pub fn commit(&mut self, prepared: &PreparedRecordBatch) -> Result<RecordBatchReceipt> {
        self.commit_observed(prepared, || Ok(()))
    }
    fn commit_observed(
        &mut self,
        prepared: &PreparedRecordBatch,
        before_fresh: impl FnOnce() -> Result<()>,
    ) -> Result<RecordBatchReceipt> {
        if let Some(receipt) = self.retained_receipt(prepared)? {
            return Ok(receipt);
        }
        if prepared.base != self.current.revision {
            return Err(Error::HeadChanged);
        }
        before_fresh()?;
        let receipt = self.owner.publish_request(&prepared.request)?;
        if !receipt.replayed {
            // Fixed, infallible adoption. No reads, callbacks, allocations,
            // deadline checks or fallible locks follow the fresh durable ACK.
            self.current.revision = receipt.revision;
            self.current.summary = prepared.next;
        }
        Ok(self.report(prepared, receipt))
    }
}
