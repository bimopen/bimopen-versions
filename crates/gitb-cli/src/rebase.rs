// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Generic guarded LinearSource scripting, separate from native BIM replay.
//!
//! Decision and publication inputs are exact canonical binary files produced by
//! RebaseDecision::canonical_bytes and RefUpdateRequest::canonical_bytes. Plan
//! and model-request files are strict JSON transport. No input is writer proof.
use clap::{Args, Subcommand};
use gitb_core::{
    CommitRequest, ContentId, Error, Limits, ProjectId, Repository, TransactionId,
    rebase_data::{MAX_DECISION_BYTES, RebaseDecision, RebasePhase, RebasePlan},
    ref_event::{MAX_REF_UPDATE_REQUEST_BYTES, RefUpdateRequest},
};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const MAX_PLAN_JSON_BYTES: usize = 1 << 20;
// JSON byte arrays can require four transport bytes per opaque value byte.
const MAX_MODEL_JSON_BYTES: usize = 96 << 20;

#[derive(Args)]
pub(crate) struct WorkspaceArgs {
    path: PathBuf,
    /// Exact immutable guarded genesis revision.
    #[arg(long)]
    genesis: ContentId,
    /// Exact immutable PRE-operation workspace revision; retain it for retries.
    #[arg(long)]
    checkpoint: ContentId,
    #[command(flatten)]
    limits: crate::MaintenanceArgs,
}

#[derive(Subcommand)]
pub(crate) enum RebaseCommand {
    /// Begin generic LinearSource history from strict plan JSON (maximum 1 MiB).
    Start {
        path: PathBuf,
        #[arg(long)]
        plan_json: PathBuf,
        #[arg(long)]
        transaction: TransactionId,
        #[command(flatten)]
        limits: crate::MaintenanceArgs,
    },
    /// Inspect a guarded Active/Ready/Cancelled checkpoint, without payloads.
    Status {
        #[command(flatten)]
        workspace: WorkspaceArgs,
        /// Derive Active step context from an explicit opaque adapter commitment.
        #[arg(long)]
        adapter_context: Option<ContentId>,
    },
    /// Record an opaque decision from canonical GBRD binary, not JSON/native proof.
    Decision {
        #[command(flatten)]
        workspace: WorkspaceArgs,
        #[arg(long)]
        decision: PathBuf,
        #[arg(long)]
        transaction: TransactionId,
    },
    /// Atomically apply strict CommitRequest JSON (maximum 96 MiB) and mapping.
    Apply {
        #[command(flatten)]
        workspace: WorkspaceArgs,
        #[arg(long)]
        request_json: PathBuf,
        #[arg(long)]
        completion_transaction: TransactionId,
        #[command(flatten)]
        cpu: crate::CpuArgs,
    },
    /// Record a declared generic skip; this does not prove a native no-op.
    Skip {
        #[command(flatten)]
        workspace: WorkspaceArgs,
        #[arg(long)]
        completion_transaction: TransactionId,
    },
    /// Publish Ready history using canonical GBRU binary with exact guards.
    Publish {
        #[command(flatten)]
        workspace: WorkspaceArgs,
        #[arg(long)]
        request: PathBuf,
    },
    /// Append terminal Cancelled state; other reference heads stay unchanged.
    Cancel {
        #[command(flatten)]
        workspace: WorkspaceArgs,
        #[arg(long)]
        transaction: TransactionId,
    },
}

pub(crate) fn read_input(path: &Path, maximum: usize) -> Result<Vec<u8>> {
    // Refuse known special files before opening: a FIFO must not block input
    // preparation. A later filesystem replacement is not a freshness guarantee.
    let before = fs::symlink_metadata(path)?;
    if !before.file_type().is_file() {
        return Err(
            Error::Invalid("rebase input must be a regular non-symlink file".into()).into(),
        );
    }
    if before.len() > maximum as u64 {
        return Err(Error::Limit("rebase input bytes").into());
    }
    let mut file = File::open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() != before.len() {
        return Err(Error::Invalid("rebase input changed while opening".into()).into());
    }
    let count =
        usize::try_from(metadata.len()).map_err(|_| Error::Limit("rebase input address space"))?;
    if count > maximum {
        return Err(Error::Limit("rebase input bytes").into());
    }
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(count)
        .map_err(|_| Error::Limit("rebase input allocation"))?;
    bytes.resize(count, 0);
    file.read_exact(&mut bytes)?;
    if file.read(&mut [0u8; 1])? != 0 {
        return Err(Error::Invalid("rebase input changed while reading".into()).into());
    }
    Ok(bytes)
}
fn json_input<T: DeserializeOwned>(path: &Path, maximum: usize, label: &'static str) -> Result<T> {
    serde_json::from_slice(&read_input(path, maximum)?)
        .map_err(|_| Error::Invalid(label.into()).into())
}
fn scoped(mut output: Value) -> Value {
    output["generic_record_history"] = json!(true);
    output["native_semantic_validity"] = json!(false);
    output["verified_user_identity"] = json!(false);
    output["shared_admission"] = json!(false);
    output
}

pub(crate) fn run(command: RebaseCommand) -> Result<Value> {
    let output = match command {
        RebaseCommand::Start {
            path,
            plan_json,
            transaction,
            limits,
        } => {
            let plan: RebasePlan =
                json_input(&plan_json, MAX_PLAN_JSON_BYTES, "invalid rebase plan JSON")?;
            plan.validate()?;
            let repository = Repository::open(path)?;
            let prepared = repository.prepare_rebase_start(&plan, limits.limits())?;
            let receipt = repository.start_rebase(&prepared, transaction)?;
            json!({"receipt":receipt})
        }
        RebaseCommand::Status {
            workspace,
            adapter_context,
        } => {
            let repository = Repository::open(workspace.path)?;
            let prepared = repository.prepare_rebase_workspace(
                workspace.genesis,
                workspace.checkpoint,
                workspace.limits.limits(),
            )?;
            let step_context = if matches!(prepared.state().phase, RebasePhase::Active) {
                adapter_context
                    .map(|id| prepared.step_context(id))
                    .transpose()?
            } else {
                None
            };
            let plan = prepared.plan();
            json!({"genesis":prepared.genesis(),"checkpoint":prepared.checkpoint(),
                "plan_id":prepared.state().plan,"operation":plan.operation,
                "source":plan.source,"candidate":plan.candidate,"archive":plan.archive,
                "workspace":plan.workspace,"source_count":plan.sources.len(),
                "state":prepared.state(),"step_context":step_context,"read_only":true})
        }
        RebaseCommand::Decision {
            workspace,
            decision,
            transaction,
        } => {
            let decision = RebaseDecision::decode(&read_input(&decision, MAX_DECISION_BYTES)?)?;
            let repository = Repository::open(workspace.path)?;
            let prepared = repository.prepare_rebase_workspace(
                workspace.genesis,
                workspace.checkpoint,
                workspace.limits.limits(),
            )?;
            let receipt = repository.record_rebase_decision(&prepared, &decision, transaction)?;
            json!({"receipt":receipt})
        }
        RebaseCommand::Apply {
            workspace,
            request_json,
            completion_transaction,
            cpu,
        } => {
            let request: CommitRequest = json_input(
                &request_json,
                MAX_MODEL_JSON_BYTES,
                "invalid rebase model request JSON",
            )?;
            // Validate ordinary request shape before opening a repository. The
            // placeholder project is discarded: the real request fingerprint
            // is derived only by the core from the selected repository project.
            drop(gitb_core::draft::request_bytes(
                ProjectId::from_bytes([0; 16]),
                &request,
                Limits::default(),
            )?);
            if request.transaction == completion_transaction {
                return Err(Error::Invalid(
                    "rebase model and completion transactions must differ".into(),
                )
                .into());
            }
            let mut repository = Repository::open(workspace.path)?;
            cpu.configure(&mut repository);
            let prepared = repository.prepare_rebase_workspace(
                workspace.genesis,
                workspace.checkpoint,
                workspace.limits.limits(),
            )?;
            let (model, completion) =
                repository.apply_rebase_step(&prepared, &request, completion_transaction)?;
            json!({"model":model,"completion":completion})
        }
        RebaseCommand::Skip {
            workspace,
            completion_transaction,
        } => {
            let repository = Repository::open(workspace.path)?;
            let prepared = repository.prepare_rebase_workspace(
                workspace.genesis,
                workspace.checkpoint,
                workspace.limits.limits(),
            )?;
            let receipt = repository.skip_rebase_step(&prepared, completion_transaction)?;
            json!({"receipt":receipt})
        }
        RebaseCommand::Publish { workspace, request } => {
            let request =
                RefUpdateRequest::decode(&read_input(&request, MAX_REF_UPDATE_REQUEST_BYTES)?)?;
            let repository = Repository::open(workspace.path)?;
            let prepared = repository.prepare_rebase_workspace(
                workspace.genesis,
                workspace.checkpoint,
                workspace.limits.limits(),
            )?;
            let receipt = repository.publish_rebase(&prepared, &request)?;
            json!({"receipt":receipt})
        }
        RebaseCommand::Cancel {
            workspace,
            transaction,
        } => {
            let repository = Repository::open(workspace.path)?;
            let prepared = repository.prepare_rebase_workspace(
                workspace.genesis,
                workspace.checkpoint,
                workspace.limits.limits(),
            )?;
            let receipt = repository.cancel_rebase(&prepared, transaction)?;
            json!({"receipt":receipt})
        }
    };
    Ok(scoped(output))
}
