// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later

use bimv_core::{
    ContentId, Error, InventorySnapshot, Result, TransactionId,
    project_directory::{
        DirectoryChoice, DirectoryEntry, DirectoryTarget, DirectoryTreeMerge,
        DirectoryTreeMergeLimits, InventoryPackEndpoints, write_experimental_inventory_pack,
    },
    revision::{ProjectInventoryRevision, StoredRevisionEnvelope},
    revision_graph::GraphLimits,
};
use clap::Args;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    io::{BufWriter, Write},
    path::{Path, PathBuf},
};

#[derive(Args)]
pub(crate) struct MergeArgs {
    repository: PathBuf,
    output: PathBuf,
    #[arg(long)]
    ours: ContentId,
    #[arg(long)]
    theirs: ContentId,
    #[arg(long)]
    transaction: TransactionId,
    #[arg(long, default_value = "Merge project inventories")]
    message: String,
    /// Resolve one conflict with a JSON path and a base, ours or theirs choice.
    #[arg(long = "resolve", value_name = "JSON")]
    resolutions: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Resolution {
    path: Vec<String>,
    choice: Side,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Side {
    Base,
    Ours,
    Theirs,
}

fn parse_resolutions(
    resolutions: &[String],
    limits: DirectoryTreeMergeLimits,
) -> Result<BTreeMap<Vec<String>, DirectoryChoice>> {
    if resolutions.len() > limits.max_conflicts {
        return Err(Error::Limit("inventory merge resolutions"));
    }
    let mut remaining = limits.max_conflict_name_bytes;
    let mut choices = BTreeMap::new();
    for raw in resolutions {
        remaining = remaining
            .checked_sub(raw.len())
            .ok_or(Error::Limit("inventory merge resolution bytes"))?;
        let resolution: Resolution = serde_json::from_str(raw).map_err(|error| {
            Error::Invalid(format!("invalid inventory merge resolution: {error}"))
        })?;
        if resolution.path.is_empty() || resolution.path.len() > limits.max_depth.saturating_add(1)
        {
            return Err(Error::Invalid(
                "invalid inventory merge resolution path length".into(),
            ));
        }
        for key in &resolution.path {
            if key.is_empty() || key == "." || key == ".." || key.contains(['/', '\\', '\0']) {
                return Err(Error::Invalid(
                    "invalid inventory merge resolution path key".into(),
                ));
            }
        }
        let choice = match resolution.choice {
            Side::Base => DirectoryChoice::Base,
            Side::Ours => DirectoryChoice::Ours,
            Side::Theirs => DirectoryChoice::Theirs,
        };
        if choices.insert(resolution.path, choice).is_some() {
            return Err(Error::Invalid(
                "duplicate inventory merge resolution path".into(),
            ));
        }
    }
    Ok(choices)
}

fn entry(value: Option<DirectoryEntry>) -> Value {
    let Some(entry) = value else {
        return Value::Null;
    };
    let (kind, id) = match entry.target() {
        DirectoryTarget::Artifact(id) => ("artifact", id),
        DirectoryTarget::Directory(id) => ("directory", id),
    };
    json!({"name":entry.name(),"key":entry.key(),"kind":kind,"id":id})
}

pub(crate) fn merge(args: MergeArgs) -> Result<Value> {
    let limits = DirectoryTreeMergeLimits {
        encoding: crate::inventory_browse::PATH_LIMITS.directory,
        max_depth: 64,
        max_reads: 100_000,
        max_input_bytes: 128 << 20,
        max_staged_bytes: 64 << 20,
        max_conflicts: 4096,
        max_conflict_name_bytes: 4 << 20,
    };
    let choices = parse_resolutions(&args.resolutions, limits)?;
    let snapshot = InventorySnapshot::open(&args.repository)?;
    let (base, plan) = snapshot.resolve_inventory_merge(
        args.ours,
        args.theirs,
        GraphLimits::default(),
        limits,
        &choices,
    )?;
    let candidate = match plan {
        DirectoryTreeMerge::Conflicts(rows) => {
            let conflicts: Vec<_> = rows.into_iter().map(|row| json!({
                "path":row.path,"ours_path":row.ours_path,"theirs_path":row.theirs_path,"base":entry(row.base),"ours":entry(row.ours),"theirs":entry(row.theirs)
            })).collect();
            return Ok(json!({"base":base,"ours":args.ours,"theirs":args.theirs,
                "conflicts":conflicts,"pack_created":false,"semantically_validated":false}));
        }
        DirectoryTreeMerge::Candidate(candidate) => candidate,
    };
    let mut revision = ProjectInventoryRevision {
        project: snapshot.project(),
        transaction: args.transaction,
        parents: vec![args.ours, args.theirs],
        directory_root: candidate.root,
        request: ContentId::from_bytes([0; 32]),
        message: args.message,
    };
    let mut request = b"bimv/inventory-merge-request/v1\0".to_vec();
    request.extend(StoredRevisionEnvelope::Inventory(revision.clone()).encode()?);
    revision.request = ContentId::hash(&request);
    let bytes = StoredRevisionEnvelope::Inventory(revision).encode()?;
    let head = ContentId::hash(&bytes);
    let mut frames: Vec<_> = candidate
        .objects
        .iter()
        .map(|(id, bytes)| (*id, bytes.as_slice()))
        .collect();
    frames.push((head, &bytes));
    frames.sort_unstable_by_key(|frame| frame.0);
    frames.dedup_by_key(|frame| frame.0);
    let parent = args
        .output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    if !fs::symlink_metadata(parent)?.is_dir() {
        return Err(bimv_core::Error::Invalid(
            "merge output requires a real parent directory".into(),
        ));
    }
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    {
        let mut writer = BufWriter::new(temporary.as_file_mut());
        write_experimental_inventory_pack(
            &mut writer,
            InventoryPackEndpoints {
                base: args.ours,
                head,
            },
            &frames,
            crate::inventory_pack::LIMITS,
        )?;
        writer.flush()?;
    }
    temporary.as_file().sync_all()?;
    temporary
        .persist_noclobber(&args.output)
        .map_err(|error| error.error)?;
    #[cfg(unix)]
    fs::File::open(parent)?.sync_all()?;
    Ok(
        json!({"merge_base":base,"base":args.ours,"theirs":args.theirs,"head":head,
        "pack_created":true,"published":false,"semantically_validated":false}),
    )
}
