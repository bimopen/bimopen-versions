// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Explicit atomic generic model merge plus an ordinary host-owned completion.
use super::candidate::MergeCandidateParts;
use super::*;
use crate::adapter::native::RecordBatchReceipt;
use crate::adapter::native::{NativeRecordSnapshot, RecordMergeCandidateLimits, RecordMergeLimits};
use crate::adapter::session::{FixedRevisionFollowup, RevisionSlot, followup};
use crate::{MergeParentLimits, Receipt, workflow::WorkflowCandidateLimits};

/// One privately bound model/completion pair. Host frame interpretation and
/// protected workflow state remain outside this ordinary LocalDraft helper.
/// There is no public constructor, Clone, Deserialize or mutable request view.
pub struct PreparedRecordMergePair {
    pub(super) model: MergeCandidateParts,
    template: CommitRequest,
    slot: RevisionSlot,
    _lease: SessionLease,
    retained_bytes: usize,
}
impl PreparedRecordMergePair {
    pub fn context(&self) -> RecordMergeContext {
        self.model.context
    }
    pub fn resulting_summary(&self) -> SnapshotSummary {
        self.model.next
    }
    pub fn retained_bytes(&self) -> usize {
        self.retained_bytes
    }
}
#[derive(Debug)]
pub struct RecordMergePairReceipt {
    pub model: RecordBatchReceipt,
    pub followup: Receipt,
    pub context: RecordMergeContext,
}
impl RecordEditSession<'_> {
    /// Consume a checked candidate and retain a fixed binary-32 completion
    /// template. This defines no durable journal/workspace format or recovery
    /// discovery. Same-parent inputs cannot create an explicit two-parent merge.
    pub fn prepare_merge_pair(
        &self,
        model: PreparedRecordMergeCandidate,
        template: &CommitRequest,
        slot: RevisionSlot,
        cx: &mut OperationContext<'_>,
    ) -> Result<PreparedRecordMergePair> {
        cx.check()?;
        self.check_merge_candidate(&model)?;
        if !self.owner.repository().supports_merge_dag()? {
            return Err(Error::Invalid(
                "generic merge pair requires explicit DAG activation and reopening".into(),
            ));
        }
        let context = model.context();
        crate::merge_commit::validate_parents(context.ours, &[context.theirs])?;
        let limits = self.current.core_limits;
        let (owned, input) = followup::request_size(template, limits)?;
        followup::check_pair_parts(
            &model.request.branch,
            model.request.transaction,
            &model.request.changes,
            template,
            limits,
        )?;
        slot.check(template)?;
        let extra = add(size_of::<PreparedRecordMergePair>(), 32)?;
        let retained = add(
            owned
                .checked_mul(5)
                .ok_or(Error::Limit("merge pair retention"))?,
            extra,
        )?;
        let total = add(retained, model.retained_bytes())?;
        let lease = self.owner.reserve(retained)?;
        cx.charge_input(input)?;
        cx.charge_output(add(input, 32)?)?;
        let levels = template.changes.len().max(1).ilog2() as usize + 1;
        let key_work = template
            .changes
            .len()
            .checked_mul(levels)
            .and_then(|n| n.checked_mul(64))
            .ok_or(Error::Limit("merge pair shape work"))?;
        cx.charge_work(add(add(owned, key_work)?, 32)?)?;
        let scratch = add(owned, 32)?;
        cx.reserve_staging(scratch)?;
        let result: Result<_> = (|| {
            crate::draft::validate_request(template, limits)?;
            let template = followup::copy_request(template, limits)?;
            let mut parents = Vec::new();
            parents
                .try_reserve_exact(1)
                .map_err(|_| Error::Limit("merge pair parent allocation"))?;
            parents.push(context.theirs);
            self.owner.ready()?;
            cx.check()?;
            Ok((template, parents))
        })();
        let released = cx.release_staging(scratch);
        let (template, parents) = result?;
        released?;
        Ok(PreparedRecordMergePair {
            model: model.into_merge_parts(parents),
            template,
            slot,
            _lease: lease,
            retained_bytes: total,
        })
    }
    fn check_merge_pair(&self, prepared: &PreparedRecordMergePair) -> Result<()> {
        self.owner.ready()?;
        if !self.owner.matches(&prepared.model.association) {
            return Err(Error::Invalid(
                "prepared merge pair belongs to another session".into(),
            ));
        }
        Ok(())
    }
    fn merge_report(
        &self,
        prepared: &PreparedRecordMergePair,
        model: Receipt,
        followup: Receipt,
    ) -> RecordMergePairReceipt {
        RecordMergePairReceipt {
            model: RecordBatchReceipt {
                receipt: model,
                session_revision: self.current.revision,
                session_summary: self.current.summary,
                declared_records: prepared.model.request.changes.len(),
                semantically_validated: false,
            },
            followup,
            context: prepared.model.context,
        }
    }
    /// Exact retained facts precede current-cursor/parent-maintenance guards.
    /// A miss never reserves a transaction or publishes a partial completion.
    pub fn retained_merge_pair_receipt(
        &self,
        prepared: &PreparedRecordMergePair,
    ) -> Result<Option<RecordMergePairReceipt>> {
        self.check_merge_pair(prepared)?;
        let Some(pair) = self.owner.retained_merge_pair::<Error>(
            &prepared.model.request,
            self.current.core_limits,
            |revision| {
                followup::bound_request(
                    &prepared.template,
                    prepared.slot,
                    revision,
                    self.current.core_limits,
                )
            },
        )?
        else {
            return Ok(None);
        };
        let completion = pair.followup.ok_or_else(|| {
            Error::Precondition("paired merge retained without completion".into())
        })?;
        Ok(Some(self.merge_report(prepared, pair.primary, completion)))
    }
    /// Explicit unvalidated local publication, separate from cancellable
    /// preparation. Fresh attempts first verify the complete selected-parent
    /// closure under these independent graph/maintenance limits; this may scan
    /// full models. Then model and completion publish atomically. Storage work
    /// has no caller-operation clock preemption or host callback in the writer.
    pub fn commit_merge_pair(
        &mut self,
        prepared: &PreparedRecordMergePair,
        allow_unvalidated: bool,
        parents: MergeParentLimits,
    ) -> Result<RecordMergePairReceipt> {
        self.commit_merge_pair_observed(prepared, allow_unvalidated, parents, || Ok(()))
    }
    pub(super) fn commit_merge_pair_observed(
        &mut self,
        prepared: &PreparedRecordMergePair,
        allow_unvalidated: bool,
        parents: MergeParentLimits,
        before_fresh: impl FnOnce() -> Result<()>,
    ) -> Result<RecordMergePairReceipt> {
        if !allow_unvalidated {
            return Err(Error::Invalid(
                "explicit unvalidated local merge opt-in required".into(),
            ));
        }
        if let Some(receipt) = self.retained_merge_pair_receipt(prepared)? {
            return Ok(receipt);
        }
        if prepared.model.context.ours != self.current.revision {
            return Err(Error::HeadChanged);
        }
        let frames = FixedRevisionFollowup::copy_from(
            &prepared.template,
            prepared.slot,
            self.current.core_limits,
        )?;
        let proof = self.owner.repository().prepare_merge_parents_capabilities(
            prepared.model.context.ours,
            &prepared.model.request.additional_parents,
            parents,
            self.owner.capabilities(),
        );
        let proof = match proof {
            Ok(proof) => proof,
            Err(error) => {
                if matches!(
                    &error,
                    Error::Io(_)
                        | Error::Storage(_)
                        | Error::StorageQuarantined(_)
                        | Error::StorageUncertain(_)
                        | Error::Integrity(_)
                        | Error::Missing(_)
                ) {
                    self.owner.retire();
                }
                return Err(error);
            }
        };
        before_fresh()?;
        let (model, completion) = self.owner.publish_merge_pair(
            &prepared.model.request,
            &proof,
            frames,
            self.current.core_limits,
        )?;
        if !model.replayed {
            // No fallible work follows a genuinely fresh durable ACK.
            self.current.revision = model.revision;
            self.current.summary = prepared.model.next;
        }
        Ok(self.merge_report(prepared, model, completion))
    }
}

impl RecordEditSession<'_> {
    /// Plan, prepare, and atomically complete one generic W-01 record step.
    /// Integration and LinearReplay retain distinct typed state transitions;
    /// both use the same checked whole-record candidate path.
    #[allow(clippy::too_many_arguments)]
    pub fn apply_workflow_step(
        &mut self,
        repository: &crate::Repository,
        at: crate::workflow::WorkspaceAt,
        base: &NativeRecordSnapshot<'_>,
        incoming: &NativeRecordSnapshot<'_>,
        transactions: (crate::TransactionId, crate::TransactionId),
        message: &str,
        allow_unvalidated: bool,
        plan_limits: RecordMergeLimits,
        model_limits: RecordMergeCandidateLimits,
        limits: crate::workflow::WorkflowIntegrationLimits,
        cx: &mut OperationContext<'_>,
    ) -> Result<crate::workflow::WorkflowStepReceipt> {
        let plan = self.plan_merge(base, incoming, plan_limits, cx)?;
        let prepared = repository.prepare_workflow_candidate(
            at,
            &plan,
            transactions.0,
            message,
            WorkflowCandidateLimits {
                history: limits.history,
                model: model_limits,
            },
            cx,
        )?;
        drop(plan);
        let choices = prepared.choice_digest();
        let completion = match prepared.workspace().state {
            crate::workflow::State::Integration(_) => {
                crate::workflow::WorkflowStepCompletion::Integration(
                    self.finalize_workflow_integration(
                        &prepared,
                        transactions.1,
                        allow_unvalidated,
                        limits,
                        cx,
                    )?,
                )
            }
            crate::workflow::State::LinearReplay(_) => {
                crate::workflow::WorkflowStepCompletion::LinearReplay(
                    self.advance_workflow_replay(
                        &prepared,
                        transactions.1,
                        allow_unvalidated,
                        limits.history,
                        cx,
                    )?,
                )
            }
        };
        Ok(crate::workflow::WorkflowStepReceipt {
            choices,
            completion,
        })
    }

    /// Publish a checked W-01 integration and its workspace completion together.
    /// This uses the same live owner as candidate preparation.
    pub fn finalize_workflow_integration(
        &mut self,
        prepared: &crate::workflow::PreparedWorkflowCandidate,
        transaction: crate::TransactionId,
        allow_unvalidated: bool,
        limits: crate::workflow::WorkflowIntegrationLimits,
        cx: &mut OperationContext<'_>,
    ) -> Result<crate::workflow::WorkflowIntegrationReceipt> {
        let candidate = self.check_workflow_candidate(prepared, allow_unvalidated)?;
        let result = self.owner.repository().complete_workflow_integration(
            prepared,
            transaction,
            self.owner.capabilities(),
            self.current.revision,
            limits,
            cx,
        );
        let receipt = self.workflow_result(result)?;
        self.adopt_workflow_model(candidate, Some(&receipt.model));
        Ok(receipt)
    }

    /// Apply or skip one checked W-01 linear-replay step and advance its
    /// workspace. An empty candidate never creates a model revision.
    pub fn advance_workflow_replay(
        &mut self,
        prepared: &crate::workflow::PreparedWorkflowCandidate,
        transaction: crate::TransactionId,
        allow_unvalidated: bool,
        limits: crate::MaintenanceLimits,
        cx: &mut OperationContext<'_>,
    ) -> Result<crate::workflow::WorkflowReplayReceipt> {
        let candidate = self.check_workflow_candidate(prepared, allow_unvalidated)?;
        let result = self.owner.repository().complete_workflow_replay(
            prepared,
            transaction,
            (self.owner.capabilities(), self.current.revision),
            limits,
            cx,
        );
        let receipt = self.workflow_result(result)?;
        self.adopt_workflow_model(candidate, receipt.model.as_ref());
        Ok(receipt)
    }

    fn check_workflow_candidate<'a>(
        &self,
        prepared: &'a crate::workflow::PreparedWorkflowCandidate,
        allow_unvalidated: bool,
    ) -> Result<&'a PreparedRecordMergeCandidate> {
        if !allow_unvalidated {
            return Err(Error::Invalid(
                "explicit unvalidated local merge opt-in required".into(),
            ));
        }
        let candidate = prepared.model_candidate();
        self.check_merge_candidate(candidate)?;
        Ok(candidate)
    }

    fn workflow_result<T>(&self, result: Result<T>) -> Result<T> {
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
        result
    }

    fn adopt_workflow_model(
        &mut self,
        candidate: &PreparedRecordMergeCandidate,
        receipt: Option<&Receipt>,
    ) {
        if let Some(model) = receipt.filter(|receipt| !receipt.replayed) {
            self.current.revision = model.revision;
            self.current.summary = candidate.resulting_summary();
        }
    }
}
