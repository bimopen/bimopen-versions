// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Explicit local artifact transfer. Content identities do not authenticate peers.
use super::{ExchangeBudget, Result, model_scope, staging};
#[path = "inventory_remote.rs"]
mod inventory_remote;
#[path = "inventory_server.rs"]
mod inventory_server;
#[path = "exchange_ssh.rs"]
mod ssh;
pub(crate) use ssh::is_interruption as is_ssh_interruption;
#[path = "exchange_watch.rs"]
mod watch;
use bimv_core::{
    ContentId, DeltaBaseOffer, MAX_DELTA_BASE_CANDIDATES, ProjectId, Repository, RepositoryProfile,
    TransactionId, revision_graph::GraphLimits,
};
use bimv_exchange::{
    ExchangeLimits,
    transfer::{
        DeltaPublishError, DiscoveryLimits, Limits, MaintenanceAction, MaintenanceLimits,
        MaintenanceRequest, Manifest, Receiver, Sender, list_cache, maintenance,
        maintenance_status, stream,
    },
};
use clap::{Args, Subcommand};
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

#[derive(Subcommand)]
pub(crate) enum TransferCommand {
    #[command(flatten)]
    Artifact(ArtifactCommand),
    #[command(flatten)]
    DeltaCache(DeltaCacheCommand),
}

// Keep command builders in separate frames. Clap's derived builders for a
// large flat enum reserve stack for all of its variants in debug builds.
#[derive(Subcommand)]
pub(crate) enum ArtifactCommand {
    /// Serve one configured inventory branch over a read-only SSH subsystem.
    ServeInventory(Box<inventory_server::ServeArgs>),
    /// Poll an authenticated SSH endpoint and retain inventory revisions for review.
    WatchInventorySsh(Box<inventory_remote::WatchArgs>),
    /// Bind an exported inventory pack to its project and revision endpoints.
    PrepareInventory(Box<PrepareInventoryArgs>),
    /// Verify cached inventory blocks and retain the history on a received branch.
    ReceiveInventory(Box<ReceiveInventoryArgs>),
    /// Verify an exported bundle and publish its no-clobber transfer manifest.
    Prepare {
        bundle: PathBuf,
        manifest: PathBuf,
        #[arg(long)]
        staging_directory: Option<PathBuf>,
        #[command(flatten)]
        native: ExchangeBudget,
        #[command(flatten)]
        transfer: TransferBudget,
    },
    /// Inventory a complete LocalDraft backup for verified replica bootstrap.
    PrepareReplica {
        backup: PathBuf,
        manifest: PathBuf,
        #[command(flatten)]
        native: ExchangeBudget,
        #[command(flatten)]
        transfer: TransferBudget,
    },
    /// Verify a portable delta and publish its no-clobber transfer manifest.
    PrepareDelta {
        delta: PathBuf,
        manifest: PathBuf,
        #[command(flatten)]
        native: ExchangeBudget,
        #[command(flatten)]
        transfer: TransferBudget,
    },
    /// Verify a complete or thin event artifact and create its transfer manifest.
    PrepareEvent {
        artifact: PathBuf,
        manifest: PathBuf,
        #[command(flatten)]
        native: ExchangeBudget,
        #[command(flatten)]
        transfer: TransferBudget,
    },
    /// Verify a packed scene set and write a carrier and its transfer manifest.
    PrepareScenes(Box<PrepareScenesArgs>),
    /// Publish a complete cached scene package to an editor inbox.
    UnpackScenes(Box<UnpackScenesArgs>),
    /// Receive missing complete chunks from an exact exported artifact.
    Receive {
        cache: PathBuf,
        bundle: PathBuf,
        manifest: PathBuf,
        #[arg(long)]
        expected_manifest: ContentId,
        /// Limit work in this invocation; received chunks remain resumable.
        #[arg(long, default_value_t = usize::MAX)]
        max_chunks_per_run: usize,
        #[command(flatten)]
        native: ExchangeBudget,
        #[command(flatten)]
        transfer: TransferBudget,
    },
    /// Serve one local artifact as a binary SSH subsystem.
    Serve {
        artifact: PathBuf,
        manifest: PathBuf,
        #[command(flatten)]
        native: ExchangeBudget,
        #[command(flatten)]
        transfer: TransferBudget,
    },
    /// Serve scene packages from an explicitly published revision directory.
    ServeScenes(Box<ServeScenesArgs>),
    /// Discover a revision scene over SSH and deliver it to an editor inbox.
    FetchScenesSsh(Box<FetchScenesSshArgs>),
    /// Fetch missing chunks over SSH into the verified local cache.
    FetchSsh {
        host: String,
        cache: PathBuf,
        #[arg(long)]
        expected_manifest: ContentId,
        #[arg(long, default_value = "bimv-transfer")]
        subsystem: String,
        /// Use an explicit local OpenSSH client configuration file.
        #[arg(long)]
        ssh_config: Option<PathBuf>,
        #[arg(long, default_value_t = usize::MAX)]
        max_chunks_per_run: usize,
        #[command(flatten)]
        native: ExchangeBudget,
        #[command(flatten)]
        transfer: TransferBudget,
    },
    /// Serve one published complete checkpoint as a binary SSH subsystem.
    ServeReplica {
        backup: PathBuf,
        manifest: PathBuf,
        #[command(flatten)]
        native: ExchangeBudget,
        #[command(flatten)]
        transfer: TransferBudget,
    },
    /// Create a verified complete replica from a published SSH checkpoint.
    CloneSsh {
        host: String,
        destination: PathBuf,
        cache: PathBuf,
        #[arg(long)]
        project: ProjectId,
        #[arg(long)]
        expected_snapshot: Option<ContentId>,
        /// Continue the exact cached transfer identified by this manifest ID.
        #[arg(long)]
        resume: Option<ContentId>,
        #[arg(long, default_value = "bimv-replica")]
        subsystem: String,
        #[arg(long)]
        ssh_config: Option<PathBuf>,
        /// Keep a partial cache when the limit is below the missing block count.
        #[arg(long, default_value_t = usize::MAX)]
        max_chunks_per_run: usize,
        #[command(flatten)]
        native: ExchangeBudget,
        #[command(flatten)]
        transfer: TransferBudget,
    },
    /// Restore a complete cached checkpoint into a new repository offline.
    RestoreReplica {
        destination: PathBuf,
        cache: PathBuf,
        transfer_id: ContentId,
        #[arg(long)]
        project: ProjectId,
        #[arg(long)]
        expected_snapshot: Option<ContentId>,
        #[command(flatten)]
        native: ExchangeBudget,
        #[command(flatten)]
        transfer: TransferBudget,
    },
}
#[derive(Subcommand)]
pub(crate) enum DeltaCacheCommand {
    /// Serve deltas negotiated from one configured branch through SSH.
    ServeDelta {
        source: PathBuf,
        #[arg(long, default_value = "main")]
        branch: String,
        #[arg(long)]
        model_only: bool,
        #[arg(long)]
        staging_directory: Option<PathBuf>,
        #[command(flatten)]
        native: ExchangeBudget,
        #[command(flatten)]
        transfer: TransferBudget,
    },
    /// Negotiate and fetch a model delta using the receiving replica's history.
    FetchDeltaSsh {
        #[command(flatten)]
        args: DeltaSshArgs,
        /// Pin the remote head. By default use the served branch tip.
        #[arg(long, conflicts_with = "resume")]
        expected_head: Option<ContentId>,
    },
    /// Negotiate and fetch using an offer file without opening the receiving repository.
    FetchOfferedDeltaSsh {
        #[command(flatten)]
        args: OfferedDeltaSshArgs,
    },
    /// Follow a remote branch into a cache using offers from an active editor.
    WatchOfferedSsh(Box<watch::OfferedWatchCommand>),
    /// Check one remote branch and retain its verified update for integration.
    SyncSsh {
        #[command(flatten)]
        args: DeltaSshArgs,
    },
    /// Continuously check a remote branch and retry interrupted transfers.
    WatchSsh {
        #[command(flatten)]
        args: DeltaSshArgs,
        #[command(flatten)]
        watch: Box<watch::WatchArgs>,
    },
    /// Inspect existing transport state without creating or repairing it.
    Status {
        cache: PathBuf,
        transfer_id: ContentId,
        #[arg(long, default_value_t = 100)]
        sample_limit: usize,
        #[command(flatten)]
        native: ExchangeBudget,
        #[command(flatten)]
        transfer: TransferBudget,
    },
    /// List a bounded page of missing chunk indexes for one immutable transfer.
    Missing {
        cache: PathBuf,
        transfer_id: ContentId,
        #[arg(long)]
        after: Option<usize>,
        #[arg(long, default_value_t = 100)]
        limit: usize,
        #[command(flatten)]
        native: ExchangeBudget,
        #[command(flatten)]
        transfer: TransferBudget,
    },
    /// Read a bounded page of retained transfer descriptors without changing cache state.
    CacheList {
        cache: PathBuf,
        #[arg(long)]
        after: Option<ContentId>,
        #[command(flatten)]
        discovery: CacheDiscoveryBudget,
        #[command(flatten)]
        native: ExchangeBudget,
        #[command(flatten)]
        transfer: TransferBudget,
    },
    /// Inspect retained maintenance claims without resuming or repairing them.
    MaintenanceStatus {
        cache: PathBuf,
        #[command(flatten)]
        discovery: CacheDiscoveryBudget,
        #[command(flatten)]
        native: ExchangeBudget,
        #[command(flatten)]
        transfer: TransferBudget,
    },
    /// Explicitly retire a cached transfer under an exact maintenance checkpoint guard.
    Retire {
        cache: PathBuf,
        transfer_id: ContentId,
        #[arg(long)]
        operation: ContentId,
        #[arg(
            long,
            required_unless_present = "expected_empty",
            conflicts_with = "expected_empty"
        )]
        expected_previous: Option<ContentId>,
        #[arg(long)]
        expected_empty: bool,
        #[arg(long)]
        collect_unreferenced: bool,
        #[command(flatten)]
        maintenance: CacheMaintenanceBudget,
        #[command(flatten)]
        native: ExchangeBudget,
        #[command(flatten)]
        transfer: TransferBudget,
    },
    /// Explicitly collect cached chunks unreferenced by all retained transfer manifests.
    Collect {
        cache: PathBuf,
        #[arg(long)]
        operation: ContentId,
        #[arg(
            long,
            required_unless_present = "expected_empty",
            conflicts_with = "expected_empty"
        )]
        expected_previous: Option<ContentId>,
        #[arg(long)]
        expected_empty: bool,
        #[command(flatten)]
        maintenance: CacheMaintenanceBudget,
        #[command(flatten)]
        native: ExchangeBudget,
        #[command(flatten)]
        transfer: TransferBudget,
    },
    /// Verify a completed delta transfer and retain its received reference.
    ImportDelta {
        target: PathBuf,
        cache: PathBuf,
        transfer_id: ContentId,
        #[arg(long)]
        expected_manifest: ContentId,
        #[arg(long)]
        expected_bundle: ContentId,
        #[command(flatten)]
        native: ExchangeBudget,
        #[command(flatten)]
        transfer: TransferBudget,
    },
    /// Verify and retain a completed reference event without moving branches.
    ImportEvent {
        target: PathBuf,
        cache: PathBuf,
        transfer_id: ContentId,
        #[arg(long)]
        expected_manifest: ContentId,
        #[arg(long)]
        expected_bundle: ContentId,
        #[arg(long)]
        expected_event: ContentId,
        #[arg(long)]
        staging_directory: Option<PathBuf>,
        #[command(flatten)]
        native: ExchangeBudget,
        #[command(flatten)]
        transfer: TransferBudget,
    },
    /// Verify and atomically retain incoming history under the exact catalog guard.
    Import {
        target: PathBuf,
        cache: PathBuf,
        transfer_id: ContentId,
        #[arg(long)]
        expected_manifest: ContentId,
        #[arg(long)]
        expected_bundle: ContentId,
        #[arg(long)]
        expected_catalog_head: ContentId,
        #[arg(long)]
        transaction: TransactionId,
        #[arg(long)]
        staging_directory: Option<PathBuf>,
        #[command(flatten)]
        native: ExchangeBudget,
        #[command(flatten)]
        transfer: TransferBudget,
    },
}

#[derive(Args)]
pub(crate) struct FetchScenesSshArgs {
    host: String,
    cache: PathBuf,
    inbox: PathBuf,
    #[arg(long)]
    project: ProjectId,
    #[arg(long)]
    revision: ContentId,
    #[arg(long, default_value = "bimv-scenes")]
    subsystem: String,
    #[arg(long)]
    ssh_config: Option<PathBuf>,
    #[arg(long, default_value_t = usize::MAX)]
    max_chunks_per_run: usize,
    #[command(flatten)]
    native: ExchangeBudget,
    #[command(flatten)]
    transfer: TransferBudget,
}

#[derive(Args)]
pub(crate) struct ServeScenesArgs {
    directory: PathBuf,
    #[arg(long)]
    project: ProjectId,
    #[command(flatten)]
    native: ExchangeBudget,
    #[command(flatten)]
    transfer: TransferBudget,
}

#[derive(Args)]
pub(crate) struct PrepareScenesArgs {
    scene_set: PathBuf,
    output: PathBuf,
    #[arg(long)]
    expected_index: ContentId,
    #[command(flatten)]
    native: ExchangeBudget,
    #[command(flatten)]
    transfer: TransferBudget,
}

#[derive(Args)]
pub(crate) struct UnpackScenesArgs {
    cache: PathBuf,
    inbox: PathBuf,
    #[arg(long)]
    expected_manifest: ContentId,
    #[arg(long)]
    expected_index: ContentId,
    #[command(flatten)]
    native: ExchangeBudget,
    #[command(flatten)]
    transfer: TransferBudget,
}

#[derive(Args)]
pub(crate) struct OfferedDeltaSshArgs {
    host: String,
    offer: PathBuf,
    cache: PathBuf,
    /// Regenerate the exact partial transfer using the original offer.
    #[arg(long)]
    resume: Option<ContentId>,
    /// Pin the remote head. A resume must match this head if it is supplied.
    #[arg(long)]
    expected_head: Option<ContentId>,
    #[arg(long, default_value = "bimv-delta")]
    subsystem: String,
    #[arg(long)]
    ssh_config: Option<PathBuf>,
    /// Limit payload chunks in this run. The delta header is always retained.
    #[arg(long, default_value_t = usize::MAX)]
    max_chunks_per_run: usize,
    #[command(flatten)]
    native: ExchangeBudget,
    #[command(flatten)]
    transfer: TransferBudget,
}
impl OfferedDeltaSshArgs {
    fn fetch(&self, started: Instant) -> Result<stream::DeltaDownloadReport> {
        let mut pending = OfferedTransfer {
            offer: super::read_delta_offer(&self.offer)?,
            resume: self.resume,
        };
        self.fetch_offer(&mut pending, started)
    }

    fn endpoint(&self) -> ssh::Endpoint<'_> {
        ssh::Endpoint {
            host: &self.host,
            subsystem: &self.subsystem,
            config: self.ssh_config.as_deref(),
        }
    }

    fn fetch_offer(
        &self,
        pending: &mut OfferedTransfer,
        started: Instant,
    ) -> Result<stream::DeltaDownloadReport> {
        let limits = self.transfer.limits(self.native.exchange());
        let mut request = stream::DeltaRequest {
            offer: pending.offer.clone(),
            head: self.expected_head,
            expected_manifest: None,
        };
        request.validate()?;
        if let Some(id) = pending.resume {
            let receiver = Receiver::open_existing(&self.cache, id, remaining(limits, started)?)
                .map_err(cache_error)?;
            let selection = receiver.retained_delta_selection().map_err(cache_error)?;
            if selection.project != request.offer.project
                || (selection.dag && !request.offer.dag)
                || !request.offer.candidates.contains(&selection.base)
                || self
                    .expected_head
                    .is_some_and(|head| head != selection.head)
            {
                return Err(
                    "retained delta selection does not match the offer and head pin".into(),
                );
            }
            if receiver.has_all_chunk_lengths().map_err(cache_error)?
                && receiver
                    .missing_page(None, 0)
                    .map_err(cache_error)?
                    .total_missing
                    == 0
            {
                return Ok(completed_delta_report(&receiver, selection));
            }
            request.offer.candidates = vec![selection.base];
            request.head = Some(selection.head);
            request.expected_manifest = Some(id);
        }
        ssh::fetch_delta(
            ssh::DeltaLink {
                endpoint: self.endpoint(),
                reuse: &mut ssh::Reuse::new(1),
            },
            &self.cache,
            &request,
            self.max_chunks_per_run,
            limits,
            started,
            |id| pending.resume = Some(id),
        )
    }

    fn watch_pass(&self, pending: &mut OfferedTransfer) -> Result<ssh::SyncResult> {
        let started = Instant::now();
        if pending.resume.is_some() || self.expected_head.is_some() {
            return self
                .fetch_offer(pending, started)
                .map(ssh::SyncResult::Downloaded);
        }
        let limits = self.transfer.limits(self.native.exchange());
        ssh::sync_delta(
            ssh::DeltaLink {
                endpoint: self.endpoint(),
                reuse: &mut ssh::Reuse::new(1),
            },
            ssh::SyncRequest {
                cache: &self.cache,
                project: pending.offer.project,
                dag: pending.offer.dag,
                offer_limit: 1,
                max_chunks: self.max_chunks_per_run,
            },
            limits,
            started,
            |remote| {
                Ok((!pending.offer.candidates.contains(&remote.candidates[0]))
                    .then(|| pending.offer.clone()))
            },
            |id| pending.resume = Some(id),
        )
    }
}

struct OfferedTransfer {
    offer: DeltaBaseOffer,
    resume: Option<ContentId>,
}

#[derive(Args)]
pub(crate) struct DeltaSshArgs {
    host: String,
    target: PathBuf,
    cache: PathBuf,
    /// Regenerate the exact transfer retained in the cache.
    #[arg(long, conflicts_with_all = ["branch", "offer_limit"])]
    resume: Option<ContentId>,
    /// Offer a local branch head and its ancestry. May be repeated.
    #[arg(long, default_value = "main")]
    branch: Vec<String>,
    #[arg(long, default_value_t = 64, value_parser = clap::value_parser!(u16).range(1..=MAX_DELTA_BASE_CANDIDATES as i64))]
    offer_limit: u16,
    #[arg(long, default_value = "bimv-delta")]
    subsystem: String,
    #[arg(long)]
    ssh_config: Option<PathBuf>,
    /// Limit payload chunks in this run. The delta header is always retained.
    #[arg(long, default_value_t = usize::MAX)]
    max_chunks_per_run: usize,
    #[command(flatten)]
    native: ExchangeBudget,
    #[command(flatten)]
    transfer: TransferBudget,
}

impl DeltaSshArgs {
    fn endpoint(&self) -> ssh::Endpoint<'_> {
        ssh::Endpoint {
            host: &self.host,
            subsystem: &self.subsystem,
            config: self.ssh_config.as_deref(),
        }
    }

    fn local_offer(
        &self,
        target: &Repository,
        limits: Limits,
        started: Instant,
    ) -> Result<DeltaBaseOffer> {
        let branches = self.branch.iter().map(String::as_str).collect::<Vec<_>>();
        Ok(target
            .offer_delta_bases_for_branches(
                &branches,
                usize::from(self.offer_limit),
                GraphLimits {
                    max_duration: remaining(limits, started)?.max_duration,
                    ..GraphLimits::default()
                },
            )?
            .value)
    }

    fn fetch(
        &self,
        expected_head: Option<ContentId>,
        limits: Limits,
        started: Instant,
        resume: Option<ContentId>,
        retained: impl FnOnce(ContentId),
        reuse: &mut ssh::Reuse,
    ) -> Result<stream::DeltaDownloadReport> {
        let target = Repository::open(&self.target)?;
        let (offer, head) = if let Some(id) = resume {
            let selection = Receiver::open_existing(&self.cache, id, remaining(limits, started)?)?
                .retained_delta_selection()?;
            let dag = target.supports_merge_dag()?;
            if target.profile()? != RepositoryProfile::LocalDraft
                || target.project() != selection.project
                || selection.dag && !dag
            {
                return Err(
                    "resume target requires the matching project and LocalDraft capability".into(),
                );
            }
            target.bounded_revision_envelope(selection.base)?;
            (
                DeltaBaseOffer {
                    version: 1,
                    project: selection.project,
                    dag,
                    candidates: vec![selection.base],
                },
                Some(selection.head),
            )
        } else {
            (self.local_offer(&target, limits, started)?, expected_head)
        };
        drop(target);
        ssh::fetch_delta(
            ssh::DeltaLink {
                endpoint: self.endpoint(),
                reuse,
            },
            &self.cache,
            &stream::DeltaRequest {
                offer,
                head,
                expected_manifest: resume,
            },
            self.max_chunks_per_run,
            limits,
            started,
            retained,
        )
    }

    fn completed_resume(
        &self,
        id: ContentId,
        limits: Limits,
        started: Instant,
    ) -> Result<Option<stream::DeltaDownloadReport>> {
        let receiver = Receiver::open_existing(&self.cache, id, remaining(limits, started)?)
            .map_err(cache_error)?;
        if !receiver.has_all_chunk_lengths().map_err(cache_error)? {
            return Ok(None);
        }
        let selection = receiver.retained_delta_selection().map_err(cache_error)?;
        Ok(Some(completed_delta_report(&receiver, selection)))
    }

    fn sync(
        &self,
        limits: Limits,
        started: Instant,
        resume: &mut Option<ContentId>,
        reuse: &mut ssh::Reuse,
    ) -> Result<ssh::SyncResult> {
        if resume.is_some() {
            return Ok(ssh::SyncResult::Downloaded(self.fetch(
                None,
                limits,
                started,
                *resume,
                |id| *resume = Some(id),
                reuse,
            )?));
        }
        let identity = |target: &Repository| -> Result<_> {
            if target.profile()? != RepositoryProfile::LocalDraft {
                return Err("branch synchronization requires LocalDraft storage".into());
            }
            Ok((target.project(), target.supports_merge_dag()?))
        };
        let (project, dag) = identity(&Repository::open(&self.target)?)?;
        ssh::sync_delta(
            ssh::DeltaLink {
                endpoint: self.endpoint(),
                reuse,
            },
            ssh::SyncRequest {
                cache: &self.cache,
                project,
                dag,
                offer_limit: usize::from(self.offer_limit),
                max_chunks: self.max_chunks_per_run,
            },
            limits,
            started,
            |remote| {
                let target = Repository::open(&self.target)?;
                if identity(&target)? != (project, dag) {
                    return Err("synchronization target project or capability changed".into());
                }
                let previous = target.first_received_delta(&remote.candidates)?;
                if previous == Some(remote.candidates[0]) {
                    return Ok(None);
                }
                let mut offer = self.local_offer(&target, limits, started)?;
                if let Some(base) = previous
                    && !offer.candidates.contains(&base)
                {
                    if offer.candidates.len() == usize::from(self.offer_limit) {
                        offer.candidates.pop();
                    }
                    offer.candidates.insert(0, base);
                }
                Ok(Some(offer))
            },
            |id| *resume = Some(id),
        )
    }

    fn sync_once(&self, pending: &mut PendingSync, reuse: &mut ssh::Reuse) -> Result<SyncPass> {
        let started = Instant::now();
        let native = self.native.exchange();
        let limits = self.transfer.limits(native);
        if pending.ready.is_none()
            && let Some(id) = pending.resume
        {
            pending.ready = self.completed_resume(id, limits, started)?;
        }
        if pending.ready.is_none() {
            match self.sync(limits, started, &mut pending.resume, reuse)? {
                ssh::SyncResult::AlreadyRetained(head) => {
                    return Ok(SyncPass::AlreadyRetained {
                        head,
                        received_ref: format!("received/closure/{head}"),
                    });
                }
                ssh::SyncResult::Downloaded(transfer) if !transfer.transfer.transport_complete => {
                    return Ok(SyncPass::Partial { transfer });
                }
                ssh::SyncResult::Downloaded(transfer) => pending.ready = Some(transfer),
            }
        }
        let transfer = pending.ready.as_ref().expect("completed pending transfer");
        let delta = publish_cached_delta(
            &self.target,
            &self.cache,
            transfer.transfer.transfer_id,
            transfer.transfer.bundle_checksum,
            native,
            limits,
            started,
        )?;
        let transfer = pending.ready.take().expect("published pending transfer");
        pending.resume = None;
        Ok(SyncPass::Received {
            transfer,
            delta: Box::new(delta),
        })
    }
}

#[derive(serde::Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
enum SyncPass {
    AlreadyRetained {
        head: ContentId,
        received_ref: String,
    },
    Partial {
        transfer: stream::DeltaDownloadReport,
    },
    Received {
        transfer: stream::DeltaDownloadReport,
        delta: Box<bimv_core::DeltaImport>,
    },
}

struct PendingSync {
    resume: Option<ContentId>,
    ready: Option<stream::DeltaDownloadReport>,
}

impl PendingSync {
    fn new(resume: Option<ContentId>) -> Self {
        Self {
            resume,
            ready: None,
        }
    }
}

#[derive(Args)]
pub(crate) struct CacheDiscoveryBudget {
    #[arg(long = "limit", alias = "max-output-transfers", default_value_t = 100)]
    max_output_transfers: usize,
    #[arg(long = "max-discovery-output-bytes", alias = "max-output-bytes", default_value_t = 1_usize << 20)]
    max_output_bytes: usize,
    #[arg(long, default_value_t = 200_000)]
    max_discovery_scanned_files: usize,
    #[arg(long, default_value_t = 1_000_000)]
    max_discovery_reference_edges: usize,
    #[arg(long, default_value_t = 2_u64 << 30)]
    max_discovery_hash_bytes: u64,
    #[arg(long, default_value_t = 16_usize << 20)]
    max_control_bytes: usize,
}
impl CacheDiscoveryBudget {
    fn limits(&self) -> DiscoveryLimits {
        DiscoveryLimits {
            max_output_transfers: self.max_output_transfers,
            max_output_bytes: self.max_output_bytes,
            max_scanned_files: self.max_discovery_scanned_files,
            max_reference_edges: self.max_discovery_reference_edges,
            max_hash_bytes: self.max_discovery_hash_bytes,
            max_control_bytes: self.max_control_bytes,
        }
    }
}

#[derive(Args)]
pub(crate) struct CacheMaintenanceBudget {
    #[arg(long, default_value_t = 16_usize << 20)]
    max_maintenance_plan_bytes: usize,
    #[arg(long, default_value_t = 100_000)]
    max_removed_files: usize,
    #[arg(long, default_value_t = 512_u64 << 20)]
    max_removed_bytes: u64,
    #[arg(long, default_value_t = 200_000)]
    max_scanned_files: usize,
    #[arg(long, default_value_t = 1_000_000)]
    max_reference_edges: usize,
    #[arg(long, default_value_t = 2_u64 << 30)]
    max_hash_bytes: u64,
}
impl CacheMaintenanceBudget {
    fn limits(&self) -> MaintenanceLimits {
        MaintenanceLimits {
            max_plan_bytes: self.max_maintenance_plan_bytes,
            max_removed_files: self.max_removed_files,
            max_removed_bytes: self.max_removed_bytes,
            max_scanned_files: self.max_scanned_files,
            max_reference_edges: self.max_reference_edges,
            max_hash_bytes: self.max_hash_bytes,
        }
    }
}

#[derive(Args)]
pub(crate) struct TransferBudget {
    #[arg(long, default_value_t = 64_u64 << 20)]
    max_transfer_bytes: u64,
    #[arg(long, default_value_t = 100_000)]
    max_transfer_chunks: usize,
    #[arg(long, default_value_t = 17_usize << 20)]
    max_transfer_chunk_bytes: usize,
    #[arg(long, default_value_t = 16_usize << 20)]
    max_transfer_manifest_bytes: usize,
    #[arg(long, default_value_t = 1_usize << 20)]
    max_transfer_metadata_bytes: usize,
    #[arg(long, default_value_t = 16_usize << 20)]
    max_transfer_scratch_bytes: usize,
    #[arg(long, default_value_t = 80_000)]
    max_transfer_objects: u64,
    #[arg(long, default_value_t = 10_000)]
    max_transfer_branches: u64,
    #[arg(long, default_value_t = 10_000)]
    max_transfer_transactions: u64,
    #[arg(long, default_value_t = 30)]
    max_transfer_seconds: u64,
    #[arg(long, default_value_t = 512_u64 << 20)]
    max_transfer_cache_bytes: u64,
    #[arg(long, default_value_t = 100_000)]
    max_transfer_cache_entries: usize,
    #[arg(long, default_value_t = 16)]
    max_transfer_sessions: usize,
}
impl TransferBudget {
    pub(crate) fn limits(&self, native: ExchangeLimits) -> Limits {
        Limits {
            max_bundle_bytes: self.max_transfer_bytes.min(native.max_bundle_bytes),
            max_chunks: self.max_transfer_chunks,
            max_chunk_bytes: self.max_transfer_chunk_bytes,
            max_manifest_bytes: self.max_transfer_manifest_bytes,
            max_metadata_bytes: self
                .max_transfer_metadata_bytes
                .min(native.max_metadata_bytes),
            max_scratch_bytes: self
                .max_transfer_scratch_bytes
                .min(usize::try_from(native.maintenance.max_scratch_bytes).unwrap_or(usize::MAX)),
            max_objects: self
                .max_transfer_objects
                .min(native.maintenance.max_objects),
            max_branches: self
                .max_transfer_branches
                .min(native.maintenance.max_branches),
            max_transactions: self
                .max_transfer_transactions
                .min(native.maintenance.max_transactions),
            max_duration: Duration::from_secs(self.max_transfer_seconds)
                .min(native.maintenance.max_duration),
            max_cache_bytes: self.max_transfer_cache_bytes,
            max_cache_entries: self.max_transfer_cache_entries,
            max_transfers: self.max_transfer_sessions,
        }
    }
}
fn remaining(limits: Limits, started: Instant) -> bimv_core::Result<Limits> {
    let max_duration = limits
        .max_duration
        .checked_sub(started.elapsed())
        .filter(|d| !d.is_zero())
        .ok_or(bimv_core::Error::Limit("transfer duration"))?;
    Ok(Limits {
        max_duration,
        ..limits
    })
}
// Native phase clocks inherit CLI setup time, including the independent typed
// deadline, which can be stricter than the transfer owner's generic deadline.
fn native_remaining(
    mut native: ExchangeLimits,
    elapsed: Duration,
) -> bimv_core::Result<ExchangeLimits> {
    native.maintenance.max_duration = native
        .maintenance
        .max_duration
        .checked_sub(elapsed)
        .filter(|duration| !duration.is_zero())
        .ok_or(bimv_core::Error::Limit("exchange duration"))?;
    native.maintenance.rebase_audit.max_duration = native
        .maintenance
        .rebase_audit
        .max_duration
        .checked_sub(elapsed)
        .unwrap_or_default();
    Ok(native)
}
fn read_regular(path: &Path, maximum: usize, limits: Limits, started: Instant) -> Result<Vec<u8>> {
    remaining(limits, started)?;
    let before = fs::symlink_metadata(path)?;
    if !before.is_file() || before.file_type().is_symlink() {
        return Err("transfer input must be a regular file".into());
    }
    if before.len() > maximum as u64 {
        return Err("transfer input exceeds its byte limit".into());
    }
    let mut file = File::open(path)?;
    let opened = file.metadata()?;
    if !opened.is_file() || opened.len() != before.len() {
        return Err("transfer input changed while opening".into());
    }
    let length = usize::try_from(opened.len())?;
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(length)?;
    let mut buffer = [0u8; 64 * 1024];
    let mut left = length;
    while left != 0 {
        remaining(limits, started)?;
        let count = left.min(buffer.len());
        file.read_exact(&mut buffer[..count])?;
        bytes.extend_from_slice(&buffer[..count]);
        left -= count;
    }
    let mut extra = [0];
    if file.read(&mut extra)? != 0 || file.metadata()?.len() != opened.len() {
        return Err("transfer input changed while reading".into());
    }
    Ok(bytes)
}
fn manifest_file(path: &Path, limits: Limits, started: Instant) -> Result<(Manifest, ContentId)> {
    let bytes = read_regular(path, limits.max_manifest_bytes, limits, started)?;
    let manifest = Manifest::decode(&bytes, remaining(limits, started)?)?;
    let id = manifest.id(remaining(limits, started)?)?;
    Ok((manifest, id))
}
fn sync_parent(path: &Path) -> Result<()> {
    #[cfg(unix)]
    File::open(path)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}
pub(super) fn write_new(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let metadata = fs::symlink_metadata(parent)?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err("transfer output requires an existing real parent directory".into());
    }
    let mut temporary = tempfile::Builder::new()
        .prefix(".bimv-transfer-cli-")
        .tempfile_in(parent)?;
    temporary.write_all(bytes)?;
    temporary.as_file().sync_all()?;
    let file = temporary
        .persist_noclobber(path)
        .map_err(|error| error.error)?;
    file.sync_all()?;
    sync_parent(parent)
}
fn initialize_cache(path: &Path) -> Result<()> {
    let builder = fs::DirBuilder::new();
    #[cfg(unix)]
    let mut builder = builder;
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    match builder.create(path) {
        Ok(()) => sync_parent(
            path.parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .unwrap_or(Path::new(".")),
        ),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error.into()),
    }
}
fn require_new_destination(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(_) => Err("replica destination already exists".into()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn page_limit(limit: usize) -> Result<()> {
    if (1..=1000).contains(&limit) {
        Ok(())
    } else {
        Err("transfer page limit must be between 1 and 1000".into())
    }
}
#[derive(serde::Serialize)]
struct DiscoverySuccess<'a> {
    api_version: u8,
    ok: bool,
    result: &'a Value,
}
struct OutputCounter {
    used: usize,
    maximum: usize,
}
impl Write for OutputCounter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.used = self
            .used
            .checked_add(bytes.len())
            .filter(|used| *used <= self.maximum)
            .ok_or_else(|| std::io::Error::other("discovery successful output byte limit"))?;
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
fn check_discovery_output(value: &Value, maximum: usize) -> Result<()> {
    let mut counter = OutputCounter { used: 0, maximum };
    serde_json::to_writer(
        &mut counter,
        &DiscoverySuccess {
            api_version: 1,
            ok: true,
            result: value,
        },
    )?;
    counter.write_all(b"\n")?;
    Ok(())
}
fn finish_discovery_response(
    value: &Value,
    maximum: usize,
    limits: Limits,
    started: Instant,
) -> Result<()> {
    check_discovery_output(value, maximum)?;
    // Read-only discovery has no authoritative ACK. Its CLI clock also covers
    // wrapper construction and output counting after the library returns.
    remaining(limits, started)?;
    Ok(())
}
fn publish_cached_delta(
    target: &Path,
    cache: &Path,
    transfer_id: ContentId,
    checksum: ContentId,
    native: ExchangeLimits,
    limits: Limits,
    started: Instant,
) -> Result<bimv_core::DeltaImport> {
    let mut receiver = open_cached_delta(cache, transfer_id, checksum, limits, started)?;
    let target = Repository::open(target)?;
    Ok(receiver.publish_delta(
        &target,
        checksum,
        native_remaining(native, started.elapsed())?,
    )?)
}

pub(crate) fn prepare_cached_delta(
    project: ProjectId,
    cache: &Path,
    expected: (ContentId, ContentId),
    native: ExchangeLimits,
    limits: Limits,
    started: Instant,
    cancellation: &dyn bimv_core::adapter::Cancellation,
) -> bimv_core::Result<bimv_exchange::transfer::PreparedDelta> {
    let (transfer_id, checksum) = expected;
    let mut receiver =
        open_cached_delta(cache, transfer_id, checksum, limits, started).map_err(cache_error)?;
    receiver
        .prepare_delta_cancellable(
            project,
            checksum,
            native_remaining(native, started.elapsed())?,
            cancellation,
        )
        .map_err(cache_error)
}

pub(crate) fn receive_cached_delta(
    target: &Repository,
    cache: &Path,
    transfer_id: ContentId,
    checksum: ContentId,
    native: ExchangeLimits,
    limits: Limits,
    started: Instant,
) -> bimv_core::Result<bimv_core::DeltaImport> {
    let prepared = prepare_cached_delta(
        target.project(),
        cache,
        (transfer_id, checksum),
        native,
        limits,
        started,
        &bimv_core::adapter::NeverCancelled,
    )?;
    publish_prepared_delta(prepared, target)
}

pub(crate) fn publish_prepared_delta(
    prepared: bimv_exchange::transfer::PreparedDelta,
    target: &Repository,
) -> bimv_core::Result<bimv_core::DeltaImport> {
    prepared.publish(target).map_err(|failure| match failure {
        DeltaPublishError::Artifact(error) => cache_error(error),
        DeltaPublishError::Native(error) => error,
    })
}

pub(crate) fn receive_cached_event(
    target: &Repository,
    cache: &Path,
    transfer_id: ContentId,
    expected: (ContentId, ContentId),
    native: ExchangeLimits,
    limits: Limits,
    started: Instant,
) -> bimv_core::Result<bimv_core::RefEventImportReport> {
    use bimv_exchange::transfer::TransferPublishError;
    let (checksum, event) = expected;
    let mut receiver = Receiver::resume_existing(cache, transfer_id, remaining(limits, started)?)
        .map_err(cached_event_error)?;
    let staging = tempfile::Builder::new().prefix("bimv-event-").tempdir()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(staging.path(), std::fs::Permissions::from_mode(0o700))?;
    }

    receiver
        .publish_event_classified(
            target,
            staging.path(),
            checksum,
            event,
            native_remaining(native, started.elapsed())?,
        )
        .map_err(|failure| match failure {
            TransferPublishError::Artifact(error) => cached_event_error(error),
            TransferPublishError::Native(error) => error,
        })
}

fn cached_event_error(error: bimv_core::Error) -> bimv_core::Error {
    match error {
        bimv_core::Error::Integrity(detail) => {
            bimv_core::Error::Invalid(format!("cached reference event integrity: {detail}"))
        }
        error => error,
    }
}

fn completed_delta_report(
    receiver: &Receiver,
    selection: bimv_core::DeltaSelection,
) -> stream::DeltaDownloadReport {
    let manifest = receiver.manifest();
    stream::DeltaDownloadReport {
        selection,
        transfer: stream::DownloadReport {
            transfer_id: receiver.id(),
            project: manifest.project,
            bundle_checksum: manifest.checksum,
            received_chunks: 0,
            missing_chunks: 0,
            total_chunks: manifest.chunks.len(),
            transport_complete: true,
            native_verification_required: true,
        },
    }
}

fn cache_error(error: bimv_core::Error) -> bimv_core::Error {
    match error {
        bimv_core::Error::Integrity(detail) => {
            bimv_core::Error::Invalid(format!("cached delta integrity: {detail}"))
        }
        error => error,
    }
}

fn open_cached_delta(
    cache: &Path,
    transfer_id: ContentId,
    checksum: ContentId,
    limits: Limits,
    started: Instant,
) -> bimv_core::Result<Receiver> {
    let receiver = Receiver::resume_existing(cache, transfer_id, remaining(limits, started)?)?;
    if receiver.manifest().checksum != checksum {
        return Err(bimv_core::Error::Invalid(
            "unexpected transfer bundle identity".into(),
        ));
    }
    Ok(receiver)
}

struct SceneFetch<'a> {
    endpoint: ssh::Endpoint<'a>,
    cache: &'a Path,
    inbox: &'a Path,
    project: ProjectId,
    revision: ContentId,
    max_chunks: usize,
    limits: Limits,
}

#[derive(serde::Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
enum SceneDeliveryReport {
    NotPublished {
        revision: ContentId,
    },
    Partial {
        revision: ContentId,
        transfer: stream::DownloadReport,
    },
    Delivered {
        revision: ContentId,
        package: crate::scenes::transport::UnpackedTransfer,
    },
}

impl SceneFetch<'_> {
    fn deliver(self, started: Instant) -> Result<SceneDeliveryReport> {
        let fetched = ssh::fetch_scenes(
            self.endpoint,
            self.cache,
            (self.project, self.revision),
            self.max_chunks,
            self.limits,
            started,
        )?;
        let revision = self.revision;
        let Some((transfer, index)) = fetched else {
            return Ok(SceneDeliveryReport::NotPublished { revision });
        };
        if !transfer.transport_complete {
            return Ok(SceneDeliveryReport::Partial { revision, transfer });
        }
        let package = unpack_cached_scenes(
            self.cache,
            self.inbox,
            transfer.transfer_id,
            index,
            Some((self.project, revision)),
            self.limits,
            started,
        )?;
        Ok(SceneDeliveryReport::Delivered { revision, package })
    }
}

fn unpack_cached_scenes(
    cache: &Path,
    inbox: &Path,
    expected_manifest: ContentId,
    expected_index: ContentId,
    revision: Option<(ProjectId, ContentId)>,
    limits: Limits,
    started: Instant,
) -> Result<crate::scenes::transport::UnpackedTransfer> {
    let deadline = started
        .checked_add(limits.max_duration)
        .ok_or(bimv_core::Error::Limit("scene transfer duration"))?;
    let receiver = Receiver::open_existing(cache, expected_manifest, remaining(limits, started)?)?;
    let manifest = receiver.manifest();
    if !manifest.is_scene_set()
        || manifest.checksum != expected_index
        || revision.is_some_and(|(project, _)| project != manifest.project)
    {
        return Err("unexpected scene set transfer, project or index identity".into());
    }
    if crate::scenes::check_directory(inbox)?.is_none()
        || inbox.canonicalize()?.starts_with(cache.canonicalize()?)
    {
        return Err("scene inbox must be a real directory outside the transfer cache".into());
    }
    Ok(crate::scenes::transport::unpack(
        receiver.scene_blocks()?,
        manifest.total_bytes,
        inbox,
        crate::scenes::transport::SceneTarget {
            project: manifest.project,
            index: expected_index,
            revision: revision.map(|(_, revision)| revision),
        },
        limits.max_bundle_bytes,
        deadline,
    )?)
}

pub(super) fn owns_stdout(command: &TransferCommand) -> bool {
    matches!(
        command,
        TransferCommand::Artifact(
            ArtifactCommand::Serve { .. }
                | ArtifactCommand::ServeInventory(_)
                | ArtifactCommand::WatchInventorySsh(_)
                | ArtifactCommand::ServeScenes(_)
                | ArtifactCommand::ServeReplica { .. }
        ) | TransferCommand::DeltaCache(
            DeltaCacheCommand::ServeDelta { .. }
                | DeltaCacheCommand::WatchSsh { .. }
                | DeltaCacheCommand::WatchOfferedSsh(_)
        )
    )
}

pub(super) fn run(command: TransferCommand) -> Result<Value> {
    let output_limit = match &command {
        TransferCommand::DeltaCache(
            DeltaCacheCommand::CacheList {
                discovery,
                native,
                transfer,
                ..
            }
            | DeltaCacheCommand::MaintenanceStatus {
                discovery,
                native,
                transfer,
                ..
            },
        ) => Some((
            discovery.max_output_bytes,
            transfer.limits(native.exchange()),
        )),
        _ => None,
    };
    let started = Instant::now();
    let mut value = match command {
        TransferCommand::Artifact(command) => run_artifact(command, started)?,
        TransferCommand::DeltaCache(command) => run_delta_cache(command, started)?,
    };
    value["model_branches_updated"] = json!(false);
    value["verified_user_identity"] = json!(false);
    if let Some((maximum, limits)) = output_limit {
        finish_discovery_response(&value, maximum, limits, started)?;
    }
    Ok(value)
}
#[derive(Args)]
pub(crate) struct PrepareInventoryArgs {
    pack: PathBuf,
    manifest: PathBuf,
    #[arg(long)]
    project: ProjectId,
    #[command(flatten)]
    scope: InventoryScope,
}

#[derive(Args)]
pub(crate) struct ReceiveInventoryArgs {
    repository: PathBuf,
    cache: PathBuf,
    transfer_id: ContentId,
    #[command(flatten)]
    scope: InventoryScope,
}

#[derive(Args)]
struct InventoryScope {
    #[arg(long)]
    base: ContentId,
    #[arg(long)]
    head: ContentId,
    #[command(flatten)]
    native: ExchangeBudget,
    #[command(flatten)]
    transfer: TransferBudget,
}

impl InventoryScope {
    fn endpoints(&self) -> bimv_core::project_directory::InventoryPackEndpoints {
        bimv_core::project_directory::InventoryPackEndpoints {
            base: self.base,
            head: self.head,
        }
    }

    fn pack_limits(&self) -> bimv_core::project_directory::InventoryPackLimits {
        let mut pack = crate::inventory_pack::LIMITS;
        let native = self.native.exchange().maintenance;
        pack.max_object_bytes = pack.max_object_bytes.min(native.max_object_bytes);
        pack.max_total_bytes = pack.max_total_bytes.min(native.max_bytes);
        pack
    }
}

fn run_artifact(command: ArtifactCommand, started: Instant) -> Result<Value> {
    Ok(match command {
        ArtifactCommand::ServeInventory(args) => {
            inventory_server::serve(*args, started)?;
            Value::Null
        }
        ArtifactCommand::WatchInventorySsh(args) => {
            inventory_remote::watch(*args)?;
            Value::Null
        }
        ArtifactCommand::PrepareInventory(args) => {
            let scope = &args.scope;
            let limits = scope.transfer.limits(scope.native.exchange());
            let manifest = bimv_exchange::transfer::build_inventory_pack_manifest(
                &args.pack,
                args.project,
                scope.endpoints(),
                scope.pack_limits(),
                remaining(limits, started)?,
            )?;
            let id = manifest.id(remaining(limits, started)?)?;
            let bytes = manifest.encode(remaining(limits, started)?)?;
            remaining(limits, started)?;
            write_new(&args.manifest, &bytes)?;
            json!({"transfer_id":id,"project":args.project,"base":scope.base,"head":scope.head,
                "total_chunks":manifest.chunks.len(),"total_bytes":manifest.total_bytes,
                "referenced_closure_verified":false})
        }
        ArtifactCommand::ReceiveInventory(args) => {
            let scope = &args.scope;
            let native = scope.native.exchange();
            let limits = scope.transfer.limits(native);
            let receiver = Receiver::open_existing(
                &args.cache,
                args.transfer_id,
                remaining(limits, started)?,
            )?;
            let project = receiver.manifest().project;
            let staged = receiver.stage_inventory_pack(
                project,
                scope.endpoints(),
                scope.pack_limits(),
                remaining(limits, started)?,
            )?;
            drop(receiver);
            let repo = bimv_core::InventoryRepository::open(&args.repository)?;
            if repo.project() != project {
                return Err(bimv_core::Error::Integrity(
                    "inventory transfer project differs".into(),
                )
                .into());
            }
            let mut maintenance = native.maintenance;
            maintenance.max_duration = remaining(limits, started)?.max_duration;
            let (branch, receipt) = repo.receive_range(&staged, maintenance)?;
            json!({"transfer_id":args.transfer_id,"project":project,"base":scope.base,"head":scope.head,
                "branch":branch,"replayed":receipt.replayed,"receipt":receipt,"shared_admission":false})
        }
        ArtifactCommand::Prepare {
            bundle,
            manifest,
            staging_directory,
            native,
            transfer,
        } => {
            let native = native.exchange();
            let limits = transfer.limits(native);
            let staging = staging(staging_directory)?;
            let prepared = bimv_exchange::transfer::build_manifest(
                &bundle,
                staging.path(),
                remaining(limits, started)?,
                native_remaining(native, started.elapsed())?,
            )?;
            let id = prepared.id(remaining(limits, started)?)?;
            let bytes = prepared.encode(remaining(limits, started)?)?;
            remaining(limits, started)?;
            write_new(&manifest, &bytes)?;
            json!({"transfer_id":id,"project":prepared.project,"bundle_checksum":prepared.checksum,
                "total_chunks":prepared.chunks.len(),"total_bytes":prepared.total_bytes})
        }
        ArtifactCommand::PrepareReplica {
            backup,
            manifest,
            native,
            transfer,
        } => {
            let native = native.exchange();
            let limits = transfer.limits(native);
            let prepared = bimv_exchange::transfer::build_replica_manifest(
                &backup,
                remaining(limits, started)?,
                native_remaining(native, started.elapsed())?,
            )?;
            let id = prepared.id(remaining(limits, started)?)?;
            let bytes = prepared.encode(remaining(limits, started)?)?;
            write_new(&manifest, &bytes)?;
            json!({"transfer_id":id,"project":prepared.project,"snapshot":prepared.backup_snapshot,
                "total_chunks":prepared.chunks.len(),"total_bytes":prepared.total_bytes})
        }
        ArtifactCommand::PrepareDelta {
            delta,
            manifest,
            native,
            transfer,
        } => {
            let native = native.exchange();
            let limits = transfer.limits(native);
            let (prepared, report) = bimv_exchange::transfer::build_delta_manifest(
                &delta,
                remaining(limits, started)?,
                native_remaining(native, started.elapsed())?,
            )?;
            let id = prepared.id(remaining(limits, started)?)?;
            let bytes = prepared.encode(remaining(limits, started)?)?;
            remaining(limits, started)?;
            write_new(&manifest, &bytes)?;
            json!({"transfer_id":id,"project":prepared.project,"bundle_checksum":prepared.checksum,
                "base":report.selection.base,"head":report.selection.head,"dag":report.selection.dag,
                "total_chunks":prepared.chunks.len(),"total_bytes":prepared.total_bytes})
        }
        ArtifactCommand::PrepareEvent {
            artifact,
            manifest,
            native,
            transfer,
        } => {
            let native = native.exchange();
            let limits = transfer.limits(native);
            let (prepared, report) = bimv_exchange::transfer::build_event_manifest(
                &artifact,
                remaining(limits, started)?,
                native_remaining(native, started.elapsed())?,
            )?;
            let id = prepared.id(remaining(limits, started)?)?;
            let bytes = prepared.encode(remaining(limits, started)?)?;
            remaining(limits, started)?;
            write_new(&manifest, &bytes)?;
            json!({"transfer_id":id,"project":prepared.project,"bundle_checksum":prepared.checksum,
                "event":report.event,"artifact_kind":report.kind,"total_chunks":prepared.chunks.len(),
                "total_bytes":prepared.total_bytes})
        }
        ArtifactCommand::PrepareScenes(args) => {
            let PrepareScenesArgs {
                scene_set,
                output,
                expected_index,
                native,
                transfer,
            } = *args;
            let limits = transfer.limits(native.exchange());
            let deadline = started
                .checked_add(limits.max_duration)
                .ok_or(bimv_core::Error::Limit("scene transfer duration"))?;
            serde_json::to_value(crate::scenes::transport::prepare(
                &scene_set,
                &output,
                expected_index,
                limits,
                deadline,
            )?)?
        }
        ArtifactCommand::UnpackScenes(args) => {
            let UnpackScenesArgs {
                cache,
                inbox,
                expected_manifest,
                expected_index,
                native,
                transfer,
            } = *args;
            let limits = transfer.limits(native.exchange());
            serde_json::to_value(unpack_cached_scenes(
                &cache,
                &inbox,
                expected_manifest,
                expected_index,
                None,
                limits,
                started,
            )?)?
        }
        ArtifactCommand::Receive {
            cache,
            bundle,
            manifest,
            expected_manifest,
            max_chunks_per_run,
            native,
            transfer,
        } => {
            let limits = transfer.limits(native.exchange());
            let (manifest, id) = manifest_file(&manifest, limits, started)?;
            if id != expected_manifest {
                return Err("unexpected transfer manifest identity".into());
            }
            // Pin and validate the existing source before creating receiver state.
            let mut sender = Sender::open(&bundle, manifest.clone(), remaining(limits, started)?)?;
            initialize_cache(&cache)?;
            let mut receiver = Receiver::open(&cache, manifest, remaining(limits, started)?)?;
            let missing = receiver.missing_page(None, max_chunks_per_run)?;
            let mut received = 0usize;
            for index in missing.indices {
                remaining(limits, started)?;
                let bytes = sender.read_chunk(index)?;
                if receiver.receive_chunk(index, &bytes)? {
                    received += 1;
                }
            }
            let missing = receiver.missing_page(None, 0)?.total_missing;
            json!({"transfer_id":id,"received_chunks":received,"missing_chunks":missing,
                "total_chunks":receiver.manifest().chunks.len(),"transport_complete":missing == 0})
        }
        ArtifactCommand::Serve {
            artifact,
            manifest,
            native,
            transfer,
        } => {
            ssh::serve(
                &artifact,
                &manifest,
                transfer.limits(native.exchange()),
                started,
            )?;
            Value::Null
        }
        ArtifactCommand::ServeScenes(args) => {
            ssh::serve_scenes(
                &args.directory,
                args.project,
                args.transfer.limits(args.native.exchange()),
                started,
            )?;
            Value::Null
        }
        ArtifactCommand::FetchScenesSsh(args) => serde_json::to_value(
            SceneFetch {
                endpoint: ssh::Endpoint {
                    host: &args.host,
                    subsystem: &args.subsystem,
                    config: args.ssh_config.as_deref(),
                },
                cache: &args.cache,
                inbox: &args.inbox,
                project: args.project,
                revision: args.revision,
                max_chunks: args.max_chunks_per_run,
                limits: args.transfer.limits(args.native.exchange()),
            }
            .deliver(started)?,
        )?,
        ArtifactCommand::FetchSsh {
            host,
            cache,
            expected_manifest,
            subsystem,
            ssh_config,
            max_chunks_per_run,
            native,
            transfer,
        } => {
            let report = ssh::fetch(
                ssh::Endpoint {
                    host: &host,
                    subsystem: &subsystem,
                    config: ssh_config.as_deref(),
                },
                &cache,
                expected_manifest,
                max_chunks_per_run,
                transfer.limits(native.exchange()),
                started,
            )?;
            serde_json::to_value(report)?
        }
        ArtifactCommand::ServeReplica {
            backup,
            manifest,
            native,
            transfer,
        } => {
            ssh::serve_replica(
                &backup,
                &manifest,
                transfer.limits(native.exchange()),
                started,
            )?;
            Value::Null
        }
        ArtifactCommand::CloneSsh {
            host,
            destination,
            cache,
            project,
            expected_snapshot,
            resume,
            subsystem,
            ssh_config,
            max_chunks_per_run,
            native,
            transfer,
        } => {
            require_new_destination(&destination)?;
            let native = native.exchange();
            let limits = transfer.limits(native);
            let download = ssh::fetch_replica(
                ssh::Endpoint {
                    host: &host,
                    subsystem: &subsystem,
                    config: ssh_config.as_deref(),
                },
                &cache,
                stream::ReplicaRequest {
                    project,
                    expected_snapshot,
                    expected_manifest: resume,
                },
                max_chunks_per_run,
                limits,
                started,
            )?;
            let backup = if download.transport_complete {
                let mut receiver = Receiver::resume_existing(
                    &cache,
                    download.transfer_id,
                    remaining(limits, started)?,
                )?;
                Some(receiver.restore_replica(
                    &destination,
                    project,
                    expected_snapshot,
                    native_remaining(native, started.elapsed())?,
                )?)
            } else {
                None
            };
            json!({"transfer":download,"destination_created":backup.is_some(),"backup":backup})
        }
        ArtifactCommand::RestoreReplica {
            destination,
            cache,
            transfer_id,
            project,
            expected_snapshot,
            native,
            transfer,
        } => {
            require_new_destination(&destination)?;
            let native = native.exchange();
            let limits = transfer.limits(native);
            let mut receiver =
                Receiver::resume_existing(&cache, transfer_id, remaining(limits, started)?)?;
            let backup = receiver.restore_replica(
                &destination,
                project,
                expected_snapshot,
                native_remaining(native, started.elapsed())?,
            )?;
            json!({"transfer_id":transfer_id,"destination_created":true,"backup":backup})
        }
    })
}

fn run_delta_cache(command: DeltaCacheCommand, started: Instant) -> Result<Value> {
    Ok(match command {
        DeltaCacheCommand::ServeDelta {
            source,
            branch,
            model_only,
            staging_directory,
            native,
            transfer,
        } => {
            let exchange = native.exchange();
            ssh::serve_delta(
                stream::DeltaSource {
                    path: &source,
                    branch: &branch,
                    scope: model_scope(model_only),
                    staging: staging_directory.as_deref(),
                },
                transfer.limits(exchange),
                exchange,
                started,
            )?;
            Value::Null
        }
        DeltaCacheCommand::FetchDeltaSsh {
            args,
            expected_head,
        } => {
            let limits = args.transfer.limits(args.native.exchange());
            serde_json::to_value(args.fetch(
                expected_head,
                limits,
                started,
                args.resume,
                |_| {},
                &mut ssh::Reuse::new(1),
            )?)?
        }
        DeltaCacheCommand::FetchOfferedDeltaSsh { args } => {
            serde_json::to_value(args.fetch(started)?)?
        }
        DeltaCacheCommand::WatchOfferedSsh(command) => {
            watch::run_offered(*command)?;
            Value::Null
        }
        DeltaCacheCommand::SyncSsh { args } => serde_json::to_value(
            args.sync_once(&mut PendingSync::new(args.resume), &mut ssh::Reuse::new(1))?,
        )?,
        DeltaCacheCommand::WatchSsh { args, watch } => {
            watch::run(&args, *watch)?;
            Value::Null
        }
        DeltaCacheCommand::Status {
            cache,
            transfer_id,
            sample_limit,
            native,
            transfer,
        } => {
            page_limit(sample_limit)?;
            let limits = transfer.limits(native.exchange());
            let receiver =
                Receiver::open_existing(&cache, transfer_id, remaining(limits, started)?)?;
            let missing = receiver.missing_page(None, sample_limit)?;
            json!({"transfer_id":transfer_id,"project":receiver.manifest().project,
                "total_chunks":receiver.manifest().chunks.len(),"missing_chunks":missing.total_missing,
                "missing_samples":missing.indices,
                "transport_complete":missing.total_missing == 0,"native_verification_required":true})
        }
        DeltaCacheCommand::Missing {
            cache,
            transfer_id,
            after,
            limit,
            native,
            transfer,
        } => {
            page_limit(limit)?;
            let limits = transfer.limits(native.exchange());
            let receiver =
                Receiver::open_existing(&cache, transfer_id, remaining(limits, started)?)?;
            let missing = receiver.missing_page(after, limit)?;
            json!({"transfer_id":transfer_id,"missing_chunks":missing.total_missing,
                "indices":missing.indices,"next":missing.next_after})
        }
        DeltaCacheCommand::CacheList {
            cache,
            after,
            discovery,
            native,
            transfer,
        } => {
            let limits = transfer.limits(native.exchange());
            let report = list_cache(
                &cache,
                remaining(limits, started)?,
                discovery.limits(),
                after,
            )?;
            json!({"cache": report})
        }
        DeltaCacheCommand::MaintenanceStatus {
            cache,
            discovery,
            native,
            transfer,
        } => {
            let limits = transfer.limits(native.exchange());
            let report =
                maintenance_status(&cache, remaining(limits, started)?, discovery.limits())?;
            json!({"maintenance": report})
        }
        DeltaCacheCommand::Retire {
            cache,
            transfer_id,
            operation,
            expected_previous,
            expected_empty: _,
            collect_unreferenced,
            maintenance: budget,
            native,
            transfer,
        } => {
            let limits = transfer.limits(native.exchange());
            let report = maintenance(
                &cache,
                &MaintenanceRequest {
                    operation,
                    expected_previous,
                    action: MaintenanceAction::Retire {
                        transfer: transfer_id,
                        collect_unreferenced,
                    },
                },
                remaining(limits, started)?,
                budget.limits(),
            )?;
            // The durable terminal maintenance checkpoint is authoritative.
            // Do not introduce a fallible timeout or fresh read after its ACK.
            json!({"maintenance": report})
        }
        DeltaCacheCommand::Collect {
            cache,
            operation,
            expected_previous,
            expected_empty: _,
            maintenance: budget,
            native,
            transfer,
        } => {
            let limits = transfer.limits(native.exchange());
            let report = maintenance(
                &cache,
                &MaintenanceRequest {
                    operation,
                    expected_previous,
                    action: MaintenanceAction::CollectUnreferenced,
                },
                remaining(limits, started)?,
                budget.limits(),
            )?;
            json!({"maintenance": report})
        }
        DeltaCacheCommand::ImportDelta {
            target,
            cache,
            transfer_id,
            expected_manifest,
            expected_bundle,
            native,
            transfer,
        } => {
            if expected_manifest != transfer_id {
                return Err("unexpected transfer manifest identity".into());
            }
            let native = native.exchange();
            let limits = transfer.limits(native);
            let delta = publish_cached_delta(
                &target,
                &cache,
                transfer_id,
                expected_bundle,
                native,
                limits,
                started,
            )?;
            json!({"transfer_id":transfer_id,"delta":delta})
        }
        DeltaCacheCommand::ImportEvent {
            target,
            cache,
            transfer_id,
            expected_manifest,
            expected_bundle,
            expected_event,
            staging_directory,
            native,
            transfer,
        } => {
            if expected_manifest != transfer_id {
                return Err("unexpected transfer manifest identity".into());
            }
            let native = native.exchange();
            let limits = transfer.limits(native);
            let mut receiver =
                Receiver::resume_existing(&cache, transfer_id, remaining(limits, started)?)?;
            let staging = staging(staging_directory)?;
            let target = Repository::open(target)?;
            let received = receiver.publish_event(
                &target,
                staging.path(),
                expected_bundle,
                expected_event,
                native_remaining(native, started.elapsed())?,
            )?;
            json!({"transfer_id":transfer_id,"received":received})
        }
        DeltaCacheCommand::Import {
            target,
            cache,
            transfer_id,
            expected_manifest,
            expected_bundle,
            expected_catalog_head,
            transaction,
            staging_directory,
            native,
            transfer,
        } => {
            if expected_manifest != transfer_id {
                return Err("unexpected transfer manifest identity".into());
            }
            let native = native.exchange();
            let limits = transfer.limits(native);
            let mut receiver =
                Receiver::resume_existing(&cache, transfer_id, remaining(limits, started)?)?;
            if receiver.manifest().checksum != expected_bundle {
                return Err("unexpected transfer bundle identity".into());
            }
            let staging = staging(staging_directory)?;
            let mut target = Repository::open(target)?;
            let exchange = receiver.publish(
                &mut target,
                staging.path(),
                &bimv_exchange::ImportRequest {
                    expected_catalog_head,
                    transaction,
                    expected_bundle: Some(expected_bundle),
                },
                native_remaining(native, started.elapsed())?,
            )?;
            // No fallible timeout or fresh target read follows authoritative ACK.
            json!({"transfer_id":transfer_id,"exchange":exchange})
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_setup_consumes_stricter_native_and_typed_deadlines() {
        let mut native = ExchangeLimits::default();
        native.maintenance.max_duration = Duration::from_secs(9);
        native.maintenance.rebase_audit.max_duration = Duration::from_secs(7);
        let actual = native_remaining(native, Duration::from_secs(3)).unwrap();
        assert_eq!(actual.maintenance.max_duration, Duration::from_secs(6));
        assert_eq!(
            actual.maintenance.rebase_audit.max_duration,
            Duration::from_secs(4)
        );
        let exhausted_typed = native_remaining(native, Duration::from_secs(8)).unwrap();
        assert_eq!(
            exhausted_typed.maintenance.max_duration,
            Duration::from_secs(1)
        );
        assert!(
            exhausted_typed
                .maintenance
                .rebase_audit
                .max_duration
                .is_zero()
        );
        assert!(native_remaining(native, Duration::from_secs(9)).is_err());
    }
    #[test]
    fn readonly_discovery_finalization_preserves_the_original_deadline() {
        let value = json!({"model_branches_updated": false, "verified_user_identity": false});
        let limits = Limits {
            max_duration: Duration::from_secs(1),
            ..Limits::default()
        };
        let expired = Instant::now().checked_sub(Duration::from_secs(2)).unwrap();
        assert!(check_discovery_output(&value, 4096).is_ok());
        assert!(finish_discovery_response(&value, 4096, limits, expired).is_err());
        assert!(finish_discovery_response(&value, 4096, Limits::default(), Instant::now()).is_ok());
    }
}
