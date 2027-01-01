// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later

use bimv_core::{
    ContentId, Error, InventorySnapshot, Result, project_directory::InventoryPackEndpoints,
};
use clap::Args;
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufWriter, Write},
    path::{Path, PathBuf},
};

#[derive(Args)]
pub(crate) struct InventoryExportArgs {
    repository: PathBuf,
    /// New pack file. Existing files are never replaced.
    output: PathBuf,
    /// Exact retained base inventory revision.
    #[arg(long)]
    base: ContentId,
    /// Exact retained head inventory revision.
    #[arg(long)]
    head: ContentId,
    /// Use a contiguous linear range of inventory advances.
    #[arg(long)]
    range: bool,
    #[command(flatten)]
    maintenance: crate::MaintenanceArgs,
}

pub(crate) fn export(args: InventoryExportArgs) -> Result<Value> {
    let parent = args
        .output
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    if !fs::symlink_metadata(parent)?.is_dir() {
        return Err(Error::Invalid(
            "inventory pack export requires an existing real parent directory".into(),
        ));
    }
    let snapshot = InventorySnapshot::open(&args.repository)?;
    let endpoints = InventoryPackEndpoints {
        base: args.base,
        head: args.head,
    };
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    let objects = {
        let mut output = BufWriter::new(temporary.as_file_mut());
        let limits = args.maintenance.limits();
        let objects = if args.range {
            snapshot.export_inventory_range(
                endpoints,
                crate::inventory_pack::LIMITS,
                limits,
                &mut output,
            )?
        } else {
            snapshot.export_inventory_pack(
                endpoints,
                crate::inventory_pack::LIMITS,
                limits,
                &mut output,
            )?
        };
        output.flush()?;
        objects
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
        "objects": objects,
        "pack_bytes": pack_bytes,
        "published": false,
        "requires_explicit_apply": true,
    }))
}
