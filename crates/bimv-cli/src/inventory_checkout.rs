// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later

use crate::inventory_browse::{
    BrowseClock, InventorySelection, PATH_LIMITS, operation_limits, path_keys,
};
use crate::opaque::Output;
use bimv_core::{
    Error, InventorySnapshot, Result,
    adapter::{NeverCancelled, OperationContext, OperationLimits},
};
use clap::Args;
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufWriter, Write},
    path::{Path, PathBuf},
    time::Instant,
};

const MAX_CHECKOUT_BYTES: usize = crate::opaque::MAX_SAVE_BYTES;

#[derive(Args)]
pub(crate) struct InventoryCheckoutArgs {
    #[command(flatten)]
    selection: InventorySelection,
    /// New destination file. Existing files are never replaced.
    output: PathBuf,
    /// Slash-separated exact keys, including the opaque artifact key.
    #[arg(long)]
    path: String,
}

pub(crate) fn checkout(args: InventoryCheckoutArgs) -> Result<Value> {
    let keys = path_keys(&args.path, false)?;
    let parent = args
        .output
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    if !fs::symlink_metadata(parent)?.is_dir() {
        return Err(Error::Invalid(
            "inventory checkout requires an existing real parent directory".into(),
        ));
    }
    let clock = BrowseClock(Instant::now());
    let limits = OperationLimits {
        max_input_bytes: 8 * MAX_CHECKOUT_BYTES,
        max_record_bytes: 8 * MAX_CHECKOUT_BYTES,
        max_output_bytes: MAX_CHECKOUT_BYTES,
        max_work: 16 * MAX_CHECKOUT_BYTES,
        ..operation_limits()
    };
    let mut context = OperationContext::new(limits, &clock, &NeverCancelled)?;
    let snapshot = InventorySnapshot::open(&args.selection.repository)?;
    let (revision, branch) = args.selection.resolve(&snapshot)?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    let (id, identity, file_bytes, records) = {
        let mut output = Output {
            writer: BufWriter::new(temporary.as_file_mut()),
            bytes: 0,
        };
        let (id, identity, report) = snapshot
            .reconstruct_inventory_opaque_artifact(
                revision,
                &keys,
                PATH_LIMITS,
                &mut output,
                &mut context,
            )?
            .ok_or_else(|| Error::Invalid("inventory artifact path not found".into()))?;
        output.writer.flush()?;
        (id, identity, output.bytes, report.records)
    };
    temporary.as_file().sync_all()?;
    temporary
        .persist_noclobber(&args.output)
        .map_err(|error| error.error)?;
    #[cfg(unix)]
    fs::File::open(parent)?.sync_all()?;

    Ok(json!({
        "project": snapshot.project(),
        "branch": branch,
        "revision": revision,
        "path": args.path,
        "artifact": id,
        "identity": identity,
        "file_bytes": file_bytes,
        "records": records,
    }))
}
