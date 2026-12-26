// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Bounded host projection input for an initial editable revision.
use crate::editor_service::{require_incremental, require_working_branch};
use bimv_core::adapter::{
    Clock, NeverCancelled, OperationContext, OperationLimits, RecordSink, codec,
    native::{ImportModel, StagedRecordSave},
};
use bimv_core::{Error, ProjectId, Repository, RepositoryProfile, Result, TransactionId};
use clap::Args;
use serde_json::{Value, json};
use std::{
    io::{self, IsTerminal, Read},
    path::PathBuf,
    time::{Duration, Instant},
};

pub(crate) const MAGIC: &[u8; 8] = b"BIMVPRJ1";
pub(crate) const MAX_ENVELOPE_BYTES: usize = 1 << 20;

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

struct Input<R> {
    reader: R,
    remaining: usize,
}

impl<R: Read> Input<R> {
    fn read(&mut self, bytes: &mut [u8]) -> Result<()> {
        if bytes.len() > self.remaining {
            return Err(Error::Limit("projection stream bytes"));
        }
        self.reader.read_exact(bytes).map_err(|error| {
            if error.kind() == io::ErrorKind::UnexpectedEof {
                Error::Invalid("truncated projection stream".into())
            } else {
                Error::Io(error)
            }
        })?;
        self.remaining -= bytes.len();
        Ok(())
    }

    fn field<T>(
        &mut self,
        cx: &mut OperationContext<'_>,
        decode: impl FnOnce(&[u8], &mut OperationContext<'_>) -> Result<T>,
    ) -> Result<T> {
        cx.check()?;
        let mut length = [0; 4];
        self.read(&mut length)?;
        let length = u32::from_be_bytes(length) as usize;
        if length > MAX_ENVELOPE_BYTES || length > self.remaining {
            return Err(Error::Limit("projection envelope bytes"));
        }
        cx.reserve_staging(length)?;
        let result = (|| {
            let mut bytes = Vec::new();
            bytes
                .try_reserve_exact(length)
                .map_err(|_| Error::Limit("projection envelope allocation"))?;
            bytes.resize(length, 0);
            self.read(&mut bytes)?;
            decode(&bytes, cx)
        })();
        cx.release_staging(length)?;
        result
    }

    fn require_eof(&mut self) -> Result<()> {
        let mut byte = [0];
        loop {
            match self.reader.read(&mut byte) {
                Ok(0) => return Ok(()),
                Ok(_) => return Err(Error::Invalid("trailing projection stream bytes".into())),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error.into()),
            }
        }
    }
}

pub(crate) fn run(args: ImportArgs) -> Result<Value> {
    let stdin = io::stdin();
    if stdin.is_terminal() {
        return Err(Error::Invalid(
            "import-records requires a projection stream on stdin".into(),
        ));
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
    limits.max_value_bytes = MAX_ENVELOPE_BYTES;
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
    let mut input = Input {
        reader: stdin.lock(),
        remaining: args.max_bytes,
    };
    let mut magic = [0; 8];
    input.read(&mut magic)?;
    if &magic != MAGIC {
        return Err(Error::Invalid(
            "unsupported projection stream version".into(),
        ));
    }
    let declaration = input.field(&mut cx, codec::decode_declaration)?;
    if declaration.project != args.project {
        return Err(Error::Invalid(
            "adapter declaration belongs to another project".into(),
        ));
    }
    require_incremental(&declaration)?;
    let mut count = [0; 8];
    input.read(&mut count)?;
    let records = usize::try_from(u64::from_be_bytes(count))
        .ok()
        .filter(|&count| count <= args.max_records)
        .ok_or(Error::Limit("projection records"))?;
    let mut staged = StagedRecordSave::new(&args.path, args.max_bytes, records, &cx)?;
    for _ in 0..records {
        input.field(&mut cx, |bytes, cx| {
            let (_, record) = codec::decode_record_envelope(bytes, cx)?;
            staged.record(record, cx)
        })?;
    }
    input.require_eof()?;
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
