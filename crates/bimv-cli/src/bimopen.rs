// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Local, unattributed versioning of exported native copies. The caller selects
//! the document lineage; the native codec does not supply a global project ID.
use bimv_bimopen::{
    AdapterLimits, NativeSnapshot, NativeState, RecordKey, native, repository, workflow,
};
use bimv_core::{ContentId, Repository, TransactionId};
use bimv_credentials::{Entropy, SystemEntropy};
use clap::{Args, Subcommand, ValueEnum};
use serde_json::{Value, json};
use std::path::PathBuf;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Subcommand)]
pub(crate) enum BimopenCommand {
    /// Version record-exact archives of the native 2027 layout.
    Archive {
        #[command(subcommand)]
        command: crate::bimopen_archive::ArchiveCommand,
    },
    /// Inspect recognized native references and direct dependents without writes.
    References {
        #[command(flatten)]
        args: crate::bimopen_references::ReferenceArgs,
    },
    /// Replay clean native records with durable whole-record conflict choices.
    Rebase {
        #[command(subcommand)]
        command: crate::bimopen_rebase::NativeRebaseCommand,
    },
    /// Review a persistent local integration without advancing its target until finalization.
    Integrate {
        /// Use bounded profile-2 deltas after one complete baseline opening per command.
        #[arg(long, global = true)]
        incremental: bool,
        /// Persist true multiple-parent model results (integration profile 3).
        #[arg(long, global = true, conflicts_with = "incremental")]
        dag: bool,
        /// Retain edited whole-record solutions and multiple-parent results (profile 4).
        #[arg(long, global = true, conflicts_with_all = ["incremental", "dag"])]
        edited: bool,
        #[command(subcommand)]
        command: IntegrationCommand,
    },
    /// Save an exported/quiescent copy in the selected document lineage.
    Import {
        path: PathBuf,
        source: PathBuf,
        #[arg(long, default_value = "main")]
        branch: String,
        /// Public retry identity; generated when omitted and returned in the result.
        #[arg(long)]
        transaction: Option<TransactionId>,
        /// Original head for an exact retry; otherwise the current head is used.
        #[arg(long, conflicts_with = "expected_empty")]
        expected_head: Option<ContentId>,
        /// Assert that the original branch was empty (including an initial retry).
        #[arg(long)]
        expected_empty: bool,
        #[arg(long, default_value = "Import BIMopen exported copy")]
        message: String,
        #[command(flatten)]
        limits: NativeLimits,
        #[command(flatten)]
        cpu: crate::CpuArgs,
    },
    /// List local version metadata, newest first, with bounded pagination.
    History {
        path: PathBuf,
        #[arg(long, default_value = "main")]
        branch: String,
        /// Start inclusively at this immutable revision instead of the branch head.
        #[arg(long)]
        start: Option<ContentId>,
        #[arg(long, default_value_t = 50)]
        limit: usize,
        /// Traverse every model parent; the display limit is not a resume cursor.
        #[arg(long)]
        dag: bool,
        /// Maximum revisions in the complete bounded DAG traversal.
        #[arg(long)]
        max_graph_revisions: Option<usize>,
    },
    /// Compare exact rows and document-local element IDs between two versions.
    Diff {
        path: PathBuf,
        before: ContentId,
        after: ContentId,
        /// Recovered overlays the working journal only for element comparison.
        #[arg(long, value_enum, default_value_t = ComparisonState::Saved)]
        state: ComparisonState,
        /// Maximum samples in each list; zero returns totals only.
        #[arg(long, default_value_t = 100)]
        limit: usize,
        #[command(flatten)]
        limits: NativeLimits,
    },
    /// Export archived rows or a selected state to a new native file.
    Export {
        path: PathBuf,
        revision: ContentId,
        output: PathBuf,
        /// Omit this option to preserve the complete archive, including the journal.
        #[arg(long, value_enum)]
        state: Option<ComparisonState>,
        /// Host-supplied placement plan for nonempty recovered journal rows.
        #[arg(long, requires = "state")]
        placements: Option<PathBuf>,
        #[command(flatten)]
        limits: NativeLimits,
    },
    /// Materialize an exact retained revision as a local-only offline export.
    Deliver {
        path: PathBuf,
        revision: ContentId,
        output: PathBuf,
        /// Omit this option to preserve the complete archive, including the journal.
        #[arg(long, value_enum)]
        state: Option<ComparisonState>,
        /// Host-supplied placement plan for nonempty recovered journal rows.
        #[arg(long, requires = "state")]
        placements: Option<PathBuf>,
        #[command(flatten)]
        limits: NativeLimits,
    },
}
#[derive(Subcommand)]
pub(crate) enum IntegrationCommand {
    /// Start a workspace from clean saved snapshots sharing the specified ancestor.
    Start {
        path: PathBuf,
        workspace: String,
        #[arg(long, default_value = "main")]
        target: String,
        #[arg(long)]
        base: ContentId,
        #[arg(long)]
        ours: ContentId,
        #[arg(long)]
        theirs: ContentId,
        #[arg(long)]
        expected_target_head: ContentId,
        #[arg(long)]
        transaction: TransactionId,
        #[command(flatten)]
        limits: IntegrationBudget,
    },
    /// Inspect bounded conflict and resolution summaries without native payloads.
    Inspect {
        path: PathBuf,
        workspace: String,
        #[arg(long, default_value_t = 100)]
        limit: usize,
        #[command(flatten)]
        limits: IntegrationBudget,
    },
    /// Save an exact conflict choice on the workspace branch only.
    Resolve {
        path: PathBuf,
        workspace: String,
        #[arg(long)]
        expected_head: ContentId,
        #[arg(long)]
        conflict: ContentId,
        #[arg(long, value_enum)]
        choice: IntegrationChoice,
        /// Exact serialized native RecordKey, required only for an edited choice.
        #[arg(long, requires = "raw_file", required_if_eq("choice", "edited"))]
        record_key_json: Option<PathBuf>,
        /// Complete replacement raw native bytes; an empty resource is not deletion.
        #[arg(long, requires = "record_key_json", required_if_eq("choice", "edited"))]
        raw_file: Option<PathBuf>,
        #[arg(long)]
        transaction: TransactionId,
        #[command(flatten)]
        limits: IntegrationBudget,
    },
    /// Atomically save the candidate and finalized workspace; semantic validation is unavailable.
    Finalize {
        path: PathBuf,
        workspace: String,
        #[arg(long)]
        expected_head: ContentId,
        #[arg(long)]
        transaction: TransactionId,
        /// Explicitly accept structural checks without qualified model validation.
        #[arg(long)]
        allow_unvalidated: bool,
        #[arg(long, default_value = "Integrate BIMopen native records")]
        message: String,
        #[command(flatten)]
        limits: IntegrationBudget,
        #[command(flatten)]
        parent_closure: ParentClosureBudget,
    },
    /// Inspect recognized incoming consequences of a resolved profile-4 candidate.
    Impact {
        path: PathBuf,
        workspace: String,
        #[arg(long)]
        dependents_of: u64,
        #[arg(long, default_value_t = 100)]
        limit: usize,
        #[arg(long, default_value_t = 4_usize << 20)]
        max_report_bytes: usize,
        #[command(flatten)]
        limits: IntegrationBudget,
        #[command(flatten)]
        references: crate::bimopen_references::ReferenceBudget,
    },
}
/// Explicit overrides for complete selected-parent verification, not native row counts.
#[derive(Args, Default)]
pub(crate) struct ParentClosureBudget {
    /// Immutable CAS objects (nodes, values and revisions); default 10000000. DAG finalize only.
    #[arg(long)]
    max_parent_objects: Option<u64>,
    /// Verified immutable object bytes, not database file size; default 4294967296. DAG finalize only.
    #[arg(long)]
    max_parent_bytes: Option<u64>,
    /// Cooperative whole parent-preparation seconds, not an interruptible I/O timeout; default 600. DAG finalize only.
    #[arg(long)]
    max_parent_seconds: Option<u64>,
}
impl ParentClosureBudget {
    fn supplied(&self) -> bool {
        self.max_parent_objects.is_some()
            || self.max_parent_bytes.is_some()
            || self.max_parent_seconds.is_some()
    }
    pub(crate) fn apply(
        &self,
        mut limits: workflow::dag::DagIntegrationLimits,
    ) -> workflow::dag::DagIntegrationLimits {
        if let Some(value) = self.max_parent_objects {
            limits.parents.closure.max_objects = value;
        }
        if let Some(value) = self.max_parent_bytes {
            limits.parents.closure.max_bytes = value;
        }
        if let Some(value) = self.max_parent_seconds {
            limits.parents.closure.max_duration = std::time::Duration::from_secs(value);
        }
        limits
    }
}
#[derive(Clone, Copy, ValueEnum)]
pub(crate) enum IntegrationChoice {
    Ours,
    Theirs,
    Base,
    Delete,
    Edited,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum IntegrationMode {
    Complete,
    Incremental,
    Dag,
    Edited,
}
impl IntegrationMode {
    fn from_flags(incremental: bool, dag: bool, edited: bool) -> Result<Self> {
        match (incremental, dag, edited) {
            (false, false, false) => Ok(Self::Complete),
            (true, false, false) => Ok(Self::Incremental),
            (false, true, false) => Ok(Self::Dag),
            (false, false, true) => Ok(Self::Edited),
            _ => Err("integration mode options are mutually exclusive".into()),
        }
    }
    // Preserve existing machine-readable compatibility fields and histories.
    fn compatibility_profile(self) -> u8 {
        match self {
            Self::Complete => 1,
            Self::Incremental => 2,
            Self::Dag => 3,
            Self::Edited => 4,
        }
    }
    fn validate_command(self, command: &IntegrationCommand) -> Result<()> {
        let budget = command.budget();
        if self != Self::Edited && budget.max_edited_decision_bytes.is_some() {
            return Err("--max-edited-decision-bytes requires --edited".into());
        }
        if self == Self::Complete && budget.max_history_bytes.is_some() {
            return Err("--max-history-bytes requires --incremental or --dag".into());
        }
        match command {
            IntegrationCommand::Finalize { parent_closure, .. }
                if parent_closure.supplied() && !matches!(self, Self::Dag | Self::Edited) =>
            {
                Err("parent closure overrides require --dag finalize".into())
            }
            IntegrationCommand::Inspect { limit, .. } if *limit > 1000 => {
                Err("integration sample limit must not exceed 1000".into())
            }
            IntegrationCommand::Impact { .. } if self != Self::Edited => {
                Err("impact requires --edited".into())
            }
            IntegrationCommand::Impact { limit, .. } if *limit > 1000 => {
                Err("impact sample limit must not exceed 1000".into())
            }
            IntegrationCommand::Resolve {
                choice,
                record_key_json,
                raw_file,
                ..
            } => {
                let has_record_input = record_key_json.is_some() || raw_file.is_some();
                if self != Self::Edited {
                    if has_record_input {
                        return Err(
                            "edited record inputs require --edited and --choice edited".into()
                        );
                    }
                    if matches!(choice, IntegrationChoice::Edited) {
                        return Err("--choice edited requires --edited".into());
                    }
                } else if matches!(choice, IntegrationChoice::Edited) {
                    if record_key_json.is_none() {
                        return Err("edited choice requires --record-key-json".into());
                    }
                    if raw_file.is_none() {
                        return Err("edited choice requires --raw-file".into());
                    }
                } else if has_record_input {
                    return Err("record inputs require --choice edited".into());
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }
}
impl IntegrationCommand {
    fn budget(&self) -> &IntegrationBudget {
        match self {
            Self::Start { limits, .. }
            | Self::Inspect { limits, .. }
            | Self::Resolve { limits, .. }
            | Self::Finalize { limits, .. }
            | Self::Impact { limits, .. } => limits,
        }
    }
}

#[derive(Args)]
pub(crate) struct IntegrationBudget {
    #[command(flatten)]
    native: NativeLimits,
    #[arg(long, default_value_t = 100_000)]
    max_ancestry: usize,
    #[arg(long, default_value_t = 100_000)]
    max_workspace_records: usize,
    #[arg(long, default_value_t = 32_usize << 20)]
    max_workspace_bytes: usize,
    /// Cumulative typed-history bytes for the incremental profile (default: 128 MiB).
    #[arg(long)]
    max_history_bytes: Option<usize>,
    /// Maximum encoded edited decision bytes; profile 4 only (default: 16 MiB).
    #[arg(long)]
    max_edited_decision_bytes: Option<usize>,
}
impl IntegrationBudget {
    pub(crate) fn edited(&self) -> workflow::edited::EditedIntegrationLimits {
        let base = self.dag();
        workflow::edited::EditedIntegrationLimits {
            session: base.session,
            preview: base.preview,
            parents: base.parents,
            max_ancestry: base.max_ancestry,
            max_workspace_records: base.max_workspace_records,
            max_workspace_bytes: base.max_workspace_bytes,
            max_history_bytes: base.max_history_bytes,
            max_decision_bytes: self.max_edited_decision_bytes.unwrap_or(16 << 20),
            ..Default::default()
        }
    }
    pub(crate) fn dag(&self) -> workflow::dag::DagIntegrationLimits {
        let base = self.incremental();
        workflow::dag::DagIntegrationLimits {
            session: base.session,
            preview: base.preview,
            max_ancestry: base.max_ancestry,
            max_workspace_records: base.max_workspace_records,
            max_workspace_bytes: base.max_workspace_bytes,
            max_history_bytes: base.max_history_bytes,
            ..Default::default()
        }
    }
    fn incremental(&self) -> workflow::incremental::IncrementalIntegrationLimits {
        workflow::incremental::IncrementalIntegrationLimits {
            session: repository::session::SessionLimits {
                adapter: self.native.adapter(),
                ..Default::default()
            },
            max_ancestry: self.max_ancestry,
            max_workspace_records: self.max_workspace_records,
            max_workspace_bytes: self.max_workspace_bytes,
            max_history_bytes: self.max_history_bytes.unwrap_or(128_usize << 20),
            ..Default::default()
        }
    }
    fn integration(&self) -> workflow::IntegrationLimits {
        workflow::IntegrationLimits {
            adapter: self.native.adapter(),
            max_ancestry: self.max_ancestry,
            max_workspace_records: self.max_workspace_records,
            max_workspace_bytes: self.max_workspace_bytes,
        }
    }
}
fn integration(command: IntegrationCommand, mode: IntegrationMode) -> Result<Value> {
    // A single pure preflight applies before all backends, including edited
    // input-file parsing. Global option placement does not change its meaning.
    mode.validate_command(&command)?;
    if mode == IntegrationMode::Edited {
        return crate::bimopen_edited::run(command);
    }
    use workflow::incremental as delta;
    let profile = mode.compatibility_profile();
    Ok(match command {
        IntegrationCommand::Start {
            path,
            workspace,
            target,
            base,
            ours,
            theirs,
            expected_target_head,
            transaction,
            limits,
        } => {
            let mut repo = Repository::open(path)?;
            let request = workflow::StartIntegration {
                workspace: workspace.clone(),
                target,
                base,
                ours,
                theirs,
                expected_target_head,
                transaction,
            };
            let receipt = if mode == IntegrationMode::Dag {
                workflow::dag::start_dag_integration(&repo, &request, limits.dag())?
            } else if mode == IntegrationMode::Incremental {
                delta::start_incremental_integration(&repo, &request, limits.incremental())?
            } else {
                workflow::start_integration(&mut repo, &request, limits.integration())?
            };
            json!({"workspace":workspace,"receipt":receipt,"target_advanced":false,
                "semantically_validated":false,"integration_profile":profile})
        }
        IntegrationCommand::Inspect {
            path,
            workspace,
            limit,
            limits,
        } => {
            let repo = Repository::open(path)?;
            if mode == IntegrationMode::Dag {
                let mut report =
                    workflow::dag::inspect_dag_integration(&repo, &workspace, limits.dag())?;
                let conflicts = report.plan.conflicts.len();
                let resolutions = report.resolutions.len();
                report.plan.conflicts.truncate(limit);
                report.resolutions.truncate(limit);
                json!({"inspection":report,"conflict_count":conflicts,"resolution_count":resolutions,
                    "conflicts_truncated":conflicts>limit,"resolutions_truncated":resolutions>limit,
                    "integration_profile":profile})
            } else if mode == IntegrationMode::Incremental {
                let mut report = delta::inspect_incremental_integration(
                    &repo,
                    &workspace,
                    limits.incremental(),
                )?;
                let conflicts = report.plan.conflicts.len();
                let resolutions = report.resolutions.len();
                report.plan.conflicts.truncate(limit);
                report.resolutions.truncate(limit);
                json!({"inspection":report,"conflict_count":conflicts,"resolution_count":resolutions,
                    "conflicts_truncated":conflicts>limit,"resolutions_truncated":resolutions>limit,
                    "integration_profile":profile})
            } else {
                let mut report =
                    workflow::inspect_integration(&repo, &workspace, limits.integration())?;
                let conflicts = report.plan.conflicts.len();
                let resolutions = report.resolutions.len();
                report.plan.conflicts.truncate(limit);
                report.resolutions.truncate(limit);
                json!({"inspection":report,"conflict_count":conflicts,"resolution_count":resolutions,
                    "conflicts_truncated":conflicts>limit,"resolutions_truncated":resolutions>limit,
                    "integration_profile":profile})
            }
        }
        IntegrationCommand::Resolve {
            path,
            workspace,
            expected_head,
            conflict,
            choice,
            record_key_json: _,
            raw_file: _,
            transaction,
            limits,
        } => {
            let mut repo = Repository::open(path)?;
            let choice = match choice {
                IntegrationChoice::Ours => bimv_bimopen::merge::ResolutionChoice::Ours,
                IntegrationChoice::Theirs => bimv_bimopen::merge::ResolutionChoice::Theirs,
                IntegrationChoice::Base => bimv_bimopen::merge::ResolutionChoice::Base,
                IntegrationChoice::Delete => bimv_bimopen::merge::ResolutionChoice::Delete,
                IntegrationChoice::Edited => unreachable!("mode preflight rejects edited choices"),
            };
            let request = workflow::ResolveIntegration {
                workspace: workspace.clone(),
                expected_head,
                conflict,
                choice,
                transaction,
            };
            let receipt = if mode == IntegrationMode::Dag {
                workflow::dag::resolve_dag_integration(&repo, &request, limits.dag())?
            } else if mode == IntegrationMode::Incremental {
                delta::resolve_incremental_integration(&repo, &request, limits.incremental())?
            } else {
                workflow::resolve_integration(&mut repo, &request, limits.integration())?
            };
            json!({"workspace":workspace,"receipt":receipt,"target_advanced":false,
                "semantically_validated":false,"integration_profile":profile})
        }
        IntegrationCommand::Finalize {
            path,
            workspace,
            expected_head,
            transaction,
            allow_unvalidated,
            message,
            limits,
            parent_closure,
        } => {
            let mut repo = Repository::open(path)?;
            let request = workflow::FinalizeIntegration {
                workspace,
                expected_head,
                transaction,
                allow_unvalidated,
                message,
            };
            let receipt = if mode == IntegrationMode::Dag {
                workflow::dag::finalize_dag_integration(
                    &repo,
                    &request,
                    parent_closure.apply(limits.dag()),
                )?
            } else if mode == IntegrationMode::Incremental {
                delta::finalize_incremental_integration(&repo, &request, limits.incremental())?
            } else {
                workflow::finalize_integration(&mut repo, &request, limits.integration())?
            };
            json!({"integration":receipt,"attribution":"unattributed-draft",
                "validation":"native-envelope-only","integration_profile":profile})
        }
        IntegrationCommand::Impact { .. } => unreachable!("edited mode is dispatched above"),
    })
}
#[derive(Clone, Copy, ValueEnum)]
pub(crate) enum ComparisonState {
    Saved,
    Recovered,
}
#[derive(Args)]
pub(crate) struct NativeLimits {
    #[arg(long, default_value_t = 1_000_000)]
    max_records: usize,
    #[arg(long, default_value_t = 64_usize << 20)]
    max_record_bytes: usize,
    #[arg(long, default_value_t = 512_usize << 20)]
    max_total_bytes: usize,
    #[arg(long, default_value_t = 4096)]
    max_key_bytes: usize,
    #[arg(long, default_value_t = 8_u64 << 30)]
    max_file_bytes: u64,
}
impl NativeLimits {
    pub(crate) fn adapter(&self) -> AdapterLimits {
        AdapterLimits {
            max_records: self.max_records,
            max_record_bytes: self.max_record_bytes,
            max_total_bytes: self.max_total_bytes,
            max_key_bytes: self.max_key_bytes,
            max_file_bytes: self.max_file_bytes,
        }
    }
}
fn record_totals(snapshot: &NativeSnapshot) -> Value {
    let mut counts = [0_usize; 7];
    for key in snapshot.records.keys() {
        let index = match key {
            RecordKey::Meta(_) => 0,
            RecordKey::Element(_) => 1,
            RecordKey::Type(_) => 2,
            RecordKey::View(_) => 3,
            RecordKey::Blob(_) => 4,
            RecordKey::Family(_) => 5,
            RecordKey::Journal(_) => 6,
        };
        counts[index] += 1;
    }
    json!({"total":snapshot.records.len(),"metadata":counts[0],"elements":counts[1],
        "types":counts[2],"views":counts[3],"blobs":counts[4],"families":counts[5],"journal":counts[6]})
}
fn export_selected_revision(
    path: PathBuf,
    revision: ContentId,
    output: PathBuf,
    state: Option<ComparisonState>,
    placements: Option<PathBuf>,
    limits: NativeLimits,
    delivery: bool,
) -> Result<Value> {
    let plan: Option<native::RecoveryPlacementPlan> = match (state, placements) {
        (Some(ComparisonState::Recovered), Some(path)) => Some(crate::public_json(path, 64 << 20)?),
        (_, None) => None,
        (_, Some(_)) => return Err("placements require recovered export".into()),
    };
    let (mode, label) = match state {
        None => (native::ExportMode::Archive, "raw-rows-with-journal"),
        Some(ComparisonState::Saved) => (native::ExportMode::Saved, "saved"),
        Some(ComparisonState::Recovered) => {
            (native::ExportMode::Recovered(plan.as_ref()), "recovered")
        }
    };
    let repo = Repository::open(path)?;
    let project = repo.project();
    let report = native::export_revision(&repo, revision, output, mode, limits.adapter())?;
    if delivery {
        Ok(json!({
            "delivery_receipt": {
                "status": "local_export_only",
                "project": project,
                "revision": revision,
                "export_mode": label,
                "native_codec": "bimopen-native-v2/adapter-v1",
                "records": report.records,
                "semantically_validated": false
            }
        }))
    } else {
        Ok(json!({
            "revision": revision,
            "records": report.records,
            "native_codec": "bimopen-native-v2/adapter-v1",
            "export_mode": label,
            "materialized_recovered_state": matches!(mode, native::ExportMode::Recovered(_)),
            "source_journal_rows": report.source_journal_rows,
            "source_journal_header": report.source_journal_header
        }))
    }
}
pub(crate) fn run(command: BimopenCommand) -> Result<Value> {
    Ok(match command {
        BimopenCommand::Archive { command } => crate::bimopen_archive::run(command)?,
        BimopenCommand::References { args } => crate::bimopen_references::run(args)?,
        BimopenCommand::Rebase { command } => crate::bimopen_rebase::run(command)?,
        BimopenCommand::Integrate {
            command,
            incremental,
            dag,
            edited,
        } => integration(
            command,
            IntegrationMode::from_flags(incremental, dag, edited)?,
        )?,
        BimopenCommand::Import {
            path,
            source,
            branch,
            transaction,
            expected_head,
            expected_empty,
            message,
            limits,
            cpu,
        } => {
            let limits = limits.adapter();
            // Read-only opening never repairs or recovers the supplied native copy.
            let snapshot = native::read_exported_copy(source, limits).map_err(|error| {
                if matches!(error, bimv_bimopen::Error::UnsupportedVersion(2027)) {
                    format!("{error}. Use `bimv bimopen archive import` for native 2027 files.")
                } else {
                    error.to_string()
                }
            })?;
            let mut repo = Repository::open(path)?;
            cpu.configure(&mut repo);
            let expected_head = if expected_empty {
                None
            } else {
                expected_head.or(repo.head(&branch)?)
            };
            let transaction = match transaction {
                Some(id) => id,
                None => {
                    let mut bytes = [0; 16];
                    SystemEntropy.fill(&mut bytes)?;
                    TransactionId::from_bytes(bytes)
                }
            };
            let report = repository::import_snapshot(
                &mut repo,
                &snapshot,
                &repository::ImportRequest {
                    branch: branch.clone(),
                    transaction,
                    expected_head,
                    message,
                },
                limits,
            )?;
            json!({"branch":branch,"transaction":transaction,"expected_head":expected_head,
                "import":report,"records":record_totals(&snapshot),"attribution":"unattributed-draft","lineage":"caller-selected",
                "native_codec":"bimopen-native-v2/adapter-v1"})
        }
        BimopenCommand::History {
            path,
            branch,
            start,
            limit,
            dag,
            max_graph_revisions,
        } => {
            if !(1..=1000).contains(&limit) {
                return Err("history limit must be between 1 and 1000".into());
            }
            let repo = Repository::open(path)?;
            let mut next = match start {
                Some(id) => Some(id),
                None => repo.head(&branch)?,
            };
            if dag {
                let mut graph_limits = bimv_core::revision_graph::GraphLimits::default();
                if let Some(cap) = max_graph_revisions {
                    graph_limits.max_revisions = cap;
                }
                let graph = match next {
                    Some(tip) => Some(repo.topological_log(&[tip], graph_limits)?),
                    None => None,
                };
                let ids = graph.as_ref().map(|r| r.value.as_slice()).unwrap_or(&[]);
                let selected = &ids[..ids.len().min(limit)];
                let versions: Vec<_> = selected
                    .iter()
                    .zip(repo.bounded_revision_envelopes(selected, limit)?)
                    .map(|(id, metadata)| {
                        json!({"revision":id,"metadata":metadata,
                        "parents":metadata.parents()})
                    })
                    .collect();
                return Ok(json!({"branch":branch,"versions":versions,
                    "truncated":ids.len()>limit,"complete_graph_revision_count":ids.len(),
                    "resumable":false,"order":"deterministic_topological",
                    "graph_report":graph.as_ref().map(|r| &r.report)}));
            }
            if max_graph_revisions.is_some() {
                return Err("--max-graph-revisions requires --dag".into());
            }
            let mut versions = Vec::with_capacity(limit);
            while versions.len() < limit {
                let Some(id) = next else {
                    break;
                };
                let metadata = repo.bounded_revision(id)?;
                next = metadata.parent;
                versions.push(json!({"revision":id,"metadata":metadata}));
            }
            json!({"branch":branch,"versions":versions,"truncated":next.is_some(),"next_revision":next})
        }
        BimopenCommand::Diff {
            path,
            before,
            after,
            state,
            limit,
            limits,
        } => {
            if limit > 1000 {
                return Err("diff sample limit must not exceed 1000".into());
            }
            let limits = limits.adapter();
            let repo = Repository::open(path)?;
            let before = repository::load_snapshot(&repo, before, limits)?;
            let after = repository::load_snapshot(&repo, after, limits)?;
            let state = match state {
                ComparisonState::Saved => NativeState::Saved,
                ComparisonState::Recovered => NativeState::Recovered,
            };
            serde_json::to_value(bimv_bimopen::diff(&before, &after, state, limits, limit)?)?
        }
        BimopenCommand::Export {
            path,
            revision,
            output,
            state,
            placements,
            limits,
        } => export_selected_revision(path, revision, output, state, placements, limits, false)?,
        BimopenCommand::Deliver {
            path,
            revision,
            output,
            state,
            placements,
            limits,
        } => export_selected_revision(path, revision, output, state, placements, limits, true)?,
    })
}

#[cfg(test)]
mod parent_closure_tests {
    use super::*;
    #[test]
    fn absent_overrides_preserve_defaults_and_only_three_fields_change() {
        let base = workflow::dag::DagIntegrationLimits::default();
        let defaults = ParentClosureBudget::default();
        assert!(!defaults.supplied());
        let unchanged = defaults.apply(base);
        assert_eq!(unchanged.parents.closure.max_objects, 10_000_000);
        assert_eq!(unchanged.parents.closure.max_bytes, 4 << 30);
        assert_eq!(
            unchanged.parents.closure.max_duration,
            std::time::Duration::from_secs(600)
        );
        let changed = ParentClosureBudget {
            max_parent_objects: Some(21_000_000),
            max_parent_bytes: Some(16 << 30),
            max_parent_seconds: Some(3600),
        }
        .apply(base);
        assert_eq!(changed.parents.closure.max_objects, 21_000_000);
        assert_eq!(changed.parents.closure.max_bytes, 16 << 30);
        assert_eq!(
            changed.parents.closure.max_duration,
            std::time::Duration::from_secs(3600)
        );
        assert_eq!(
            changed.parents.closure.max_pending_work,
            base.parents.closure.max_pending_work
        );
        assert_eq!(
            changed.parents.closure.max_shape_reads,
            base.parents.closure.max_shape_reads
        );
        assert_eq!(
            changed.parents.closure.max_revision_edges,
            base.parents.closure.max_revision_edges
        );
        assert_eq!(
            changed.parents.closure.max_scratch_bytes,
            base.parents.closure.max_scratch_bytes
        );
        assert_eq!(
            changed.parents.graph.max_revisions,
            base.parents.graph.max_revisions
        );
        assert_eq!(
            changed.parents.graph.max_edges,
            base.parents.graph.max_edges
        );
        assert_eq!(
            changed.parents.graph.max_duration,
            base.parents.graph.max_duration
        );
        assert_eq!(changed.max_history_bytes, base.max_history_bytes);
        assert_eq!(
            changed.preview.max_candidate_bytes,
            base.preview.max_candidate_bytes
        );
    }
}

#[cfg(test)]
mod integration_dispatch_tests {
    use super::*;
    use clap::Parser;

    fn selected(extra: &[&str]) -> (IntegrationCommand, IntegrationMode) {
        let mut arguments = vec!["bimv", "bimopen", "integrate"];
        arguments.extend_from_slice(extra);
        let cli = crate::Cli::try_parse_from(arguments).unwrap();
        match cli.command {
            crate::Command::Bimopen {
                command:
                    BimopenCommand::Integrate {
                        command,
                        incremental,
                        dag,
                        edited,
                    },
            } => (
                command,
                IntegrationMode::from_flags(incremental, dag, edited).unwrap(),
            ),
            _ => panic!("expected integration command"),
        }
    }
    fn refusal(extra: &[&str], expected: &str) {
        let (command, mode) = selected(extra);
        // The path is deliberately nonexistent. The exact mode error must win
        // over native opening and input-file access, without any I/O fallback.
        let error = integration(command, mode).unwrap_err();
        assert_eq!(error.to_string(), expected);
    }
    #[test]
    fn selectors_preserve_defaults_and_compatibility_numbers_and_refuse_combinations() {
        for (flags, expected, profile) in [
            ((false, false, false), IntegrationMode::Complete, 1),
            ((true, false, false), IntegrationMode::Incremental, 2),
            ((false, true, false), IntegrationMode::Dag, 3),
            ((false, false, true), IntegrationMode::Edited, 4),
        ] {
            let mode = IntegrationMode::from_flags(flags.0, flags.1, flags.2).unwrap();
            assert_eq!(mode, expected);
            assert_eq!(mode.compatibility_profile(), profile);
        }
        for flags in [
            (true, true, false),
            (true, false, true),
            (false, true, true),
            (true, true, true),
        ] {
            assert!(IntegrationMode::from_flags(flags.0, flags.1, flags.2).is_err());
        }
        let (_, default) = selected(&["inspect", "missing-integration-repository", "workspace"]);
        assert_eq!(default, IntegrationMode::Complete);
    }
    #[test]
    fn actual_global_flags_before_or_after_child_preserve_mode_and_limits() {
        for flag in ["--incremental", "--dag", "--edited"] {
            let (before, before_mode) = selected(&[
                flag,
                "inspect",
                "missing-integration-repository",
                "workspace",
                "--limit",
                "0",
                "--max-history-bytes",
                "123",
            ]);
            let (after, after_mode) = selected(&[
                "inspect",
                "missing-integration-repository",
                "workspace",
                flag,
                "--limit",
                "0",
                "--max-history-bytes",
                "123",
            ]);
            assert_eq!(before_mode, after_mode);
            before_mode.validate_command(&before).unwrap();
            after_mode.validate_command(&after).unwrap();
            assert_eq!(before.budget().max_history_bytes, Some(123));
            assert_eq!(after.budget().max_history_bytes, Some(123));
            assert_eq!(before.budget().native.adapter().max_records, 1_000_000);
            assert_eq!(after.budget().native.adapter().max_records, 1_000_000);
        }
    }
    #[test]
    fn unsupported_budgets_and_commands_refuse_before_repository_open() {
        refusal(
            &[
                "inspect",
                "missing-integration-repository",
                "workspace",
                "--max-history-bytes",
                "1",
            ],
            "--max-history-bytes requires --incremental or --dag",
        );
        for flag in [None, Some("--incremental"), Some("--dag")] {
            let mut arguments = Vec::new();
            arguments.extend(flag);
            arguments.extend([
                "inspect",
                "missing-integration-repository",
                "workspace",
                "--max-edited-decision-bytes",
                "1",
            ]);
            refusal(&arguments, "--max-edited-decision-bytes requires --edited");
            let mut arguments = Vec::new();
            arguments.extend(flag);
            arguments.extend([
                "impact",
                "missing-integration-repository",
                "workspace",
                "--dependents-of",
                "7",
            ]);
            refusal(&arguments, "impact requires --edited");
        }
    }
    #[test]
    fn sample_bounds_are_shared_without_changing_zero_count_inspection() {
        for flag in [None, Some("--incremental"), Some("--dag"), Some("--edited")] {
            for limit in ["0", "1000"] {
                let mut arguments = Vec::new();
                arguments.extend(flag);
                arguments.extend([
                    "inspect",
                    "missing-integration-repository",
                    "workspace",
                    "--limit",
                    limit,
                ]);
                let (command, mode) = selected(&arguments);
                mode.validate_command(&command).unwrap();
            }
            let mut arguments = Vec::new();
            arguments.extend(flag);
            arguments.extend([
                "inspect",
                "missing-integration-repository",
                "workspace",
                "--limit",
                "1001",
            ]);
            refusal(&arguments, "integration sample limit must not exceed 1000");
        }
        refusal(
            &[
                "--edited",
                "impact",
                "missing-integration-repository",
                "workspace",
                "--dependents-of",
                "7",
                "--limit",
                "1001",
            ],
            "impact sample limit must not exceed 1000",
        );
    }
    #[test]
    fn record_input_eligibility_is_checked_before_any_file_is_read() {
        let head = "01".repeat(32);
        let transaction = "02".repeat(16);
        for flag in [None, Some("--incremental"), Some("--dag")] {
            let mut arguments = Vec::new();
            arguments.extend(flag);
            arguments.extend([
                "resolve",
                "missing-integration-repository",
                "workspace",
                "--expected-head",
                &head,
                "--conflict",
                &head,
                "--transaction",
                &transaction,
                "--choice",
                "edited",
                "--record-key-json",
                "missing-key.json",
                "--raw-file",
                "missing-record.raw",
            ]);
            refusal(
                &arguments,
                "edited record inputs require --edited and --choice edited",
            );
        }
        refusal(
            &[
                "--edited",
                "resolve",
                "missing-integration-repository",
                "workspace",
                "--expected-head",
                &head,
                "--conflict",
                &head,
                "--transaction",
                &transaction,
                "--choice",
                "ours",
                "--record-key-json",
                "missing-key.json",
                "--raw-file",
                "missing-record.raw",
            ],
            "record inputs require --choice edited",
        );
    }
    #[test]
    fn parent_overrides_remain_available_only_for_explicit_merge_result_modes() {
        let head = "01".repeat(32);
        let transaction = "02".repeat(16);
        for flag in [None, Some("--incremental"), Some("--dag"), Some("--edited")] {
            let mut arguments = Vec::new();
            arguments.extend(flag);
            arguments.extend([
                "finalize",
                "missing-integration-repository",
                "workspace",
                "--expected-head",
                &head,
                "--transaction",
                &transaction,
                "--max-parent-objects",
                "1",
            ]);
            let (command, mode) = selected(&arguments);
            if matches!(mode, IntegrationMode::Dag | IntegrationMode::Edited) {
                mode.validate_command(&command).unwrap();
            } else {
                assert_eq!(
                    integration(command, mode).unwrap_err().to_string(),
                    "parent closure overrides require --dag finalize"
                );
            }
        }
    }
    #[test]
    fn actual_parser_keeps_mode_conflicts_and_parent_override_placement_rules() {
        for flags in [
            ["--incremental", "--dag"],
            ["--incremental", "--edited"],
            ["--dag", "--edited"],
        ] {
            let args = [
                "bimv",
                "bimopen",
                "integrate",
                flags[0],
                flags[1],
                "inspect",
                "missing-integration-repository",
                "workspace",
            ];
            assert!(crate::Cli::try_parse_from(args).is_err());
        }
        assert!(
            crate::Cli::try_parse_from([
                "bimv",
                "bimopen",
                "integrate",
                "--dag",
                "inspect",
                "missing-integration-repository",
                "workspace",
                "--max-parent-objects",
                "1"
            ])
            .is_err()
        );
    }
}
