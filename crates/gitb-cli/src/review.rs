// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use clap::Subcommand;
use gitb_core::{
    ContentId, Repository, TransactionId,
    review::{Anchor, Proposal},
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
        /// Opening transaction ID, also used to identify the review.
        #[arg(long)]
        transaction: TransactionId,
        #[arg(long)]
        title: String,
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

pub(crate) fn run(command: ReviewCommand) -> Result<Value> {
    let result = match command {
        ReviewCommand::Open {
            path,
            source_branch,
            source,
            destination_branch,
            destination,
            base,
            candidate,
            transaction,
            title,
        } => {
            let repo = Repository::open(path)?;
            let receipt = repo.open_local_review(
                transaction,
                Proposal {
                    source_branch,
                    source,
                    destination_branch,
                    destination,
                    base,
                    candidate,
                    title,
                },
                GraphLimits::default(),
            )?;
            json!({"review": transaction, "receipt": receipt})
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
