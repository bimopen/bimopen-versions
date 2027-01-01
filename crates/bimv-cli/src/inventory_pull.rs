// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later

use bimv_core::{
    Error, InventoryRepository, InventorySnapshot, Result,
    project_directory::{InventoryPackEndpoints, StagedInventoryPack},
    revision::RevisionContent,
    revision_graph::GraphLimits,
};
use clap::Args;
use serde_json::{Value, json};
use std::{
    io::{BufReader, BufWriter, Seek, Write},
    path::PathBuf,
    time::Instant,
};

#[derive(Args)]
pub(crate) struct PullArgs {
    local: PathBuf,
    peer: PathBuf,
    #[arg(long, default_value = "main")]
    branch: String,
    #[arg(long, default_value = "main")]
    peer_branch: String,
    /// Inspect ancestry only. Do not copy objects or change references.
    #[arg(long)]
    dry_run: bool,
    #[command(flatten)]
    maintenance: crate::MaintenanceArgs,
}

pub(crate) fn pull(args: PullArgs) -> Result<Value> {
    let start = Instant::now();
    let mut limits = args.maintenance.limits();
    let duration = limits.max_duration;
    let remaining = || {
        duration
            .checked_sub(start.elapsed())
            .ok_or(Error::Limit("inventory pull duration"))
    };
    let local = InventorySnapshot::open(&args.local)?;
    let peer = InventorySnapshot::open(&args.peer)?;
    let project = local.project();
    let ours = local
        .head(&args.branch)?
        .ok_or_else(|| Error::Invalid("missing local inventory head".into()))?;
    let head = peer
        .head(&args.peer_branch)?
        .ok_or_else(|| Error::Invalid("missing peer inventory head".into()))?;
    let defaults = GraphLimits::default();
    let cap = |n: usize, max: u64| n.min(usize::try_from(max).unwrap_or(usize::MAX));
    let graph = GraphLimits {
        max_duration: defaults.max_duration.min(remaining()?),
        max_revisions: cap(
            defaults.max_revisions,
            limits.max_transactions.min(limits.max_objects),
        ),
        max_pending_work: defaults.max_pending_work.min(limits.max_pending_work),
        max_edges: cap(defaults.max_edges, limits.max_revision_edges),
        max_scratch_bytes: cap(defaults.max_scratch_bytes, limits.max_scratch_bytes),
        max_revision_bytes: cap(defaults.max_revision_bytes, limits.max_bytes),
        ..defaults
    };
    let bases = local.inventory_peer_bases(&peer, ours, head, graph)?.value;
    let [base] = bases.as_slice() else {
        return Err(Error::Invalid(format!(
            "pull requires one common inventory ancestor, found {}",
            bases.len()
        )));
    };
    if !matches!(
        local.revision(*base)?.content(),
        RevisionContent::Inventory(_)
    ) || !matches!(
        peer.revision(*base)?.content(),
        RevisionContent::Inventory(_)
    ) {
        return Err(Error::Invalid(
            "pull requires a shared inventory revision".into(),
        ));
    }
    let action = if ours == head {
        "up_to_date"
    } else if *base == head {
        "local_ahead"
    } else if *base == ours {
        "fast_forward"
    } else {
        "received"
    };
    let branch = if action == "received" {
        format!("received/closure/{head}")
    } else {
        args.branch.clone()
    };
    let mut result = json!({"project":project,"local_head":ours,"peer_head":head,"base":base,
        "action":action,"branch":branch,"dry_run":args.dry_run,"shared_admission":false,"pack_bytes":0});
    if args.dry_run || *base == head {
        return Ok(result);
    }
    drop(local);
    let endpoints = InventoryPackEndpoints { base: *base, head };
    let mut pack_limits = crate::inventory_pack::LIMITS;
    pack_limits.max_total_bytes = pack_limits.max_total_bytes.min(limits.max_bytes);
    pack_limits.max_object_bytes = pack_limits.max_object_bytes.min(limits.max_object_bytes);
    pack_limits.max_objects = cap(pack_limits.max_objects as usize, limits.max_objects) as u32;
    let mut file = tempfile::tempfile()?;
    limits.max_duration = remaining()?;
    {
        let mut writer = BufWriter::new(&mut file);
        peer.export_inventory_range(endpoints, pack_limits, limits, &mut writer)?;
        writer.flush()?;
    }
    drop(peer);
    result["pack_bytes"] = json!(file.stream_position()?);
    file.rewind()?;
    remaining()?;
    let staged = StagedInventoryPack::stage(BufReader::new(file), endpoints, pack_limits)?;
    let repo = InventoryRepository::open(&args.local)?;
    if repo.project() != project {
        return Err(Error::HeadChanged);
    }
    limits.max_duration = remaining()?;
    let receipt = if *base == ours {
        repo.apply_range(&args.branch, &staged, limits)?
    } else {
        repo.receive_range(&staged, limits)?.1
    };
    result["replayed"] = json!(receipt.replayed);
    result["receipt"] = json!(receipt);
    Ok(result)
}
