// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Explicit offline union of unattributed history and stable advertisements.
//! A claimed origin is a label, not authenticated user or branch ownership.
use bimv_core::{
    ContentId, DeltaBase, DeltaBaseOffer, DeltaExportRequest, MAX_DELTA_BASE_CANDIDATES,
    ModelTransferScope, NodeId, Repository, TransactionId,
};
use bimv_exchange::{CatalogLimits, ExchangeLimits};
use clap::{Args, Subcommand};
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io::{BufReader, BufWriter, Write},
    path::{Path, PathBuf},
};
#[path = "exchange_difference.rs"]
mod difference;
#[path = "exchange_transfer.rs"]
mod transfer;
pub(crate) use transfer::{
    TransferBudget, is_ssh_interruption, prepare_cached_delta, publish_prepared_delta,
    receive_cached_delta, receive_cached_event,
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const MAX_DELTA_OFFER_BYTES: usize = 20 << 10;
const MAX_PUBLICATION_BATCH_BYTES: usize = 4 << 20;

fn bundle_error(error: bimv_core::Error, object_limit: u64) -> Box<dyn std::error::Error> {
    match error {
        bimv_core::Error::Limit("inspection object bytes" | "backup object bytes") => format!(
            "{error}; an encoded object exceeded the configured limit of {object_limit} bytes (--max-object-bytes)"
        )
        .into(),
        _ => error.into(),
    }
}

pub(crate) fn owns_stdout(command: &ExchangeCommand) -> bool {
    matches!(command, ExchangeCommand::Transfer { command } if transfer::owns_stdout(command))
}

#[derive(Subcommand)]
pub(crate) enum ExchangeCommand {
    /// Compare complete local replica inventories as bounded redacted observations.
    Diff {
        #[command(flatten)]
        args: difference::DifferenceArgs,
    },
    /// Receive one verified local revision by copying its missing dependencies.
    Pull {
        source: PathBuf,
        target: PathBuf,
        #[arg(long, default_value = "main")]
        branch: String,
        #[arg(long)]
        expected_head: ContentId,
        /// Allow event-enabled sources and transfer only the selected model history.
        #[arg(long)]
        model_only: bool,
        #[command(flatten)]
        limits: crate::MaintenanceArgs,
    },
    /// List recent revision hints from the receiving replica in a portable offer.
    OfferDelta {
        path: PathBuf,
        output: PathBuf,
        /// Include a branch head and its ancestry. Repeat to offer multiple branches.
        #[arg(long, default_value = "main")]
        branch: Vec<String>,
        #[arg(long, default_value_t = 64, value_parser = clap::value_parser!(u16).range(1..=MAX_DELTA_BASE_CANDIDATES as i64))]
        limit: u16,
    },
    /// Write the difference between a verified base and a local branch to a portable file.
    ExportDelta {
        path: PathBuf,
        output: PathBuf,
        #[arg(long, default_value = "main")]
        branch: String,
        /// Exact base already present in the receiving replica.
        #[arg(long, required_unless_present = "offer", conflicts_with = "offer")]
        base: Option<ContentId>,
        /// A recipient's offer created with exchange offer-delta.
        #[arg(long)]
        offer: Option<PathBuf>,
        #[arg(long)]
        expected_head: ContentId,
        /// Allow event-enabled sources and transfer only the selected model history.
        #[arg(long)]
        model_only: bool,
        #[command(flatten)]
        limits: crate::MaintenanceArgs,
    },
    /// Verify and retain a portable delta without moving model branches.
    ImportDelta {
        path: PathBuf,
        bundle: PathBuf,
        /// Independently obtained SHA-256 identity printed at export.
        #[arg(long)]
        expected_checksum: Option<ContentId>,
        #[command(flatten)]
        limits: crate::MaintenanceArgs,
    },
    /// Export one retained reference event and its immutable dependencies.
    ExportEvent {
        path: PathBuf,
        output: PathBuf,
        #[arg(long)]
        transaction: TransactionId,
        /// Omit the closure of a revision already held by the recipient. Repeat for multiple bases.
        #[arg(long, conflicts_with = "offer")]
        base: Vec<ContentId>,
        /// Omit the first eligible base from a recipient's revision offer.
        #[arg(long)]
        offer: Option<PathBuf>,
        /// Omit all eligible offered closures, dropping redundant ancestor bases.
        #[arg(long, requires = "offer")]
        all_offered_bases: bool,
        #[arg(long)]
        staging_directory: Option<PathBuf>,
        #[command(flatten)]
        limits: crate::MaintenanceArgs,
    },
    /// Verify and retain one reference event capsule without moving branches.
    ImportEvent {
        path: PathBuf,
        capsule: PathBuf,
        #[arg(long)]
        expected_snapshot: ContentId,
        #[arg(long)]
        expected_event: ContentId,
        /// Import an artifact created by export-event --base.
        #[arg(long)]
        thin: bool,
        #[arg(long)]
        staging_directory: Option<PathBuf>,
        #[command(flatten)]
        limits: crate::MaintenanceArgs,
    },
    /// Resume bounded transfers of exported history without following model heads.
    Transfer {
        #[command(subcommand)]
        command: transfer::TransferCommand,
    },
    /// Explicitly initialize the local advertisement catalog; model branches stay unchanged.
    Init {
        path: PathBuf,
        #[arg(long)]
        transaction: TransactionId,
        #[command(flatten)]
        limits: ExchangeBudget,
    },
    /// Retain an immutable local branch observation with a claimed origin label.
    Publish {
        path: PathBuf,
        #[arg(long, default_value = "main")]
        branch: String,
        #[arg(long)]
        origin: NodeId,
        #[arg(
            long,
            required_unless_present = "expected_empty",
            conflicts_with = "expected_empty"
        )]
        expected_head: Option<ContentId>,
        /// Publish an observed empty branch; mutually exclusive with expected-head.
        #[arg(long)]
        expected_empty: bool,
        #[arg(long)]
        expected_catalog_head: ContentId,
        #[arg(long)]
        transaction: TransactionId,
        #[command(flatten)]
        limits: ExchangeBudget,
    },
    /// Publish several local branch observations in one durable catalog revision.
    PublishBatch {
        path: PathBuf,
        /// JSON array of branch, origin and explicit expected_head fields.
        #[arg(long)]
        observations: PathBuf,
        #[arg(long)]
        expected_catalog_head: ContentId,
        #[arg(long)]
        transaction: TransactionId,
        #[command(flatten)]
        limits: ExchangeBudget,
    },
    /// Export a full-history bundle with existing advertisements forwarded unchanged.
    Export {
        path: PathBuf,
        output: PathBuf,
        /// Parent directory for isolated temporary staging; defaults to the host temporary directory.
        #[arg(long)]
        staging_directory: Option<PathBuf>,
        #[command(flatten)]
        limits: ExchangeBudget,
    },
    /// Join history and received references without moving local model branches.
    Import {
        path: PathBuf,
        bundle: PathBuf,
        #[arg(long)]
        expected_bundle: Option<ContentId>,
        #[arg(long)]
        expected_catalog_head: ContentId,
        #[arg(long)]
        transaction: TransactionId,
        #[arg(long)]
        staging_directory: Option<PathBuf>,
        #[command(flatten)]
        limits: ExchangeBudget,
    },
    /// List bounded immutable observations and any actual received reference.
    List {
        path: PathBuf,
        #[arg(long)]
        after: Option<ContentId>,
        #[arg(long, default_value_t = 100)]
        limit: usize,
        #[command(flatten)]
        limits: ExchangeBudget,
    },
}
#[derive(Args)]
pub(crate) struct ExchangeBudget {
    #[command(flatten)]
    maintenance: crate::MaintenanceArgs,
    #[arg(long, default_value_t = 10_000)]
    max_advertisements: usize,
    #[arg(long, default_value_t = 32_usize << 20)]
    max_catalog_bytes: usize,
    #[arg(long, default_value_t = 2048)]
    max_catalog_record_bytes: usize,
    #[arg(long, default_value_t = 100_000)]
    max_catalog_history_work: usize,
    #[arg(long, default_value_t = 8_u64 << 30)]
    max_bundle_bytes: u64,
    #[arg(long, default_value_t = 32_usize << 20)]
    max_metadata_bytes: usize,
}
impl ExchangeBudget {
    pub(crate) fn exchange(&self) -> ExchangeLimits {
        ExchangeLimits {
            catalog: CatalogLimits {
                max_advertisements: self.max_advertisements,
                max_catalog_bytes: self.max_catalog_bytes,
                max_record_bytes: self.max_catalog_record_bytes,
                max_history_work: self.max_catalog_history_work,
            },
            maintenance: self.maintenance.limits(),
            max_bundle_bytes: self.max_bundle_bytes,
            max_metadata_bytes: self.max_metadata_bytes,
        }
    }
}
fn staging(parent: Option<PathBuf>) -> Result<tempfile::TempDir> {
    let directory = tempfile::Builder::new()
        .prefix("bimv-exchange-")
        .tempdir_in(parent.unwrap_or_else(std::env::temp_dir))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(directory)
}
fn model_scope(model_only: bool) -> ModelTransferScope {
    if model_only {
        ModelTransferScope::ModelOnly
    } else {
        ModelTransferScope::Standard
    }
}

fn read_delta_offer(path: &Path) -> Result<DeltaBaseOffer> {
    let bytes = crate::input::read_regular(
        path,
        MAX_DELTA_OFFER_BYTES,
        "delta base offer",
        "delta base offer bytes",
    )?;
    Ok(serde_json::from_slice(&bytes)?)
}

pub(crate) fn run(command: ExchangeCommand) -> Result<Value> {
    Ok(match command {
        ExchangeCommand::Diff { args } => difference::run(args)?,
        ExchangeCommand::Pull {
            source,
            target,
            branch,
            expected_head,
            model_only,
            limits,
        } => {
            if source.canonicalize()? == target.canonicalize()? {
                return Err("pull requires distinct repository directories".into());
            }
            let source = Repository::open(source)?;
            let target = Repository::open(target)?;
            let pull = target.pull_local_draft_scoped(
                &source,
                &branch,
                expected_head,
                limits.limits(),
                model_scope(model_only),
            )?;
            let mut result = json!({"pull": pull, "model_branches_updated": false, "verified_user_identity": false});
            if model_only {
                result["model_closure_only"] = json!(true);
            }
            result
        }
        ExchangeCommand::OfferDelta {
            path,
            output,
            branch,
            limit,
        } => {
            let repo = Repository::open(path)?;
            let branches = branch.iter().map(String::as_str).collect::<Vec<_>>();
            let offer = repo.offer_delta_bases_for_branches(
                &branches,
                usize::from(limit),
                Default::default(),
            )?;
            let bytes = serde_json::to_vec(&offer.value)?;
            transfer::write_new(&output, &bytes)?;
            json!({"project":offer.value.project,"candidates":offer.value.candidates.len(),
                "head":offer.value.candidates[0],"graph":offer.report,
                "model_branches_updated":false,"verified_user_identity":false})
        }
        ExchangeCommand::ExportDelta {
            path,
            output,
            branch,
            base,
            offer,
            expected_head,
            model_only,
            limits,
        } => {
            let parent = output
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            if !fs::symlink_metadata(parent)?.is_dir() {
                return Err("delta output requires an existing real parent directory".into());
            }
            let offer = offer.as_deref().map(read_delta_offer).transpose()?;
            let repo = Repository::open(path)?;
            let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
            let mut writer = BufWriter::new(temporary.as_file_mut());
            let base = match (base, offer.as_ref()) {
                (Some(base), None) => DeltaBase::Explicit(base),
                (None, Some(offer)) => DeltaBase::Offered(offer),
                _ => return Err("an exact base or a recipient offer is required".into()),
            };
            let (bundle, base_search) = repo.export_local_delta_scoped(
                DeltaExportRequest {
                    branch: &branch,
                    base,
                    expected_head,
                    scope: model_scope(model_only),
                },
                &mut writer,
                limits.limits(),
            )?;
            writer.flush()?;
            drop(writer);
            temporary.as_file().sync_all()?;
            temporary
                .persist_noclobber(&output)
                .map_err(|error| error.error)?;
            #[cfg(unix)]
            File::open(parent)?.sync_all()?;
            let mut result = json!({"bundle": bundle, "model_branches_updated": false,
                "verified_user_identity": false});
            if let Some(search) = base_search {
                result["base_search"] = json!(search);
            }
            if model_only {
                result["model_closure_only"] = json!(true);
            }
            result
        }
        ExchangeCommand::ImportDelta {
            path,
            bundle,
            expected_checksum,
            limits,
        } => {
            let limits = limits.limits();
            let before = fs::symlink_metadata(&bundle)?;
            if !before.is_file() {
                return Err("delta input must be a regular file".into());
            }
            if before.len() > limits.max_bytes {
                return Err("delta input exceeds its byte limit".into());
            }
            let file = File::open(bundle)?;
            let opened = file.metadata()?;
            if !opened.is_file() || opened.len() != before.len() {
                return Err("delta input changed while opening".into());
            }
            let repo = Repository::open(path)?;
            let bundle =
                repo.import_local_delta(&mut BufReader::new(file), expected_checksum, limits)?;
            json!({"bundle": bundle, "model_branches_updated": false, "verified_user_identity": false})
        }
        ExchangeCommand::ExportEvent {
            path,
            output,
            transaction,
            base,
            offer,
            all_offered_bases,
            staging_directory,
            limits,
        } => {
            let offer = offer.as_deref().map(read_delta_offer).transpose()?;
            let repository = Repository::open(path)?;
            let staging = staging(staging_directory)?;
            let limits = limits.limits();
            let capsule = match (base.as_slice(), offer.as_ref()) {
                ([], Some(offer)) if all_offered_bases => {
                    serde_json::to_value(repository.export_ref_event_delta_for_all_offered_bases(
                        &output,
                        staging.path(),
                        transaction,
                        offer,
                        limits,
                    )?)?
                }
                ([], Some(offer)) => {
                    serde_json::to_value(repository.export_ref_event_delta_for_offer(
                        &output,
                        staging.path(),
                        transaction,
                        offer,
                        limits,
                    )?)?
                }
                ([], None) => serde_json::to_value(repository.export_ref_event_capsule(
                    &output,
                    staging.path(),
                    transaction,
                    limits,
                )?)?,
                (bases, None) => {
                    serde_json::to_value(repository.export_ref_event_delta_for_bases(
                        &output,
                        staging.path(),
                        transaction,
                        bases,
                        limits,
                    )?)?
                }
                (_, Some(_)) => {
                    return Err("choose either an exact base or a recipient offer".into());
                }
            };
            json!({"capsule": capsule, "model_branches_updated": false, "verified_user_identity": false})
        }
        ExchangeCommand::ImportEvent {
            path,
            capsule,
            expected_snapshot,
            expected_event,
            thin,
            staging_directory,
            limits,
        } => {
            let repository = Repository::open(path)?;
            let staging = staging(staging_directory)?;
            let limits = limits.limits();
            let (received, delta) = if thin {
                let (delta, received) = repository.import_ref_event_delta(
                    &capsule,
                    staging.path(),
                    expected_snapshot,
                    expected_event,
                    limits,
                )?;
                (received, Some(delta))
            } else {
                (
                    repository.import_ref_event_capsule(
                        &capsule,
                        staging.path(),
                        expected_snapshot,
                        expected_event,
                        limits,
                    )?,
                    None,
                )
            };
            let mut result = json!({"received": received, "model_branches_updated": false, "verified_user_identity": false});
            if let Some(delta) = delta {
                result["delta"] = json!(delta);
            }
            result
        }
        ExchangeCommand::Transfer { command } => transfer::run(command)?,
        ExchangeCommand::Init {
            path,
            transaction,
            limits,
        } => {
            let mut repo = Repository::open(path)?;
            let catalog = bimv_exchange::initialize(&mut repo, transaction, limits.exchange())?;
            json!({"catalog":catalog,"model_branches_updated":false,"verified_user_identity":false})
        }
        ExchangeCommand::Publish {
            path,
            branch,
            origin,
            expected_head,
            expected_empty: _,
            expected_catalog_head,
            transaction,
            limits,
        } => {
            let mut repo = Repository::open(path)?;
            let publication = bimv_exchange::publish(
                &mut repo,
                &bimv_exchange::PublishRequest {
                    branch,
                    origin,
                    expected_head,
                    expected_catalog_head,
                    transaction,
                },
                limits.exchange(),
            )?;
            json!({"advertisement_id":publication.advertisement.id(),"publication":publication,
                "origin_is_claimed":true,"model_branches_updated":false,"verified_user_identity":false})
        }
        ExchangeCommand::PublishBatch {
            path,
            observations,
            expected_catalog_head,
            transaction,
            limits,
        } => {
            let bytes = crate::input::read_regular(
                &observations,
                MAX_PUBLICATION_BATCH_BYTES,
                "catalog publication batch",
                "catalog publication batch bytes",
            )?;
            let observations: Vec<bimv_exchange::BranchObservation> =
                serde_json::from_slice(&bytes)?;
            let mut repo = Repository::open(path)?;
            let publication = bimv_exchange::publish_batch(
                &mut repo,
                &observations,
                expected_catalog_head,
                transaction,
                limits.exchange(),
            )?;
            let advertisement_ids: Vec<_> = publication
                .advertisements
                .iter()
                .map(bimv_exchange::Advertisement::id)
                .collect();
            json!({"advertisement_ids":advertisement_ids,"publication":publication,
                "origin_is_claimed":true,"model_branches_updated":false,"verified_user_identity":false})
        }
        ExchangeCommand::Export {
            path,
            output,
            staging_directory,
            limits,
        } => {
            let mut repo = Repository::open(path)?;
            let staging = staging(staging_directory)?;
            let limits = limits.exchange();
            let bundle = bimv_exchange::export(&mut repo, &output, staging.path(), limits)
                .map_err(|error| bundle_error(error, limits.maintenance.max_object_bytes))?;
            json!({"bundle":bundle,"model_branches_updated":false,"verified_user_identity":false})
        }
        ExchangeCommand::Import {
            path,
            bundle,
            expected_bundle,
            expected_catalog_head,
            transaction,
            staging_directory,
            limits,
        } => {
            let mut repo = Repository::open(path)?;
            let staging = staging(staging_directory)?;
            let limits = limits.exchange();
            let exchange = bimv_exchange::import(
                &mut repo,
                &bundle,
                staging.path(),
                &bimv_exchange::ImportRequest {
                    transaction,
                    expected_catalog_head,
                    expected_bundle,
                },
                limits,
            )
            .map_err(|error| bundle_error(error, limits.maintenance.max_object_bytes))?;
            json!({"exchange":exchange,"model_branches_updated":false,"verified_user_identity":false})
        }
        ExchangeCommand::List {
            path,
            after,
            limit,
            limits,
        } => {
            if !(1..=1000).contains(&limit) {
                return Err("advertisement list limit must be between 1 and 1000".into());
            }
            let repo = Repository::open(path)?;
            let page = bimv_exchange::list(&repo, after, limit, limits.exchange())?;
            let mut advertisements = Vec::with_capacity(page.items.len());
            for ad in page.items {
                let id = ad.id();
                let reference = bimv_exchange::tracking_ref(id);
                let received_ref = match repo.head(&reference) {
                    Ok(head) if head == ad.head => Some(reference),
                    Ok(_) => return Err("received reference differs from its advertisement".into()),
                    Err(bimv_core::Error::BranchMissing(_)) => None,
                    Err(error) => return Err(error.into()),
                };
                advertisements
                    .push(json!({"id":id,"advertisement":ad,"received_ref":received_ref}));
            }
            json!({"catalog":page.catalog,"advertisements":advertisements,"next":page.next,
                "origins_are_claimed":true,"verified_user_identity":false})
        }
    })
}
