// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Append an exact terminal workflow state while preserving every model ref.

use super::*;
use crate::{native_write::NativeWrite, workflow::encode};

pub(super) const MESSAGE: &str = "Cancel workflow";
const SCRATCH: u64 = 4 << 10;

struct Cancellation {
    request: CommitRequest,
    fingerprint: ContentId,
    state: State,
}

impl Repository {
    /// Close an Active Integration or an Active/Ready LinearReplay.
    /// A fresh cancellation checks only the exact workspace head.
    /// The model refs and all prior workspace records are retained.
    pub fn cancel_workflow(
        &self,
        at: WorkspaceAt,
        transaction: TransactionId,
        limits: MaintenanceLimits,
        cx: &mut OperationContext<'_>,
    ) -> Result<Receipt> {
        self.cancel_workflow_observed(at, transaction, limits, cx, || Ok(()))
    }

    pub(in crate::workflow::native) fn cancel_workflow_observed(
        &self,
        at: WorkspaceAt,
        transaction: TransactionId,
        limits: MaintenanceLimits,
        cx: &mut OperationContext<'_>,
        before_writer: impl FnOnce() -> Result<()>,
    ) -> Result<Receipt> {
        let budget = WriterBudget::new(limits, Instant::now())?;
        let (receipt, write) =
            self.audit_workspace(at, limits, cx, &budget, |store, audit, cx| {
                let cancellation = Cancellation::build(store, &audit, transaction, cx)?;
                crate::ref_namespace::ensure_model_read(
                    store.read,
                    audit.capabilities.profile,
                    transaction,
                )?;
                let result = if let Some(id) =
                    cancellation.retained(&store.read.open_table(TRANSACTIONS)?, &budget)?
                {
                    let receipt = cancellation.verify(
                        store.read.open_table(OBJECTS)?,
                        store,
                        audit.root,
                        id,
                    )?;
                    (receipt, None)
                } else {
                    limits.counts(0, 0, 1)?;
                    let guard = [RefGuard {
                        branch: cancellation.request.branch.clone(),
                        state: RefState::Present(at.checkpoint),
                    }];
                    budget.rows(1)?;
                    check_ref_table(&store.read.open_table(REFS)?, &guard)?;
                    cx.check()?;
                    budget.checkpoint()?;
                    before_writer()?;
                    cancellation.stage(self, store, &audit, &guard)?
                };
                cancellation.release(&budget)?;
                Ok(result)
            })?;
        budget.finish()?;
        if let Some(write) = write {
            write.commit()?;
        }
        Ok(receipt)
    }
}

impl Cancellation {
    fn build(
        store: &Store<'_>,
        audit: &Audit<'_>,
        transaction: TransactionId,
        cx: &mut OperationContext<'_>,
    ) -> Result<Self> {
        let at = audit.inspection.at;
        let state = audit.plan.cancel(audit.inspection.state, at.checkpoint)?;
        let key = genesis::workspace_key(b"state");
        let old = store
            .lookup(audit.root, key)?
            .ok_or_else(|| corrupt("workflow cancellation state preimage is missing"))?;
        store.budget.reserve(SCRATCH)?;
        let value = encode(Record::State(state), cx)?;
        if value.len() as u64 + 4 > store.limits.max_object_bytes {
            return Err(Error::Limit("workflow cancellation state bytes"));
        }
        let request = CommitRequest {
            branch: workspace(audit.plan).into(),
            transaction,
            expected_head: Some(at.checkpoint),
            changes: vec![Change {
                element: key,
                expected: Some(old),
                value: Some(value),
            }],
            message: MESSAGE.into(),
        };
        let scratch = request_encoder_scratch(&request, store.draft_limits)?;
        store.budget.reserve(scratch)?;
        cx.charge_work(scratch as usize)?;
        let bytes = crate::draft::request_bytes(store.project, &request, store.draft_limits)?;
        let fingerprint = guarded_fingerprint(
            4,
            state.kind(),
            audit.inspection.context,
            at.genesis,
            &bytes,
        );
        drop(bytes);
        store.budget.release(scratch)?;
        Ok(Self {
            request,
            fingerprint,
            state,
        })
    }

    fn retained(
        &self,
        transactions: &impl ReadableTable<&'static [u8], &'static [u8]>,
        budget: &WriterBudget,
    ) -> Result<Option<ContentId>> {
        genesis::receipt_id(
            transactions,
            self.request.transaction,
            self.fingerprint,
            budget,
        )
    }

    fn verify(
        &self,
        objects: impl ReadableTable<&'static [u8], &'static [u8]>,
        store: &Store<'_>,
        root: Option<ContentId>,
        id: ContentId,
    ) -> Result<Receipt> {
        verify_workspace_receipt(
            store.project,
            objects,
            id,
            root,
            (&self.request, self.fingerprint),
            (store.limits, store.budget),
            1,
        )
    }

    fn stage(
        &self,
        repository: &Repository,
        store: &Store<'_>,
        audit: &Audit<'_>,
        guard: &[RefGuard],
    ) -> Result<(Receipt, Option<NativeWrite>)> {
        let budget = store.budget;
        let mut write = repository.db.begin_write()?;
        write.set_durability(Durability::Immediate)?;
        write.set_two_phase_commit(true);
        let profile = genesis::check_writer(repository, &write, audit.capabilities)?;
        crate::ref_namespace::ensure_model_write(&write, profile, self.request.transaction)?;
        if let Some(id) = self.retained(&write.open_table(TRANSACTIONS)?, budget)? {
            let receipt = self.verify(write.open_table(OBJECTS)?, store, audit.root, id)?;
            return Ok((receipt, None));
        }
        budget.rows(guard.len() as u64)?;
        check_guards(&write, guard)?;
        let receipt = stage_workspace(
            repository,
            &write,
            &self.request,
            self.fingerprint,
            budget,
            &mut tree::EditBudget::default(),
        )?;
        if receipt.replayed {
            return Err(corrupt("workflow cancellation changed inside writer"));
        }
        Ok((receipt, Some(write)))
    }

    fn release(self, budget: &WriterBudget) -> Result<()> {
        drop(self);
        budget.release(SCRATCH)
    }
}

pub(super) fn audit_cancelled(
    store: &Store<'_>,
    audit: &mut Audit<'_>,
    id: ContentId,
    revision: &Revision,
    cx: &mut OperationContext<'_>,
) -> Result<()> {
    let cancellation = Cancellation::build(store, audit, revision.transaction, cx)?;
    crate::ref_namespace::ensure_model_read(
        store.read,
        audit.capabilities.profile,
        revision.transaction,
    )?;
    let retained = cancellation
        .retained(&store.read.open_table(TRANSACTIONS)?, store.budget)
        .map_err(|error| match error {
            Error::TransactionReused => corrupt("workflow cancellation receipt differs"),
            other => other,
        })?;
    if retained != Some(id) {
        return Err(corrupt(
            "workflow cancellation receipt is missing or differs",
        ));
    }
    check_workspace_revision(revision, &cancellation.request, cancellation.fingerprint)?;
    verify_workspace_update(
        store.read.open_table(OBJECTS)?,
        audit.root,
        revision.root,
        &cancellation.request,
        store.budget,
        1,
    )?;
    audit.inspection.state = cancellation.state;
    cancellation.release(store.budget)
}
