// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later

use crate::{
    inventory_browse::{BrowseClock, PATH_LIMITS, operation_limits, path_keys},
    opaque::Input,
};
use bimv_core::{
    ContentId, Error, InventorySnapshot, Result, TransactionId,
    adapter::{NeverCancelled, OperationContext, OperationLimits},
    project_directory::InventoryFileRequest,
};
use clap::Args;
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufWriter, Write},
    path::{Path, PathBuf},
    time::Instant,
};

const MAX_FILE_BYTES: usize = 64 << 20;

#[derive(Args)]
pub(crate) struct InventoryFileArgs {
    repository: PathBuf,
    /// Existing regular file whose exact bytes are retained.
    input: PathBuf,
    /// New pack file. Existing files are never replaced.
    output: PathBuf,
    /// Exact inventory revision to edit.
    #[arg(long)]
    base: ContentId,
    /// Slash-separated exact directory keys, including the artifact key.
    #[arg(long)]
    path: String,
    /// Artifact display name. An update must retain the existing name.
    #[arg(long)]
    name: String,
    /// Stable artifact identity. An update must retain the existing identity.
    #[arg(long)]
    identity: ContentId,
    /// Exact existing artifact descriptor for an update. Omit for insertion.
    #[arg(long)]
    expected: Option<ContentId>,
    #[arg(long)]
    transaction: TransactionId,
    #[arg(long, default_value = "Save inventory file")]
    message: String,
    /// Refuse input larger than this many bytes.
    #[arg(long, default_value_t = MAX_FILE_BYTES as u64, value_parser = clap::value_parser!(u64).range(..=MAX_FILE_BYTES as u64))]
    max_file_bytes: u64,
}

pub(crate) fn file(args: InventoryFileArgs) -> Result<Value> {
    let path = path_keys(&args.path, false)?;
    let (key, directory_keys) = path
        .split_last()
        .ok_or_else(|| Error::Invalid("inventory file requires an artifact path".into()))?;
    let parent = args
        .output
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    if !fs::symlink_metadata(parent)?.is_dir() {
        return Err(Error::Invalid(
            "inventory file pack requires an existing real parent directory".into(),
        ));
    }
    let clock = BrowseClock(Instant::now());
    let limits = OperationLimits {
        max_input_bytes: 8 * MAX_FILE_BYTES,
        max_record_bytes: 8 * MAX_FILE_BYTES,
        max_output_bytes: crate::inventory_pack::LIMITS.max_total_bytes as usize,
        max_work: 16 * MAX_FILE_BYTES,
        ..operation_limits()
    };
    let mut context = OperationContext::new(limits, &clock, &NeverCancelled)?;
    let (source, file_bytes) = crate::input::open_regular(
        &args.input,
        args.max_file_bytes as usize,
        "inventory file",
        "inventory source file bytes",
    )?;
    let mut input = Input::from_regular(source, file_bytes);
    let snapshot = InventorySnapshot::open(&args.repository)?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    let endpoints = {
        let request = InventoryFileRequest {
            base: args.base,
            directory_keys,
            key,
            name: &args.name,
            identity: args.identity,
            expected: args.expected,
            transaction: args.transaction,
            message: &args.message,
        };
        let mut output = BufWriter::new(temporary.as_file_mut());
        let endpoints = snapshot.write_inventory_file_pack(
            &request,
            PATH_LIMITS,
            crate::inventory_pack::LIMITS,
            &mut context,
            &mut input,
            &mut output,
        )?;
        output.flush()?;
        endpoints
    };
    temporary.as_file().sync_all()?;
    let pack_bytes = temporary.as_file().metadata()?.len();
    temporary
        .persist_noclobber(&args.output)
        .map_err(|error| error.error)?;
    #[cfg(unix)]
    fs::File::open(parent)?.sync_all()?;

    Ok(json!({
        "project": snapshot.project(),
        "base": endpoints.base,
        "head": endpoints.head,
        "path": args.path,
        "identity": args.identity,
        "transaction": args.transaction,
        "file_bytes": file_bytes,
        "pack_bytes": pack_bytes,
        "published": false,
        "requires_explicit_apply": true,
    }))
}
