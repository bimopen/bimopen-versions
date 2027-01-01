// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later

use bimv_core::{
    ContentId, Error, InventorySnapshot, Result,
    adapter::{Clock, NeverCancelled, OperationContext, OperationLimits},
    project_directory::{
        DirectoryEncodingLimits, DirectoryTarget, InventoryChange, InventoryFileVersion,
        InventoryPathLimits, MAX_INVENTORY_DIRECTORY_PAGE,
    },
};
use clap::Args;
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

pub(crate) const PATH_LIMITS: InventoryPathLimits = InventoryPathLimits {
    max_path_segments: 64,
    directory: DirectoryEncodingLimits {
        max_entries: 100_000,
        max_name_bytes: 16 << 20,
        max_encoded_bytes: 16 << 20,
    },
};

#[derive(Args)]
pub(crate) struct InventorySelection {
    pub(crate) repository: PathBuf,
    /// Resolve this exact inventory revision.
    #[arg(long, conflicts_with = "branch")]
    revision: Option<ContentId>,
    /// Resolve the pinned branch head. Defaults to main without --revision.
    #[arg(long)]
    branch: Option<String>,
}

impl InventorySelection {
    pub(crate) fn resolve(
        &self,
        snapshot: &InventorySnapshot,
    ) -> Result<(ContentId, Option<&str>)> {
        if let Some(revision) = self.revision {
            return Ok((revision, None));
        }
        let branch = self.branch.as_deref().unwrap_or("main");
        let revision = snapshot
            .head(branch)?
            .ok_or_else(|| Error::Invalid("inventory branch has no revision".into()))?;
        Ok((revision, Some(branch)))
    }
}

#[derive(Args)]
pub(crate) struct LogArgs {
    #[command(flatten)]
    selection: InventorySelection,
    /// Follow parent zero only. The output still shows every parent ID.
    #[arg(long)]
    first_parent: bool,
    /// Exclusive ID from the same head and traversal order.
    #[arg(long, requires = "revision")]
    after: Option<ContentId>,
    /// Emit every remaining page from one pinned graph traversal.
    #[arg(long)]
    pub(crate) stream: bool,
    #[arg(long,default_value_t=50,value_parser=clap::value_parser!(u16).range(1..=128))]
    limit: u16,
}

pub(crate) fn log(args: LogArgs) -> Result<Value> {
    use bimv_core::{revision::StoredRevisionEnvelope, revision_graph::GraphLimits};
    use std::io::Write;
    let snapshot = InventorySnapshot::open(&args.selection.repository)?;
    let (head, branch) = args.selection.resolve(&snapshot)?;
    let history = snapshot.inventory_log(head, args.first_parent, GraphLimits::default())?;
    let ids = &history.value;
    let mut start = match args.after {
        None => 0,
        Some(cursor) => {
            ids.iter().position(|id| *id == cursor).ok_or_else(|| {
                Error::Invalid("inventory log cursor is outside this traversal".into())
            })? + 1
        }
    };
    let mut output = std::io::stdout().lock();
    loop {
        let end = ids.len().min(start + usize::from(args.limit));
        let mut revisions = Vec::with_capacity(end - start);
        for &id in &ids[start..end] {
            let revision = snapshot.revision(id)?;
            let (kind, message) = match &revision {
                StoredRevisionEnvelope::Model(model) => ("records", model.message()),
                StoredRevisionEnvelope::Inventory(inventory) => {
                    ("inventory", inventory.message.as_str())
                }
            };
            revisions.push(json!({"id":id,"kind":kind,"message":message,
                "parents":revision.parents(),"transaction":revision.transaction()}));
        }
        let next_after = (end < ids.len()).then(|| ids[end - 1]);
        let result = json!({"project":snapshot.project(),"branch":branch,"head":head,
            "first_parent":args.first_parent,"revisions":revisions,"next_after":next_after,
            "total":ids.len(),"attribution":"unattributed-draft"});
        if !args.stream {
            return Ok(result);
        }
        writeln!(
            output,
            "{}",
            json!({"api_version":1,"ok":true,"result":result})
        )?;
        output.flush()?;
        if end == ids.len() {
            return Ok(Value::Null);
        }
        start = end;
    }
}

#[derive(Args)]
pub(crate) struct InventoryDirectoryArgs {
    #[command(flatten)]
    selection: InventorySelection,
    /// Slash-separated exact directory keys. Omit for the root directory.
    #[arg(long, default_value = "")]
    path: String,
    /// Exclusive exact key returned by a previous page at the same revision.
    #[arg(long, requires = "revision")]
    after: Option<String>,
    /// Maximum entries returned in one page.
    #[arg(long, default_value_t = 50)]
    limit: usize,
}

#[derive(Args)]
pub(crate) struct InventoryArtifactArgs {
    #[command(flatten)]
    selection: InventorySelection,
    /// Slash-separated exact keys, including the artifact key.
    #[arg(long)]
    path: String,
}

#[derive(Args)]
pub(crate) struct InventoryDiffArgs {
    repository: PathBuf,
    /// Exact base inventory revision.
    #[arg(long)]
    base: ContentId,
    /// Exact head inventory revision.
    #[arg(long)]
    head: ContentId,
    /// Zero-based index of the first change in the page.
    #[arg(long, default_value_t = 0)]
    offset: usize,
    /// Emit all remaining pages as newline-delimited JSON from a single comparison.
    #[arg(long)]
    pub(crate) stream: bool,
    /// Maximum changes returned in one page.
    #[arg(long, default_value_t = 50)]
    limit: usize,
}

pub(crate) struct BrowseClock(pub(crate) Instant);
impl Clock for BrowseClock {
    fn now(&self) -> Duration {
        self.0.elapsed()
    }
}

pub(crate) fn operation_limits() -> OperationLimits {
    OperationLimits {
        max_metadata_bytes: 64 << 20,
        max_input_bytes: 64 << 20,
        max_output_bytes: 4 << 20,
        max_work: 128 << 20,
        ..OperationLimits::default()
    }
}

pub(crate) fn path_keys(path: &str, allow_root: bool) -> Result<Vec<&str>> {
    if path.is_empty() && allow_root {
        return Ok(Vec::new());
    }
    let mut keys = Vec::new();
    for key in path.split('/') {
        if keys.len() >= PATH_LIMITS.max_path_segments {
            return Err(Error::Limit("project artifact path segments"));
        }
        if key.is_empty() || key == "." || key == ".." || key.contains(['\\', '\0']) {
            return Err(Error::Invalid("invalid project directory segment".into()));
        }
        keys.push(key);
    }
    Ok(keys)
}

pub(crate) fn list(args: InventoryDirectoryArgs) -> Result<Value> {
    if !(1..=MAX_INVENTORY_DIRECTORY_PAGE).contains(&args.limit) {
        return Err(Error::Limit("inventory directory page size"));
    }
    let keys = path_keys(&args.path, true)?;
    let clock = BrowseClock(Instant::now());
    let mut context = OperationContext::new(operation_limits(), &clock, &NeverCancelled)?;
    let snapshot = InventorySnapshot::open(&args.selection.repository)?;
    let (revision, branch) = args.selection.resolve(&snapshot)?;
    let page = snapshot
        .inventory_directory_page(
            revision,
            &keys,
            args.after.as_deref(),
            args.limit,
            PATH_LIMITS,
            &mut context,
        )?
        .ok_or_else(|| Error::Invalid("inventory directory path not found".into()))?;
    let entries: Vec<_> = page
        .entries
        .iter()
        .map(|entry| {
            let (kind, id) = match entry.target() {
                DirectoryTarget::Directory(id) => ("directory", id),
                DirectoryTarget::Artifact(id) => ("artifact", id),
            };
            json!({"key": entry.key(), "name": entry.name(), "kind": kind, "id": id})
        })
        .collect();
    Ok(json!({
        "project": snapshot.project(),
        "branch": branch,
        "revision": page.revision,
        "path": args.path,
        "directory": page.directory,
        "entries": entries,
        "next_after": page.next_after,
    }))
}

pub(crate) fn artifact(args: InventoryArtifactArgs) -> Result<Value> {
    let keys = path_keys(&args.path, false)?;
    let clock = BrowseClock(Instant::now());
    let mut context = OperationContext::new(operation_limits(), &clock, &NeverCancelled)?;
    let snapshot = InventorySnapshot::open(&args.selection.repository)?;
    let (revision, branch) = args.selection.resolve(&snapshot)?;
    let resolved = snapshot
        .inventory_artifact_at(revision, &keys, PATH_LIMITS, &mut context)?
        .ok_or_else(|| Error::Invalid("inventory artifact path not found".into()))?;
    Ok(json!({
        "project": snapshot.project(),
        "branch": branch,
        "revision": resolved.revision,
        "path": args.path,
        "artifact": resolved.id,
        "identity": resolved.descriptor.identity,
        "record_root": resolved.descriptor.record_root,
        "declaration": resolved.descriptor.declaration,
    }))
}

pub(crate) fn diff(args: InventoryDiffArgs) -> Result<Value> {
    if !(1..=MAX_INVENTORY_DIRECTORY_PAGE).contains(&args.limit) {
        return Err(Error::Limit("inventory diff page size"));
    }
    let clock = BrowseClock(Instant::now());
    let mut context = OperationContext::new(operation_limits(), &clock, &NeverCancelled)?;
    let snapshot = InventorySnapshot::open(&args.repository)?;
    let changes = snapshot.inventory_diff(args.base, args.head, PATH_LIMITS, &mut context)?;
    // A slow reader must not hold the pinned repository transaction open.
    drop(snapshot);
    emit_diff(&args, &changes, &mut std::io::stdout().lock(), 4 << 20)
}

#[derive(serde::Serialize)]
struct FileSide<'a> {
    path: &'a [String],
    name: &'a str,
    descriptor: ContentId,
    identity: ContentId,
}

impl<'a> From<&'a InventoryFileVersion> for FileSide<'a> {
    fn from(file: &'a InventoryFileVersion) -> Self {
        Self {
            path: &file.path,
            name: &file.name,
            descriptor: file.descriptor,
            identity: file.identity,
        }
    }
}

#[derive(serde::Serialize)]
struct ChangeRow<'a> {
    kind: &'static str,
    before: Option<FileSide<'a>>,
    after: Option<FileSide<'a>>,
}

#[derive(serde::Serialize)]
struct DiffPage<'a> {
    base: ContentId,
    head: ContentId,
    total: usize,
    changes: Vec<ChangeRow<'a>>,
    next_offset: Option<usize>,
    semantically_validated: bool,
}

#[derive(serde::Serialize)]
struct DiffResponse<'a> {
    api_version: u8,
    ok: bool,
    result: DiffPage<'a>,
}

fn emit_diff(
    args: &InventoryDiffArgs,
    changes: &[InventoryChange],
    output: &mut impl std::io::Write,
    max_bytes: usize,
) -> Result<Value> {
    let total = changes.len();
    let mut offset = args.offset;
    if offset > total {
        return Err(Error::Invalid(
            "inventory diff offset exceeds change count".into(),
        ));
    }
    let mut bytes = Vec::new();
    let mut limit = args.limit;
    loop {
        let end = offset.saturating_add(limit).min(total);
        let response = DiffResponse {
            api_version: 1,
            ok: true,
            result: DiffPage {
                base: args.base,
                head: args.head,
                total,
                changes: changes[offset..end]
                    .iter()
                    .map(|change| ChangeRow {
                        kind: change.kind(),
                        before: change.before.as_ref().map(FileSide::from),
                        after: change.after.as_ref().map(FileSide::from),
                    })
                    .collect(),
                next_offset: (end < total).then_some(end),
                semantically_validated: false,
            },
        };
        // Buffer a single bounded page before touching stdout. Oversized
        // pages can be split without rereading the repository.
        bytes.clear();

        let mut writer = PageBuffer {
            bytes: &mut bytes,
            limit: max_bytes.saturating_sub(1),
        };
        if serde_json::to_writer(&mut writer, &response).is_err() {
            if args.stream && end - offset > 1 {
                limit = (end - offset) / 2;
                continue;
            }
            return Err(Error::Limit("inventory diff output bytes"));
        }
        if !args.stream {
            return serde_json::to_value(response.result)
                .map_err(|error| Error::Invalid(error.to_string()));
        }
        bytes.push(b'\n');
        output.write_all(&bytes)?;
        if end == total {
            output.flush()?;
            return Ok(Value::Null);
        }
        offset = end;
    }
}

struct PageBuffer<'a> {
    bytes: &'a mut Vec<u8>,
    limit: usize,
}
impl std::io::Write for PageBuffer<'_> {
    fn write(&mut self, chunk: &[u8]) -> std::io::Result<usize> {
        if chunk.len() > self.limit.saturating_sub(self.bytes.len()) {
            return Err(std::io::Error::other("inventory diff output byte limit"));
        }
        self.bytes.extend_from_slice(chunk);
        Ok(chunk.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn stream_splits_large_pages_and_reports_truncated_writes() {
        let id = ContentId::hash(b"version");
        let args = InventoryDiffArgs {
            repository: PathBuf::new(),
            base: id,
            head: id,
            offset: 0,
            limit: 2,
            stream: true,
        };
        let changes = ["first", "second"].map(|key| InventoryChange {
            before: None,
            after: Some(InventoryFileVersion {
                path: vec![key.to_owned()],
                name: "x".repeat(512),
                identity: id,
                descriptor: id,
            }),
        });
        let mut output = Vec::new();
        emit_diff(&args, &changes, &mut output, 1200).unwrap();
        let pages = std::str::from_utf8(&output)
            .unwrap()
            .lines()
            .map(|line| {
                assert!(line.len() < 1200);
                serde_json::from_str::<Value>(line).unwrap()
            })
            .collect::<Vec<_>>();
        assert_eq!(pages.len(), 2);
        assert_eq!(pages[0]["result"]["next_offset"], 1);
        assert!(pages[1]["result"]["next_offset"].is_null());
        output.clear();
        assert!(emit_diff(&args, &changes, &mut output, 100).is_err());
        assert!(output.is_empty());
        let mut short = [0u8; 32];
        assert!(emit_diff(&args, &changes, &mut short.as_mut_slice(), 1200).is_err());
    }

    #[derive(Parser)]
    struct List {
        #[command(flatten)]
        args: InventoryDirectoryArgs,
    }

    #[test]
    fn cursor_requires_pinned_revision_and_keys_keep_their_exact_case() {
        let revision = ContentId::hash(b"pinned revision").to_string();
        let parsed = List::try_parse_from([
            "list",
            "repository",
            "--path",
            "Models/Room",
            "--revision",
            &revision,
            "--after",
            "Door",
        ])
        .unwrap();
        assert_eq!(
            path_keys(&parsed.args.path, true).unwrap(),
            ["Models", "Room"]
        );
        assert_eq!(parsed.args.after.as_deref(), Some("Door"));
        assert!(List::try_parse_from(["list", "repository", "--after", "Door"]).is_err());
        assert!(path_keys("Models//Room", true).is_err());
        assert!(path_keys("", true).unwrap().is_empty());
        assert!(path_keys("", false).is_err());
    }
}
