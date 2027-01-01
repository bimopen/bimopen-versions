// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::{ExchangeBudget, Result, TransferBudget, initialize_cache, remaining, ssh};
use bimv_core::{
    ContentId, InventoryRepository, InventorySnapshot, ProjectId,
    project_directory::InventoryPackEndpoints, revision::RevisionContent,
};
use bimv_exchange::transfer::{Receiver, stream};
use clap::Args;
use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    path::PathBuf,
    time::{Duration, Instant},
};

#[derive(Args)]
pub(crate) struct WatchArgs {
    host: String,
    repository: PathBuf,
    cache: PathBuf,
    #[arg(long)]
    project: ProjectId,
    #[arg(long)]
    base: ContentId,
    #[arg(long, default_value = "bimv-inventory")]
    subsystem: String,
    #[arg(long)]
    ssh_config: Option<PathBuf>,
    #[arg(long,default_value_t=5,value_parser=clap::value_parser!(u64).range(1..=3600))]
    interval_seconds: u64,
    #[arg(long,value_parser=clap::value_parser!(u64).range(1..))]
    attempts: Option<u64>,
    #[arg(long,default_value_t=8,value_parser=clap::value_parser!(u32).range(1..))]
    max_consecutive_failures: u32,
    #[arg(long,default_value_t=usize::MAX)]
    max_chunks_per_run: usize,
    /// Resume the exact head and transfer ID from a partial response.
    #[arg(long, requires = "resume_transfer")]
    resume_head: Option<ContentId>,
    #[arg(long, requires = "resume_head")]
    resume_transfer: Option<ContentId>,
    #[command(flatten)]
    native: ExchangeBudget,
    #[command(flatten)]
    transfer: TransferBudget,
}

struct Cursor {
    base: ContentId,
    pending: Option<(ContentId, ContentId)>,
}

impl WatchArgs {
    fn pass(&self, cursor: &mut Cursor) -> Result<Value> {
        let started = Instant::now();
        let native = self.native.exchange();
        let limits = self.transfer.limits(native);
        let base = cursor.base;
        {
            let local = InventorySnapshot::open(&self.repository)?;
            if local.project() != self.project
                || !matches!(
                    local.revision(base)?.content(),
                    RevisionContent::Inventory(_)
                )
            {
                return Err("expected a retained inventory base in the selected project".into());
            }
        }
        let endpoint = ssh::Endpoint {
            host: &self.host,
            subsystem: &self.subsystem,
            config: self.ssh_config.as_deref(),
        };
        let mut pack = crate::inventory_pack::LIMITS;
        pack.max_total_bytes = pack.max_total_bytes.min(native.maintenance.max_bytes);
        pack.max_object_bytes = pack
            .max_object_bytes
            .min(native.maintenance.max_object_bytes);
        let response = ssh::with_ssh(endpoint, limits, started, |mut input, mut output| {
            output.write_all(b"BIMVIN01")?;
            output.write_all(self.project.as_bytes())?;
            output.write_all(base.as_bytes())?;
            output.write_all(
                cursor
                    .pending
                    .as_ref()
                    .map_or(&[0; 32], |(head, _)| head.as_bytes()),
            )?;
            output.flush()?;
            let mut status = [0];
            input.read_exact(&mut status)?;
            match status {
                [0] if cursor.pending.is_none() => return Ok(None),
                [1] => {}
                _ => return Err("unexpected inventory advertisement".into()),
            }
            let mut bytes = [0; 32];
            input.read_exact(&mut bytes)?;
            let head = ContentId::from_bytes(bytes);
            input.read_exact(&mut bytes)?;
            let id = ContentId::from_bytes(bytes);
            if head == base
                || cursor
                    .pending
                    .is_some_and(|expected| expected != (head, id))
            {
                return Err("inventory transfer selection changed".into());
            }
            let download =
                stream::Download::connect(input, output, id, remaining(limits, started)?)?;
            let endpoints = InventoryPackEndpoints { base, head };
            download.manifest().check_inventory_binding(
                self.project,
                endpoints,
                remaining(limits, started)?,
            )?;
            if download.manifest().total_bytes > pack.max_total_bytes {
                return Err("inventory transfer exceeds pack limit".into());
            }
            cursor.pending = Some((head, id));
            initialize_cache(&self.cache)?;
            Ok(Some((
                endpoints,
                download.receive(&self.cache, self.max_chunks_per_run)?,
            )))
        })?;
        let Some((endpoints, report)) = response else {
            return Ok(json!({"action":"up_to_date","project":self.project,"base":base}));
        };
        let head = endpoints.head;
        let mut event = json!({"action":"partial","project":self.project,"base":base,"head":head,
            "transfer_id":report.transfer_id,"transfer":report,"shared_admission":false});
        if report.transport_complete {
            let receiver = Receiver::open_existing(
                &self.cache,
                report.transfer_id,
                remaining(limits, started)?,
            )?;
            let staged = receiver.stage_inventory_pack(
                self.project,
                endpoints,
                pack,
                remaining(limits, started)?,
            )?;
            drop(receiver);
            let repo = InventoryRepository::open(&self.repository)?;
            if repo.project() != self.project {
                return Err("inventory destination project changed".into());
            }
            let mut maintenance = native.maintenance;
            maintenance.max_duration = remaining(limits, started)?.max_duration;
            let (branch, receipt) = repo.receive_range(&staged, maintenance)?;
            event["action"] = json!("received");
            event["branch"] = json!(branch);
            event["replayed"] = json!(receipt.replayed);
            cursor.base = head;
            cursor.pending = None;
        }
        Ok(event)
    }
}

pub(super) fn watch(args: WatchArgs) -> Result<()> {
    if args.max_chunks_per_run == 0 {
        return Err("watch requires a positive chunk allowance".into());
    }
    let mut cursor = Cursor {
        base: args.base,
        pending: args.resume_head.zip(args.resume_transfer),
    };
    let mut output = std::io::stdout().lock();
    let mut failures = 0u32;
    for attempt in 1..=u64::MAX {
        let last = args.attempts == Some(attempt);
        let event = match args.pass(&mut cursor) {
            Ok(result) => {
                failures = 0;
                json!({"api_version":1,"ok":true,"attempt":attempt,"result":result})
            }
            Err(error) if ssh::is_interruption(error.as_ref()) => {
                failures += 1;
                if last || failures >= args.max_consecutive_failures {
                    return Err(error);
                }
                json!({"api_version":1,"ok":false,"attempt":attempt,"code":"ssh_interrupted",
                    "retrying":true,"base":cursor.base,"pending":cursor.pending})
            }
            Err(error) => return Err(error),
        };
        writeln!(output, "{event}")?;
        output.flush()?;
        if last {
            break;
        }
        let seconds = args
            .interval_seconds
            .saturating_mul(1u64 << failures.min(6))
            .min(60.max(args.interval_seconds));
        std::thread::sleep(Duration::from_secs(seconds));
    }
    Ok(())
}
