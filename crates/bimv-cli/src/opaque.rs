// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Local file versioning through the opaque adapter and ordinary draft history.

use bimv_core::{
    ContentId, Error, Repository, Result as CoreResult, TransactionId,
    adapter::{
        AdapterDeclaration, ByteSink, ByteSource, Clock, FileAdapter, ModelAdapter, NeverCancelled,
        OperationContext, OperationLimits,
        native::{
            FileImportOptions, ImportModel, NativeRecordSnapshot, StagedRecordSave,
            export_file_model, import_file_model,
        },
        opaque::OpaqueAdapter,
        opaque_diff::{BinaryBlock, BinaryChunkChange, BinaryDiffSink, compare_files},
    },
};
use clap::{Args, Subcommand};
use serde_json::{Value, json};
use std::{
    fs,
    io::{self, BufReader, Read, Seek, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
pub(crate) const MAX_SAVE_BYTES: usize = 256 << 20;
// Fixed-size opaque block and declaration envelopes fit comfortably here.
const FRAMING_ALLOWANCE: usize = 1 << 20;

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
    /// Refuse input larger than this many bytes.
    #[arg(long, default_value_t = MAX_SAVE_BYTES as u64, value_parser = clap::value_parser!(u64).range(..=MAX_SAVE_BYTES as u64))]
    max_file_bytes: u64,
    #[arg(long, default_value = "Save opaque file")]
    message: String,
}

struct ProcessClock(Instant);
impl Clock for ProcessClock {
    fn now(&self) -> Duration {
        self.0.elapsed()
    }
}

pub(crate) struct Input {
    reader: BufReader<fs::File>,
    remaining: usize,
    initial_length: usize,
}
impl Input {
    pub(crate) fn from_regular(file: fs::File, length: usize) -> Self {
        Self {
            reader: BufReader::new(file),
            remaining: length,
            initial_length: length,
        }
    }
}
impl ByteSource for Input {
    fn read(&mut self, buffer: &mut [u8], cx: &mut OperationContext<'_>) -> CoreResult<usize> {
        if self.remaining == 0 {
            let current_length = usize::try_from(self.reader.get_ref().metadata()?.len())
                .map_err(|_| Error::Limit("opaque file length"))?;
            if current_length != self.initial_length {
                return Err(Error::Invalid(
                    "opaque file size changed while reading".into(),
                ));
            }
            return Ok(0);
        }
        let cap = buffer.len().min(self.remaining);
        if cap == 0 {
            return Ok(0);
        }
        let count = self.reader.read(&mut buffer[..cap])?;
        if count == 0 {
            return Err(Error::Invalid(
                "opaque file input shrank while reading".into(),
            ));
        }
        self.remaining -= count;
        cx.charge_input(count)?;
        Ok(count)
    }
}

pub(crate) struct Output<W> {
    pub(crate) writer: W,
    pub(crate) bytes: usize,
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
    let (file, file_bytes) = crate::input::open_regular(
        &args.input,
        args.max_file_bytes as usize,
        "opaque file",
        "opaque save file bytes",
    )?;
    let mut repo = Repository::open(&args.path)?;
    let mut limits = repo.draft_limits();
    limits.max_commit_bytes = file_bytes + FRAMING_ALLOWANCE;
    repo.set_limits(limits)?;
    let (receipt, report) = if let Some(base) = args.expected_head {
        let mut incoming = StagedRecordSave::new(
            &args.path,
            limits.max_commit_bytes,
            limits.max_changes - 1,
            cx,
        )?;
        let report = adapter.decompose(
            &mut Input::from_regular(file, file_bytes),
            &mut incoming,
            cx,
        )?;
        let snapshot = open_opaque(&repo, base, adapter, cx)?;
        adapter.recompose(
            &snapshot,
            &mut Output {
                writer: io::sink(),
                bytes: 0,
            },
            cx,
        )?;
        let receipt = incoming
            .replace(&snapshot, &args.branch, args.transaction, &args.message, cx)?
            .ok_or_else(|| Error::Invalid("opaque file matches the selected revision".into()))?;
        (receipt, report)
    } else {
        let declaration = AdapterDeclaration {
            project: repo.project(),
            lineage: Vec::new(),
            descriptor: adapter.descriptor().clone(),
        };
        import_file_model(
            &repo,
            adapter,
            &mut Input::from_regular(file, file_bytes),
            FileImportOptions {
                scratch_directory: &args.path,
                max_spool_bytes: limits.max_commit_bytes,
                max_records: limits.max_changes - 1,
            },
            &ImportModel {
                branch: &args.branch,
                transaction: args.transaction,
                declaration: &declaration,
                message: &args.message,
            },
            cx,
        )?
    };
    Ok(
        json!({"receipt": receipt, "file_bytes": file_bytes, "records": report.records,
              "semantically_validated": false, "shared_admission": false}),
    )
}

/// Reconstruct one verified opaque revision for a bounded, text-only preview.
pub(crate) fn preview_text(repo: &Repository, revision: ContentId) -> CoreResult<String> {
    const MAX_TEXT_BYTES: usize = 1 << 20;
    let text = String::from_utf8(preview_bytes(repo, revision, MAX_TEXT_BYTES)?)
        .map_err(|_| Error::Invalid("retained file is not UTF-8 text".into()))?;
    if text.contains('\0') {
        return Err(Error::Invalid("retained file contains binary data".into()));
    }
    Ok(text)
}

pub(crate) fn preview_png(repo: &Repository, revision: ContentId) -> CoreResult<Vec<u8>> {
    let bytes = preview_bytes(repo, revision, 4 << 20)?;
    validate_preview_png(&bytes)?;
    Ok(bytes)
}

fn validate_preview_png(bytes: &[u8]) -> CoreResult<()> {
    let invalid = || Error::Invalid("retained file is not a supported static PNG".into());
    let mut chunks = bytes
        .strip_prefix(b"\x89PNG\r\n\x1a\n")
        .ok_or_else(invalid)?;
    let mut has_image_data = false;
    for index in 0..4096 {
        let (header, rest) = chunks.split_first_chunk::<8>().ok_or_else(invalid)?;
        let length = u32::from_be_bytes(header[..4].try_into().expect("chunk length")) as usize;
        let (payload, tail) = rest.split_at_checked(length).ok_or_else(invalid)?;
        chunks = tail.get(4..).ok_or_else(invalid)?; // Leave CRC and raster decoding to the browser.
        match (&header[4..], index) {
            (b"IHDR", 0) if payload.len() == 13 => {
                let width = u32::from_be_bytes(payload[..4].try_into().expect("PNG width"));
                let height = u32::from_be_bytes(payload[4..8].try_into().expect("PNG height"));
                if width == 0 || height == 0 {
                    return Err(invalid());
                }
                if width > 8192
                    || height > 8192
                    || u64::from(width) * u64::from(height) > 16_000_000
                {
                    return Err(Error::Limit("PNG preview dimensions"));
                }
            }
            (_, 0) | (b"IHDR" | b"acTL" | b"fcTL" | b"fdAT", _) => return Err(invalid()),
            (b"IDAT", _) => has_image_data = true,
            (b"IEND", _) if payload.is_empty() && chunks.is_empty() && has_image_data => {
                return Ok(());
            }
            (b"IEND", _) => return Err(invalid()),
            _ => {}
        }
    }
    Err(Error::Limit("PNG preview chunks"))
}

/// Reconstruct and verify the whole attachment before the server sends headers.
pub(crate) fn prepare_download(
    repo: &Repository,
    revision: ContentId,
) -> CoreResult<(fs::File, usize)> {
    let mut file = tempfile::tempfile()?;
    let bytes = reconstruct_bytes(repo, revision, 64 << 20, Duration::from_secs(10), &mut file)?;
    file.rewind()?;
    Ok((file, bytes))
}

fn preview_bytes(repo: &Repository, revision: ContentId, max_bytes: usize) -> CoreResult<Vec<u8>> {
    let mut bytes = Vec::new();
    reconstruct_bytes(
        repo,
        revision,
        max_bytes,
        Duration::from_secs(3),
        &mut bytes,
    )?;
    Ok(bytes)
}

fn reconstruct_bytes(
    repo: &Repository,
    revision: ContentId,
    max_bytes: usize,
    max_duration: Duration,
    writer: impl Write,
) -> CoreResult<usize> {
    let clock = ProcessClock(Instant::now());
    let defaults = OperationLimits::default();
    let limits = OperationLimits {
        // The snapshot scan, inventory and point reads all charge records.
        max_records: 512
            .max(8 * (max_bytes.div_ceil(bimv_core::adapter::opaque::DEFAULT_CHUNK_BYTES) + 1)),
        // Opening and recomposing charge cumulative verification work.
        max_work: defaults.max_work.max(8 * max_bytes),
        max_record_bytes: 8 * max_bytes,
        max_value_bytes: max_bytes + 4096,
        max_input_bytes: 8 * max_bytes,
        max_output_bytes: max_bytes,
        max_duration,
        ..defaults
    };
    let mut cx = OperationContext::new(limits, &clock, &NeverCancelled)?;
    let adapter = OpaqueAdapter::default();
    let snapshot = open_opaque(repo, revision, &adapter, &mut cx)?;
    let mut output = Output { writer, bytes: 0 };
    export_file_model(&snapshot, &adapter, &mut output, &mut cx)?;
    Ok(output.bytes)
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
    let report = export_file_model(&snapshot, adapter, &mut output, cx)?;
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
    // Save, retry and compare verify multiple views of the same projection.
    // These are cumulative work bounds, not allocation sizes.
    let projection = MAX_SAVE_BYTES + FRAMING_ALLOWANCE;
    let limits = OperationLimits {
        max_record_bytes: projection * 12,
        max_input_bytes: projection * 12,
        max_output_bytes: projection * 12,
        max_work: projection.saturating_mul(24),
        max_duration: Duration::from_secs(120),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_refuses_file_growth_after_declared_payload() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("input.bin");
        fs::write(&path, b"a").unwrap();
        let file = fs::File::open(&path).unwrap();
        let mut input = Input {
            reader: BufReader::new(file),
            remaining: 1,
            initial_length: 1,
        };
        let clock = ProcessClock(Instant::now());
        let cancel = NeverCancelled;
        let mut cx = OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
        let mut bytes = [0; 1];
        assert_eq!(input.read(&mut bytes, &mut cx).unwrap(), 1);

        use std::io::Write as _;
        fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"b")
            .unwrap();
        assert!(matches!(
            input.read(&mut bytes, &mut cx),
            Err(Error::Invalid(message)) if message.contains("size changed")
        ));
    }
}
