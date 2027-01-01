// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later

use bimv_core::{ContentId, InventorySnapshot, ProjectId, Repository, Result};
use clap::Subcommand;
use serde_json::{Value, json};
use std::path::PathBuf;

#[derive(Subcommand)]
pub(crate) enum InventoryCommand {
    /// Create a working branch at an exact retained inventory revision.
    Branch {
        repository: PathBuf,
        name: String,
        #[arg(long)]
        from: ContentId,
        #[command(flatten)]
        limits: crate::MaintenanceArgs,
    },
    /// Advance a working branch to a verified local descendant without a new commit.
    FastForward {
        repository: PathBuf,
        name: String,
        #[arg(long)]
        base: ContentId,
        #[arg(long)]
        head: ContentId,
        #[command(flatten)]
        limits: crate::MaintenanceArgs,
    },
    /// List branch names and heads, optionally limited to received work.
    Branches {
        repository: PathBuf,
        #[arg(long)]
        received_only: bool,
        /// Exclusive branch name boundary.
        #[arg(long)]
        after: Option<String>,
        #[arg(long, default_value_t = 50)]
        limit: u16,
    },
    /// Read saved revision messages, including history before inventory conversion.
    Log(crate::inventory_browse::LogArgs),
    /// Pull from another accessible inventory copy without merging divergent work.
    Pull(crate::inventory_pull::PullArgs),
    /// Poll a trusted local copy and emit one JSON event per pass.
    Watch(crate::inventory_pull::WatchArgs),
    /// Restore the exact bytes of an opaque artifact to a new file.
    Checkout(crate::inventory_checkout::InventoryCheckoutArgs),
    /// List the entries of a directory in a saved project revision.
    List(crate::inventory_browse::InventoryDirectoryArgs),
    /// Read the declaration and record root of a saved artifact.
    Artifact(crate::inventory_browse::InventoryArtifactArgs),
    /// Compare artifact identities, paths and descriptors at two exact revisions.
    Diff(crate::inventory_browse::InventoryDiffArgs),
    /// Inspect a protected inventory repository through an exact branch head.
    Inspect {
        repository: PathBuf,
        #[arg(long, default_value = "main")]
        branch: String,
    },
    /// Export a verified inventory archive to a new file.
    Backup {
        repository: PathBuf,
        output: PathBuf,
        #[command(flatten)]
        limits: crate::MaintenanceArgs,
    },
    /// Restore an exact inventory archive into a new protected directory.
    Restore {
        archive: PathBuf,
        destination: PathBuf,
        #[arg(long)]
        project: ProjectId,
        #[arg(long)]
        snapshot: ContentId,
        #[command(flatten)]
        limits: crate::MaintenanceArgs,
    },
}

pub(crate) fn run(command: InventoryCommand) -> Result<Value> {
    match command {
        InventoryCommand::Branch {
            repository,
            name,
            from,
            limits,
        } => {
            let repo = bimv_core::InventoryRepository::open(repository)?;
            repo.create_branch(&name, from, limits.limits())?;
            Ok(json!({"project":repo.project(),"branch":name,"head":from,"shared_admission":false}))
        }
        InventoryCommand::FastForward {
            repository,
            name,
            base,
            head,
            limits,
        } => {
            let repo = bimv_core::InventoryRepository::open(repository)?;
            repo.fast_forward(&name, base, head, limits.limits())?;
            Ok(
                json!({"project":repo.project(),"branch":name,"base":base,"head":head,"shared_admission":false}),
            )
        }
        InventoryCommand::Branches {
            repository,
            received_only,
            after,
            limit,
        } => {
            let snapshot = InventorySnapshot::open(repository)?;
            let page = snapshot.branch_page(after.as_deref(), limit, received_only)?;
            Ok(
                json!({"project":snapshot.project(),"branches":page.branches,
                "next_after":page.next_after,"received_only":received_only}),
            )
        }
        InventoryCommand::Log(args) => crate::inventory_browse::log(args),
        InventoryCommand::Watch(args) => crate::inventory_pull::watch(args),
        InventoryCommand::Pull(args) => crate::inventory_pull::pull(args),
        InventoryCommand::Checkout(args) => crate::inventory_checkout::checkout(args),
        InventoryCommand::List(args) => crate::inventory_browse::list(args),
        InventoryCommand::Artifact(args) => crate::inventory_browse::artifact(args),
        InventoryCommand::Diff(args) => crate::inventory_browse::diff(args),
        InventoryCommand::Inspect { repository, branch } => {
            use bimv_core::revision::RevisionContent;
            let snapshot = InventorySnapshot::open(repository)?;
            let head = snapshot.head(&branch)?;
            let revision = head.map(|id| snapshot.revision(id)).transpose()?;
            let content = match revision.as_ref().map(|revision| revision.content()) {
                Some(RevisionContent::Records(root)) => json!({"kind": "records", "root": root}),
                Some(RevisionContent::Inventory(root)) => {
                    json!({"kind": "inventory", "root": root})
                }
                None => Value::Null,
            };
            Ok(json!({
                "project": snapshot.project(),
                "branch": branch,
                "head": head,
                "parents": revision.as_ref().map(|revision| revision.parents()),
                "content": content,
            }))
        }
        InventoryCommand::Backup {
            repository,
            output,
            limits,
        } => {
            let snapshot = InventorySnapshot::open(repository)?;
            let report = snapshot.export_inventory_backup(output, limits.limits())?;
            Ok(json!({"inventory_backup": report}))
        }
        InventoryCommand::Restore {
            archive,
            destination,
            project,
            snapshot,
            limits,
        } => {
            let limits = limits.limits();
            let cap = usize::try_from(limits.max_bytes).unwrap_or(usize::MAX);
            let (input, _) =
                crate::input::open_regular(&archive, cap, "inventory backup", "backup bytes")?;
            let (_, report) = Repository::restore_inventory_backup(
                std::io::BufReader::new(input),
                &destination,
                project,
                snapshot,
                limits,
            )?;
            Ok(json!({"inventory_restore": report}))
        }
    }
}
