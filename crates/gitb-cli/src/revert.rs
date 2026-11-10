// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use clap::{Args, Subcommand};
use gitb_core::{
    ContentId, Repository, RevertLimits, RevertRequest, RevertSelection, TransactionId,
};
use serde_json::{Value, json};
use std::path::PathBuf;

#[derive(Subcommand)]
pub(crate) enum RevertCommand {
    /// Show which changed records can be reverted at an exact model revision.
    Preview {
        #[command(flatten)]
        selection: SelectionArgs,
    },
    /// Create a compensating local draft while retaining the original history.
    Apply {
        #[command(flatten)]
        selection: SelectionArgs,
        #[arg(long, default_value = "main")]
        branch: String,
        #[arg(long)]
        transaction: TransactionId,
        /// Accept a whole-record result without adapter validation.
        #[arg(long)]
        allow_unvalidated: bool,
        /// Optional explanation stored with the reverted revision ID.
        #[arg(long, default_value = "")]
        message: String,
    },
}

#[derive(Args)]
pub(crate) struct SelectionArgs {
    path: PathBuf,
    revision: ContentId,
    #[arg(long)]
    expected_head: ContentId,
    /// One-based parent number, required when reverting a merge.
    #[arg(long)]
    mainline: Option<usize>,
}

impl SelectionArgs {
    fn open(self) -> gitb_core::Result<(Repository, RevertSelection)> {
        Ok((
            Repository::open(self.path)?,
            RevertSelection {
                revision: self.revision,
                expected_head: self.expected_head,
                mainline: self.mainline,
            },
        ))
    }
}

pub(crate) fn run(command: RevertCommand) -> gitb_core::Result<Value> {
    let limits = RevertLimits::default();
    Ok(match command {
        RevertCommand::Preview { selection } => {
            let (repo, selection) = selection.open()?;
            json!(repo.plan_local_revert(selection, limits)?)
        }
        RevertCommand::Apply {
            selection,
            branch,
            transaction,
            allow_unvalidated,
            message,
        } => {
            let (repo, selection) = selection.open()?;
            let receipt = repo.revert_local_draft(
                &RevertRequest {
                    selection,
                    branch,
                    transaction,
                    allow_unvalidated,
                    message,
                },
                limits,
            )?;
            json!({"reverted": selection.revision, "receipt": receipt, "semantically_validated": false})
        }
    })
}
