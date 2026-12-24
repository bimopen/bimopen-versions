// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Read-only legacy replay observations through the original guarded reader.

use super::{Edited, Legacy, Policy, check_retained_context, supported};
use crate::{Error, Result};
use bimv_core::{
    ContentId, MaintenanceLimits, Repository, RetainedRebaseInspection,
    rebase_data::{RebaseDecision, RebasePlan, RebaseState},
    ref_event::RefUpdateEvent,
};
use std::time::Instant;

/// A bounded observation of a historical replay checkpoint. The guarded core
/// preparation stays private to this report.
pub struct LegacyRebaseInspection<'repo> {
    workspace: RetainedRebaseInspection<'repo>,
    decision_summary: Option<(ContentId, usize)>,
}

/// The current Active-step choice frame, borrowed from the exact retained
/// decision. Its introduction predecessor can be older than the checkpoint.
/// The frame does not establish validity against a reconstructed native plan.
#[derive(Debug)]
pub struct LegacyRebaseDecision<'a> {
    pub decision: &'a RebaseDecision,
    pub native_plan: ContentId,
    pub choice_count: usize,
}

impl LegacyRebaseInspection<'_> {
    pub fn genesis(&self) -> ContentId {
        self.workspace.genesis()
    }

    pub fn checkpoint(&self) -> ContentId {
        self.workspace.checkpoint()
    }

    pub fn plan(&self) -> &RebasePlan {
        self.workspace.plan()
    }

    pub fn state(&self) -> &RebaseState {
        self.workspace.state()
    }

    pub fn retained_decision(&self) -> Option<LegacyRebaseDecision<'_>> {
        let (native_plan, choice_count) = self.decision_summary?;
        Some(LegacyRebaseDecision {
            decision: self.workspace.retained_decision()?,
            native_plan,
            choice_count,
        })
    }

    /// The original verified event, present at a Published checkpoint.
    pub fn publication(&self) -> Option<&RefUpdateEvent> {
        self.workspace.publication()
    }
}

/// Inspect the exact checkpoint of a guarded native replay. Published
/// completions include their original event and completion verification.
/// The committed plan chooses the adapter. The original core limits cover
/// history and closure, and the codec preflights the borrowed current choice
/// frame without allocating decoded choices or opening a native model.
pub fn inspect_rebase_at(
    repository: &Repository,
    genesis: ContentId,
    checkpoint: ContentId,
    limits: MaintenanceLimits,
    max_decision_choices: usize,
) -> Result<LegacyRebaseInspection<'_>> {
    let start = Instant::now();
    let workspace = repository.inspect_guarded_rebase_workspace(genesis, checkpoint, limits)?;
    describe_rebase(workspace, limits, max_decision_choices, start)
}

pub fn inspect_rebase_checkpoint(
    repository: &Repository,
    checkpoint: ContentId,
    limits: MaintenanceLimits,
    max_decision_choices: usize,
) -> Result<Option<LegacyRebaseInspection<'_>>> {
    let start = Instant::now();
    repository
        .inspect_guarded_rebase_checkpoint(checkpoint, limits)?
        .map(|workspace| describe_rebase(workspace, limits, max_decision_choices, start))
        .transpose()
}

fn describe_rebase(
    workspace: RetainedRebaseInspection<'_>,
    limits: MaintenanceLimits,
    max_decision_choices: usize,
    start: Instant,
) -> Result<LegacyRebaseInspection<'_>> {
    let decision_summary = match workspace.plan().adapter_profile {
        Legacy::ADAPTER_PROFILE => inspect_decision::<Legacy>(&workspace, max_decision_choices)?,
        Edited::ADAPTER_PROFILE => inspect_decision::<Edited>(&workspace, max_decision_choices)?,
        _ => return Err(Error::Invalid("unsupported native rebase profile")),
    };
    if start.elapsed() > limits.max_duration.min(limits.rebase_audit.max_duration) {
        return Err(Error::Limit("native rebase history duration"));
    }
    Ok(LegacyRebaseInspection {
        workspace,
        decision_summary,
    })
}

fn inspect_decision<P: Policy>(
    workspace: &RetainedRebaseInspection<'_>,
    max_decision_choices: usize,
) -> Result<Option<(ContentId, usize)>> {
    supported::<P>(workspace.plan())?;
    let Some(decision) = workspace.retained_decision() else {
        return Ok(None);
    };
    if decision.decision_profile != P::DECISION_PROFILE {
        return Err(Error::Invalid("unsupported native rebase decision profile"));
    }
    let summary = P::inspect_payload(&decision.payload, max_decision_choices)?;
    check_retained_context::<P>(
        workspace.genesis(),
        workspace.step_context(decision.context.adapter_context_commitment)?,
        decision,
    )?;
    Ok(Some(summary))
}
