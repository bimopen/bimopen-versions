// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Record-exact native 2027 archival history through the shared adapter writer.

use crate::bimopen::NativeLimits;
use bimv_bimopen::{
    AdapterLimits,
    native::archive2027::{self, ArchiveAdapter, ArchiveDiffOptions, ArchiveSource},
};
use bimv_core::{
    ContentId, Limits, ProjectId, Repository, TransactionId,
    adapter::{
        AdapterDeclaration, Clock, ModelAdapter, NeverCancelled, OperationContext, OperationLimits,
        RecordSource,
        native::{ImportModel, ReplacementBase, StagedRecordSave},
        projection::{ExportedProjection, ProjectionReader},
    },
    tree::ChangeLimits,
};
use clap::{Args, Subcommand};
use serde_json::{Value, json};
use std::{
    io::BufReader,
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
        /// Shared logical staging allowance for the record index and transient buffers.
        #[arg(long)]
        max_staging_bytes: Option<usize>,
        /// Use a smaller payload spool by rereading indexed rows from the pinned input.
        #[arg(long, requires = "expected_head")]
        max_spool_bytes: Option<usize>,
        #[command(flatten)]
        limits: NativeLimits,
    },
    /// Compare exact native table rows between two archive revisions.
    Diff {
        path: PathBuf,
        before: ContentId,
        after: ContentId,
        /// Limit samples to one native table while retaining the complete totals.
        #[arg(long)]
        table: Option<String>,
        /// Maximum sampled rows. Zero returns counts only.
        #[arg(long, default_value_t = 100, value_parser = clap::value_parser!(u16).range(0..=1000))]
        limit: u16,
        /// Maximum structural node reads in the comparison.
        #[arg(long, default_value_t = ChangeLimits::default().max_node_reads)]
        max_node_reads: u64,
        /// Maximum changed projected records, including the table inventory.
        #[arg(long, default_value_t = ChangeLimits::default().max_changes)]
        max_changes: usize,
        /// Cumulative logical record checks across both openings and the comparison.
        #[arg(long, default_value_t = 4_000_000)]
        max_record_checks: usize,
        /// Cumulative input bytes charged across both openings and the comparison.
        #[arg(long, default_value_t = 1 << 30)]
        max_input_bytes: usize,
    },
    /// Reconstruct a native file from an editor projection and its exact receipt.
    Materialize(Box<MaterializeArgs>),
    /// Reconstruct the archived native rows in a new file.
    Export {
        path: PathBuf,
        revision: ContentId,
        output: PathBuf,
        /// Verify the revision while staging the native output in one full scan.
        #[arg(long)]
        single_pass: bool,
        #[command(flatten)]
        limits: NativeLimits,
    },
}

#[derive(Args)]
pub(crate) struct MaterializeArgs {
    projection: PathBuf,
    output: PathBuf,
    /// Receipt returned by export_projection, stored as a JSON object.
    #[arg(long)]
    receipt: PathBuf,
    /// Independently expected project identity.
    #[arg(long)]
    project: ProjectId,
    /// Revision selected independently of the detached receipt.
    #[arg(long)]
    expected_revision: Option<ContentId>,
    /// Projection checksum obtained independently of the detached receipt.
    #[arg(long)]
    expected_checksum: Option<ContentId>,
    #[command(flatten)]
    limits: NativeLimits,
}

struct ProcessClock(Instant);
impl Clock for ProcessClock {
    fn now(&self) -> Duration {
        self.0.elapsed()
    }
}

fn operation_limits(limits: AdapterLimits, indexed_update: bool) -> OperationLimits {
    let framed = limits
        .max_total_bytes
        .saturating_add(limits.max_records.saturating_mul(96));
    // Indexed updates can charge a complete source visit, its staged envelopes,
    // the predecessor checks, source point reads and replacement encodes, then
    // reread the retained result and its source when returning an exact retry.
    let record_passes = if indexed_update { 10 } else { 8 };
    OperationLimits {
        max_key_bytes: limits.max_key_bytes,
        max_value_bytes: limits.max_record_bytes,
        max_records: limits
            .max_records
            .saturating_add(2)
            .saturating_mul(record_passes),
        max_record_bytes: framed.saturating_mul(record_passes),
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
            max_staging_bytes,
            max_spool_bytes,
            limits,
        } => {
            let limits = limits.adapter();
            let indexed_update = max_spool_bytes.is_some();
            let mut budget = operation_limits(limits, indexed_update);
            if let Some(max_staging_bytes) = max_staging_bytes {
                budget.max_staging_bytes = max_staging_bytes;
            }
            let mut cx = OperationContext::new(budget, &clock, &NeverCancelled)?;
            let mut repo = Repository::open(&path)?;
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
            let max_spool_bytes = max_spool_bytes
                .unwrap_or(draft.max_commit_bytes)
                .min(draft.max_commit_bytes);
            repo.set_limits(draft)?;
            let adapter = ArchiveAdapter::default();
            let incoming = ArchiveSource::open(source, limits)?;
            let previous = expected_head
                .map(|revision| {
                    ReplacementBase::open(&repo, revision, adapter.descriptor(), &mut cx)
                })
                .transpose()?;
            // The archive emits its table inventory in addition to the native rows.
            let mut staged = StagedRecordSave::new(
                &path,
                max_spool_bytes,
                limits.max_records.saturating_add(1),
                &cx,
            )?;
            if !indexed_update && let Err(error) = incoming.visit(&mut staged, &mut cx) {
                let _ = staged.discard(&mut cx);
                return Err(error.into());
            }
            let receipt = if let Some(previous) = &previous {
                let receipt = if indexed_update {
                    staged.replace_revision_from_source(
                        previous,
                        &branch,
                        transaction,
                        &message,
                        &incoming,
                        &mut cx,
                    )?
                } else {
                    staged.replace_revision(previous, &branch, transaction, &message, &mut cx)?
                };
                if receipt.is_none() && repo.head(&branch)? != expected_head {
                    return Err(bimv_core::Error::HeadChanged.into());
                }
                receipt
            } else {
                let declaration = AdapterDeclaration {
                    project: repo.project(),
                    lineage: Vec::new(),
                    descriptor: adapter.descriptor().clone(),
                };
                Some(staged.import(
                    &repo,
                    &ImportModel {
                        branch: &branch,
                        transaction,
                        declaration: &declaration,
                        message: &message,
                    },
                    &mut cx,
                )?)
            };
            let revision = receipt
                .as_ref()
                .map(|receipt| receipt.revision)
                .or(expected_head);
            json!({"revision":revision,"receipt":receipt,"unchanged":receipt.is_none(),"native_format":2027,"archive_only":true})
        }
        ArchiveCommand::Diff {
            path,
            before,
            after,
            table,
            limit,
            max_node_reads,
            max_changes,
            max_record_checks,
            max_input_bytes,
        } => {
            let mut cx = OperationContext::new(
                OperationLimits {
                    max_records: max_record_checks,
                    max_record_bytes: max_input_bytes,
                    max_input_bytes,
                    max_work: max_input_bytes.saturating_mul(32),
                    max_duration: Duration::from_secs(600),
                    ..OperationLimits::default()
                },
                &clock,
                &NeverCancelled,
            )?;
            let repo = Repository::open(path)?;
            let diff = archive2027::diff(
                &repo,
                before,
                after,
                ArchiveDiffOptions {
                    table: table.as_deref(),
                    max_samples: usize::from(limit),
                    comparison: ChangeLimits {
                        max_node_reads,
                        max_read_bytes: max_node_reads.saturating_mul(128),
                        max_changes,
                        max_work: max_node_reads
                            .saturating_add(max_changes as u64)
                            .saturating_mul(4),
                        ..ChangeLimits::default()
                    },
                },
                &mut cx,
            )?;
            json!({"before":before,"after":after,"diff":diff,"native_format":2027,"archive_only":true})
        }
        ArchiveCommand::Materialize(args) => {
            let MaterializeArgs {
                projection,
                output,
                receipt,
                project,
                expected_revision,
                expected_checksum,
                limits,
            } = *args;
            let limits = limits.adapter();
            let maximum = limits
                .max_total_bytes
                .saturating_add(limits.max_records.saturating_mul(96))
                .saturating_add(1 << 20);
            let receipt = crate::input::read_regular(
                &receipt,
                8 << 10,
                "projection receipt",
                "projection receipt bytes",
            )?;
            let receipt: ExportedProjection = serde_json::from_slice(&receipt)?;
            if expected_revision.is_some_and(|expected| expected != receipt.revision) {
                return Err(
                    "projection receipt revision differs from the expected revision".into(),
                );
            }
            if expected_checksum.is_some_and(|expected| expected != receipt.checksum) {
                return Err(
                    "projection receipt checksum differs from the expected checksum".into(),
                );
            }
            let (file, bytes) = crate::input::open_regular(
                &projection,
                maximum,
                "model projection",
                "projection stream bytes",
            )?;
            if bytes != receipt.bytes || receipt.semantically_validated {
                return Err("invalid editor projection receipt".into());
            }
            let mut cx =
                OperationContext::new(operation_limits(limits, false), &clock, &NeverCancelled)?;
            let reader = ProjectionReader::open(
                BufReader::new(file),
                project,
                limits.max_records.saturating_add(1),
                maximum,
                Some(receipt.expectation()),
                &mut cx,
            )?;
            let rows = archive2027::materialize_projection(reader, output, limits, &mut cx)?;
            json!({"revision":receipt.revision,"checksum":receipt.checksum,"rows":rows,"native_format":2027,"archive_only":true})
        }
        ArchiveCommand::Export {
            path,
            revision,
            output,
            single_pass,
            limits,
        } => {
            let limits = limits.adapter();
            let mut cx =
                OperationContext::new(operation_limits(limits, false), &clock, &NeverCancelled)?;
            let repo = Repository::open(path)?;
            let rows = if single_pass {
                archive2027::export_single_pass(&repo, revision, output, limits, &mut cx)?
            } else {
                archive2027::export(&repo, revision, output, limits, &mut cx)?
            };
            json!({"revision":revision,"rows":rows,"native_format":2027,"archive_only":true})
        }
    })
}
