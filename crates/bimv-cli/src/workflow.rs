// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Explicit W-01 CLI for contract-managed models and exact local draft receipts.

#[path = "workflow_history.rs"]
mod history;
#[path = "workflow_integration_start.rs"]
pub(crate) mod integration_start;
#[path = "workflow_replay_start.rs"]
mod replay_start;

use bimv_core::{
    ContentId, Error, MaintenanceLimits, MergeParentLimits, Receipt, Repository, TransactionId,
    WorkflowOperationId,
    adapter::{
        Clock, NeverCancelled, OperationContext, OperationLimits, RecordAddressRef, codec,
        merge::{Choice, Conflict, Decision},
        native::{
            NativeRecordSnapshot, RecordEditSession, RecordMergeCandidateLimits,
            RecordMergeContext, RecordMergeLimits,
        },
        session::SessionPendingLimits,
    },
    revision_graph::GraphLimits,
    workflow::{
        self, Context, Inputs, IntegrationPhase, Record, RecordChoice, ReplayPhase, ReplayState,
        Roles, Selection, State, Step, WorkflowIntegrationLimits, WorkflowIntegrationReceipt,
        WorkflowPreviewSelection, WorkflowReplayRunOutcome, WorkflowStepCompletion,
        WorkflowStepReceipt, WorkflowWorkspaceDescription, WorkspaceAt,
    },
};
#[cfg(test)]
use bimv_core::{adapter::native::RecordMergePlan, workflow::WorkflowCandidateLimits};
use clap::{Args, Subcommand, ValueEnum};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const CONTEXT_BYTES: usize = 1024;
const INPUTS_BYTES: usize = 160 << 10;
pub(crate) const EDITED_BYTES: usize = 1 << 20;
const MAX_WORKFLOW_PAGE_ROWS: u16 = 100;

#[derive(Args)]
pub(crate) struct WorkflowLimits {
    #[command(flatten)]
    maintenance: crate::MaintenanceArgs,
    /// Bound cumulative adapter records across this invocation.
    #[arg(long)]
    max_operation_records: Option<usize>,
    /// Bound cumulative key and payload bytes across this invocation.
    #[arg(long)]
    max_operation_record_bytes: Option<usize>,
    /// Bound cumulative input bytes, including repeated immutable reads.
    #[arg(long)]
    max_operation_input_bytes: Option<usize>,
    /// Bound cumulative adapter work independently of native audit work.
    #[arg(long)]
    max_operation_work: Option<usize>,
    /// Bound the cooperative adapter operation deadline in seconds.
    #[arg(long)]
    max_operation_seconds: Option<u64>,
}

impl WorkflowLimits {
    fn operation(&self, maintenance: MaintenanceLimits) -> OperationLimits {
        let default = OperationLimits::default();
        OperationLimits {
            max_records: self.max_operation_records.unwrap_or(default.max_records),
            max_record_bytes: self
                .max_operation_record_bytes
                .unwrap_or(default.max_record_bytes),
            max_input_bytes: self
                .max_operation_input_bytes
                .unwrap_or(default.max_input_bytes),
            max_work: self.max_operation_work.unwrap_or(default.max_work),
            max_duration: self
                .max_operation_seconds
                .map(Duration::from_secs)
                .unwrap_or(default.max_duration)
                .min(maintenance.max_duration),
            ..default
        }
    }
}

#[derive(Args)]
pub(crate) struct WorkspaceArgs {
    path: PathBuf,
    /// Optional immutable workflow genesis, to skip checkpoint discovery.
    #[arg(long)]
    genesis: Option<ContentId>,
    /// Immutable selected revision. Retain the original value for a retry.
    #[arg(long)]
    checkpoint: ContentId,
    #[command(flatten)]
    limits: WorkflowLimits,
}
impl WorkspaceArgs {
    fn describe(
        &self,
        repo: &Repository,
        limits: MaintenanceLimits,
        cx: &mut OperationContext<'_>,
    ) -> bimv_core::Result<WorkflowWorkspaceDescription> {
        match self.genesis {
            Some(genesis) => repo.describe_workflow_workspace(
                WorkspaceAt {
                    genesis,
                    checkpoint: self.checkpoint,
                },
                limits,
                cx,
            ),
            None => repo
                .describe_workflow_checkpoint(self.checkpoint, limits, cx)?
                .ok_or_else(|| invalid("checkpoint does not identify a W-01 workspace")),
        }
    }

    fn at(
        &self,
        repo: &Repository,
        limits: MaintenanceLimits,
        cx: &mut OperationContext<'_>,
    ) -> bimv_core::Result<WorkspaceAt> {
        match self.genesis {
            Some(genesis) => Ok(WorkspaceAt {
                genesis,
                checkpoint: self.checkpoint,
            }),
            None => Ok(self.describe(repo, limits, cx)?.inspection.at),
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
enum Alternative {
    Base,
    Ours,
    Theirs,
    Delete,
}

impl From<Alternative> for Choice {
    fn from(value: Alternative) -> Self {
        match value {
            Alternative::Base => Self::Base,
            Alternative::Ours => Self::Ours,
            Alternative::Theirs => Self::Theirs,
            Alternative::Delete => Self::Delete,
        }
    }
}

#[derive(Args)]
pub(crate) struct Resolution {
    /// Exact record namespace as hexadecimal bytes from the conflicts output.
    #[arg(long)]
    namespace_hex: String,
    /// Exact record key as hexadecimal bytes from the conflicts output.
    #[arg(long)]
    key_hex: String,
    /// Select an existing alternative or delete the record.
    #[arg(
        long,
        value_enum,
        required_unless_present = "edited_file",
        conflicts_with = "edited_file"
    )]
    take: Option<Alternative>,
    /// Read the replacement's raw record bytes from a regular file, up to 1 MiB.
    #[arg(long)]
    edited_file: Option<PathBuf>,
    #[arg(long)]
    transaction: TransactionId,
}

#[derive(Clone, Copy, ValueEnum)]
pub(crate) enum ExportSide {
    Base,
    Ours,
    Theirs,
}

impl ExportSide {
    fn index(self) -> usize {
        match self {
            Self::Base => 0,
            Self::Ours => 1,
            Self::Theirs => 2,
        }
    }
}

#[derive(Subcommand)]
pub(crate) enum WorkflowCommand {
    /// Start Integration or LinearReplay from the host's canonical GBWF records.
    Start {
        path: PathBuf,
        /// Canonical GBWF Context record, at most 1 KiB.
        #[arg(long)]
        context: PathBuf,
        /// Canonical GBWF Inputs record, at most 160 KiB.
        #[arg(long)]
        inputs: PathBuf,
        #[arg(long)]
        transaction: TransactionId,
        #[command(flatten)]
        limits: WorkflowLimits,
    },
    /// Start structured integration from exact tips of two branches.
    StartIntegration {
        #[command(flatten)]
        selection: integration_start::IntegrationArgs,
    },
    /// Start a structured replay from exact revisions and a source branch.
    StartReplay {
        #[command(flatten)]
        selection: replay_start::ReplayArgs,
    },
    /// Rediscover canonical Integration and LinearReplay workspaces.
    List {
        path: PathBuf,
        /// Exclusive cursor over scanned branch refs.
        #[arg(long)]
        after: Option<String>,
        /// Maximum branch refs scanned (including non-workspaces).
        #[arg(long, default_value_t = 16)]
        limit: u16,
        /// Also scan bounded pages across all refs for host-named W-01 workspaces.
        #[arg(long)]
        include_custom: bool,
        /// Show only workflows that still require work or publication.
        #[arg(long)]
        pending: bool,
        #[command(flatten)]
        limits: WorkflowLimits,
    },
    /// Inspect an exact retained checkpoint, including terminal states.
    Status {
        #[command(flatten)]
        workspace: history::StatusArgs,
    },
    /// List a bounded sample of exact conflict addresses and retained choices.
    Conflicts {
        #[command(flatten)]
        workspace: WorkspaceArgs,
        /// Start at a retained conflict offset and include page continuation.
        #[arg(long)]
        offset: Option<usize>,
        #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u16).range(0..=i64::from(MAX_WORKFLOW_PAGE_ROWS)))]
        limit: u16,
    },
    /// Read the exact alternatives of one conflict without recording a choice.
    ConflictValues {
        #[command(flatten)]
        workspace: WorkspaceArgs,
        #[arg(long)]
        namespace_hex: String,
        #[arg(long)]
        key_hex: String,
        /// Export one present raw alternative to a new file.
        #[arg(long, value_enum, requires = "output")]
        export_side: Option<ExportSide>,
        #[arg(long, requires = "export_side")]
        output: Option<PathBuf>,
    },
    /// Preview automatic changes and the effects of retained decisions.
    Preview {
        #[command(flatten)]
        workspace: WorkspaceArgs,
        #[arg(long, default_value_t = 0)]
        offset: usize,
        #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u16).range(0..=i64::from(MAX_WORKFLOW_PAGE_ROWS)))]
        limit: u16,
    },
    /// Record one whole-record choice for the selected checkpoint.
    Resolve {
        #[command(flatten)]
        workspace: WorkspaceArgs,
        #[command(flatten)]
        resolution: Resolution,
    },
    /// Finalize Integration or apply/skip one checked LinearReplay step.
    Finish {
        #[command(flatten)]
        workspace: WorkspaceArgs,
        #[arg(long)]
        model_transaction: TransactionId,
        #[arg(long)]
        workspace_transaction: TransactionId,
        #[arg(long)]
        message: String,
        /// Explicitly accept a local result without semantic validation.
        #[arg(long, required = true)]
        allow_unvalidated: bool,
    },
    /// Apply remaining LinearReplay steps until Ready or the first error.
    ReplayRun {
        #[command(flatten)]
        workspace: WorkspaceArgs,
        /// Explicit model transaction IDs, one per remaining source step.
        #[arg(long, required = true, action = clap::ArgAction::Append, num_args = 1)]
        model_transaction: Vec<TransactionId>,
        /// Explicit workspace transaction IDs, one per remaining source step.
        #[arg(long, required = true, action = clap::ArgAction::Append, num_args = 1)]
        workspace_transaction: Vec<TransactionId>,
        /// Base message; the source-step number is appended to each model commit.
        #[arg(long)]
        message: String,
        /// Explicitly accept local results without semantic validation.
        #[arg(long, required = true)]
        allow_unvalidated: bool,
    },
    /// Atomically publish an exact Ready replay and retain the original path.
    Publish {
        #[command(flatten)]
        workspace: WorkspaceArgs,
        #[arg(long)]
        event_transaction: TransactionId,
        #[arg(long)]
        workspace_transaction: TransactionId,
        #[arg(long, required = true)]
        allow_unvalidated: bool,
    },
    /// Cancel a workspace while retaining model refs, choices and mappings.
    Cancel {
        #[command(flatten)]
        workspace: WorkspaceArgs,
        #[arg(long)]
        transaction: TransactionId,
    },
}

#[cfg(test)]
mod tests;

impl WorkflowCommand {
    fn limits(&self) -> &WorkflowLimits {
        match self {
            Self::Start { limits, .. } => limits,
            Self::StartIntegration { selection } => &selection.limits,
            Self::StartReplay { selection } => &selection.limits,
            Self::List { limits, .. } => limits,
            Self::Status { workspace } => &workspace.limits,
            Self::Conflicts { workspace, .. }
            | Self::ConflictValues { workspace, .. }
            | Self::Preview { workspace, .. }
            | Self::Resolve { workspace, .. }
            | Self::Finish { workspace, .. }
            | Self::ReplayRun { workspace, .. }
            | Self::Publish { workspace, .. }
            | Self::Cancel { workspace, .. } => &workspace.limits,
        }
    }
}

struct ProcessClock(Instant);
impl Clock for ProcessClock {
    fn now(&self) -> Duration {
        self.0.elapsed()
    }
}

fn invalid(message: &str) -> Error {
    Error::Invalid(message.into())
}

fn read(path: &Path, maximum: usize) -> Result<Vec<u8>> {
    Ok(crate::input::read_regular(
        path,
        maximum,
        "workflow",
        "workflow input bytes",
    )?)
}

pub(crate) fn graph_limits(limits: MaintenanceLimits) -> GraphLimits {
    GraphLimits {
        max_duration: GraphLimits::default().max_duration.min(limits.max_duration),
        ..GraphLimits::default()
    }
}

fn start(
    repo: &Repository,
    context: &[u8],
    inputs: &[u8],
    transaction: TransactionId,
    limits: MaintenanceLimits,
    cx: &mut OperationContext<'_>,
) -> bimv_core::Result<Receipt> {
    if let Some(receipt) = repo.retained_workflow_start(context, inputs, transaction, limits, cx)? {
        return Ok(receipt);
    }
    match repo.prepare_workflow_start(context, inputs, graph_limits(limits), cx) {
        Ok(prepared) => repo.start_workflow(&prepared, transaction, limits, cx),
        // A competing start may have occupied the workspace after the miss.
        Err(Error::HeadChanged) => repo
            .retained_workflow_start(context, inputs, transaction, limits, cx)?
            .ok_or(Error::HeadChanged),
        Err(error) => Err(error),
    }
}

pub(crate) fn start_selected(
    repo: &Repository,
    operation: WorkflowOperationId,
    roles: Roles<'_>,
    selection: Inputs<'_>,
    transaction: TransactionId,
    limits: MaintenanceLimits,
    cx: &mut OperationContext<'_>,
) -> bimv_core::Result<Receipt> {
    let (model, missing_manifest) = match selection {
        Inputs::Integration(endpoints) => (
            endpoints.ours,
            "integration target has no adapter declaration",
        ),
        Inputs::LinearReplay(replay) => (
            replay.original_tip,
            "replay source has no adapter declaration",
        ),
    };
    let manifest = repo
        .value_bounded(model, codec::manifest_id(), cx.remaining_metadata_bytes())?
        .ok_or_else(|| invalid(missing_manifest))?;
    cx.charge_input(manifest.len())?;
    cx.charge_work(manifest.len())?;
    let inputs = workflow::encode(Record::Inputs(selection), cx)?;
    let context = workflow::encode(
        Record::Context(Context {
            project: repo.project(),
            operation,
            declaration: ContentId::hash(&manifest),
            inputs: ContentId::hash(&inputs),
            roles,
        }),
        cx,
    )?;
    start(repo, &context, &inputs, transaction, limits, cx)
}

struct Model<'a> {
    selection: ModelSelection,
    branch: String,
    session: RecordEditSession<'a>,
    base: NativeRecordSnapshot<'a>,
    incoming: NativeRecordSnapshot<'a>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ModelSelection {
    genesis: ContentId,
    context: ContentId,
    step: Step,
}

/// Reuse one checked model opening through the same live repository handle.
/// Workspace history and choices remain independently audited per request.
pub(crate) struct ModelCache<'repo> {
    repo: &'repo Repository,
    model: Option<Model<'repo>>,
}

#[cfg(test)]
impl<'a> Model<'a> {
    fn plan(&self, cx: &mut OperationContext<'_>) -> bimv_core::Result<RecordMergePlan<'_, 'a>> {
        self.session
            .plan_merge(&self.base, &self.incoming, RecordMergeLimits::default(), cx)
    }
}

impl<'repo> ModelCache<'repo> {
    pub(crate) fn new(repo: &'repo Repository) -> Self {
        Self { repo, model: None }
    }

    pub(crate) fn clear(&mut self) {
        self.model = None;
    }

    fn open(
        &mut self,
        description: &WorkflowWorkspaceDescription,
        cx: &mut OperationContext<'_>,
    ) -> bimv_core::Result<&mut Model<'repo>> {
        let inspection = description.inspection;
        match inspection.state {
            State::Integration(state) if state.phase == IntegrationPhase::Active => {}
            State::LinearReplay(state) if state.phase == ReplayPhase::Active => {}
            _ => return Err(invalid("workflow checkpoint has no active record step")),
        }
        let [base, ours, incoming] = match inspection.step {
            Step::Integration(e) => [e.base, e.ours, e.theirs],
            Step::LinearReplay {
                original_parent,
                original_revision,
                mapped_parent,
                ..
            } => [original_parent, mapped_parent, original_revision],
        };
        let selection = ModelSelection {
            genesis: inspection.at.genesis,
            context: inspection.context,
            step: inspection.step,
        };
        if self.model.as_ref().is_some_and(|model| {
            model.selection == selection
                && model.session.revision() == ours
                && model.session.declaration_id() == description.declaration
                && !model.session.is_retired()
        }) {
            return Ok(self.model.as_mut().expect("matched model"));
        }
        let can_advance_replay = self.model.as_ref().is_some_and(|model| {
            let (
                Step::LinearReplay {
                    source_index: previous_index,
                    original_revision: previous_revision,
                    ..
                },
                Step::LinearReplay {
                    source_index,
                    original_parent,
                    mapped_parent,
                    ..
                },
            ) = (model.selection.step, inspection.step)
            else {
                return false;
            };
            model.selection.genesis == inspection.at.genesis
                && model.selection.context == inspection.context
                && previous_index.checked_add(1) == Some(source_index)
                && previous_revision == original_parent
                && model.incoming.revision() == original_parent
                && model.incoming.declaration_id() == description.declaration
                && model.branch == description.model_branch
                && model.session.revision() == mapped_parent
                && model.session.declaration_id() == description.declaration
                && !model.session.is_retired()
        });
        if can_advance_replay {
            let Step::LinearReplay {
                original_revision, ..
            } = inspection.step
            else {
                unreachable!("roll-forward requires LinearReplay")
            };
            let incoming = NativeRecordSnapshot::open(self.repo, original_revision, cx)?;
            if incoming.declaration_id() != description.declaration {
                return Err(invalid("workflow replay adapter declaration changed"));
            }
            let model = self.model.as_mut().expect("roll-forward model exists");
            model.base = std::mem::replace(&mut model.incoming, incoming);
            model.selection = selection;
            return Ok(model);
        }
        self.clear();
        let (session, base, incoming) = RecordEditSession::open_merge(
            self.repo,
            description.model_branch.clone(),
            RecordMergeContext {
                project: self.repo.project(),
                declaration: description.declaration,
                base,
                ours,
                theirs: incoming,
            },
            SessionPendingLimits::default(),
            cx,
        )?;
        Ok(self.model.insert(Model {
            selection,
            branch: description.model_branch.clone(),
            session,
            base,
            incoming,
        }))
    }
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut text = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        text.push(char::from(DIGITS[usize::from(byte >> 4)]));
        text.push(char::from(DIGITS[usize::from(byte & 15)]));
    }
    text
}

pub(crate) fn from_hex(text: &str, limit: usize) -> bimv_core::Result<Vec<u8>> {
    fn digit(byte: u8) -> bimv_core::Result<u8> {
        match byte {
            b'0'..=b'9' => Ok(byte - b'0'),
            b'a'..=b'f' => Ok(byte - b'a' + 10),
            b'A'..=b'F' => Ok(byte - b'A' + 10),
            _ => Err(invalid("workflow address requires hexadecimal digits")),
        }
    }
    if !text.len().is_multiple_of(2) {
        return Err(invalid(
            "workflow address requires pairs of hexadecimal digits",
        ));
    }
    if text.len() / 2 > limit {
        return Err(Error::Limit("workflow address bytes"));
    }
    let (pairs, _) = text.as_bytes().as_chunks::<2>();
    pairs
        .iter()
        .map(|[high, low]| Ok((digit(*high)? << 4) | digit(*low)?))
        .collect()
}

pub(crate) fn replay_state(state: ReplayState) -> Value {
    let (phase, completion) = match state.phase {
        ReplayPhase::Active => ("active", Value::Null),
        ReplayPhase::Ready => ("ready", Value::Null),
        ReplayPhase::Published(publication) => (
            "published",
            json!({
                "workspace_predecessor": publication.workspace_predecessor,
                "transaction": publication.transaction,
                "event": publication.event,
            }),
        ),
        ReplayPhase::Cancelled {
            workspace_predecessor,
        } => (
            "cancelled",
            json!({"workspace_predecessor": workspace_predecessor}),
        ),
    };
    json!({"phase": phase, "completion": completion, "next_index": state.next_index,
           "mapped_tip": state.mapped_tip, "mapping_digest": state.mapping_digest})
}

pub(crate) fn status(description: WorkflowWorkspaceDescription) -> Value {
    let report = description.inspection;
    let (kind, phase, state) = match report.state {
        State::Integration(state) => {
            let (phase, completion) = match state.phase {
                IntegrationPhase::Active => ("active", Value::Null),
                IntegrationPhase::Finalized(done) => (
                    "finalized",
                    json!({
                        "workspace_predecessor": done.workspace_predecessor, "choices": done.choices,
                        "model_transaction": done.model.transaction, "model_request": done.model.request,
                        "model_revision": done.model.revision,
                    }),
                ),
                IntegrationPhase::Cancelled {
                    workspace_predecessor,
                } => (
                    "cancelled",
                    json!({"workspace_predecessor": workspace_predecessor}),
                ),
            };
            (
                "integration",
                phase,
                json!({"phase": phase, "completion": completion}),
            )
        }
        State::LinearReplay(state) => {
            let phase = match state.phase {
                ReplayPhase::Active => "active",
                ReplayPhase::Ready => "ready",
                ReplayPhase::Published(_) => "published",
                ReplayPhase::Cancelled { .. } => "cancelled",
            };
            ("linear-replay", phase, replay_state(state))
        }
    };
    let step = match report.step {
        Step::Integration(e) => json!({"base": e.base, "ours": e.ours, "theirs": e.theirs}),
        Step::LinearReplay {
            source_index,
            original_parent,
            original_revision,
            mapped_parent,
        } => {
            json!({"source_index": source_index, "original_parent": original_parent,
                   "original_revision": original_revision, "mapped_parent": mapped_parent})
        }
    };
    json!({"kind": kind, "state": state, "step": step, "context": report.context,
    "genesis": report.at.genesis, "checkpoint": report.at.checkpoint,
    "retained_choices": report.choices, "declaration": description.declaration,
    "workspace_branch": description.workspace_branch, "model_branch": description.model_branch,
    "workflow_summary": workflow_summary(
        WorkflowSummary {
            format: "bimv-w01",
            schema_version: Some(workflow::SCHEMA_VERSION),
            adapter_profile: None,
            kind,
            phase,
            checkpoint: report.at.checkpoint,
            workspace_branch: &description.workspace_branch,
            model_branch: &description.model_branch,
        })})
}

pub(crate) struct WorkflowSummary<'a> {
    pub(crate) format: &'a str,
    pub(crate) schema_version: Option<u16>,
    pub(crate) adapter_profile: Option<u16>,
    pub(crate) kind: &'a str,
    pub(crate) phase: &'a str,
    pub(crate) checkpoint: ContentId,
    pub(crate) workspace_branch: &'a str,
    pub(crate) model_branch: &'a str,
}

pub(crate) fn workflow_summary(summary: WorkflowSummary<'_>) -> Value {
    json!({
        "summary_version": 1,
        "format": summary.format,
        "schema_version": summary.schema_version,
        "adapter_profile": summary.adapter_profile,
        "kind": summary.kind,
        "phase": summary.phase,
        "checkpoint": summary.checkpoint,
        "workspace_branch": summary.workspace_branch,
        "model_branch": summary.model_branch,
    })
}

pub(crate) fn conflicts(
    repo: &Repository,
    description: WorkflowWorkspaceDescription,
    limit: u16,
    offset: Option<usize>,
    limits: MaintenanceLimits,
    cx: &mut OperationContext<'_>,
) -> bimv_core::Result<Value> {
    if limit > MAX_WORKFLOW_PAGE_ROWS {
        return Err(Error::Limit("workflow conflict page size"));
    }
    let mut samples = Vec::new();
    let mut unresolved = 0;
    let mut position = 0;
    let start = offset.unwrap_or_default();
    repo.visit_workflow_conflicts_sparse(
        description.inspection.at,
        RecordMergeLimits::default(),
        limits,
        cx,
        |row, retained, cx| {
            unresolved += usize::from(!retained);
            position += 1;
            if position <= start || samples.len() == usize::from(limit) {
                return Ok(());
            }
            let Decision::Conflict(conflict) = row.decision else {
                unreachable!("filtered conflicts");
            };
            let kind = conflict_name(conflict);
            cx.charge_output(2 * (row.address.namespace.len() + row.address.key.len()) + 512)?;
            let mut sample = json!({
                "namespace_hex": hex(row.address.namespace), "key_hex": hex(row.address.key),
                "conflict": kind, "choice_recorded": retained,
                "base": row.base, "ours": row.ours, "theirs": row.theirs,
            });
            if offset.is_some() {
                sample["element"] = json!(codec::record_id(row.address, cx)?);
            }
            samples.push(sample);
            Ok(())
        },
    )?;
    let total = position;
    let end = start.saturating_add(samples.len());
    let mut result = json!({"workflow": status(description), "verification_scope": "affected-records", "total_conflicts": total,
        "unresolved_conflicts": unresolved, "truncated": end < total, "conflicts": samples});
    if offset.is_some() {
        result["next_offset"] = json!((limit != 0 && end < total).then_some(end));
    }
    Ok(result)
}

pub(crate) fn conflict_values(
    repo: &Repository,
    at: WorkspaceAt,
    namespace_hex: &str,
    key_hex: &str,
    limits: MaintenanceLimits,
    cx: &mut OperationContext<'_>,
) -> bimv_core::Result<Value> {
    let namespace = from_hex(namespace_hex, cx.limits().max_namespace_bytes)?;
    let key = from_hex(key_hex, cx.limits().max_key_bytes)?;
    let address = RecordAddressRef {
        namespace: &namespace,
        key: &key,
    };
    repo.inspect_workflow_conflict(at, address, limits, cx, |conflict, records, cx| {
        cx.charge_output(512 + 2 * (namespace.len() + key.len()))?;
        let mut values = [Value::Null, Value::Null, Value::Null];
        for (value, record) in values.iter_mut().zip(records) {
            if let Some(record) = record {
                let bytes = record.value;
                let inline = bytes.len() <= 64 << 10;
                cx.charge_output(128 + if inline { 2 * bytes.len() } else { 0 })?;
                *value = json!({
                    "bytes": bytes.len(),
                    "value_hex": inline.then(|| hex(bytes)),
                    "value_omitted": !inline,
                });
            }
        }
        let [base, ours, theirs] = values;
        Ok(json!({
            "genesis": at.genesis, "checkpoint": at.checkpoint,
            "namespace_hex": hex(&namespace), "key_hex": hex(&key),
            "conflict": conflict_name(conflict), "base": base, "ours": ours, "theirs": theirs,
            "semantically_validated": false,
        }))
    })
}

fn export_conflict_value(
    repo: &Repository,
    at: WorkspaceAt,
    [namespace_hex, key_hex]: [&str; 2],
    side: ExportSide,
    path: &Path,
    limits: MaintenanceLimits,
    cx: &mut OperationContext<'_>,
) -> Result<Value> {
    let namespace = from_hex(namespace_hex, cx.limits().max_namespace_bytes)?;
    let key = from_hex(key_hex, cx.limits().max_key_bytes)?;
    let address = RecordAddressRef {
        namespace: &namespace,
        key: &key,
    };
    let parent = path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    if !fs::symlink_metadata(parent)?.is_dir() {
        return Err(invalid("conflict output requires an existing real parent directory").into());
    }
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    let (bytes, hash) =
        repo.inspect_workflow_conflict(at, address, limits, cx, |_, records, cx| {
            let record = records[side.index()]
                .ok_or_else(|| invalid("selected conflict alternative is absent"))?;
            cx.charge_output(record.value.len())?;
            cx.charge_work(record.value.len())?;
            temporary.write_all(record.value)?;
            Ok((record.value.len(), ContentId::hash(record.value)))
        })?;
    temporary.as_file().sync_all()?;
    temporary.persist_noclobber(path).map_err(|error| {
        if error.error.kind() == io::ErrorKind::AlreadyExists {
            invalid("conflict output already exists").into()
        } else {
            Box::<dyn std::error::Error>::from(error.error)
        }
    })?;
    #[cfg(unix)]
    fs::File::open(parent)?.sync_all()?;
    Ok(json!({
        "genesis": at.genesis, "checkpoint": at.checkpoint,
        "bytes": bytes, "payload_sha256": hash, "semantically_validated": false,
    }))
}

fn conflict_name(conflict: Conflict) -> &'static str {
    match conflict {
        Conflict::ConcurrentAdd => "concurrent-add",
        Conflict::EditDelete => "edit-delete",
        Conflict::EditEdit => "edit-edit",
    }
}

#[derive(Default, Serialize)]
struct PreviewCounts {
    added: usize,
    modified: usize,
    removed: usize,
    unchanged: usize,
    unresolved: usize,
}

pub(crate) fn preview(
    repo: &Repository,
    description: WorkflowWorkspaceDescription,
    offset: usize,
    limit: u16,
    limits: MaintenanceLimits,
    cx: &mut OperationContext<'_>,
) -> bimv_core::Result<Value> {
    if limit > MAX_WORKFLOW_PAGE_ROWS {
        return Err(Error::Limit("workflow preview page size"));
    }
    let mut counts = PreviewCounts::default();
    let mut rows = Vec::new();
    let mut position = 0;
    repo.visit_workflow_preview_sparse(
        description.inspection.at,
        RecordMergeLimits::default(),
        limits,
        cx,
        |row, selected, cx| {
            let (selection, choice, after) = match selected {
                WorkflowPreviewSelection::Automatic(value) => ("automatic", None, Some(value)),
                WorkflowPreviewSelection::Unresolved => ("unresolved", None, None),
                WorkflowPreviewSelection::Chosen { choice, value } => {
                    let name = match choice {
                        Choice::Base => "base",
                        Choice::Ours => "ours",
                        Choice::Theirs => "theirs",
                        Choice::Delete => "delete",
                    };
                    ("resolved", Some(name), Some(value))
                }
                WorkflowPreviewSelection::Edited(value) => {
                    ("resolved", Some("edited"), Some(Some(value)))
                }
            };
            let (change, count) = match (row.ours, after) {
                (_, None) => ("unresolved", &mut counts.unresolved),
                (before, Some(after)) if before == after => ("unchanged", &mut counts.unchanged),
                (None, Some(Some(_))) => ("added", &mut counts.added),
                (Some(_), Some(None)) => ("removed", &mut counts.removed),
                (_, Some(_)) => ("modified", &mut counts.modified),
            };
            *count += 1;
            position += 1;
            if position <= offset || rows.len() == usize::from(limit) {
                return Ok(());
            }
            let conflict = match row.decision {
                Decision::Conflict(conflict) => Some(conflict_name(conflict)),
                Decision::Selected(_) => None,
            };
            cx.charge_output(2 * (row.address.namespace.len() + row.address.key.len()) + 768)?;
            rows.push(json!({
                "element": codec::record_id(row.address, cx)?,
                "namespace_hex": hex(row.address.namespace), "key_hex": hex(row.address.key),
                "base": row.base, "ours": row.ours, "theirs": row.theirs, "after": after.flatten(),
                "selection": selection, "choice": choice, "change": change, "conflict": conflict,
            }));
            Ok(())
        },
    )?;
    let total = position;
    if offset > total {
        return Err(invalid(
            "workflow preview offset exceeds the affected record count",
        ));
    }
    let end = offset + rows.len();
    Ok(json!({
        "workflow": status(description), "verification_scope": "affected-records",
        "total_rows": total, "counts": counts,
        "rows": rows, "offset": offset, "next_offset": (limit != 0 && end < total).then_some(end),
    }))
}

fn resolve_cli(
    repo: &Repository,
    workspace: &WorkspaceArgs,
    resolution: Resolution,
    limits: MaintenanceLimits,
    cx: &mut OperationContext<'_>,
) -> Result<(WorkspaceAt, Receipt)> {
    let namespace = from_hex(&resolution.namespace_hex, cx.limits().max_namespace_bytes)?;
    let key = from_hex(&resolution.key_hex, cx.limits().max_key_bytes)?;
    let edited = resolution
        .edited_file
        .as_deref()
        .map(|path| read(path, EDITED_BYTES))
        .transpose()?;
    let selection = match (resolution.take, edited.as_deref()) {
        (Some(take), None) => Selection::Choose(take.into()),
        (None, Some(value)) => Selection::Edited(value),
        _ => return Err(invalid("select one workflow resolution").into()),
    };
    let description = workspace.describe(repo, limits, cx)?;
    let receipt = resolve(
        repo,
        &description,
        RecordAddressRef {
            namespace: &namespace,
            key: &key,
        },
        selection,
        resolution.transaction,
        limits,
        cx,
    )?;
    Ok((description.inspection.at, receipt))
}

pub(crate) fn resolve(
    repo: &Repository,
    description: &WorkflowWorkspaceDescription,
    address: RecordAddressRef<'_>,
    selection: Selection<'_>,
    transaction: TransactionId,
    limits: MaintenanceLimits,
    cx: &mut OperationContext<'_>,
) -> bimv_core::Result<Receipt> {
    let at = description.inspection.at;
    let choice = workflow::encode(
        Record::Choice(RecordChoice {
            context: description.inspection.context,
            step: description.inspection.step,
            introduction_predecessor: at.checkpoint,
            address,
            selection,
        }),
        cx,
    )?;
    repo.save_workflow_point_choice(at, transaction, &choice, limits, cx)
}

pub(crate) struct Finished {
    pub(crate) result: Value,
    pub(crate) model_changed: bool,
}

fn integration_finished(
    at: WorkspaceAt,
    choices: ContentId,
    receipt: WorkflowIntegrationReceipt,
) -> Finished {
    Finished {
        model_changed: !receipt.model.replayed,
        result: json!({"genesis": at.genesis, "checkpoint": receipt.workspace.revision,
                       "choices": choices, "outcome": "finalized",
                       "model_receipt": receipt.model, "workspace_receipt": receipt.workspace}),
    }
}

fn step_finished(at: WorkspaceAt, receipt: WorkflowStepReceipt) -> Finished {
    let choices = receipt.choices;
    match receipt.completion {
        WorkflowStepCompletion::Integration(receipt) => integration_finished(at, choices, receipt),
        WorkflowStepCompletion::LinearReplay(receipt) => {
            let outcome = if receipt.model.is_some() {
                "applied"
            } else {
                "skipped"
            };
            Finished {
                model_changed: receipt.model.as_ref().is_some_and(|model| !model.replayed),
                result: json!({"genesis": at.genesis, "checkpoint": receipt.workspace.revision, "choices": choices,
                      "outcome": outcome, "state": replay_state(receipt.state),
                      "model_receipt": receipt.model, "workspace_receipt": receipt.workspace}),
            }
        }
    }
}

pub(crate) fn finish(
    models: &mut ModelCache<'_>,
    description: &WorkflowWorkspaceDescription,
    transactions: (TransactionId, TransactionId),
    message: &str,
    allow_unvalidated: bool,
    limits: MaintenanceLimits,
    cx: &mut OperationContext<'_>,
) -> bimv_core::Result<Finished> {
    let at = description.inspection.at;
    let repo = models.repo;
    let integration_limits = WorkflowIntegrationLimits {
        history: limits,
        parents: MergeParentLimits {
            graph: graph_limits(limits),
            closure: limits,
        },
    };
    if allow_unvalidated && matches!(description.inspection.state, State::Integration(_)) {
        match repo.retained_workflow_integration(
            at,
            transactions,
            message,
            bimv_core::workflow::WorkflowCandidateLimits {
                history: limits,
                model: RecordMergeCandidateLimits::default(),
            },
            cx,
        ) {
            Ok(Some((receipt, choices))) => return Ok(integration_finished(at, choices, receipt)),
            Ok(None) | Err(Error::Limit(_)) => cx.check()?,
            Err(error) => return Err(error),
        }
    }
    let model = models.open(description, cx)?;
    let receipt = model.session.apply_workflow_step(
        repo,
        at,
        &model.base,
        &model.incoming,
        transactions,
        message,
        allow_unvalidated,
        RecordMergeLimits::default(),
        RecordMergeCandidateLimits::default(),
        integration_limits,
        cx,
    )?;
    let finished = step_finished(at, receipt);
    if finished.model_changed {
        models.clear();
    }
    Ok(finished)
}

fn replay_run(
    models: &mut ModelCache<'_>,
    at: WorkspaceAt,
    transactions: &[(TransactionId, TransactionId)],
    message: &str,
    allow_unvalidated: bool,
    limits: MaintenanceLimits,
    cx: &mut OperationContext<'_>,
) -> bimv_core::Result<Value> {
    let repo = models.repo;
    let outcome =
        repo.run_workflow_replay(at, transactions, limits, cx, |description, pair, cx| {
            let Step::LinearReplay { source_index, .. } = description.inspection.step else {
                return Err(invalid("workflow checkpoint is not a replay step"));
            };
            let model = models.open(description, cx)?;
            let message = format!("{message} (replay source {})", source_index + 1);
            let receipt = model.session.apply_workflow_step(
                repo,
                description.inspection.at,
                &model.base,
                &model.incoming,
                pair,
                &message,
                allow_unvalidated,
                RecordMergeLimits::default(),
                RecordMergeCandidateLimits::default(),
                WorkflowIntegrationLimits {
                    history: limits,
                    parents: MergeParentLimits::default(),
                },
                cx,
            )?;
            match receipt.completion {
                WorkflowStepCompletion::LinearReplay(receipt) => Ok(receipt),
                WorkflowStepCompletion::Integration(_) => {
                    Err(invalid("workflow checkpoint is not a replay step"))
                }
            }
        })?;
    let result = match outcome {
        WorkflowReplayRunOutcome::Ready(progress) => json!({
            "outcome": "ready",
            "genesis": progress.at.genesis,
            "checkpoint": progress.at.checkpoint,
            "checkpoint_confirmed": progress.checkpoint_confirmed,
            "state": replay_state(progress.state),
            "completed_steps": progress.completed_steps,
            "applied_steps": progress.applied_steps,
            "skipped_steps": progress.skipped_steps,
            "transaction_pair_offset": progress.completed_steps,
            "model_changed": progress.model_changed,
            "publish_required": true,
        }),
        WorkflowReplayRunOutcome::Failed(failure) => {
            let progress = failure.progress;
            json!({
                "outcome": "stopped",
                "genesis": progress.at.genesis,
                "checkpoint": progress.at.checkpoint,
                "checkpoint_confirmed": progress.checkpoint_confirmed,
                "state": replay_state(progress.state),
                "completed_steps": progress.completed_steps,
                "applied_steps": progress.applied_steps,
                "skipped_steps": progress.skipped_steps,
                "transaction_pair_offset": progress.completed_steps,
                "model_changed": progress.model_changed,
                "error": failure.error.to_string(),
                "requires_reinspection": failure.requires_reinspection,
            })
        }
    };
    Ok(result)
}

pub(crate) fn run(command: WorkflowCommand) -> Result<Value> {
    let limits = command.limits().maintenance.limits();
    let clock = ProcessClock(Instant::now());
    let mut cx =
        OperationContext::new(command.limits().operation(limits), &clock, &NeverCancelled)?;
    let result = match command {
        WorkflowCommand::Start {
            path,
            context,
            inputs,
            transaction,
            ..
        } => {
            let context = read(&context, CONTEXT_BYTES)?;
            let inputs = read(&inputs, INPUTS_BYTES)?;
            let repo = Repository::open(path)?;
            let receipt = start(&repo, &context, &inputs, transaction, limits, &mut cx)?;
            json!({"genesis": receipt.revision, "checkpoint": receipt.revision, "workspace_receipt": receipt})
        }
        WorkflowCommand::StartIntegration { selection } => selection.start(limits, &mut cx)?,
        WorkflowCommand::StartReplay { selection } => selection.start(limits, &mut cx)?,
        WorkflowCommand::List {
            path,
            after,
            limit,
            include_custom,
            pending,
            ..
        } => {
            let repo = Repository::open(path)?;
            let page = repo.workflow_workspaces_with_custom(
                after.as_deref(),
                limit,
                limits,
                include_custom,
                &mut cx,
            )?;
            let workspaces = page
                .workspaces
                .into_iter()
                .filter(|description| {
                    !pending
                        || match description.inspection.state {
                            State::Integration(state) => state.phase == IntegrationPhase::Active,
                            State::LinearReplay(state) => {
                                matches!(state.phase, ReplayPhase::Active | ReplayPhase::Ready)
                            }
                        }
                })
                .map(|description| {
                    let mut summary = status(description.clone());
                    summary["destination_branch"] = json!(description.destination_branch);
                    summary
                })
                .collect::<Vec<_>>();
            json!({
                "scope": if include_custom {
                    "all-w01-workspaces"
                } else {
                    "canonical-cli-managed-workflows"
                },
                "workspaces": workspaces,
                "next_after": page.next_after,
            })
        }
        WorkflowCommand::Status { workspace } => {
            return workspace.inspect(limits, &mut cx);
        }
        WorkflowCommand::Conflicts {
            workspace,
            offset,
            limit,
        } => {
            let repo = Repository::open(&workspace.path)?;
            let description = workspace.describe(&repo, limits, &mut cx)?;
            conflicts(&repo, description, limit, offset, limits, &mut cx)?
        }
        WorkflowCommand::ConflictValues {
            workspace,
            namespace_hex,
            key_hex,
            export_side,
            output,
        } => {
            let repo = Repository::open(&workspace.path)?;
            let at = workspace.at(&repo, limits, &mut cx)?;
            match (export_side, output.as_deref()) {
                (Some(side), Some(path)) => export_conflict_value(
                    &repo,
                    at,
                    [&namespace_hex, &key_hex],
                    side,
                    path,
                    limits,
                    &mut cx,
                )?,
                (None, None) => {
                    conflict_values(&repo, at, &namespace_hex, &key_hex, limits, &mut cx)?
                }
                _ => return Err(invalid("conflict export requires both side and output").into()),
            }
        }
        WorkflowCommand::Preview {
            workspace,
            offset,
            limit,
        } => {
            let repo = Repository::open(&workspace.path)?;
            let description = workspace.describe(&repo, limits, &mut cx)?;
            preview(&repo, description, offset, limit, limits, &mut cx)?
        }
        WorkflowCommand::Resolve {
            workspace,
            resolution,
        } => {
            let repo = Repository::open(&workspace.path)?;
            let (at, receipt) = resolve_cli(&repo, &workspace, resolution, limits, &mut cx)?;
            json!({"genesis": at.genesis, "checkpoint": receipt.revision, "workspace_receipt": receipt})
        }
        WorkflowCommand::Finish {
            workspace,
            model_transaction,
            workspace_transaction,
            message,
            allow_unvalidated,
        } => {
            let repo = Repository::open(&workspace.path)?;
            let description = workspace.describe(&repo, limits, &mut cx)?;
            finish(
                &mut ModelCache::new(&repo),
                &description,
                (model_transaction, workspace_transaction),
                &message,
                allow_unvalidated,
                limits,
                &mut cx,
            )?
            .result
        }
        WorkflowCommand::ReplayRun {
            workspace,
            model_transaction,
            workspace_transaction,
            message,
            allow_unvalidated,
        } => {
            if model_transaction.len() != workspace_transaction.len() {
                return Err(invalid("model and workspace transaction counts differ").into());
            }
            let transactions: Vec<_> = model_transaction
                .into_iter()
                .zip(workspace_transaction)
                .collect();
            let repo = Repository::open(&workspace.path)?;
            let at = workspace.at(&repo, limits, &mut cx)?;
            replay_run(
                &mut ModelCache::new(&repo),
                at,
                &transactions,
                &message,
                allow_unvalidated,
                limits,
                &mut cx,
            )?
        }
        WorkflowCommand::Publish {
            workspace,
            event_transaction,
            workspace_transaction,
            allow_unvalidated,
        } => {
            let repo = Repository::open(&workspace.path)?;
            let at = workspace.at(&repo, limits, &mut cx)?;
            let receipt = repo.publish_workflow_replay(
                at,
                event_transaction,
                workspace_transaction,
                allow_unvalidated,
                limits,
                &mut cx,
            )?;
            json!({"genesis": at.genesis, "checkpoint": receipt.workspace.revision, "event": receipt.event,
                   "state": replay_state(receipt.state), "workspace_receipt": receipt.workspace})
        }
        WorkflowCommand::Cancel {
            workspace,
            transaction,
        } => {
            let repo = Repository::open(&workspace.path)?;
            let at = workspace.at(&repo, limits, &mut cx)?;
            let receipt = repo.cancel_workflow(at, transaction, limits, &mut cx)?;
            json!({"genesis": at.genesis, "checkpoint": receipt.revision, "workspace_receipt": receipt})
        }
    };
    Ok(report(result))
}

pub(crate) fn report(mut result: Value) -> Value {
    result["schema_version"] = json!(workflow::SCHEMA_VERSION);
    local_observation(result)
}

fn local_observation(mut result: Value) -> Value {
    result["semantically_validated"] = json!(false);
    result["verified_user_identity"] = json!(false);
    result["shared_admission"] = json!(false);
    result
}
