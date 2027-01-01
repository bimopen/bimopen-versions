// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later

use bimv_core::{
    ContentId, InventorySnapshot, Result, TransactionId,
    project_directory::{
        DirectoryEntry, DirectoryTarget, DirectoryTreeMerge, DirectoryTreeMergeLimits,
        InventoryPackEndpoints, write_experimental_inventory_pack,
    },
    revision::{ProjectInventoryRevision, StoredRevisionEnvelope},
    revision_graph::GraphLimits,
};
use clap::Args;
use serde_json::{Value, json};
use std::{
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
    let snapshot = InventorySnapshot::open(&args.repository)?;
    let limits = DirectoryTreeMergeLimits {
        encoding: crate::inventory_browse::PATH_LIMITS.directory,
        max_depth: 64,
        max_reads: 100_000,
        max_input_bytes: 128 << 20,
        max_staged_bytes: 64 << 20,
        max_conflicts: 4096,
        max_conflict_name_bytes: 4 << 20,
    };
    let (base, plan) =
        snapshot.plan_inventory_merge(args.ours, args.theirs, GraphLimits::default(), limits)?;
    let candidate = match plan {
        DirectoryTreeMerge::Conflicts(rows) => {
            let conflicts: Vec<_> = rows.into_iter().map(|row| json!({
                "path":row.path,"base":entry(row.base),"ours":entry(row.ours),"theirs":entry(row.theirs)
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
