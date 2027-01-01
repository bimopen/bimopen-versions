// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later

use crate::{
    inventory_browse::{BrowseClock, PATH_LIMITS, operation_limits, path_keys},
    opaque::Input,
};
use bimv_core::{
    ContentId, Error, InventorySnapshot, Result, TransactionId,
    adapter::{NeverCancelled, OperationContext, OperationLimits},
    project_directory::{InventoryDirectoryInput, InventoryFileInput, InventoryFileRequest},
};
use clap::Args;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufWriter, Write},
    path::{Path, PathBuf},
    time::Instant,
};

const MAX_FILES: usize = 64;
const MAX_DIRECTORIES: usize = 256;
const MAX_SPEC_BYTES: usize = 16 << 10;
const MAX_BATCH_BYTES: usize = 64 << 20;

#[derive(Args)]
pub(crate) struct InventoryBatchArgs {
    repository: PathBuf,
    /// New pack file. Existing files are never replaced.
    output: PathBuf,
    #[arg(long)]
    base: ContentId,
    #[arg(long)]
    transaction: TransactionId,
    #[arg(long)]
    message: String,
    /// One JSON object per file: input, path, name, identity and optional expected descriptor.
    #[arg(long = "file", required = true)]
    files: Vec<String>,
    /// One JSON object per new directory used by the batch, with exact path and display name.
    #[arg(long = "directory")]
    directories: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileSpec {
    input: PathBuf,
    path: String,
    name: String,
    identity: ContentId,
    expected: Option<ContentId>,
}

fn parse_file(spec: &str) -> Result<FileSpec> {
    if spec.len() > MAX_SPEC_BYTES {
        return Err(Error::Limit("inventory file specification bytes"));
    }
    serde_json::from_str(spec)
        .map_err(|error| Error::Invalid(format!("invalid inventory file specification: {error}")))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DirectorySpec {
    path: String,
    name: String,
}

fn parse_directory(spec: &str) -> Result<DirectorySpec> {
    if spec.len() > MAX_SPEC_BYTES {
        return Err(Error::Limit("inventory directory specification bytes"));
    }
    serde_json::from_str(spec).map_err(|error| {
        Error::Invalid(format!(
            "invalid inventory directory specification: {error}"
        ))
    })
}

pub(crate) fn batch(args: InventoryBatchArgs) -> Result<Value> {
    if !(1..=MAX_FILES).contains(&args.files.len()) {
        return Err(Error::Limit("inventory file batch count"));
    }
    if args.directories.len() > MAX_DIRECTORIES {
        return Err(Error::Limit("inventory directory batch count"));
    }
    let clock = BrowseClock(Instant::now());
    let specs = args
        .files
        .iter()
        .map(|spec| parse_file(spec))
        .collect::<Result<Vec<_>>>()?;
    let paths = specs
        .iter()
        .map(|spec| path_keys(&spec.path, false))
        .collect::<Result<Vec<_>>>()?;

    let directory_specs = args
        .directories
        .iter()
        .map(|spec| parse_directory(spec))
        .collect::<Result<Vec<_>>>()?;
    let directory_paths = directory_specs
        .iter()
        .map(|spec| path_keys(&spec.path, false))
        .collect::<Result<Vec<_>>>()?;
    let directories: Vec<_> = directory_specs
        .iter()
        .zip(&directory_paths)
        .map(|(spec, keys)| InventoryDirectoryInput {
            keys,
            name: &spec.name,
        })
        .collect();

    let parent = args
        .output
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    if !fs::symlink_metadata(parent)?.is_dir() {
        return Err(Error::Invalid(
            "inventory batch pack requires an existing real parent directory".into(),
        ));
    }
    let limits = OperationLimits {
        max_input_bytes: 8 * MAX_BATCH_BYTES,
        max_record_bytes: 8 * MAX_BATCH_BYTES,
        max_output_bytes: crate::inventory_pack::LIMITS.max_total_bytes as usize,
        max_work: 16 * MAX_BATCH_BYTES,
        ..operation_limits()
    };
    let mut context = OperationContext::new(limits, &clock, &NeverCancelled)?;
    let snapshot = InventorySnapshot::open(&args.repository)?;
    let mut remaining = MAX_BATCH_BYTES;
    let mut inputs = Vec::with_capacity(specs.len());
    for spec in &specs {
        context.check()?;
        let (source, bytes) = crate::input::open_regular(
            &spec.input,
            remaining,
            "inventory batch file",
            "inventory batch source bytes",
        )?;
        remaining -= bytes;
        inputs.push(Input::from_regular(source, bytes));
    }
    let mut files = specs
        .iter()
        .zip(&paths)
        .zip(&mut inputs)
        .map(|((spec, path), input)| {
            let (key, directory_keys) = path
                .split_last()
                .ok_or_else(|| Error::Invalid("inventory file requires an artifact path".into()))?;
            Ok(InventoryFileInput {
                request: InventoryFileRequest {
                    base: args.base,
                    directory_keys,
                    key,
                    name: &spec.name,
                    identity: spec.identity,
                    expected: spec.expected,
                    transaction: args.transaction,
                    message: &args.message,
                },
                input,
            })
        })
        .collect::<Result<Vec<_>>>()?;

    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    let endpoints = {
        let mut output = BufWriter::new(temporary.as_file_mut());
        let endpoints = snapshot.write_inventory_batch_with_directories(
            &mut files,
            &directories,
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
        "files": specs.len(),
        "new_directories": directories.len(),
        "file_bytes": MAX_BATCH_BYTES - remaining,
        "pack_bytes": pack_bytes,
        "published": false,
        "requires_explicit_apply": true,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_spec_accepts_only_declared_fields() {
        let identity = ContentId::hash(b"new identity");
        let mut value = json!({
            "input": "fixture",
            "path": "Documents/Report",
            "name": "Report",
            "identity": identity,
        });
        let file = parse_file(&value.to_string()).unwrap();
        assert_eq!(file.path, "Documents/Report");
        assert_eq!(file.identity, identity);
        assert!(file.expected.is_none());
        value["unexpected"] = json!(true);
        assert!(parse_file(&value.to_string()).is_err());
    }
}
