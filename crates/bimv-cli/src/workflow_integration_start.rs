// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Shared structured integration start for the CLI and supervised editor.

use super::{WorkflowLimits, graph_limits, invalid, start_selected};
use bimv_core::{
    ContentId, MaintenanceLimits, Repository, Result, TransactionId, WorkflowOperationId,
    adapter::OperationContext,
    workflow::{Endpoints, Inputs, Roles},
};
use clap::Args;
use serde_json::{Value, json};
use std::path::PathBuf;

#[derive(Args)]
pub(crate) struct IntegrationArgs {
    path: PathBuf,
    /// Branch to update when the integration is explicitly finished.
    #[arg(long)]
    target: String,
    /// Exact expected revision of the target branch.
    #[arg(long)]
    target_tip: ContentId,
    /// Branch supplying the alternate revision.
    #[arg(long)]
    source: String,
    /// Exact expected revision of the source branch.
    #[arg(long)]
    source_tip: ContentId,
    /// Exact common ancestor to use when selecting the merge base explicitly.
    #[arg(long)]
    base: Option<ContentId>,
    /// Unique operation ID used to name the workspace.
    #[arg(long)]
    operation: WorkflowOperationId,
    /// Transaction ID for the original start request and its exact retries.
    #[arg(long)]
    transaction: TransactionId,
    #[command(flatten)]
    pub(super) limits: WorkflowLimits,
}

impl IntegrationArgs {
    pub(super) fn start(
        &self,
        limits: MaintenanceLimits,
        cx: &mut OperationContext<'_>,
    ) -> Result<Value> {
        let repo = Repository::open(&self.path)?;
        let workspace = format!("workflow/integration/{}", self.operation);
        IntegrationStart {
            target: &self.target,
            source: &self.source,
            workspace: &workspace,
            ours: self.target_tip,
            theirs: self.source_tip,
            base: self.base,
            operation: self.operation,
            transaction: self.transaction,
        }
        .start(&repo, limits, cx)
    }
}

pub(crate) struct IntegrationStart<'a> {
    pub target: &'a str,
    pub source: &'a str,
    pub workspace: &'a str,
    pub ours: ContentId,
    pub theirs: ContentId,
    pub base: Option<ContentId>,
    pub operation: WorkflowOperationId,
    pub transaction: TransactionId,
}

impl IntegrationStart<'_> {
    pub(crate) fn start(
        self,
        repo: &Repository,
        limits: MaintenanceLimits,
        cx: &mut OperationContext<'_>,
    ) -> Result<Value> {
        if self.ours == self.theirs {
            return Err(invalid("integration requires distinct revisions"));
        }
        let base = match self.base {
            Some(base) => base,
            None => {
                let bases = repo.merge_bases(self.ours, self.theirs, graph_limits(limits))?;
                match bases.value.as_slice() {
                    [base] => *base,
                    [] => return Err(invalid("integration has no common merge base")),
                    candidates => {
                        let sample = candidates
                            .iter()
                            .take(8)
                            .map(ContentId::to_string)
                            .collect::<Vec<_>>()
                            .join(", ");
                        return Err(invalid(&format!(
                            "integration requires one common merge base; {} candidates, showing up to eight: {sample}",
                            candidates.len()
                        )));
                    }
                }
            }
        };
        let receipt = start_selected(
            repo,
            self.operation,
            Roles::Integration {
                target: self.target,
                source: self.source,
                workspace: self.workspace,
            },
            Inputs::Integration(Endpoints {
                base,
                ours: self.ours,
                theirs: self.theirs,
            }),
            self.transaction,
            limits,
            cx,
        )?;
        Ok(json!({
            "genesis": receipt.revision, "checkpoint": receipt.revision,
            "workspace_branch": self.workspace, "base": base, "workspace_receipt": receipt,
        }))
    }
}
