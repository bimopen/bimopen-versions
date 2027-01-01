// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later

use bimv_core::{
    ContentId, Error, InventoryRepository, InventorySnapshot, ProjectId, Result,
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
    /// Keep incoming work on a received branch even for fast forwards.
    #[arg(long)]
    fetch_only: bool,
}

pub(crate) fn pull(args: PullArgs) -> Result<Value> {
    pass(&args, None, &mut None)
}

#[derive(Args)]
pub(crate) struct WatchArgs {
    #[command(flatten)]
    pull: PullArgs,
    /// Require both copies to keep this project identity on every pass.
    #[arg(long)]
    project: ProjectId,
    #[arg(long, default_value_t=5, value_parser=clap::value_parser!(u64).range(1..=3600))]
    interval_seconds: u64,
    /// Stop after this many passes, including retryable failures.
    #[arg(long, value_parser=clap::value_parser!(u64).range(1..))]
    attempts: Option<u64>,
    #[arg(long,default_value_t=8,value_parser=clap::value_parser!(u32).range(1..))]
    max_consecutive_failures: u32,
}

pub(crate) fn watch(args: WatchArgs) -> Result<Value> {
    let mut previous = None;
    let mut failures = 0u32;
    let mut attempt = 0u64;
    let mut output = std::io::stdout().lock();
    loop {
        attempt = attempt.saturating_add(1);
        let last = args.attempts == Some(attempt);
        let event = match pass(&args.pull, Some(args.project), &mut previous) {
            Ok(result) => {
                failures = 0;
                json!({"api_version":1,"ok":true,"attempt":attempt,"result":result})
            }
            Err(error @ (Error::StorageBusy(_) | Error::HeadChanged)) => {
                previous = None;
                failures = failures.saturating_add(1);
                if last || failures >= args.max_consecutive_failures {
                    return Err(error);
                }
                json!({"api_version":1,"ok":false,"attempt":attempt,"retrying":true,"code":error.code()})
            }
            Err(error) => return Err(error),
        };
        writeln!(output, "{event}")?;
        output.flush()?;
        if last {
            return Ok(Value::Null);
        }
        let delay = args
            .interval_seconds
            .saturating_mul(1u64 << failures.min(6))
            .min(60.max(args.interval_seconds));
        std::thread::sleep(std::time::Duration::from_secs(delay));
    }
}

// Reuse only the graph decision for identical immutable tips. Reopen both
// snapshots and recheck project, tip receipts and destination refs every pass.
struct Decision {
    local: ContentId,
    peer: ContentId,
    base: ContentId,
}

fn pass(
    args: &PullArgs,
    expected: Option<ProjectId>,
    previous: &mut Option<Decision>,
) -> Result<Value> {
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
    if expected.is_some_and(|id| id != project) || peer.project() != project {
        return Err(Error::Invalid("inventory project identity changed".into()));
    }
    if args.branch.starts_with("received/") {
        return Err(Error::Invalid(
            "choose a working branch as pull destination".into(),
        ));
    }
    let ours = local
        .head(&args.branch)?
        .ok_or_else(|| Error::Invalid("missing local inventory head".into()))?;
    let head = peer
        .head(&args.peer_branch)?
        .ok_or_else(|| Error::Invalid("missing peer inventory head".into()))?;
    let cap = |n: usize, max: u64| n.min(usize::try_from(max).unwrap_or(usize::MAX));
    let base = if let Some(cached) = previous
        .as_ref()
        .filter(|d| d.local == ours && d.peer == head)
    {
        local.revision(ours)?;
        peer.revision(head)?;
        cached.base
    } else {
        let defaults = GraphLimits::default();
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
        let base = *base;
        *previous = Some(Decision {
            local: ours,
            peer: head,
            base,
        });
        base
    };
    if !matches!(
        local.revision(base)?.content(),
        RevisionContent::Inventory(_)
    ) || !matches!(
        peer.revision(base)?.content(),
        RevisionContent::Inventory(_)
    ) {
        return Err(Error::Invalid(
            "pull requires a shared inventory revision".into(),
        ));
    }
    let action = if ours == head {
        "up_to_date"
    } else if base == head {
        "local_ahead"
    } else if base == ours && !args.fetch_only {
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
    if args.dry_run || base == head {
        return Ok(result);
    }
    if expected.is_some() && action == "received" && local.head(&branch)? == Some(head) {
        local.revision(head)?;
        result["action"] = json!("already_received");
        return Ok(result);
    }
    // A previous fetch may already have installed the exact closure.
    // Reverify locally under the branch guard instead of rebuilding a pack.
    if action == "fast_forward" {
        match local.revision(head) {
            Ok(_) => {
                drop(local);
                drop(peer);
                let repo = InventoryRepository::open(&args.local)?;
                if repo.project() != project {
                    return Err(Error::HeadChanged);
                }
                limits.max_duration = remaining()?;
                let receipt = repo.fast_forward(&args.branch, base, head, limits)?;
                result["replayed"] = json!(receipt.replayed);
                result["receipt"] = json!(receipt);
                return Ok(result);
            }
            Err(Error::Missing(id)) if id == head => {}
            Err(error) => return Err(error),
        }
    }
    drop(local);
    let endpoints = InventoryPackEndpoints { base, head };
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
    let receipt = if action == "fast_forward" {
        repo.apply_range(&args.branch, &staged, limits)?
    } else {
        repo.receive_range(&staged, limits)?.1
    };
    result["replayed"] = json!(receipt.replayed);
    result["receipt"] = json!(receipt);
    Ok(result)
}
