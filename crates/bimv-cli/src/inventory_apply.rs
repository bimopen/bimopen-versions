// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later

use bimv_core::{
    ContentId, InventoryRepository, Result, project_directory::InventoryPackEndpoints,
};
use clap::Args;
use serde_json::{Value, json};
use std::path::PathBuf;

#[derive(Args)]
pub(crate) struct InventoryApplyArgs {
    repository: PathBuf,
    pack: PathBuf,
    branch: String,
    /// Exact expected base of the named local inventory branch.
    #[arg(long)]
    base: ContentId,
    /// Exact new inventory revision carried by the pack.
    #[arg(long)]
    head: ContentId,
    /// Use a contiguous linear range of inventory advances.
    #[arg(long)]
    range: bool,
    #[command(flatten)]
    maintenance: crate::MaintenanceArgs,
}

pub(crate) fn apply(args: InventoryApplyArgs) -> Result<Value> {
    let limits = args.maintenance.limits();
    let endpoints = InventoryPackEndpoints {
        base: args.base,
        head: args.head,
    };
    let repo = InventoryRepository::open(&args.repository)?;
    let project = repo.project();
    let (staged, size) = crate::inventory_pack::stage_pack(&args.pack, endpoints, limits)?;
    let receipt = if args.range {
        repo.apply_range(&args.branch, &staged, limits)?
    } else {
        repo.apply_pack(&args.branch, &staged, limits)?
    };
    Ok(json!({
        "project": project,
        "branch": args.branch,
        "base": args.base,
        "head": receipt.revision,
        "pack_bytes": size,
        "receipt": receipt,
        "published": true,
        "shared_admission": false,
        "repository_profile": "bimv-local-draft-project-inventory-v7",
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct Apply {
        #[command(flatten)]
        args: InventoryApplyArgs,
    }

    #[test]
    fn requires_both_exact_endpoints_without_a_transition_flag() {
        let base = ContentId::hash(b"base");
        let head = ContentId::hash(b"head");
        let base_text = base.to_string();
        let head_text = head.to_string();
        let args = [
            "apply",
            "repository",
            "pack",
            "review",
            "--base",
            &base_text,
        ];
        assert!(Apply::try_parse_from(args).is_err());
        let parsed = Apply::try_parse_from(args.into_iter().chain(["--head", &head_text])).unwrap();
        assert_eq!(parsed.args.branch, "review");
        assert_eq!(parsed.args.base, base);
        assert_eq!(parsed.args.head, head);
    }
}
