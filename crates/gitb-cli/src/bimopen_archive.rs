// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Record-exact native 2027 archival history through the shared adapter writer.

use crate::{adapter_save::Records, bimopen::NativeLimits};
use clap::Subcommand;
use gitb_bimopen::{
    AdapterLimits,
    native::archive2027::{self, ArchiveAdapter, ArchiveSource},
};
use gitb_core::{
    ContentId, Limits, Repository, TransactionId,
    adapter::{
        AdapterDeclaration, Clock, ModelAdapter, NeverCancelled, OperationContext, OperationLimits,
        RecordSource,
        native::{ImportModel, NativeRecordSnapshot, import_new_model},
    },
};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Subcommand)]
pub(crate) enum ArchiveCommand {
    /// Archive a complete native copy on an empty branch or against an exact predecessor.
    Import {
        path: PathBuf,
        source: PathBuf,
        #[arg(long, default_value = "main")]
        branch: String,
        #[arg(long)]
        transaction: TransactionId,
        /// Exact predecessor for updates. Omit when the branch is empty.
        #[arg(long)]
        expected_head: Option<ContentId>,
        #[arg(long, default_value = "Archive native model")]
        message: String,
        #[command(flatten)]
        limits: NativeLimits,
    },
    /// Reconstruct the archived native rows in a new file.
    Export {
        path: PathBuf,
        revision: ContentId,
        output: PathBuf,
        #[command(flatten)]
        limits: NativeLimits,
    },
}

struct ProcessClock(Instant);
impl Clock for ProcessClock {
    fn now(&self) -> Duration {
        self.0.elapsed()
    }
}

fn operation_limits(limits: AdapterLimits) -> OperationLimits {
    let framed = limits
        .max_total_bytes
        .saturating_add(limits.max_records.saturating_mul(96));
    OperationLimits {
        max_key_bytes: limits.max_key_bytes,
        max_value_bytes: limits.max_record_bytes,
        max_records: limits.max_records.saturating_add(2).saturating_mul(8),
        max_record_bytes: framed.saturating_mul(8),
        max_input_bytes: framed.saturating_mul(8),
        max_output_bytes: framed.saturating_mul(8),
        max_work: framed.saturating_mul(32),
        max_staging_bytes: framed.saturating_mul(4),
        max_duration: Duration::from_secs(600),
        ..OperationLimits::default()
    }
}

pub(crate) fn run(command: ArchiveCommand) -> Result<Value> {
    let clock = ProcessClock(Instant::now());
    Ok(match command {
        ArchiveCommand::Import {
            path,
            source,
            branch,
            transaction,
            expected_head,
            message,
            limits,
        } => {
            let limits = limits.adapter();
            let mut cx = OperationContext::new(operation_limits(limits), &clock, &NeverCancelled)?;
            let mut repo = Repository::open(path)?;
            let draft = Limits {
                max_changes: limits.max_records.saturating_add(2).saturating_mul(2),
                max_value_bytes: limits
                    .max_record_bytes
                    .saturating_add(limits.max_key_bytes)
                    .saturating_add(96),
                max_commit_bytes: limits
                    .max_total_bytes
                    .saturating_add(limits.max_records.saturating_mul(96))
                    .saturating_add(4096),
                ..Limits::default()
            };
            repo.set_limits(draft)?;
            let adapter = ArchiveAdapter::default();
            let incoming = ArchiveSource::open(source, limits)?;
            let receipt = if let Some(base) = expected_head {
                let previous = NativeRecordSnapshot::open(&repo, base, &mut cx)?;
                if &previous.declaration().descriptor != adapter.descriptor() {
                    return Err("predecessor is not a native 2027 archive".into());
                }
                let mut staged = Records::default();
                incoming.visit(&mut staged, &mut cx)?;
                let receipt = crate::adapter_save::replace(
                    &previous,
                    branch.clone(),
                    transaction,
                    message,
                    staged,
                    &mut cx,
                )?;
                if receipt.is_none() && repo.head(&branch)? != Some(base) {
                    return Err(gitb_core::Error::HeadChanged.into());
                }
                receipt
            } else {
                let declaration = AdapterDeclaration {
                    project: repo.project(),
                    lineage: Vec::new(),
                    descriptor: adapter.descriptor().clone(),
                };
                Some(import_new_model(
                    &repo,
                    &ImportModel {
                        branch: &branch,
                        transaction,
                        declaration: &declaration,
                        message: &message,
                    },
                    &incoming,
                    &mut cx,
                )?)
            };
            let revision = receipt
                .as_ref()
                .map(|receipt| receipt.revision)
                .or(expected_head);
            json!({"revision":revision,"receipt":receipt,"unchanged":receipt.is_none(),"native_format":2027,"archive_only":true})
        }
        ArchiveCommand::Export {
            path,
            revision,
            output,
            limits,
        } => {
            let limits = limits.adapter();
            let mut cx = OperationContext::new(operation_limits(limits), &clock, &NeverCancelled)?;
            let repo = Repository::open(path)?;
            let rows = archive2027::export(&repo, revision, output, limits, &mut cx)?;
            json!({"revision":revision,"rows":rows,"native_format":2027,"archive_only":true})
        }
    })
}
