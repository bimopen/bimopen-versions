// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Drive exact linear-replay steps through Ready without publishing them.

use super::WorkflowReplayReceipt;
use crate::workflow::native::{WorkflowWorkspaceDescription, WorkspaceAt};
use crate::{
    Error, MaintenanceLimits, Repository, Result, TransactionId,
    adapter::OperationContext,
    workflow::{ReplayPhase, ReplayState, State},
};

/// Durable progress returned by a replay driver, including after a later step
/// fails. The checkpoint is confirmed unless `checkpoint_confirmed` is false.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkflowReplayRunProgress {
    pub at: WorkspaceAt,
    pub state: ReplayState,
    pub completed_steps: u32,
    pub applied_steps: u32,
    pub skipped_steps: u32,
    pub model_changed: bool,
    pub checkpoint_confirmed: bool,
}

/// Failure after the driver has begun. Resume from `progress.at` when the
/// checkpoint is confirmed; otherwise inspect the reported checkpoint first.
#[derive(Debug)]
pub struct WorkflowReplayRunFailure {
    pub progress: WorkflowReplayRunProgress,
    pub error: Error,
    pub requires_reinspection: bool,
}

/// A replay run never publishes. Publication remains a separate explicit call.
#[derive(Debug)]
pub enum WorkflowReplayRunOutcome {
    Ready(WorkflowReplayRunProgress),
    Failed(WorkflowReplayRunFailure),
}

impl Repository {
    /// Coordinate all remaining source steps of one exact W-01 LinearReplay.
    /// The caller supplies one `(model, workspace)` transaction pair per
    /// source step and a host callback that prepares and applies that step.
    /// Each step remains its own durable transaction pair; a later failure
    /// returns the last confirmed checkpoint. This method stops at `Ready` and
    /// does not publish or move model branch references.
    pub fn run_workflow_replay(
        &self,
        at: WorkspaceAt,
        transactions: &[(TransactionId, TransactionId)],
        limits: MaintenanceLimits,
        cx: &mut OperationContext<'_>,
        mut advance: impl FnMut(
            &WorkflowWorkspaceDescription,
            (TransactionId, TransactionId),
            &mut OperationContext<'_>,
        ) -> Result<WorkflowReplayReceipt>,
    ) -> Result<WorkflowReplayRunOutcome> {
        let initial = self.describe_workflow_workspace(at, limits, cx)?;
        let State::LinearReplay(state) = initial.inspection.state else {
            return Err(Error::Invalid(
                "workflow workspace is not a linear replay".into(),
            ));
        };
        let Some(remaining) = initial.remaining_replay_steps else {
            return Err(Error::Invalid("workflow replay is terminal".into()));
        };
        if transactions.len() != remaining as usize {
            return Err(Error::Invalid(
                "transaction pair count must equal remaining replay steps".into(),
            ));
        }
        let initial_staging = cx.work().staging_bytes;
        let check_transactions = (|| {
            let id_count = transactions
                .len()
                .checked_mul(2)
                .ok_or(Error::Limit("workflow replay transaction identifiers"))?;
            let staging = id_count
                .checked_mul(
                    std::mem::size_of::<TransactionId>() * 2 + std::mem::size_of::<usize>(),
                )
                .ok_or(Error::Limit("workflow replay transaction identifiers"))?;
            cx.reserve_staging(staging)?;
            cx.charge_work(id_count.saturating_mul(4))?;
            let mut ids = std::collections::HashSet::new();
            ids.try_reserve(id_count)
                .map_err(|_| Error::Limit("workflow replay transaction identifiers"))?;
            for &(model, workspace) in transactions {
                cx.check()?;
                if model == workspace || !ids.insert(model) || !ids.insert(workspace) {
                    return Err(Error::Invalid(
                        "workflow replay transaction identifiers must be distinct".into(),
                    ));
                }
            }
            Ok(())
        })();
        let release = cx.release_staging(cx.work().staging_bytes - initial_staging);
        check_transactions?;
        release?;

        let mut progress = WorkflowReplayRunProgress {
            at,
            state,
            completed_steps: 0,
            applied_steps: 0,
            skipped_steps: 0,
            model_changed: false,
            checkpoint_confirmed: true,
        };
        if state.phase == ReplayPhase::Ready {
            return Ok(WorkflowReplayRunOutcome::Ready(progress));
        }

        let mut description = initial;
        for &pair in transactions {
            let previous = progress.state;
            let receipt = match advance(&description, pair, cx) {
                Ok(receipt) => receipt,
                Err(error) => {
                    let requires_reinspection = matches!(
                        error,
                        Error::Io(_)
                            | Error::Storage(_)
                            | Error::StorageQuarantined(_)
                            | Error::StorageUncertain(_)
                            | Error::Integrity(_)
                            | Error::Missing(_)
                    );
                    return Ok(WorkflowReplayRunOutcome::Failed(WorkflowReplayRunFailure {
                        progress,
                        error,
                        requires_reinspection,
                    }));
                }
            };
            let next_at = WorkspaceAt {
                checkpoint: receipt.workspace.revision,
                ..progress.at
            };
            progress.at = next_at;
            progress.state = receipt.state;
            progress.checkpoint_confirmed = false;

            let Some(expected_index) = previous.next_index.checked_add(1) else {
                return Ok(failed(progress, "workflow replay step index overflow"));
            };
            if receipt.model_transaction != pair.0
                || receipt.workspace_transaction != pair.1
                || receipt.state.context != previous.context
                || receipt.state.next_index != expected_index
                || receipt.model.is_none() && receipt.state.mapped_tip != previous.mapped_tip
                || receipt
                    .model
                    .as_ref()
                    .is_some_and(|model| model.revision != receipt.state.mapped_tip)
            {
                return Ok(failed(
                    progress,
                    "workflow replay receipt does not match its step",
                ));
            }

            match self.describe_workflow_workspace(next_at, limits, cx) {
                Ok(next) => {
                    let State::LinearReplay(audited) = next.inspection.state else {
                        return Ok(failed(progress, "workflow replay left its state family"));
                    };
                    if audited != receipt.state || next.inspection.context != previous.context {
                        return Ok(failed(
                            progress,
                            "workflow replay receipt differs from audit",
                        ));
                    }
                    progress.checkpoint_confirmed = true;
                    progress.completed_steps += 1;
                    if let Some(model) = &receipt.model {
                        progress.applied_steps += 1;
                        progress.model_changed |= !model.replayed;
                    } else {
                        progress.skipped_steps += 1;
                    }
                    description = next;
                }
                Err(error) => {
                    return Ok(WorkflowReplayRunOutcome::Failed(WorkflowReplayRunFailure {
                        progress,
                        error,
                        requires_reinspection: true,
                    }));
                }
            }
            if progress.state.phase == ReplayPhase::Ready {
                return Ok(WorkflowReplayRunOutcome::Ready(progress));
            }
            if progress.state.phase != ReplayPhase::Active {
                return Ok(failed(progress, "workflow replay entered a terminal state"));
            }
        }
        Ok(failed(progress, "workflow replay stopped before Ready"))
    }
}

fn failed(progress: WorkflowReplayRunProgress, message: &'static str) -> WorkflowReplayRunOutcome {
    WorkflowReplayRunOutcome::Failed(WorkflowReplayRunFailure {
        progress,
        error: Error::Integrity(message.into()),
        requires_reinspection: true,
    })
}
