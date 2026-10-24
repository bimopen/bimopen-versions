// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Local, unattributed versioning of exported native copies. The caller selects
//! the document lineage; the native codec does not supply a global project ID.
use clap::{Args, Subcommand, ValueEnum};
use gitb_bimopen::{
    AdapterLimits, NativeSnapshot, NativeState, RecordKey, native, repository, workflow,
};
use gitb_core::{ContentId, Repository, TransactionId};
use gitb_credentials::{Entropy, SystemEntropy};
use serde_json::{Value, json};
use std::path::PathBuf;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Subcommand)]
pub(crate) enum BimopenCommand {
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
    /// Write all archived rows, including the journal, to a new native file.
    Export {
        path: PathBuf,
        revision: ContentId,
        output: PathBuf,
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
fn integration(
    command: IntegrationCommand,
    incremental: bool,
    dag: bool,
    edited: bool,
) -> Result<Value> {
    if edited {
        return crate::bimopen_edited::run(command);
    }
    // Validate across the parsed group: a global flag may precede or follow
    // the nested subcommand and must have identical budget semantics.
    let budget = match &command {
        IntegrationCommand::Start { limits, .. }
        | IntegrationCommand::Inspect { limits, .. }
        | IntegrationCommand::Resolve { limits, .. }
        | IntegrationCommand::Finalize { limits, .. }
        | IntegrationCommand::Impact { limits, .. } => limits,
    };
    if budget.max_edited_decision_bytes.is_some() {
        return Err("--max-edited-decision-bytes requires --edited".into());
    }
    if !incremental && !dag && budget.max_history_bytes.is_some() {
        return Err("--max-history-bytes requires --incremental or --dag".into());
    }
    if let IntegrationCommand::Finalize { parent_closure, .. } = &command
        && parent_closure.supplied()
        && !dag
    {
        return Err("parent closure overrides require --dag finalize".into());
    }
    use workflow::incremental as delta;
    let profile = if dag {
        3
    } else if incremental {
        2
    } else {
        1
    };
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
            let receipt = if dag {
                workflow::dag::start_dag_integration(&repo, &request, limits.dag())?
            } else if incremental {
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
            if limit > 1000 {
                return Err("integration sample limit must not exceed 1000".into());
            }
            let repo = Repository::open(path)?;
            if dag {
                let mut report =
                    workflow::dag::inspect_dag_integration(&repo, &workspace, limits.dag())?;
                let conflicts = report.plan.conflicts.len();
                let resolutions = report.resolutions.len();
                report.plan.conflicts.truncate(limit);
                report.resolutions.truncate(limit);
                json!({"inspection":report,"conflict_count":conflicts,"resolution_count":resolutions,
                    "conflicts_truncated":conflicts>limit,"resolutions_truncated":resolutions>limit,
                    "integration_profile":profile})
            } else if incremental {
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
            record_key_json,
            raw_file,
            transaction,
            limits,
        } => {
            if record_key_json.is_some() || raw_file.is_some() {
                return Err("edited record inputs require --edited and --choice edited".into());
            }
            let mut repo = Repository::open(path)?;
            let choice = match choice {
                IntegrationChoice::Ours => gitb_bimopen::merge::ResolutionChoice::Ours,
                IntegrationChoice::Theirs => gitb_bimopen::merge::ResolutionChoice::Theirs,
                IntegrationChoice::Base => gitb_bimopen::merge::ResolutionChoice::Base,
                IntegrationChoice::Delete => gitb_bimopen::merge::ResolutionChoice::Delete,
                IntegrationChoice::Edited => return Err("--choice edited requires --edited".into()),
            };
            let request = workflow::ResolveIntegration {
                workspace: workspace.clone(),
                expected_head,
                conflict,
                choice,
                transaction,
            };
            let receipt = if dag {
                workflow::dag::resolve_dag_integration(&repo, &request, limits.dag())?
            } else if incremental {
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
            let receipt = if dag {
                workflow::dag::finalize_dag_integration(
                    &repo,
                    &request,
                    parent_closure.apply(limits.dag()),
                )?
            } else if incremental {
                delta::finalize_incremental_integration(&repo, &request, limits.incremental())?
            } else {
                workflow::finalize_integration(&mut repo, &request, limits.integration())?
            };
            json!({"integration":receipt,"attribution":"unattributed-draft",
                "validation":"native-envelope-only","integration_profile":profile})
        }
        IntegrationCommand::Impact { .. } => return Err("impact requires --edited".into()),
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
pub(crate) fn run(command: BimopenCommand) -> Result<Value> {
    Ok(match command {
        BimopenCommand::References { args } => crate::bimopen_references::run(args)?,
        BimopenCommand::Rebase { command } => crate::bimopen_rebase::run(command)?,
        BimopenCommand::Integrate {
            command,
            incremental,
            dag,
            edited,
        } => integration(command, incremental, dag, edited)?,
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
            let snapshot = native::read_exported_copy(source, limits)?;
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
                let mut graph_limits = gitb_core::revision_graph::GraphLimits::default();
                if let Some(cap) = max_graph_revisions {
                    graph_limits.max_revisions = cap;
                }
                let graph = match next {
                    Some(tip) => Some(repo.topological_log(&[tip], graph_limits)?),
                    None => None,
                };
                let ids = graph.as_ref().map(|r| r.value.as_slice()).unwrap_or(&[]);
                let mut versions = Vec::with_capacity(ids.len().min(limit));
                for id in ids.iter().take(limit) {
                    let metadata = repo.bounded_revision_envelope(*id)?;
                    versions.push(json!({"revision":id,"metadata":metadata,
                        "parents":metadata.parents()}));
                }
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
            serde_json::to_value(gitb_bimopen::diff(&before, &after, state, limits, limit)?)?
        }
        BimopenCommand::Export {
            path,
            revision,
            output,
            limits,
        } => {
            let limits = limits.adapter();
            let repo = Repository::open(path)?;
            let snapshot = repository::load_snapshot(&repo, revision, limits)?;
            native::write_new(&snapshot, output, limits)?;
            json!({"revision":revision,"records":record_totals(&snapshot),
                "native_codec":"bimopen-native-v2/adapter-v1","export_mode":"raw-rows-with-journal",
                "materialized_recovered_state":false})
        }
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
