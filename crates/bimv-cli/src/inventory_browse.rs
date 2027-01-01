// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later

use bimv_core::{
    ContentId, Error, InventorySnapshot, Result,
    adapter::{Clock, NeverCancelled, OperationContext, OperationLimits},
    project_directory::{
        DirectoryEncodingLimits, DirectoryTarget, InventoryPathLimits, MAX_INVENTORY_DIRECTORY_PAGE,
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
    let total = changes.len();
    if args.offset > total {
        return Err(Error::Invalid(
            "inventory diff offset exceeds change count".into(),
        ));
    }
    let end = args.offset.saturating_add(args.limit).min(total);
    let next_offset = (end < total).then_some(end);
    let page: Vec<_> = changes[args.offset..end]
        .iter()
        .map(|change| {
            let before = change.before.as_ref().map(|side| {
                json!({
                    "path": side.path,
                    "name": side.name,
                    "descriptor": side.descriptor,
                    "identity": side.identity,
                })
            });
            let after = change.after.as_ref().map(|side| {
                json!({
                    "path": side.path,
                    "name": side.name,
                    "descriptor": side.descriptor,
                    "identity": side.identity,
                })
            });
            json!({"kind": change.kind(), "before": before, "after": after})
        })
        .collect();
    let result = json!({
        "base": args.base,
        "head": args.head,
        "total": total,
        "changes": page,
        "next_offset": next_offset,
        "semantically_validated": false,
    });
    check_diff_output_size(&result)?;
    Ok(result)
}

fn check_diff_output_size(result: &Value) -> Result<()> {
    use serde::Serialize;
    use std::io::{self, Write};

    struct OutputBudget(usize);
    impl Write for OutputBudget {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0 = self
                .0
                .checked_sub(bytes.len())
                .ok_or_else(|| io::Error::other("inventory diff output byte limit"))?;
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[derive(Serialize)]
    struct Response<'a> {
        api_version: u8,
        ok: bool,
        result: &'a Value,
    }

    // Match the CLI response framing and reserve one byte for the newline.
    serde_json::to_writer(
        OutputBudget((4 << 20) - 1),
        &Response {
            api_version: 1,
            ok: true,
            result,
        },
    )
    .map_err(|_| Error::Limit("inventory diff output bytes"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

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
