// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Bind a complete retained choice set to the existing generic model candidate.

use super::*;
use crate::adapter::{
    merge::Decision,
    native::{PreparedRecordMergeCandidate, RecordMergeCandidateLimits, RecordMergeResolutionRef},
};
use crate::workflow::lifecycle::ChoiceSetHasher;
use std::mem::size_of;

/// Exact, immutable workspace and candidate evidence from the original
/// checked model session. The inner candidate retains that session's lease.
pub struct PreparedWorkflowCandidate {
    workspace: WorkflowWorkspaceInspection,
    choice_digest: ContentId,
    candidate: PreparedRecordMergeCandidate,
}

impl PreparedWorkflowCandidate {
    pub fn workspace(&self) -> WorkflowWorkspaceInspection {
        self.workspace
    }

    pub fn choice_digest(&self) -> ContentId {
        self.choice_digest
    }

    /// Borrow the model candidate for read-only inspection with its original
    /// edit session. A guarded writer must also check the workspace binding.
    pub fn model_candidate(&self) -> &PreparedRecordMergeCandidate {
        &self.candidate
    }
}

/// Independent native audit and model candidate ceilings.
#[derive(Clone, Copy, Debug, Default)]
pub struct WorkflowCandidateLimits {
    pub history: MaintenanceLimits,
    pub model: RecordMergeCandidateLimits,
}

impl Repository {
    /// Prepare the whole-record candidate from exactly one retained choice
    /// per conflict. The selected checkpoint is immutable and may be historical.
    /// Preparation only reads model and workspace data.
    pub fn prepare_workflow_candidate(
        &self,
        at: WorkspaceAt,
        model: &RecordMergePlan<'_, '_>,
        transaction: TransactionId,
        message: &str,
        limits: WorkflowCandidateLimits,
        cx: &mut OperationContext<'_>,
    ) -> Result<PreparedWorkflowCandidate> {
        let budget = WriterBudget::new(limits.history, Instant::now())?;
        let candidate =
            self.audit_workspace(at, limits.history, cx, &budget, |store, audit, cx| {
                ensure_active(audit.inspection.state)?;
                check_model(self, &audit, model, cx)?;
                let expected = model.summary().conflicts;
                if audit.inspection.choices != expected as u64 {
                    return Err(invalid(
                        "workflow checkpoint does not contain one choice for every conflict",
                    ));
                }
                let initial = cx.work().staging_bytes;
                let result: Result<_> = (|| {
                    let values = collect_choices(store, &audit, model, expected, cx)?;
                    let (choices, choice_digest) = decode_choices(&values, &audit, cx)?;
                    let candidate = model.prepare_borrowed_candidate(
                        model.context(),
                        transaction,
                        message,
                        choices.iter().copied(),
                        limits.model,
                        cx,
                    )?;
                    Ok(PreparedWorkflowCandidate {
                        workspace: audit.inspection,
                        choice_digest,
                        candidate,
                    })
                })();
                // The collected guards and decoded views are dropped before their
                // logical staging charge is released. The result has its own lease.
                let release = cx.release_staging(cx.work().staging_bytes - initial);
                let candidate = result?;
                release?;
                Ok(candidate)
            })?;
        budget.finish()?;
        Ok(candidate)
    }
}

struct StoredChoice<'store, 'model> {
    address: RecordAddressRef<'model>,
    value: AccessGuard<'store, &'static [u8]>,
}

fn collect_choices<'store, 'model>(
    store: &'store Store<'_>,
    audit: &Audit<'_>,
    model: &'model RecordMergePlan<'_, '_>,
    expected: usize,
    cx: &mut OperationContext<'_>,
) -> Result<Vec<StoredChoice<'store, 'model>>> {
    let metadata = expected
        .checked_mul(size_of::<StoredChoice<'_, '_>>())
        .ok_or(Error::Limit("workflow choice guards"))?;
    cx.reserve_staging(metadata)?;
    let mut values = Vec::new();
    values
        .try_reserve_exact(expected)
        .map_err(|_| Error::Limit("workflow choice guards"))?;
    let mut input = 0usize;
    let mut max_address = 1usize;
    model.visit(cx, |row, cx| {
        if !matches!(row.decision, Decision::Conflict(_)) {
            return Ok(());
        }
        if values.len() >= expected {
            return Err(corrupt("workflow conflict count changed during collection"));
        }
        let key = choice_key(
            audit.inspection.context,
            audit.inspection.step,
            row.address,
            cx,
        )?;
        let available = cx
            .remaining_input_bytes()
            .checked_sub(input)
            .ok_or(Error::Limit("workflow candidate choice input"))?;
        let value = store.required_value(audit.root, key, available)?;
        let bytes = value.value().len() - 4;
        input = input
            .checked_add(bytes)
            .ok_or(Error::Limit("workflow candidate choice input"))?;
        // Reserve the logical retained input even though native guards borrow it.
        cx.reserve_staging(bytes)?;
        max_address = max_address.max(row.address.namespace.len() + row.address.key.len());
        values.push(StoredChoice {
            address: row.address,
            value,
        });
        Ok(())
    })?;
    if values.len() != expected {
        return Err(corrupt("workflow conflict count changed during collection"));
    }
    // Admit address comparisons before ordering the borrowed views. The
    // workspace digest uses raw address order, independently of projected IDs.
    let levels = values.len().max(1).ilog2() as usize + 1;
    let ordering_work = values
        .len()
        .checked_mul(levels)
        .and_then(|n| n.checked_mul(16))
        .and_then(|n| n.checked_mul(max_address))
        .ok_or(Error::Limit("workflow choice ordering work"))?;
    cx.charge_work(ordering_work)?;
    values.sort_unstable_by_key(|entry| entry.address);
    Ok(values)
}

fn decode_choices<'a>(
    values: &'a [StoredChoice<'_, '_>],
    audit: &Audit<'_>,
    cx: &mut OperationContext<'_>,
) -> Result<(Vec<RecordMergeResolutionRef<'a>>, ContentId)> {
    let metadata = values
        .len()
        .checked_mul(size_of::<RecordMergeResolutionRef<'_>>())
        .ok_or(Error::Limit("workflow choice views"))?;
    cx.reserve_staging(metadata)?;
    let mut choices = Vec::new();
    choices
        .try_reserve_exact(values.len())
        .map_err(|_| Error::Limit("workflow choice views"))?;
    let mut digest = ChoiceSetHasher::new(audit.plan, audit.inspection.step, cx)?;
    for stored in values {
        let bytes = &stored.value.value()[4..];
        let choice = decode_choice(bytes, cx)?;
        if choice.address != stored.address {
            return Err(corrupt(
                "workflow conflict choice does not match its exact address",
            ));
        }
        digest.push(choice, bytes, cx)?;
        choices.push(RecordMergeResolutionRef {
            address: choice.address,
            selection: choice.selection,
        });
    }
    Ok((choices, digest.finish(cx)?))
}
