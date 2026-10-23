// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use clap::{Parser, Subcommand};
use gitb_core::{CommitRequest, ContentId, ElementId, MaintenanceLimits, ProjectId, Repository};
use gitb_core::{
    DomainId,
    identity::{crypto::PublicKey, dossier::AuthorityDossier, policy::TrustAnchor},
};
use serde_json::{Value, json};
use std::{fs::File, io::Read, path::PathBuf};

#[derive(Parser)]
#[command(
    name = "gitb",
    version,
    about = "Incremental local draft repositories for BIM and CAD"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}
#[derive(Subcommand)]
enum Command {
    /// Describe implemented capabilities without opening a repository.
    Capabilities,
    /// Verify public action evidence against an independently trusted root.
    InspectAction {
        dossier: PathBuf,
        #[arg(long)]
        project: ProjectId,
        #[arg(long)]
        domain: DomainId,
        #[arg(long)]
        trusted_root: String,
        #[arg(long)]
        remembered_policy: Option<ContentId>,
    },
    /// Initialize a new repository directory. Existing paths are never overwritten.
    Init {
        path: PathBuf,
        #[arg(long)]
        project: ProjectId,
    },
    /// Return the immutable revision at a local branch head.
    Head {
        path: PathBuf,
        #[arg(long, default_value = "main")]
        branch: String,
    },
    /// Save a bounded JSON changeset as an unattributed local draft.
    Commit {
        path: PathBuf,
        #[arg(long)]
        request: PathBuf,
    },
    /// Create a local branch without copying model contents.
    Branch {
        path: PathBuf,
        name: String,
        #[arg(long)]
        from: Option<ContentId>,
    },
    /// Inspect revision metadata.
    Revision { path: PathBuf, revision: ContentId },
    /// Read exact object bytes at a historical revision.
    Get {
        path: PathBuf,
        revision: ContentId,
        element: ElementId,
    },
    /// Verify all retained history, resources, tree structure, and receipts.
    Verify {
        path: PathBuf,
        #[command(flatten)]
        limits: MaintenanceArgs,
    },
    /// Export a pinned full-history snapshot to a new backup file.
    Backup {
        path: PathBuf,
        output: PathBuf,
        #[command(flatten)]
        limits: MaintenanceArgs,
    },
    /// Verify and restore a backup into a new directory.
    Restore {
        backup: PathBuf,
        destination: PathBuf,
        #[arg(long)]
        expected_snapshot: Option<ContentId>,
        #[command(flatten)]
        limits: MaintenanceArgs,
    },
}
#[derive(clap::Args)]
struct MaintenanceArgs {
    #[arg(long, default_value_t = 4_u64 << 30)]
    max_bytes: u64,
    #[arg(long, default_value_t = 10_000_000)]
    max_objects: u64,
    #[arg(long, default_value_t = 100_000)]
    max_branches: u64,
    #[arg(long, default_value_t = 2_000_000)]
    max_transactions: u64,
    #[arg(long, default_value_t = 16_u64 * 1024 * 1024 + 4)]
    max_object_bytes: u64,
    #[arg(long, default_value_t = 100_000)]
    max_pending_work: usize,
    #[arg(long, default_value_t = 600)]
    max_seconds: u64,
}
impl MaintenanceArgs {
    fn limits(&self) -> MaintenanceLimits {
        MaintenanceLimits {
            max_bytes: self.max_bytes,
            max_objects: self.max_objects,
            max_branches: self.max_branches,
            max_transactions: self.max_transactions,
            max_object_bytes: self.max_object_bytes,
            max_pending_work: self.max_pending_work,
            max_duration: std::time::Duration::from_secs(self.max_seconds),
        }
    }
}
fn run(cli: Cli) -> Result<Value, Box<dyn std::error::Error>> {
    Ok(match cli.command {
        Command::Capabilities => json!({
            "profile": "gitb-local-draft-v1",
            "implemented": ["atomic-local-drafts", "immutable-revisions", "incremental-model-roots", "historical-point-reads", "local-branches", "idempotent-retry", "integrity-inspection", "snapshot-backup", "staged-restore", "signed-action-inspection"],
            "verified_user_identity": false, "shared_admission": false, "production_qualified": false,
        }),
        Command::InspectAction {
            dossier,
            project,
            domain,
            trusted_root,
            remembered_policy,
        } => {
            let public_key: PublicKey = serde_json::from_value(Value::String(trusted_root))?;
            let mut bytes = Vec::new();
            File::open(dossier)?
                .take((16 << 20) + 1)
                .read_to_end(&mut bytes)?;
            if bytes.len() > 16 << 20 {
                return Err("authority dossier exceeds 16 MiB".into());
            }
            let dossier: AuthorityDossier = serde_json::from_slice(&bytes)?;
            let evaluation = dossier.evaluate(
                TrustAnchor::new(project, domain, public_key),
                remembered_policy,
            )?;
            json!({"evaluation":evaluation,"freshness_scope":"presented-policy-only","shared_admission":false})
        }
        Command::Verify { path, limits } => {
            serde_json::to_value(Repository::open(path)?.verify(limits.limits())?)?
        }
        Command::Backup {
            path,
            output,
            limits,
        } => serde_json::to_value(Repository::open(path)?.export_backup(output, limits.limits())?)?,
        Command::Restore {
            backup,
            destination,
            expected_snapshot,
            limits,
        } => {
            let (_repository, report) = Repository::restore_backup(
                backup,
                destination,
                expected_snapshot,
                limits.limits(),
            )?;
            serde_json::to_value(report)?
        }
        Command::Init { path, project } => {
            let repo = Repository::create(path, project)?;
            json!({"project": repo.project(), "branch":"main", "head":null})
        }
        Command::Head { path, branch } => {
            json!({"branch": branch, "head": Repository::open(path)?.head(&branch)?})
        }
        Command::Commit { path, request } => {
            let mut bytes = Vec::new();
            File::open(request)?
                .take((32 << 20) + 1)
                .read_to_end(&mut bytes)?;
            if bytes.len() > 32 << 20 {
                return Err("request file exceeds 32 MiB".into());
            }
            let request: CommitRequest = serde_json::from_slice(&bytes)?;
            serde_json::to_value(Repository::open(path)?.commit(&request)?)?
        }
        Command::Branch { path, name, from } => {
            Repository::open(path)?.create_branch(&name, from)?;
            json!({"branch":name,"head":from})
        }
        Command::Revision { path, revision } => {
            serde_json::to_value(Repository::open(path)?.revision(revision)?)?
        }
        Command::Get {
            path,
            revision,
            element,
        } => json!({"element":element,"value":Repository::open(path)?.value(revision,element)?}),
    })
}
fn main() -> std::process::ExitCode {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(error) if error.use_stderr() => {
            eprintln!(
                "{}",
                json!({"api_version":1,"ok":false,"code":"invalid_arguments","error":error.to_string()})
            );
            return std::process::ExitCode::from(2);
        }
        Err(message) => {
            print!("{message}");
            return std::process::ExitCode::SUCCESS;
        }
    };
    match run(cli) {
        Ok(result) => {
            println!("{}", json!({"api_version":1,"ok":true,"result":result}));
            std::process::ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!(
                "{}",
                json!({"api_version":1,"ok":false,"error":error.to_string()})
            );
            std::process::ExitCode::FAILURE
        }
    }
}
