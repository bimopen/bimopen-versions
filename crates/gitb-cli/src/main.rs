// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use clap::{Parser, Subcommand};
use gitb_core::{CommitRequest, ContentId, ElementId, ProjectId, Repository};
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
}
fn run(cli: Cli) -> Result<Value, Box<dyn std::error::Error>> {
    Ok(match cli.command {
        Command::Capabilities => json!({
            "profile": "gitb-local-draft-v1",
            "implemented": ["atomic-local-drafts", "immutable-revisions", "incremental-model-roots", "historical-point-reads", "local-branches", "idempotent-retry"],
            "verified_user_identity": false, "shared_admission": false, "production_qualified": false,
        }),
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
