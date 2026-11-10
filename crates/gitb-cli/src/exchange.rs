// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Explicit offline union of unattributed history and stable advertisements.
//! A claimed origin is a label, not authenticated user or branch ownership.
use clap::{Args, Subcommand};
use gitb_core::{ContentId, NodeId, Repository, TransactionId};
use gitb_exchange::{CatalogLimits, ExchangeLimits};
use serde_json::{Value, json};
use std::path::PathBuf;
#[path = "exchange_difference.rs"]
mod difference;
#[path = "exchange_transfer.rs"]
mod transfer;
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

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
    fn exchange(&self) -> ExchangeLimits {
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
        .prefix("gitb-exchange-")
        .tempdir_in(parent.unwrap_or_else(std::env::temp_dir))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(directory)
}
pub(crate) fn run(command: ExchangeCommand) -> Result<Value> {
    Ok(match command {
        ExchangeCommand::Diff { args } => difference::run(args)?,
        ExchangeCommand::Pull {
            source,
            target,
            branch,
            expected_head,
            limits,
        } => {
            if source.canonicalize()? == target.canonicalize()? {
                return Err("pull requires distinct repository directories".into());
            }
            let source = Repository::open(source)?;
            let target = Repository::open(target)?;
            let pull = target.pull_local_draft(&source, &branch, expected_head, limits.limits())?;
            json!({"pull": pull, "model_branches_updated": false, "verified_user_identity": false})
        }
        ExchangeCommand::Transfer { command } => transfer::run(command)?,
        ExchangeCommand::Init {
            path,
            transaction,
            limits,
        } => {
            let mut repo = Repository::open(path)?;
            let catalog = gitb_exchange::initialize(&mut repo, transaction, limits.exchange())?;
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
            let publication = gitb_exchange::publish(
                &mut repo,
                &gitb_exchange::PublishRequest {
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
        ExchangeCommand::Export {
            path,
            output,
            staging_directory,
            limits,
        } => {
            let mut repo = Repository::open(path)?;
            let staging = staging(staging_directory)?;
            let bundle =
                gitb_exchange::export(&mut repo, &output, staging.path(), limits.exchange())?;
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
            let exchange = gitb_exchange::import(
                &mut repo,
                &bundle,
                staging.path(),
                &gitb_exchange::ImportRequest {
                    transaction,
                    expected_catalog_head,
                    expected_bundle,
                },
                limits.exchange(),
            )?;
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
            let page = gitb_exchange::list(&repo, after, limit, limits.exchange())?;
            let mut advertisements = Vec::with_capacity(page.items.len());
            for ad in page.items {
                let id = ad.id();
                let reference = gitb_exchange::tracking_ref(id);
                let received_ref = match repo.head(&reference) {
                    Ok(head) if head == ad.head => Some(reference),
                    Ok(_) => return Err("received reference differs from its advertisement".into()),
                    Err(gitb_core::Error::BranchMissing(_)) => None,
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
