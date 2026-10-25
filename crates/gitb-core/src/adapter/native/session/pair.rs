// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Prepared atomic model/followup operations without host frame interpretation.
use super::{PreparedRecordBatch, RecordBatchReceipt, RecordEditSession};
use crate::{
    CommitRequest, Error, Receipt, Result,
    adapter::{
        OperationContext,
        session::{FixedRevisionFollowup, RevisionSlot, SessionLease, followup},
    },
};
use std::mem::size_of;

/// Consumes one private model preparation and binds its immutable followup.
/// No caller can replace either request after preparation. Retention covers the
/// stored template, both publication copies and conservative encoder scratch.
/// This establishes no application journal semantics or shared admission.
pub struct PreparedRecordPair {
    model: PreparedRecordBatch,
    template: CommitRequest,
    slot: RevisionSlot,
    _lease: SessionLease,
    retained_bytes: usize,
}
impl PreparedRecordPair {
    pub fn base_revision(&self) -> crate::ContentId {
        self.model.base_revision()
    }
    pub fn resulting_summary(&self) -> super::SnapshotSummary {
        self.model.resulting_summary()
    }
    /// Complete logical retained allowance, including the model preparation.
    pub fn retained_bytes(&self) -> usize {
        self.retained_bytes
    }
}
#[derive(Debug)]
pub struct RecordPairReceipt {
    pub model: RecordBatchReceipt,
    pub followup: Receipt,
}
impl RecordEditSession<'_> {
    /// Consume a checked model batch and retain an ordinary LocalDraft followup
    /// template. Its slot must be exactly 32 zero bytes in a replacement value.
    /// Protected workflow publication still requires its own guarded APIs;
    /// this method cannot bypass their native writer guards.
    pub fn prepare_pair(
        &self,
        model: PreparedRecordBatch,
        template: &CommitRequest,
        slot: RevisionSlot,
        cx: &mut OperationContext<'_>,
    ) -> Result<PreparedRecordPair> {
        self.check_prepared(&model)?;
        cx.check()?;
        let limits = self.current.core_limits;
        let (owned, input) = followup::request_size(template, limits)?;
        followup::check_pair(&model.request, template, limits)?;
        slot.check(template)?;
        let retained = owned
            .checked_mul(5)
            .and_then(|n| n.checked_add(size_of::<PreparedRecordPair>()))
            .ok_or(Error::Limit("paired followup retention"))?;
        let total = retained
            .checked_add(model.retained_bytes())
            .ok_or(Error::Limit("paired model retention"))?;
        let lease = self.owner.reserve(retained)?;
        cx.charge_input(input)?;
        let levels = (template.changes.len().max(1).ilog2() as usize) + 1;
        let key_work = template
            .changes
            .len()
            .checked_mul(levels)
            .and_then(|n| n.checked_mul(64))
            .ok_or(Error::Limit("paired followup shape work"))?;
        cx.charge_work(
            owned
                .checked_add(key_work)
                .ok_or(Error::Limit("paired followup shape work"))?,
        )?;
        cx.reserve_staging(owned)?;
        let scope = cx.scope();
        let copied = crate::draft::validate_request(template, limits)
            .and_then(|()| followup::copy_request(template, limits));
        let released = if cx.same_scope(&scope) {
            cx.release_staging(owned)
        } else {
            Err(Error::Invalid("paired followup context changed".into()))
        };
        let template = copied?;
        released?;
        self.owner.ready()?;
        cx.check()?;
        Ok(PreparedRecordPair {
            model,
            template,
            slot,
            _lease: lease,
            retained_bytes: total,
        })
    }
    /// Read both exact retained facts. Partial model-only history refuses;
    /// neither a miss nor historical success moves the current session.
    pub fn retained_pair_receipt(
        &self,
        prepared: &PreparedRecordPair,
    ) -> Result<Option<RecordPairReceipt>> {
        self.check_prepared(&prepared.model)?;
        let Some(pair) = self
            .owner
            .retained_pair(&prepared.model.request, |revision| {
                followup::bound_request(
                    &prepared.template,
                    prepared.slot,
                    revision,
                    self.current.core_limits,
                )
            })?
        else {
            return Ok(None);
        };
        let recorded = pair.followup.ok_or_else(|| {
            Error::Precondition("paired model retained without completion".into())
        })?;
        Ok(Some(RecordPairReceipt {
            model: self.report(&prepared.model, pair.primary),
            followup: recorded,
        }))
    }
    /// Explicit atomic publication with the same fresh-ACK rule as commit.
    /// A retained pair proves exact facts, not original pair origin/authorship.
    pub fn commit_pair(&mut self, prepared: &PreparedRecordPair) -> Result<RecordPairReceipt> {
        self.commit_pair_observed(prepared, || Ok(()))
    }
    pub(super) fn commit_pair_observed(
        &mut self,
        prepared: &PreparedRecordPair,
        before_fresh: impl FnOnce() -> Result<()>,
    ) -> Result<RecordPairReceipt> {
        if let Some(receipt) = self.retained_pair_receipt(prepared)? {
            return Ok(receipt);
        }
        if prepared.model.base != self.current.revision {
            return Err(Error::HeadChanged);
        }
        let followup = FixedRevisionFollowup::copy_from(
            &prepared.template,
            prepared.slot,
            self.current.core_limits,
        )?;
        before_fresh()?;
        let (model, recorded) = self.owner.publish_pair(&prepared.model.request, followup)?;
        if !model.replayed {
            self.current.revision = model.revision;
            self.current.summary = prepared.model.next;
        }
        Ok(RecordPairReceipt {
            model: self.report(&prepared.model, model),
            followup: recorded,
        })
    }
}
