// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later

use crate::inventory_browse::{BrowseClock, PATH_LIMITS, operation_limits, path_keys};
use bimv_core::{
    ContentId, Error, InventorySnapshot, Result, TransactionId,
    adapter::{NeverCancelled, OperationContext},
    project_directory::InventoryRenameRequest,
};
use clap::Args;
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufWriter, Write},
    path::{Path, PathBuf},
    time::Instant,
};

#[derive(Args)]
pub(crate) struct InventoryRenameArgs {
    repository: PathBuf,
    /// New pack file. Existing files are never replaced.
    output: PathBuf,
    /// Exact inventory revision to edit.
    #[arg(long)]
    base: ContentId,
    /// Slash-separated exact keys, including the artifact being renamed.
    #[arg(long)]
    path: String,
    /// Exact destination directory keys separated by slashes. Use an empty
    /// string for the root. Omit to keep the current parent.
    #[arg(long)]
    destination: Option<String>,
    /// New display name.
    #[arg(long)]
    name: String,
    /// New exact directory key supplied by the caller's portable name policy.
    #[arg(long)]
    key: String,
    /// Transaction ID of the proposed inventory revision.
    #[arg(long)]
    transaction: TransactionId,
    #[arg(long, default_value = "Rename inventory artifact")]
    message: String,
}

pub(crate) fn rename(args: InventoryRenameArgs) -> Result<Value> {
    let path = path_keys(&args.path, false)?;
    let (old_key, directory_keys) = path
        .split_last()
        .ok_or_else(|| Error::Invalid("inventory rename requires an artifact path".into()))?;
    let destination = args
        .destination
        .as_deref()
        .map(|path| path_keys(path, true))
        .transpose()?;
    let destination_keys = destination.as_deref().unwrap_or(directory_keys);
    let parent = args
        .output
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    if !fs::symlink_metadata(parent)?.is_dir() {
        return Err(Error::Invalid(
            "inventory rename pack requires an existing real parent directory".into(),
        ));
    }

    let clock = BrowseClock(Instant::now());
    let mut context = OperationContext::new(operation_limits(), &clock, &NeverCancelled)?;
    let snapshot = InventorySnapshot::open(&args.repository)?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    let endpoints = {
        let request = InventoryRenameRequest {
            base: args.base,
            directory_keys,
            old_key,
            new_name: &args.name,
            new_key: &args.key,
            transaction: args.transaction,
            message: &args.message,
        };
        let mut output = BufWriter::new(temporary.as_file_mut());
        let endpoints = snapshot.write_inventory_move_pack(
            &request,
            destination_keys,
            PATH_LIMITS,
            crate::inventory_pack::LIMITS,
            &mut context,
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
        "transaction": args.transaction,
        "pack_bytes": pack_bytes,
        "published": false,
        "requires_explicit_apply": true,
    }))
}
