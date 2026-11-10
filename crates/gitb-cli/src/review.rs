// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use clap::{Args, Subcommand};
use gitb_core::{
    ContentId, Repository, TransactionId,
    review::{Anchor, Proposal, ReplacementRequest},
    revision_graph::GraphLimits,
};
use serde_json::{Value, json};
use std::path::PathBuf;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Subcommand)]
pub(crate) enum ReviewCommand {
    /// Open an unattributed proposal at exact source and destination heads.
    Open {
        path: PathBuf,
        #[arg(long)]
        transaction: TransactionId,
        #[command(flatten)]
        proposal: ProposalArgs,
    },
    /// Close an exact local review head while preserving its history.
    Close {
        path: PathBuf,
        review: TransactionId,
        #[arg(long)]
        expected_head: ContentId,
        #[arg(long)]
        transaction: TransactionId,
        #[arg(long)]
        reason: String,
    },
    /// Atomically open a fresh proposal and supersede the exact prior review head.
    Supersede {
        path: PathBuf,
        review: TransactionId,
        #[arg(long)]
        expected_head: ContentId,
        #[arg(long)]
        transaction: TransactionId,
        /// Opening transaction ID and identifier of the replacement review.
        #[arg(long)]
        replacement: TransactionId,
        #[arg(long)]
        reason: String,
        #[command(flatten)]
        proposal: ProposalArgs,
    },
    /// Add an unattributed comment at an exact review head.
    Comment {
        path: PathBuf,
        review: TransactionId,
        #[arg(long)]
        expected_head: ContentId,
        #[arg(long)]
        transaction: TransactionId,
        /// JSON anchor descriptor. Omit for a project-level comment.
        #[arg(long)]
        anchor: Option<PathBuf>,
        #[arg(long)]
        text: String,
    },
    /// Read retained proposals and comments newest first.
    History {
        path: PathBuf,
        review: TransactionId,
        /// Inclusive immutable event cursor returned by the previous page.
        #[arg(long)]
        start: Option<ContentId>,
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
}

#[derive(Args)]
pub(crate) struct ProposalArgs {
    #[arg(long)]
    source_branch: String,
    #[arg(long)]
    source: ContentId,
    #[arg(long, default_value = "main")]
    destination_branch: String,
    #[arg(long)]
    destination: ContentId,
    #[arg(long)]
    base: ContentId,
    #[arg(long)]
    candidate: Option<ContentId>,
    #[arg(long)]
    title: String,
}

impl From<ProposalArgs> for Proposal {
    fn from(args: ProposalArgs) -> Self {
        Self {
            source_branch: args.source_branch,
            source: args.source,
            destination_branch: args.destination_branch,
            destination: args.destination,
            base: args.base,
            candidate: args.candidate,
            title: args.title,
        }
    }
}

pub(crate) fn run(command: ReviewCommand) -> Result<Value> {
    let result = match command {
        ReviewCommand::Open {
            path,
            transaction,
            proposal,
        } => {
            let repo = Repository::open(path)?;
            let receipt =
                repo.open_local_review(transaction, proposal.into(), GraphLimits::default())?;
            json!({"review": transaction, "receipt": receipt})
        }
        ReviewCommand::Close {
            path,
            review,
            expected_head,
            transaction,
            reason,
        } => {
            let repo = Repository::open(path)?;
            let receipt = repo.close_local_review(review, expected_head, transaction, reason)?;
            json!({"review": review, "receipt": receipt})
        }
        ReviewCommand::Supersede {
            path,
            review,
            expected_head,
            transaction,
            replacement,
            proposal,
            reason,
        } => {
            let repo = Repository::open(path)?;
            let receipts = repo.replace_local_review(
                &ReplacementRequest {
                    review,
                    expected_head,
                    transaction,
                    replacement,
                    proposal: proposal.into(),
                    reason,
                },
                GraphLimits::default(),
            )?;
            json!({"review": review, "receipts": receipts})
        }
        ReviewCommand::Comment {
            path,
            review,
            expected_head,
            transaction,
            anchor,
            text,
        } => {
            let anchor = anchor
                .map(|path| crate::public_json(path, 32 << 10))
                .transpose()?
                .unwrap_or(Anchor::Project);
            let repo = Repository::open(path)?;
            let receipt =
                repo.comment_local_review(review, expected_head, transaction, anchor, text)?;
            json!({"review": review, "receipt": receipt})
        }
        ReviewCommand::History {
            path,
            review,
            start,
            limit,
        } => {
            let repo = Repository::open(path)?;
            serde_json::to_value(repo.local_review_history(review, start, limit)?)?
        }
    };
    Ok(
        json!({"local_review": result, "verified_user_identity": false, "approved": false, "semantically_validated": false, "shared_admission": false}),
    )
}
