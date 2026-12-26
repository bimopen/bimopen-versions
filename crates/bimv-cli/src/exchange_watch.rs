// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Foreground synchronization with bounded retry and one JSON event per pass.

use super::{
    CacheMaintenanceBudget, DeltaSshArgs, OfferedDeltaSshArgs, OfferedTransfer, PendingSync,
    Result, SceneDeliveryReport, SceneFetch, cache_error, remaining, ssh, unpack_cached_scenes,
};
#[path = "exchange_watch_retirement.rs"]
mod retirement;
use bimv_core::{ContentId, Error, Repository};
use bimv_exchange::transfer::Receiver;
use clap::Args;
use retirement::Retirement;
use serde_json::{Value, json};
use std::{
    io::{self, Write},
    path::PathBuf,
    thread,
    time::{Duration, Instant},
};

#[derive(Args)]
pub(crate) struct OfferedWatchCommand {
    #[command(flatten)]
    args: OfferedDeltaSshArgs,
    /// Delay between successful passes.
    #[arg(long, default_value_t = 5, value_parser = clap::value_parser!(u64).range(1..=3600))]
    interval_seconds: u64,
    /// Maximum delay after consecutive retryable failures.
    #[arg(long, default_value_t = 60, value_parser = clap::value_parser!(u64).range(1..=3600))]
    max_backoff_seconds: u64,
    /// Stop at this many consecutive interruptions. Zero keeps retrying.
    #[arg(long, default_value_t = 8)]
    max_consecutive_failures: u32,
    /// Stop after this many passes, including failed attempts.
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
    attempts: Option<u64>,
}

pub(super) fn run_offered(command: OfferedWatchCommand) -> Result<()> {
    let args = &command.args;
    if command.max_backoff_seconds < command.interval_seconds {
        return Err("watch maximum backoff must be at least its interval".into());
    }
    if args.max_chunks_per_run == 0 {
        return Err("watch requires a positive payload chunk allowance".into());
    }

    let read_offer = || -> Result<bimv_core::DeltaBaseOffer> {
        let offer = super::super::read_delta_offer(&args.offer)?;
        bimv_exchange::transfer::stream::DeltaRequest {
            offer: offer.clone(),
            head: args.expected_head,
            expected_manifest: None,
        }
        .validate()?;
        Ok(offer)
    };
    let initial = read_offer()?;
    let project = initial.project;
    let mut pending = OfferedTransfer {
        offer: initial,
        resume: args.resume,
    };
    let mut attempt = 0u64;
    let mut failures = 0u32;
    let mut backoff = command.interval_seconds;
    let stdout = io::stdout();
    loop {
        attempt = attempt.saturating_add(1);
        let last = command.attempts == Some(attempt);
        let pass = (|| {
            if attempt != 1 && pending.resume.is_none() {
                let offer = read_offer()?;
                if offer.project != project {
                    return Err("watch offer project changed".into());
                }
                pending.offer = offer;
            }
            args.watch_pass(&mut pending)
        })();
        let delay = match pass {
            Ok(result) => {
                failures = 0;
                backoff = command.interval_seconds;
                let result = match result {
                    ssh::SyncResult::AlreadyRetained(head) => {
                        json!({"state":"head_in_offer","head":head})
                    }
                    ssh::SyncResult::Downloaded(report) => {
                        let complete = report.transfer.transport_complete;
                        if complete {
                            pending.resume = None;
                        }
                        json!({"state":if complete {"cached"} else {"partial"},"transfer":report})
                    }
                };
                let delay = (!last).then_some(command.interval_seconds);
                emit(
                    &mut stdout.lock(),
                    &json!({
                        "api_version":1,"ok":true,"attempt":attempt,"result":result,
                        "retry_in_seconds":delay,"resume":pending.resume,
                    }),
                )?;
                delay
            }
            Err(error) => {
                failures = failures.saturating_add(1);
                let storage = crate::storage::error_code(error.as_ref());
                let interrupted = ssh::is_interruption(error.as_ref());
                let retry = (interrupted || storage == Some("storage_busy"))
                    && !last
                    && (command.max_consecutive_failures == 0
                        || failures < command.max_consecutive_failures);
                let delay = retry.then_some(backoff);
                emit(
                    &mut stdout.lock(),
                    &json!({
                        "api_version":1,"ok":false,"attempt":attempt,"error":error.to_string(),
                        "code":storage.or(interrupted.then_some("ssh_interrupted")),
                        "retry_in_seconds":delay,"resume":pending.resume,
                    }),
                )?;
                if !retry {
                    return Err(error);
                }
                backoff = backoff.saturating_mul(2).min(command.max_backoff_seconds);
                delay
            }
        };
        let Some(delay) = delay else {
            return Ok(());
        };
        thread::sleep(Duration::from_secs(delay));
    }
}

#[derive(Args)]
pub(crate) struct WatchArgs {
    /// Delay between successful synchronization passes.
    #[arg(long, default_value_t = 5, value_parser = clap::value_parser!(u64).range(1..=3600))]
    interval_seconds: u64,
    /// Upper bound on the exponential delay after consecutive failures.
    #[arg(long, default_value_t = 60, value_parser = clap::value_parser!(u64).range(1..=3600))]
    max_backoff_seconds: u64,
    /// Stop at this many consecutive interruptions. Zero keeps retrying.
    #[arg(long, default_value_t = 8)]
    max_consecutive_failures: u32,
    /// Stop after this many passes, including failed attempts.
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
    attempts: Option<u64>,
    /// Number of passes allowed per SSH connection. One uses the single-pass protocol.
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u8).range(1..=bimv_exchange::transfer::stream::MAX_SESSION_ROUNDS as i64))]
    session_rounds: u8,
    /// Retire each admitted delta and its otherwise unreferenced chunks.
    #[arg(long)]
    retire_completed: bool,
    #[command(flatten)]
    scenes: Box<SceneWatchArgs>,
    #[command(flatten)]
    maintenance: CacheMaintenanceBudget,
}

#[derive(Args)]
struct SceneWatchArgs {
    /// Revision that must already have been received before fetching scenes.
    #[arg(long, requires_all = ["scene_manifest", "scene_index", "scene_inbox"])]
    scene_revision: Option<ContentId>,
    #[arg(long, requires = "scene_revision")]
    scene_manifest: Option<ContentId>,
    #[arg(long, requires = "scene_revision")]
    scene_index: Option<ContentId>,
    #[arg(long, requires = "scene_revision")]
    scene_inbox: Option<PathBuf>,
    /// Discover a published scene for each received branch tip.
    #[arg(long, conflicts_with = "scene_revision")]
    discover_scenes_inbox: Option<PathBuf>,
    #[arg(long)]
    scene_subsystem: Option<String>,
}

struct SceneDelivery<'a> {
    revision: ContentId,
    manifest: ContentId,
    index: ContentId,
    inbox: &'a std::path::Path,
    subsystem: &'a str,
    complete: bool,
}

impl SceneWatchArgs {
    fn delivery(&self) -> Result<Option<SceneDelivery<'_>>> {
        match (
            self.scene_revision,
            self.scene_manifest,
            self.scene_index,
            self.scene_inbox.as_deref(),
        ) {
            (None, None, None, None) => Ok(None),
            (Some(revision), Some(manifest), Some(index), Some(inbox)) => Ok(Some(SceneDelivery {
                revision,
                manifest,
                index,
                inbox,
                subsystem: self.scene_subsystem.as_deref().unwrap_or("bimv-transfer"),
                complete: false,
            })),
            _ => Err("scene delivery requires revision, manifest, index and inbox".into()),
        }
    }
}

impl SceneDelivery<'_> {
    fn poll(&mut self, args: &DeltaSshArgs) -> Result<Option<Value>> {
        if self.complete {
            return Ok(None);
        }
        let started = Instant::now();
        let limits = args.transfer.limits(args.native.exchange());
        let target = Repository::open(&args.target)?;
        if target.first_received_delta(&[self.revision])? != Some(self.revision) {
            return Ok(None);
        }
        let project = target.project();
        drop(target);

        let cached = match Receiver::open_existing(
            &args.cache,
            self.manifest,
            remaining(limits, started)?,
        ) {
            Ok(receiver) => {
                let manifest = receiver.manifest();
                if !manifest.is_scene_set()
                    || manifest.project != project
                    || manifest.checksum != self.index
                {
                    return Err("unexpected scene set transfer, project or index identity".into());
                }
                receiver.has_all_chunk_lengths().map_err(cache_error)?
            }
            Err(Error::Io(error)) if error.kind() == io::ErrorKind::NotFound => false,
            Err(error) => return Err(cache_error(error).into()),
        };
        if !cached {
            let download = ssh::fetch(
                ssh::Endpoint {
                    subsystem: self.subsystem,
                    ..args.endpoint()
                },
                &args.cache,
                self.manifest,
                args.max_chunks_per_run,
                limits,
                started,
            )?;
            if !download.transport_complete {
                return Ok(Some(json!({"state": "partial", "transfer": download})));
            }
        }
        let package = unpack_cached_scenes(
            &args.cache,
            self.inbox,
            self.manifest,
            self.index,
            Some((project, self.revision)),
            limits,
            started,
        )?;
        self.complete = true;
        Ok(Some(json!({"state": "delivered", "package": package})))
    }
}

impl SceneWatchArgs {
    fn discover(
        &self,
        args: &DeltaSshArgs,
        head: ContentId,
        inbox: &std::path::Path,
    ) -> Result<SceneDeliveryReport> {
        let started = Instant::now();
        let limits = args.transfer.limits(args.native.exchange());
        let target = Repository::open(&args.target)?;
        if target.first_received_delta(&[head])? != Some(head) {
            return Err("scene discovery requires the matching retained model revision".into());
        }
        let project = target.project();
        drop(target);

        SceneFetch {
            endpoint: ssh::Endpoint {
                subsystem: self.scene_subsystem.as_deref().unwrap_or("bimv-scenes"),
                ..args.endpoint()
            },
            cache: &args.cache,
            inbox,
            project,
            revision: head,
            max_chunks: args.max_chunks_per_run,
            limits,
        }
        .deliver(started)
    }
}

fn emit(output: &mut impl Write, event: &Value) -> Result<()> {
    serde_json::to_writer(&mut *output, event)?;
    output.write_all(b"\n")?;
    output.flush()?;
    Ok(())
}

pub(super) fn run(args: &DeltaSshArgs, watch: WatchArgs) -> Result<()> {
    if watch.max_backoff_seconds < watch.interval_seconds {
        return Err("watch maximum backoff must be at least its interval".into());
    }
    if args.max_chunks_per_run == 0 {
        return Err("watch requires a positive payload chunk allowance".into());
    }

    let mut scenes = watch.scenes.delivery()?;
    let mut delivered_head = None;
    let mut pending = PendingSync::new(args.resume);
    let mut reuse = ssh::Reuse::new(watch.session_rounds);
    let mut retirement = watch
        .retire_completed
        .then(|| Retirement::new(watch.maintenance.limits()));
    let mut attempt = 0u64;
    let mut failures = 0u32;
    let mut backoff = watch.interval_seconds;
    let stdout = io::stdout();
    loop {
        attempt = attempt.saturating_add(1);
        let last = watch.attempts == Some(attempt);
        let mut result = None;
        let mut retired = None;
        let mut scene = None;
        let pass = (|| -> Result<()> {
            if let Some(retirement) = retirement.as_mut()
                && let Some(report) = retirement.run_pending(args)?
            {
                if pending.resume == report.retired_transfer {
                    pending.resume = None;
                }
                result =
                    Some(json!({"state":"cache_retired","transfer_id":report.retired_transfer}));
                retired = Some(report);
                return Ok(());
            }
            let sync = args.sync_once(&mut pending, &mut reuse)?;
            let head = match &sync {
                super::SyncPass::AlreadyRetained { head, .. } => Some(*head),
                super::SyncPass::Received { transfer, .. } => Some(transfer.selection.head),
                super::SyncPass::Partial { .. } => None,
            };
            result = Some(serde_json::to_value(&sync)?);
            let mut can_retire = true;
            if let Some(delivery) = scenes.as_mut() {
                let resume_for_scene = match &sync {
                    super::SyncPass::Received { transfer, .. }
                        if transfer.selection.head == delivery.revision && !delivery.complete =>
                    {
                        Some(transfer.transfer.transfer_id)
                    }
                    _ => None,
                };
                if let Some(id) = resume_for_scene {
                    pending.resume = Some(id);
                }
                scene = delivery.poll(args)?;
                if resume_for_scene.is_some() {
                    can_retire = delivery.complete;
                    if can_retire {
                        pending.resume = None;
                    }
                }
            }
            if can_retire && let Some(retirement) = retirement.as_mut() {
                retirement.queue(&sync);
                retired = retirement.run_pending(args)?;
            }
            if scenes.is_none()
                && let (Some(inbox), Some(head)) =
                    (watch.scenes.discover_scenes_inbox.as_deref(), head)
                && delivered_head != Some(head)
            {
                let report = watch.scenes.discover(args, head, inbox)?;
                if matches!(report, SceneDeliveryReport::Delivered { .. }) {
                    delivered_head = Some(head);
                }
                scene = Some(serde_json::to_value(report)?);
            }
            Ok(())
        })();
        let delay = match pass {
            Ok(()) => {
                failures = 0;
                backoff = watch.interval_seconds;
                let delay = (!last).then_some(watch.interval_seconds);
                let mut event = json!({
                    "api_version": 1, "ok": true, "attempt": attempt, "result": result,
                    "retry_in_seconds": delay, "resume": pending.resume,
                });
                if let Some(delivery) = scene {
                    event["scene_delivery"] = delivery;
                }
                if let Some(report) = retired {
                    event["retirement"] = json!(report);
                }
                emit(&mut stdout.lock(), &event)?;
                delay
            }
            Err(error) => {
                reuse.abort();
                failures = failures.saturating_add(1);
                let storage = crate::storage::error_code(error.as_ref());
                let interrupted = ssh::is_interruption(error.as_ref());
                let retry = (interrupted || storage == Some("storage_busy"))
                    && !last
                    && (watch.max_consecutive_failures == 0
                        || failures < watch.max_consecutive_failures);
                let delay = retry.then_some(backoff);
                let mut event = json!({
                    "api_version": 1, "ok": false, "attempt": attempt, "error": error.to_string(),
                    "code": storage.or(interrupted.then_some("ssh_interrupted")),
                    "retry_in_seconds": delay, "resume": pending.resume,
                });
                if let Some(result) = result {
                    event["result"] = result;
                }
                if let Some(delivery) = scene {
                    event["scene_delivery"] = delivery;
                }
                if let Some(id) = retirement.as_ref().and_then(Retirement::pending_id) {
                    event["retirement_pending"] = json!(id);
                }
                emit(&mut stdout.lock(), &event)?;
                if !retry {
                    return Err(error);
                }
                backoff = backoff.saturating_mul(2).min(watch.max_backoff_seconds);
                delay
            }
        };
        let Some(delay) = delay.map(Duration::from_secs) else {
            reuse.close();
            return Ok(());
        };
        reuse.wait_for(delay);
        thread::sleep(delay);
    }
}
