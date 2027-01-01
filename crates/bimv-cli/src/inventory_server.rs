// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::{ExchangeBudget, Result, TransferBudget, remaining, ssh};
use bimv_core::{
    ContentId, Error, InventorySnapshot, ProjectId, project_directory::InventoryPackEndpoints,
    revision::RevisionContent, revision_graph::GraphLimits,
};
use bimv_exchange::transfer::{Sender, build_inventory_pack_manifest, stream};
use std::{
    io::{BufWriter, Read, Write},
    path::PathBuf,
    time::Instant,
};

#[derive(clap::Args)]
pub(crate) struct ServeArgs {
    repository: PathBuf,
    #[arg(long)]
    project: ProjectId,
    #[arg(long, default_value = "main")]
    branch: String,
    #[command(flatten)]
    native: ExchangeBudget,
    #[command(flatten)]
    transfer: TransferBudget,
}

pub(super) fn serve(args: ServeArgs, started: Instant) -> Result<()> {
    let native = args.native.exchange();
    let limits = args.transfer.limits(native);
    let mut maintenance = native.maintenance;
    ssh::with_server(limits, started, |mut input, mut output| {
        let mut request = [0; 88];
        input.read_exact(&mut request)?;
        if &request[..8] != b"BIMVIN01" || &request[8..24] != args.project.as_bytes() {
            return Err("unexpected inventory protocol or project".into());
        }
        let base = ContentId::from_bytes(request[24..56].try_into()?);
        let pending = ContentId::from_bytes(request[56..].try_into()?);
        let snapshot = InventorySnapshot::open(&args.repository)?;
        if snapshot.project() != args.project {
            return Err("published inventory project changed".into());
        }
        let tip = snapshot
            .head(&args.branch)?
            .ok_or_else(|| Error::BranchMissing(args.branch.clone()))?;
        if !matches!(
            snapshot.revision(tip)?.content(),
            RevisionContent::Inventory(_)
        ) {
            return Err("published branch requires an inventory tip".into());
        }
        // A resumed transfer may finish an older snapshot, but never expose
        // a revision outside the configured branch's pinned ancestry.
        let head = if pending == ContentId::from_bytes([0; 32]) || pending == tip {
            tip
        } else {
            let defaults = GraphLimits::default();
            let cap = |n: usize, max: u64| n.min(usize::try_from(max).unwrap_or(usize::MAX));
            let graph = GraphLimits {
                max_duration: defaults
                    .max_duration
                    .min(remaining(limits, started)?.max_duration),
                max_revisions: cap(
                    defaults.max_revisions,
                    maintenance.max_transactions.min(maintenance.max_objects),
                ),
                max_pending_work: defaults.max_pending_work.min(maintenance.max_pending_work),
                max_edges: cap(defaults.max_edges, maintenance.max_revision_edges),
                max_scratch_bytes: cap(defaults.max_scratch_bytes, maintenance.max_scratch_bytes),
                max_revision_bytes: cap(defaults.max_revision_bytes, maintenance.max_bytes),
                ..defaults
            };
            if snapshot
                .inventory_merge_bases(pending, tip, graph)?
                .value
                .as_slice()
                != [pending]
            {
                return Err("pending inventory revision is outside the published branch".into());
            }
            pending
        };
        remaining(limits, started)?;
        if base == head {
            output.write_all(&[0])?;
            output.flush()?;
            return Ok(());
        }
        let endpoints = InventoryPackEndpoints { base, head };
        let mut pack = crate::inventory_pack::LIMITS;
        pack.max_total_bytes = pack
            .max_total_bytes
            .min(maintenance.max_bytes)
            .min(limits.max_bundle_bytes);
        pack.max_object_bytes = pack.max_object_bytes.min(maintenance.max_object_bytes);
        pack.max_objects = u64::from(pack.max_objects)
            .min(maintenance.max_objects)
            .min(limits.max_objects) as u32;
        let mut temporary = tempfile::NamedTempFile::new()?;
        {
            let mut writer = BufWriter::new(temporary.as_file_mut());
            maintenance.max_duration = remaining(limits, started)?.max_duration;
            snapshot.export_inventory_range(endpoints, pack, maintenance, &mut writer)?;
            writer.flush()?;
        }
        drop(snapshot);
        let manifest = build_inventory_pack_manifest(
            temporary.path(),
            args.project,
            endpoints,
            pack,
            remaining(limits, started)?,
        )?;
        let sender = Sender::open(temporary.path(), manifest, remaining(limits, started)?)?;
        // The sender holds an independent open descriptor throughout the download.
        drop(temporary);
        output.write_all(&[1])?;
        output.write_all(head.as_bytes())?;
        output.write_all(sender.id().as_bytes())?;
        output.flush()?;
        Ok(stream::serve(
            input,
            output,
            sender,
            remaining(limits, started)?,
        )?)
    })
}
