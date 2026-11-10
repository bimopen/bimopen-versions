// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Local file versioning through the opaque adapter and ordinary draft history.

use clap::{Args, Subcommand};
use gitb_core::{
    ContentId, Error, Repository, Result as CoreResult, TransactionId,
    adapter::{
        AdapterDeclaration, ByteSink, ByteSource, Clock, FileAdapter, ModelAdapter, NeverCancelled,
        OperationContext, OperationLimits, RecordAddress, RecordAddressRef, RecordBatch,
        RecordChange, RecordRef, RecordSink, RecordSource, codec,
        native::{ImportModel, NativeRecordSnapshot, commit_record_batch, import_new_model},
        opaque::OpaqueAdapter,
        opaque_diff::{BinaryBlock, BinaryChunkChange, BinaryDiffSink, compare_files},
    },
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Read, Write},
    mem::size_of,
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

fn own(address: RecordAddressRef<'_>, cx: &mut OperationContext<'_>) -> CoreResult<RecordAddress> {
    cx.reserve_staging(address.namespace.len() + address.key.len() + size_of::<RecordAddress>())?;
    Ok(RecordAddress {
        namespace: address.namespace.into(),
        key: address.key.into(),
    })
}

#[derive(Default)]
struct Records(BTreeMap<RecordAddress, Vec<u8>>);
impl RecordSink for Records {
    fn record(&mut self, record: RecordRef<'_>, cx: &mut OperationContext<'_>) -> CoreResult<()> {
        cx.reserve_staging(record.value.len() + size_of::<Vec<u8>>() + 64)?;
        let address = own(record.address, cx)?;
        if self.0.insert(address, record.value.to_vec()).is_some() {
            return Err(Error::Integrity("duplicate opaque record address".into()));
        }
        Ok(())
    }
}
impl RecordSource for Records {
    fn visit(&self, out: &mut dyn RecordSink, cx: &mut OperationContext<'_>) -> CoreResult<()> {
        for (address, value) in &self.0 {
            cx.charge_work(1)?;
            cx.charge_input(value.len())?;
            out.record(
                RecordRef {
                    address: address.as_ref(),
                    value,
                },
                cx,
            )?;
        }
        Ok(())
    }

    fn read(
        &self,
        address: RecordAddressRef<'_>,
        out: &mut dyn RecordSink,
        cx: &mut OperationContext<'_>,
    ) -> CoreResult<bool> {
        for (stored, value) in &self.0 {
            cx.charge_work(1)?;
            if stored.as_ref() == address {
                cx.charge_input(value.len())?;
                out.record(RecordRef { address, value }, cx)?;
                return Ok(true);
            }
        }
        Ok(false)
    }
}

struct Changes<'a> {
    incoming: &'a mut Records,
    changes: Vec<RecordChange>,
}
impl RecordSink for Changes<'_> {
    fn record(&mut self, old: RecordRef<'_>, cx: &mut OperationContext<'_>) -> CoreResult<()> {
        let address = own(old.address, cx)?;
        let value = self.incoming.0.remove(&address);
        cx.charge_work(old.value.len())?;
        if value.as_deref() == Some(old.value) {
            return Ok(());
        }
        let envelope = codec::encode_record(old, cx)?;
        cx.charge_work(envelope.len())?;
        self.changes.push(RecordChange {
            address,
            expected_blob: Some(Repository::blob_id(&envelope)),
            value,
        });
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
        let mut changes = Changes {
            incoming: &mut incoming,
            changes: Vec::new(),
        };
        snapshot.visit(&mut changes, cx)?;
        let mut changes = changes.changes;
        changes.extend(incoming.0.into_iter().map(|(address, value)| RecordChange {
            address,
            expected_blob: None,
            value: Some(value),
        }));
        if changes.is_empty() {
            return Err(Error::Invalid("opaque file matches the selected revision".into()).into());
        }
        commit_record_batch(
            &snapshot,
            &RecordBatch {
                project: repo.project(),
                branch: args.branch,
                base,
                declaration: snapshot.declaration_id(),
                transaction: args.transaction,
                changes,
                message: args.message,
            },
            cx,
        )?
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
