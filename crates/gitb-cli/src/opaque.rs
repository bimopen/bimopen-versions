// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Local file versioning through the opaque adapter and ordinary draft history.

use crate::adapter_save::Records;
use clap::{Args, Subcommand};
use gitb_core::{
    ContentId, Error, Repository, Result as CoreResult, TransactionId,
    adapter::{
        AdapterDeclaration, ByteSink, ByteSource, Clock, FileAdapter, ModelAdapter, NeverCancelled,
        OperationContext, OperationLimits,
        native::{ImportModel, NativeRecordSnapshot, import_new_model},
        opaque::OpaqueAdapter,
        opaque_diff::{BinaryBlock, BinaryChunkChange, BinaryDiffSink, compare_files},
    },
};
use serde_json::{Value, json};
use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
// Leave room in the default 16 MiB draft for chunk framing and declarations.
pub(crate) const MAX_SAVE_BYTES: usize = 15 << 20;

#[derive(Subcommand)]
pub(crate) enum OpaqueCommand {
    /// Save a binary file to an empty branch or update an exact predecessor.
    Save(SaveArgs),
    /// Restore the exact bytes of a revision to a new file.
    Export {
        path: PathBuf,
        revision: ContentId,
        output: PathBuf,
    },
    /// Compare verified fixed-size blocks from two revisions.
    Diff {
        path: PathBuf,
        before: ContentId,
        after: ContentId,
        /// Maximum number of changed blocks to include in the output.
        #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u8).range(0..=100))]
        limit: u8,
    },
}

#[derive(Args)]
pub(crate) struct SaveArgs {
    path: PathBuf,
    input: PathBuf,
    #[arg(long, default_value = "main")]
    branch: String,
    #[arg(long)]
    transaction: TransactionId,
    /// Exact prior revision for an update. Omit for an empty branch.
    #[arg(long)]
    expected_head: Option<ContentId>,
    #[arg(long, default_value = "Save opaque file")]
    message: String,
}

struct ProcessClock(Instant);
impl Clock for ProcessClock {
    fn now(&self) -> Duration {
        self.0.elapsed()
    }
}

struct Input<'a>(&'a [u8]);
impl ByteSource for Input<'_> {
    fn read(&mut self, buffer: &mut [u8], cx: &mut OperationContext<'_>) -> CoreResult<usize> {
        let count = self.0.read(buffer)?;
        cx.charge_input(count)?;
        Ok(count)
    }
}

struct Output<W> {
    writer: W,
    bytes: usize,
}
impl<W: Write> ByteSink for Output<W> {
    fn write(&mut self, bytes: &[u8], cx: &mut OperationContext<'_>) -> CoreResult<()> {
        cx.charge_output(bytes.len())?;
        self.bytes += bytes.len();
        self.writer.write_all(bytes)?;
        Ok(())
    }
}

fn open_opaque<'repo>(
    repository: &'repo Repository,
    revision: ContentId,
    adapter: &OpaqueAdapter,
    cx: &mut OperationContext<'_>,
) -> CoreResult<NativeRecordSnapshot<'repo>> {
    let snapshot = NativeRecordSnapshot::open(repository, revision, cx)?;
    if &snapshot.declaration().descriptor != adapter.descriptor() {
        return Err(Error::Invalid("revision uses another adapter".into()));
    }
    Ok(snapshot)
}

fn save(args: SaveArgs, adapter: &OpaqueAdapter, cx: &mut OperationContext<'_>) -> Result<Value> {
    let bytes = crate::input::read_regular(
        &args.input,
        MAX_SAVE_BYTES,
        "opaque file",
        "opaque save file bytes",
    )?;
    let file_bytes = bytes.len();
    let mut incoming = Records::default();
    let report = adapter.decompose(&mut Input(&bytes), &mut incoming, cx)?;
    drop(bytes);
    let repo = Repository::open(args.path)?;
    let receipt = if let Some(base) = args.expected_head {
        let snapshot = open_opaque(&repo, base, adapter, cx)?;
        adapter.recompose(
            &snapshot,
            &mut Output {
                writer: io::sink(),
                bytes: 0,
            },
            cx,
        )?;
        crate::adapter_save::replace(
            &snapshot,
            args.branch,
            args.transaction,
            args.message,
            incoming,
            cx,
        )?
        .ok_or_else(|| Error::Invalid("opaque file matches the selected revision".into()))?
    } else {
        let declaration = AdapterDeclaration {
            project: repo.project(),
            lineage: Vec::new(),
            descriptor: adapter.descriptor().clone(),
        };
        import_new_model(
            &repo,
            &ImportModel {
                branch: &args.branch,
                transaction: args.transaction,
                declaration: &declaration,
                message: &args.message,
            },
            &incoming,
            cx,
        )?
    };
    Ok(
        json!({"receipt": receipt, "file_bytes": file_bytes, "records": report.records,
              "semantically_validated": false, "shared_admission": false}),
    )
}

fn export(
    repo: &Repository,
    revision: ContentId,
    path: &Path,
    adapter: &OpaqueAdapter,
    cx: &mut OperationContext<'_>,
) -> Result<Value> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    if !fs::symlink_metadata(parent)?.is_dir() {
        return Err(Error::Invalid(
            "opaque output requires an existing real parent directory".into(),
        )
        .into());
    }
    let snapshot = open_opaque(repo, revision, adapter, cx)?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    let mut output = Output {
        writer: temporary.as_file_mut(),
        bytes: 0,
    };
    let report = adapter.recompose(&snapshot, &mut output, cx)?;
    let file_bytes = output.bytes;
    temporary.as_file().sync_all()?;
    temporary
        .persist_noclobber(path)
        .map_err(|error| error.error)?;
    #[cfg(unix)]
    fs::File::open(parent)?.sync_all()?;
    Ok(json!({"revision": revision, "file_bytes": file_bytes, "records": report.records}))
}

struct Samples {
    limit: usize,
    rows: Vec<Value>,
}
fn block(value: BinaryBlock) -> Value {
    json!({"length": value.length, "digest": value.digest})
}
impl BinaryDiffSink for Samples {
    fn changed(
        &mut self,
        change: BinaryChunkChange,
        _: &mut OperationContext<'_>,
    ) -> CoreResult<()> {
        if self.rows.len() < self.limit {
            self.rows.push(json!({"ordinal": change.ordinal, "offset": change.offset,
                                  "before": change.before.map(block), "after": change.after.map(block)}));
        }
        Ok(())
    }
}

pub(crate) fn run(command: OpaqueCommand) -> Result<Value> {
    let clock = ProcessClock(Instant::now());
    let limits = OperationLimits {
        max_work: 512 << 20,
        ..OperationLimits::default()
    };
    let mut cx = OperationContext::new(limits, &clock, &NeverCancelled)?;
    let adapter = OpaqueAdapter::default();
    match command {
        OpaqueCommand::Save(args) => save(args, &adapter, &mut cx),
        OpaqueCommand::Export {
            path,
            revision,
            output,
        } => export(
            &Repository::open(path)?,
            revision,
            &output,
            &adapter,
            &mut cx,
        ),
        OpaqueCommand::Diff {
            path,
            before,
            after,
            limit,
        } => {
            let repo = Repository::open(path)?;
            let old = open_opaque(&repo, before, &adapter, &mut cx)?;
            let new = open_opaque(&repo, after, &adapter, &mut cx)?;
            let mut samples = Samples {
                limit: usize::from(limit),
                rows: Vec::new(),
            };
            let report = compare_files(&adapter, &old, &new, &mut samples, &mut cx)?;
            Ok(json!({
                "before":{"revision": before, "length": report.before.length, "digest": report.before.digest},
                "after":{"revision": after, "length": report.after.length, "digest": report.after.digest},
                "block_bytes": report.block_bytes, "changed_blocks": report.changed_blocks,
                "truncated": samples.rows.len() < report.changed_blocks, "blocks": samples.rows,
            }))
        }
    }
}
