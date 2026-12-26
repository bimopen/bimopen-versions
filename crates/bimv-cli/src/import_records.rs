// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Bounded host projection input for an initial editable revision.
use crate::editor_service::{require_incremental, require_working_branch};
use bimv_core::adapter::{
    Clock, NeverCancelled, OperationContext, OperationLimits,
    native::{ImportModel, StagedRecordSave},
    projection::{MAX_ENVELOPE_BYTES, ProjectionLimits, ProjectionReader},
};
use bimv_core::{Error, ProjectId, Repository, RepositoryProfile, Result, TransactionId};
use clap::Args;
use serde_json::{Value, json};
use std::{
    io::{self, IsTerminal},
    path::PathBuf,
    time::{Duration, Instant},
};

const DEFAULT_IMPORT_ENVELOPE_BYTES: usize = 1 << 20;

#[derive(Args)]
pub(crate) struct ImportArgs {
    path: PathBuf,
    /// Independently expected project identity.
    #[arg(long)]
    project: ProjectId,
    /// Existing, empty working branch for the initial revision.
    #[arg(long)]
    branch: String,
    /// Use the same transaction ID for an exact retry.
    #[arg(long)]
    transaction: TransactionId,
    #[arg(long, default_value = "Import initial model records")]
    message: String,
    /// Maximum number of model records, excluding the declaration.
    #[arg(long, default_value_t = OperationLimits::default().max_records)]
    max_records: usize,
    /// Maximum total bytes of the input stream, including framing.
    #[arg(long, default_value_t = 512 << 20)]
    max_bytes: usize,
    /// Maximum bytes for one encoded declaration or record envelope.
    #[arg(long, default_value_t = DEFAULT_IMPORT_ENVELOPE_BYTES)]
    max_envelope_bytes: usize,
    /// Logical staging allowance for the record index and buffers.
    #[arg(long, default_value_t = 512 << 20)]
    max_staging_bytes: usize,
    /// Cooperative time limit for reading, staging, and writing.
    #[arg(long, default_value_t = 600)]
    max_seconds: u64,
}

struct ProcessClock(Instant);
impl Clock for ProcessClock {
    fn now(&self) -> Duration {
        self.0.elapsed()
    }
}

pub(crate) fn run(args: ImportArgs) -> Result<Value> {
    let stdin = io::stdin();
    if stdin.is_terminal() {
        return Err(Error::Invalid(
            "import-records requires a projection stream on stdin".into(),
        ));
    }
    if !(1..=MAX_ENVELOPE_BYTES).contains(&args.max_envelope_bytes) {
        return Err(Error::Limit("projection envelope bytes"));
    }
    require_working_branch(&args.branch)?;
    let mut repository = Repository::open(&args.path)?;
    if repository.project() != args.project
        || repository.profile()? != RepositoryProfile::LocalDraft
    {
        return Err(Error::Invalid(
            "expected project with the LocalDraft profile".into(),
        ));
    }
    repository.check_storage_health()?;
    repository.head(&args.branch)?;
    let mut limits = repository.draft_limits();
    limits.max_changes = args
        .max_records
        .checked_add(1)
        .ok_or(Error::Limit("projection records"))?;
    limits.max_value_bytes = args.max_envelope_bytes;
    limits.max_commit_bytes = args.max_bytes;
    if args.message.len() > limits.max_message_bytes {
        return Err(Error::Limit("projection commit message"));
    }
    repository.set_limits(limits)?;

    let clock = ProcessClock(Instant::now());
    // Each record is decoded, staged, and on retry checked in two retained scans.
    let mut cx = OperationContext::new(
        OperationLimits {
            max_records: args.max_records.saturating_mul(4),
            max_record_bytes: args.max_bytes.saturating_mul(4),
            max_input_bytes: args.max_bytes.saturating_mul(4),
            max_output_bytes: args.max_bytes,
            max_work: args
                .max_bytes
                .saturating_mul(16)
                .saturating_add(args.max_records.saturating_mul(512)),
            max_staging_bytes: args.max_staging_bytes,
            max_duration: Duration::from_secs(args.max_seconds),
            ..OperationLimits::default()
        },
        &clock,
        &NeverCancelled,
    )?;
    let input = ProjectionReader::open_with_limits(
        stdin.lock(),
        args.project,
        ProjectionLimits {
            records: args.max_records,
            bytes: args.max_bytes,
            envelope_bytes: args.max_envelope_bytes,
        },
        None,
        &mut cx,
    )?;
    require_incremental(input.declaration())?;
    let records = input.records();
    let mut staged = StagedRecordSave::new(&args.path, args.max_bytes, records, &cx)?;
    let declaration = input.visit(&mut staged, &mut cx)?;
    let receipt = staged.import(
        &repository,
        &ImportModel {
            branch: &args.branch,
            transaction: args.transaction,
            declaration: &declaration,
            message: &args.message,
        },
        &mut cx,
    )?;
    Ok(
        json!({"receipt": receipt, "records": records, "semantically_validated": false, "shared_admission": false}),
    )
}
