// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Route read-only workflow status to the reader for the retained format.

use super::{
    Result, WorkflowLimits, WorkflowSummary, local_observation, report, status, workflow_summary,
};
use bimv_bimopen::{
    rebase::NativeRebaseLimits,
    workflow::{
        IntegrationStatus,
        dag::DagIntegrationStatus,
        edited::EditedIntegrationStatus,
        history::{self, LegacyIntegrationInspection, LegacyRebaseInspection},
        incremental::IncrementalIntegrationStatus,
    },
};
use bimv_core::{
    ContentId, Error, MaintenanceLimits, Repository,
    adapter::OperationContext,
    rebase_data::RebasePhase,
    workflow::{WorkflowGenesisFormat, WorkspaceAt},
};
use clap::Args;
use serde_json::{Value, json};
use std::path::PathBuf;

#[derive(Args)]
pub(crate) struct StatusArgs {
    path: PathBuf,
    /// Exact genesis of a structured workspace or guarded replay.
    #[arg(long, conflicts_with = "workspace_branch")]
    genesis: Option<ContentId>,
    /// Original workspace name for a legacy integration checkpoint.
    #[arg(long)]
    workspace_branch: Option<String>,
    /// Exact retained workspace revision.
    #[arg(long)]
    checkpoint: ContentId,
    /// Maximum choices in a retained legacy replay decision.
    #[arg(long, default_value_t = NativeRebaseLimits::default().max_decision_choices)]
    max_decision_choices: usize,
    #[command(flatten)]
    pub(super) limits: WorkflowLimits,
    #[command(flatten, next_help_heading = "Legacy integration limits")]
    legacy: crate::bimopen::IntegrationBudget,
}

impl StatusArgs {
    pub(super) fn inspect(
        &self,
        limits: MaintenanceLimits,
        cx: &mut OperationContext<'_>,
    ) -> Result<Value> {
        let repo = Repository::open(&self.path)?;
        let Some(genesis) = self.genesis else {
            if self.workspace_branch.is_none()
                && let Some(description) =
                    repo.describe_workflow_checkpoint(self.checkpoint, limits, cx)?
            {
                return Ok(report(status(description)));
            }
            if self.workspace_branch.is_none()
                && let Some(observation) = history::inspect_rebase_checkpoint(
                    &repo,
                    self.checkpoint,
                    limits,
                    self.max_decision_choices,
                )?
            {
                return Ok(local_observation(legacy_replay(&observation)?));
            }
            let limits = self.legacy.edited();
            let observation = match &self.workspace_branch {
                Some(branch) => history::inspect_at(&repo, branch, self.checkpoint, limits)?,
                None => history::inspect_revision(&repo, self.checkpoint, limits)?,
            };
            return legacy_integration(&observation).map(local_observation);
        };
        match repo.workflow_genesis_format(genesis)? {
            WorkflowGenesisFormat::Structured => {
                Ok(report(status(repo.describe_workflow_workspace(
                    WorkspaceAt {
                        genesis,
                        checkpoint: self.checkpoint,
                    },
                    limits,
                    cx,
                )?)))
            }
            WorkflowGenesisFormat::LegacyReplay => {
                let observation = history::inspect_rebase_at(
                    &repo,
                    genesis,
                    self.checkpoint,
                    limits,
                    self.max_decision_choices,
                )?;
                Ok(local_observation(legacy_replay(&observation)?))
            }
        }
    }
}

fn legacy_integration(observation: &LegacyIntegrationInspection) -> Result<Value> {
    let profile = observation.profile();
    macro_rules! describe {
        ($observed:ident, $active:path, $finalized:path) => {{
            let meta = &$observed.metadata;
            let (phase, completion) = match &meta.status {
                $active => ("active", Value::Null),
                $finalized(done) => ("finalized", serde_json::to_value(done)?),
            };
            json!({
                "kind": "integration",
                "history_format": "bimopen-integration",
                "history_profile": profile,
                "checkpoint": $observed.workspace_head,
                "workspace_branch": meta.workspace,
                "model_branch": meta.target,
                "step": {"base": meta.base, "ours": meta.ours, "theirs": meta.theirs},
                "state": {"phase": phase, "completion": completion},
                "retained_choices": $observed.resolutions.len(),
                "unresolved": $observed.unresolved,
                "native_plan": meta.plan,
                "workflow_summary": workflow_summary(
                    WorkflowSummary {
                        format: "bimopen-integration",
                        schema_version: None,
                        adapter_profile: Some(profile),
                        kind: "integration",
                        phase,
                        checkpoint: $observed.workspace_head,
                        workspace_branch: &meta.workspace,
                        model_branch: &meta.target,
                    }),
            })
        }};
    }
    Ok(match observation {
        LegacyIntegrationInspection::Complete(r) => {
            describe!(r, IntegrationStatus::Active, IntegrationStatus::Finalized)
        }
        LegacyIntegrationInspection::Incremental(r) => describe!(
            r,
            IncrementalIntegrationStatus::Active,
            IncrementalIntegrationStatus::Finalized
        ),
        LegacyIntegrationInspection::Dag(r) => describe!(
            r,
            DagIntegrationStatus::Active,
            DagIntegrationStatus::Finalized
        ),
        LegacyIntegrationInspection::Edited(r) => describe!(
            r,
            EditedIntegrationStatus::Active,
            EditedIntegrationStatus::Finalized
        ),
    })
}

fn legacy_replay(observation: &LegacyRebaseInspection<'_>) -> Result<Value> {
    let plan = observation.plan();
    let state = observation.state();
    let (phase, completion) = match state.phase {
        RebasePhase::Active => ("active", Value::Null),
        RebasePhase::Ready => ("ready", Value::Null),
        RebasePhase::Published {
            event_id,
            event_transaction,
            source_old_tip,
            source_new_tip,
        } => (
            "published",
            json!({
                "event": event_id, "transaction": event_transaction,
                "source_old_tip": source_old_tip, "source_new_tip": source_new_tip,
            }),
        ),
        RebasePhase::Cancelled { reason } => ("cancelled", json!({"reason": reason})),
    };
    let step = if matches!(state.phase, RebasePhase::Active) {
        let index = state.next_index as usize;
        let original = plan
            .sources
            .get(index)
            .ok_or_else(|| Error::Integrity("active replay step outside source range".into()))?;
        let parent = plan.sources[..index]
            .last()
            .copied()
            .unwrap_or(plan.boundary);
        json!({"source_index": index, "original_parent": parent, "original_revision": original, "mapped_parent": state.mapped_tip})
    } else {
        Value::Null
    };
    let decision = observation.retained_decision();
    let retained_choices =
        (!step.is_null()).then(|| decision.as_ref().map_or(0, |choice| choice.choice_count));
    Ok(json!({
        "kind": "linear-replay",
        "history_format": "bimopen-replay",
        "history_profile": plan.adapter_profile,
        "checkpoint": observation.checkpoint(),
        "genesis": observation.genesis(),
        "workspace_branch": plan.workspace,
        "model_branch": plan.candidate,
        "source_branch": plan.source,
        "state": {"phase": phase, "completion": completion, "next_index": state.next_index,
                  "mapped_tip": state.mapped_tip, "mapping_digest": state.mapping_digest},
        "step": step,
        "native_plan": state.plan,
        "retained_choices": retained_choices,
        "current_decision": decision.map(|choice| json!({
            "profile": choice.decision.decision_profile,
            "native_plan": choice.native_plan,
            "introduction_predecessor": choice.decision.context.workspace_predecessor,
        })),
        "workflow_summary": workflow_summary(
            WorkflowSummary {
                format: "bimopen-replay",
                schema_version: None,
                adapter_profile: Some(plan.adapter_profile),
                kind: "linear-replay",
                phase,
                checkpoint: observation.checkpoint(),
                workspace_branch: &plan.workspace,
                model_branch: &plan.candidate,
            }),
    }))
}
