// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Assemble a structured replay plan from exact command-line selections.

use super::{WorkflowLimits, start_selected};
use bimv_core::{
    ContentId, MaintenanceLimits, Repository, Result, TransactionId, WorkflowOperationId,
    adapter::OperationContext,
    workflow::{Inputs, Onto, ReplayInputs, Roles, SourceRevisions},
};
use clap::Args;
use serde_json::{Value, json};
use std::path::PathBuf;

#[derive(Args)]
pub(crate) struct ReplayArgs {
    path: PathBuf,
    /// Branch to update later, when the replay is explicitly published.
    #[arg(long)]
    source: String,
    /// Exact original source tip. Retain it for retries after publication.
    #[arg(long)]
    source_tip: ContentId,
    /// Excluded ancestor of the original source tip.
    #[arg(long)]
    boundary: ContentId,
    /// Exact revision on which to replay the selected changes.
    #[arg(long)]
    onto: ContentId,
    /// Additionally guard the destination branch at the selected onto revision.
    #[arg(long)]
    onto_branch: Option<String>,
    /// Unique operation ID used to name the workspace, candidate and archive.
    #[arg(long)]
    operation: WorkflowOperationId,
    /// Transaction ID for the original start request and its exact retries.
    #[arg(long)]
    transaction: TransactionId,
    #[command(flatten)]
    pub(super) limits: WorkflowLimits,
}

impl ReplayArgs {
    pub(super) fn start(
        &self,
        limits: MaintenanceLimits,
        cx: &mut OperationContext<'_>,
    ) -> Result<Value> {
        let repo = Repository::open(&self.path)?;
        let sources = repo.workflow_replay_sources(self.boundary, self.source_tip, cx)?;
        let onto = match self.onto_branch.as_deref() {
            Some(branch) => Onto::Observed {
                branch,
                revision: self.onto,
            },
            None => Onto::Pinned(self.onto),
        };
        let operation = self.operation;
        let candidate = format!("workflow/candidate/{operation}");
        let archive = format!("workflow/archive/{operation}");
        let workspace = format!("workflow/replay/{operation}");
        let receipt = start_selected(
            &repo,
            operation,
            Roles::LinearReplay {
                source: &self.source,
                candidate: &candidate,
                archive: &archive,
                workspace: &workspace,
            },
            Inputs::LinearReplay(ReplayInputs {
                boundary: self.boundary,
                original_tip: self.source_tip,
                onto,
                sources: SourceRevisions::new(&sources),
            }),
            self.transaction,
            limits,
            cx,
        )?;
        Ok(json!({
            "genesis": receipt.revision, "checkpoint": receipt.revision, "workspace_receipt": receipt,
            "workspace_branch": workspace, "candidate_branch": candidate, "archive_branch": archive,
            "source_revisions": sources.len(),
        }))
    }
}
