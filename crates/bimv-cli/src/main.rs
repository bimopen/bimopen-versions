// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
mod bimopen;
mod bimopen_archive;
mod bimopen_edited;
mod bimopen_rebase;
mod bimopen_references;
mod credentials;
mod editor_service;
mod exchange;
mod import_records;
mod input;
mod inventory;
mod inventory_apply;
mod inventory_batch;
mod inventory_browse;
mod inventory_checkout;
mod inventory_export;
mod inventory_file;
mod inventory_merge;
mod inventory_pack;
mod inventory_prepare;
mod inventory_pull;
mod inventory_rename;
mod merge_base_cache;
mod opaque;
mod rebase;
mod revert;
mod review;
mod scene_backup;
mod scenes;
mod storage;
mod trust;
mod web;
mod workflow;
use bimv_core::{
    ActionId, DomainId,
    identity::{
        action::SignedAction,
        crypto::PublicKey,
        dossier::AuthorityDossier,
        policy::{SignedControlRecord, TrustAnchor},
    },
};
use bimv_core::{
    CommitRequest, ContentId, ElementId, MAX_BRANCH_PAGE_ROWS, MaintenanceLimits, ProjectId,
    Repository,
};
use clap::{Parser, Subcommand};
use serde_json::{Value, json};
use std::{fs::File, io::Read, path::PathBuf};

#[derive(Parser)]
#[command(
    name = "bimv",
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
    /// Serve a loopback project browser with local review comments.
    Web(web::WebArgs),
    /// Manage exact-revision scenes produced by a format host.
    Scene {
        #[command(subcommand)]
        command: scenes::SceneCommand,
    },
    /// Keep a local repository open for one editor over inherited pipes.
    ServeStdio(editor_service::ServiceArgs),
    /// Import a host's initial editable model records from a binary stream on stdin.
    ImportRecords(import_records::ImportArgs),
    /// Version exported BIMopen copies and compare exact native records.
    Bimopen {
        #[command(subcommand)]
        command: bimopen::BimopenCommand,
    },
    /// Version, compare and restore files as exact bytes.
    Opaque {
        #[command(subcommand)]
        command: opaque::OpaqueCommand,
    },
    /// Exchange complete offline history and stable, unattributed branch observations.
    Exchange {
        #[command(subcommand)]
        command: exchange::ExchangeCommand,
    },
    /// Inspect, back up and restore native project inventories.
    Inventory {
        #[command(subcommand)]
        command: inventory::InventoryCommand,
    },
    /// Inspect experimental project inventory packs.
    InventoryPack {
        #[command(subcommand)]
        command: inventory_pack::InventoryPackCommand,
    },
    /// Guarded generic local rebase scripting; no native BIM semantic replay.
    Rebase {
        #[command(subcommand)]
        command: rebase::RebaseCommand,
    },
    /// Undo a revision with a new local commit while preserving later work.
    Revert {
        #[command(subcommand)]
        command: revert::RevertCommand,
    },
    /// Record and inspect local review proposals and their discussion history.
    Review {
        #[command(subcommand)]
        command: review::ReviewCommand,
    },
    /// Use the explicit W-01 workflow for contract-managed structured models.
    Workflow {
        #[command(subcommand)]
        command: workflow::WorkflowCommand,
    },
    /// Diagnose native storage without opening a mutable database.
    Storage {
        #[command(subcommand)]
        command: storage::StorageCommand,
    },
    /// Independently confirmed roots and account-local policy floors.
    Trust {
        #[command(subcommand)]
        command: trust::TrustCommand,
    },
    /// Local protected software keys and public enrollment/signing artifacts.
    Credentials {
        #[command(subcommand)]
        command: credentials::CredentialCommand,
    },
    /// Atomically activate proof-based credentials for every current domain.
    EnableCredentialLifecycle {
        path: PathBuf,
        #[arg(long)]
        trust_store: PathBuf,
        #[arg(long)]
        project: ProjectId,
        #[arg(long)]
        activations: PathBuf,
    },
    /// Register a new profile-4 authority with a confirmed signed activation.
    RegisterLifecycleAuthority {
        path: PathBuf,
        #[command(flatten)]
        authority: AuthorityArgs,
        #[arg(long)]
        activation: PathBuf,
    },
    /// Atomically add signed-edit storage and explicit identities for every branch.
    EnableSignedRealization {
        path: PathBuf,
        #[arg(long)]
        project: ProjectId,
        #[arg(long)]
        bindings: PathBuf,
    },
    /// Create a new local branch with an explicit stable identity and authority domain.
    BranchWithIdentity {
        path: PathBuf,
        #[arg(long)]
        project: ProjectId,
        #[arg(long)]
        binding: PathBuf,
        #[arg(long)]
        from: Option<ContentId>,
    },
    /// Atomically apply exact signed opaque-edit intent under the known local policy.
    RealizeEdit {
        path: PathBuf,
        #[command(flatten)]
        authority: AuthorityArgs,
        #[arg(long)]
        remembered_policy: Option<ContentId>,
        #[arg(long)]
        expected_policy: ContentId,
        #[arg(long)]
        edit: PathBuf,
    },
    /// Derive exact opaque-edit intent from bounded, complete declared preimages.
    InspectEdit { package: PathBuf },
    /// Atomically upgrade a draft repository to retain authority evidence.
    EnableJournal { path: PathBuf },
    /// Register a public declaration using an independently pinned project and root.
    RegisterAuthority {
        path: PathBuf,
        #[command(flatten)]
        authority: AuthorityArgs,
    },
    /// Append an exactly confirmed signed permission control.
    AppendControl {
        path: PathBuf,
        #[command(flatten)]
        authority: AuthorityArgs,
        #[arg(long)]
        expected_policy: ContentId,
        #[arg(long)]
        remembered_policy: Option<ContentId>,
        #[arg(long)]
        record: PathBuf,
    },
    /// Retain historically valid signed intent as a durable proposal.
    RetainAction {
        path: PathBuf,
        #[command(flatten)]
        authority: AuthorityArgs,
        #[arg(long)]
        remembered_policy: Option<ContentId>,
        #[arg(long)]
        action: PathBuf,
    },
    /// Atomically retain a bounded batch of historically valid signed proposals.
    RetainActions {
        path: PathBuf,
        #[command(flatten)]
        authority: AuthorityArgs,
        #[arg(long)]
        remembered_policy: Option<ContentId>,
        #[arg(long)]
        actions: PathBuf,
    },
    /// Read retained evidence without asserting a trusted identity or freshness.
    RetainedAction {
        path: PathBuf,
        #[arg(long)]
        domain: DomainId,
        #[arg(long)]
        action: ActionId,
    },
    /// Verify public action evidence against an independently trusted root.
    InspectAction {
        dossier: PathBuf,
        #[command(flatten)]
        authority: AuthorityArgs,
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
        #[command(flatten)]
        cpu: CpuArgs,
    },
    /// List a bounded page of local branch names and heads.
    Branches {
        path: PathBuf,
        #[arg(long)]
        after: Option<String>,
        #[arg(long, default_value_t = 50, value_parser = clap::value_parser!(u16).range(1..=i64::from(MAX_BRANCH_PAGE_ROWS)))]
        limit: u16,
    },
    /// Create a local branch without copying model contents.
    Branch {
        path: PathBuf,
        name: String,
        #[arg(long)]
        from: Option<ContentId>,
    },
    /// Remove a LocalDraft branch name after an exact-head check; retain its history.
    BranchDelete {
        path: PathBuf,
        name: String,
        #[arg(
            long,
            required_unless_present = "expected_empty",
            conflicts_with = "expected_empty"
        )]
        expected_head: Option<ContentId>,
        /// Assert that the branch exists and is empty.
        #[arg(long)]
        expected_empty: bool,
        /// Require the source head to be reachable from this working branch.
        #[arg(long, requires = "expected_head")]
        merged_into: Option<String>,
    },
    /// Inspect revision metadata.
    Revision {
        path: PathBuf,
        revision: ContentId,
        /// Read either revision codec and display every retained parent.
        #[arg(long)]
        dag: bool,
    },
    /// Count revisions unique to either of two saved tips and common to both.
    HistoryDistance {
        path: PathBuf,
        left: ContentId,
        right: ContentId,
    },
    /// List maximal common ancestors for two exact revisions.
    MergeBases {
        path: PathBuf,
        left: ContentId,
        right: ContentId,
        /// Exclusive candidate ID cursor.
        #[arg(long)]
        after: Option<ContentId>,
        #[arg(long, default_value_t = bimv_core::revision_graph::MAX_MERGE_BASE_PAGE)]
        limit: u16,
    },
    /// Read exact object bytes at a historical revision.
    Get {
        path: PathBuf,
        revision: ContentId,
        element: ElementId,
    },
    /// Verify stored draft content, receipts, and public authority evidence.
    Verify {
        path: PathBuf,
        /// Inspect only one exact LocalDraft revision and its ancestry.
        #[arg(long)]
        revision: Option<ContentId>,
        #[command(flatten)]
        limits: MaintenanceArgs,
    },
    /// Export a pinned full-history snapshot to a new backup file.
    Backup {
        path: PathBuf,
        output: PathBuf,
        /// Create a directory with the history backup and its archived scenes.
        #[arg(long)]
        include_scenes: bool,
        #[command(flatten)]
        limits: MaintenanceArgs,
    },
    /// Verify and restore a backup into a new directory.
    Restore {
        backup: PathBuf,
        destination: PathBuf,
        #[arg(long)]
        expected_snapshot: Option<ContentId>,
        /// Independently expected index digest for a backup with scenes.
        #[arg(long)]
        expected_scene_index: Option<ContentId>,
        #[command(flatten)]
        limits: MaintenanceArgs,
    },
}
#[derive(clap::Args)]
pub(crate) struct AuthorityArgs {
    /// Independent account-local store selected by this host, outside the repository.
    #[arg(long)]
    trust_store: PathBuf,
    #[arg(long)]
    project: ProjectId,
    #[arg(long)]
    domain: DomainId,
    #[arg(long)]
    trusted_root: PublicKey,
}
impl AuthorityArgs {
    fn anchor(&self, repo: &Repository) -> Result<TrustAnchor, Box<dyn std::error::Error>> {
        if self.project != repo.project() {
            return Err("repository does not match the independently expected project".into());
        }
        Ok(TrustAnchor::new(
            self.project,
            self.domain,
            self.trusted_root,
        ))
    }
}
fn public_json<T: serde::de::DeserializeOwned>(
    path: PathBuf,
    max: u64,
) -> Result<T, Box<dyn std::error::Error>> {
    let mut bytes = Vec::new();
    File::open(path)?.take(max + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max {
        return Err("public evidence input exceeds its byte limit".into());
    }
    Ok(serde_json::from_slice(&bytes)?)
}
fn parse_cpu_execution(value: &str) -> Result<bimv_core::CpuExecution, String> {
    if value == "auto" {
        return Ok(bimv_core::CpuExecution::automatic());
    }
    value
        .parse::<usize>()
        .map_err(|_| "hash workers must be auto or an integer from 1 to 32".to_owned())
        .and_then(|workers| {
            bimv_core::CpuExecution::bounded(workers).map_err(|error| error.to_string())
        })
}
#[derive(clap::Args)]
struct CpuArgs {
    /// Independent value-hash workers: auto or 1..32; small batches stay serial.
    #[arg(long, default_value = "1", value_parser = parse_cpu_execution)]
    hash_workers: bimv_core::CpuExecution,
}
impl CpuArgs {
    fn configure(&self, repository: &mut Repository) {
        repository.set_cpu_execution(self.hash_workers);
    }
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
    /// Bound all retained revision parent edges, including merge parents.
    #[arg(long, default_value_t = 16_000_000)]
    max_revision_edges: u64,
    #[arg(long, default_value_t = 16_u64 * 1024 * 1024 + 4)]
    max_object_bytes: u64,
    #[arg(long, default_value_t = 16_u64 * 1024 * 1024 + 128)]
    max_resource_bytes: u64,
    #[arg(long, default_value_t = 32_u64 * 1024 * 1024)]
    max_descriptor_bytes: u64,
    /// Bound key and canonical content bytes in one verification replay overlay.
    #[arg(long, default_value_t = 64_u64 * 1024 * 1024)]
    max_scratch_bytes: u64,
    /// Set the cache capacity for the disposable verification summary index (MiB).
    #[arg(long, default_value_t = MaintenanceLimits::MIN_VERIFICATION_CACHE_MIB,
        value_parser = clap::value_parser!(u16).range(
            i64::from(MaintenanceLimits::MIN_VERIFICATION_CACHE_MIB)
                ..=i64::from(MaintenanceLimits::MAX_VERIFICATION_CACHE_MIB)
        ))]
    verification_cache_mib: u16,
    /// Bound additional shape-node reads across the complete signed-history replay.
    #[arg(long, default_value_t = bimv_core::tree::DEFAULT_MAX_SHAPE_READS)]
    max_shape_reads: usize,
    #[arg(long, default_value_t = 100_000)]
    max_pending_work: usize,
    #[arg(long, default_value_t = 600)]
    max_seconds: u64,
    /// Bound immutable fetch attempts across the complete typed event audit.
    #[arg(long, default_value_t = bimv_core::RebaseAuditLimits::default().max_immutable_fetches)]
    max_rebase_immutable_fetches: u64,
    #[arg(long, default_value_t = bimv_core::RebaseAuditLimits::default().max_immutable_bytes)]
    max_rebase_immutable_bytes: u64,
    #[arg(long, default_value_t = bimv_core::RebaseAuditLimits::default().max_workspace_revisions)]
    max_rebase_workspace_revisions: u64,
    #[arg(long, default_value_t = bimv_core::RebaseAuditLimits::default().max_row_work)]
    max_rebase_row_work: u64,
    #[arg(long, default_value_t = bimv_core::RebaseAuditLimits::default().max_delta_work)]
    max_rebase_delta_work: u64,
    #[arg(long, default_value_t = bimv_core::RebaseAuditLimits::default().max_model_edges)]
    max_rebase_model_edges: u64,
    /// Logical typed-audit scratch peak, separate from model replay scratch and RSS.
    #[arg(long, default_value_t = bimv_core::RebaseAuditLimits::default().max_scratch_bytes)]
    max_rebase_scratch_bytes: u64,
    #[arg(long, default_value_t = bimv_core::RebaseAuditLimits::default().max_decision_bytes)]
    max_rebase_decision_bytes: u64,
    /// Cooperative typed-audit deadline measured from the whole maintenance start.
    #[arg(long, default_value_t = bimv_core::RebaseAuditLimits::default().max_duration.as_secs())]
    max_rebase_seconds: u64,
}
impl MaintenanceArgs {
    fn limits(&self) -> MaintenanceLimits {
        MaintenanceLimits {
            max_bytes: self.max_bytes,
            max_objects: self.max_objects,
            max_branches: self.max_branches,
            max_transactions: self.max_transactions,
            max_revision_edges: self.max_revision_edges,
            max_object_bytes: self.max_object_bytes,
            max_resource_bytes: self.max_resource_bytes,
            max_descriptor_bytes: self.max_descriptor_bytes,
            max_scratch_bytes: self.max_scratch_bytes,
            verification_cache_mib: self.verification_cache_mib,
            max_shape_reads: self.max_shape_reads,
            max_pending_work: self.max_pending_work,
            max_duration: std::time::Duration::from_secs(self.max_seconds),
            rebase_audit: bimv_core::RebaseAuditLimits {
                max_immutable_fetches: self.max_rebase_immutable_fetches,
                max_immutable_bytes: self.max_rebase_immutable_bytes,
                max_workspace_revisions: self.max_rebase_workspace_revisions,
                max_row_work: self.max_rebase_row_work,
                max_delta_work: self.max_rebase_delta_work,
                max_model_edges: self.max_rebase_model_edges,
                max_scratch_bytes: self.max_rebase_scratch_bytes,
                max_decision_bytes: self.max_rebase_decision_bytes,
                max_duration: std::time::Duration::from_secs(self.max_rebase_seconds),
            },
        }
    }
}
fn run(cli: Cli) -> Result<Value, Box<dyn std::error::Error>> {
    Ok(match cli.command {
        Command::ServeStdio(args) => {
            editor_service::run(args)?;
            Value::Null
        }
        Command::Web(args) => {
            web::run(args)?;
            Value::Null
        }
        Command::Scene { command } => scenes::run(command)?,
        Command::ImportRecords(args) => import_records::run(args)?,
        Command::Bimopen { command } => bimopen::run(command)?,
        Command::Opaque { command } => opaque::run(command)?,
        Command::Exchange { command } => exchange::run(command)?,
        Command::Inventory { command } => inventory::run(command)?,
        Command::InventoryPack { command } => inventory_pack::run(command)?,
        Command::Revert { command } => revert::run(command)?,
        Command::Review { command } => review::run(command)?,
        Command::Rebase { command } => rebase::run(command)?,
        Command::Workflow { command } => workflow::run(command)?,
        Command::Storage { command } => storage::run(command)?,
        Command::Credentials { command } => credentials::run(command)?,
        Command::Trust { command } => trust::run(command)?,
        Command::EnableCredentialLifecycle {
            path,
            trust_store,
            project,
            activations,
        } => {
            let activations: Vec<SignedControlRecord> = public_json(activations, 16 << 20)?;
            let store = trust::independent_store(&trust_store, &path)?;
            let repository = Repository::open(path)?;
            if repository.project() != project {
                return Err("repository does not match the independently expected project".into());
            }
            let receipt = bimv_trust::repository::enable_credential_lifecycle(
                &store,
                &repository,
                &activations,
            )?;
            json!({"profile":"bimv-credential-lifecycle-v4","receipt":receipt,"shared_admission":false})
        }
        Command::RegisterLifecycleAuthority {
            path,
            authority,
            activation,
        } => {
            let activation: SignedControlRecord = public_json(activation, 16 << 10)?;
            let store = trust::independent_store(&authority.trust_store, &path)?;
            let repository = Repository::open(path)?;
            let anchor = authority.anchor(&repository)?;
            let head = activation.id()?;
            let receipt = bimv_trust::repository::register_lifecycle_authority(
                &store,
                &repository,
                &anchor,
                activation,
            )?;
            json!({"declared_policy":head,"receipt":receipt,"shared_admission":false})
        }
        Command::Capabilities => json!({
            "profile": "bimv-local-draft-v1",
            "local_scenes":{"attach":true,"status":true,"export":true,"editor_inbox":true,"editor_scene_package_intake":true,"max_scene_bytes":scenes::MAX_FILE_BYTES,"max_preview_scene_bytes":scenes::MAX_PREVIEW_BYTES,"portable_backup":true,"portable_selection":true},
            "local_web_ui":{"editor_preview":true,"read_only":true,"loopback_only":true,"shared_sync":false,"revision_history":true,"local_reviews":true},
            "editor_stdio":{"protocol_version":1,"local_draft_only":true,"initial_record_stream_version":1,"record_batches":true,"delta_offers":true,"cached_delta_intake":true,"cached_delta_pages":true,"structured_integration":true,"integration_workspace_pages":true,"local_branch_integration":true,"integration_preview":true,"revision_history":true,"revision_declarations":true,"record_history":true,"background_comparison":true,"guarded_overlay_comparison":true,"revision_value_pages":true,"branch_pages":true,"received_branch_pages":true,"branch_creation":true,"branch_deletion":true,"revert":true,"shared_admission":false},
            "implemented": ["atomic-local-drafts", "immutable-revisions", "incremental-model-roots", "historical-point-reads", "local-branches", "idempotent-retry", "integrity-inspection", "snapshot-backup", "staged-restore", "signed-action-inspection", "persistent-authority-journal", "retained-signed-proposals", "atomic-signed-local-edits", "deduplicated-edit-resources", "proof-based-credential-lifecycle", "protected-software-key-provider", "public-enrollment-transfer", "independent-host-root-pins", "durable-policy-floors", "recoverable-policy-coordination", "bimopen-native-v2-local-archives", "bimopen-exact-record-diff", "bimopen-persistent-local-integration", "bimopen-bounded-incremental-integration", "local-multiple-parent-merge-dag", "offline-history-exchange", "stable-branch-advertisements", "guarded-generic-linear-source-rebase", "local-rebase-cancellation", "bounded-parallel-blob-hashing", "bimopen-clean-native-record-rebase", "bimopen-recognized-reference-inspection", "bimopen-edited-record-solutions", "bimopen-candidate-reference-impact"],
            "repository_profiles":["bimv-local-draft-v1","bimv-authority-journal-v2","bimv-signed-realization-v3","bimv-credential-lifecycle-v4","bimv-local-draft-dag-v5","bimv-authority-journal-dag-v5","bimv-signed-realization-dag-v5","bimv-credential-lifecycle-dag-v5","bimv-local-draft-dag-ref-events-v6","bimv-authority-journal-dag-ref-events-v6","bimv-signed-realization-dag-ref-events-v6","bimv-credential-lifecycle-dag-ref-events-v6"],
            "bimopen_adapter":{"native_version":2,"adapter_version":1,"local_draft_import":true,"raw_journal_preserved":true,"native_2027_record_archive":true,"native_2027_record_diff":true,"selected_state_export":true,"recovered_upsert_placement_required":true,"persistent_integration_workspaces":true,"integration_profile":1,"incremental_integration_profile":2,"dag_integration_profile":3,"edited_integration_profile":4,"edited_rebase_adapter_profile":2,"edited_record_choices":true,"recognized_reference_impact":true,"bounded_delta_integration":true,"structural_integration":true,"recognized_reference_inspection":true,"complete_reference_coverage":false,"qualified_model_validation":false,"semantic_merge":false,"global_lineage_identity":false},
            "offline_exchange":{"local_draft_only":true,"stable_advertisements":true,"model_head_updates":false,"authenticated_origins":false,"automatic_initialization":false,
                                "incremental_local_pull":{"selected_native_closure":true,"reference_event_sources":false},
                                "portable_delta":{"explicit_base":true,"reference_event_sources":false}},
            "ssh_transfer":{"stream_version":1,"pinned_manifest":true,"resumable":true,"requires_openssh":true,"on_demand_branch_delta":true,"verified_branch_sync":true,"foreground_branch_watch":true,"watch_session_reuse":true,"watch_retire_completed":true,"complete_replica_bootstrap":true,"automatic_import":false,"authenticated_origins":false},
            "revert":{"local_draft_only":true,"merge_mainline":true,"semantically_validated":false},
            "review":{"local_draft_proposals":true,"immutable_comments":true,"signed_comments":true,"signed_comment_transfer":true,"close_and_supersede":true,"local_signed_approval_evidence":true,"signed_publication_evidence":true,"approved_publication":false},
            "opaque_files":{"exact_file_bytes":true,"binary_diff":true,"semantic_merge":false,"max_save_file_bytes":opaque::MAX_SAVE_BYTES},
            "local_merge_dag":{"explicit_upgrade":true,"revision_kind":3,"revision_profile":2,"maximum_parents":8,"signed_merge":false,"preserve_merges_rebase":false,"parallel_graph_traversal":false},
            "reference_events":{"explicit_dag_prerequisite":true,"explicit_upgrade":true,"all_base_roles_retain_history":true,"fresh_publication_local_draft_only":true,"exchange_profile":3,"received_events_executed":false},
            "local_controlled_rebase":{"generic_linear_source":true,"cli":true,"cancellation":true,"preserve_merges":false,"native_replay":true,"native_record_replay":true,"qualified_native_semantics":false,"signed_reapplication":false,"parallel_value_hashing":true,"parallel_audit":false},
            "structured_workflow":{"schema_version":bimv_core::workflow::SCHEMA_VERSION,"cli":true,"start_from_revisions":true,"preview":true,"local_draft_only":true,"legacy_projection":false,"semantic_validation":false},
            "local_cpu_execution":{"independent_blob_hashes":true,"opt_in":true,"default_serial":true,"maximum_participants":32,"automatic_cap":8,"maximum_batch_changes":4096,"minimum_batch_bytes":1048576,"parallel_native_writers":false,"parallel_full_verification":false,"network_jobs":false},
            "signed_model_application":true,"journal_content_closure":false,
            "verified_user_identity": false, "shared_admission": false, "production_qualified": false,
        }),
        Command::EnableSignedRealization {
            path,
            project,
            bindings,
        } => {
            let bindings: Vec<bimv_core::BranchBinding> = public_json(bindings, 32 << 20)?;
            let repo = Repository::open(path)?;
            if repo.project() != project {
                return Err("repository does not match the independently expected project".into());
            }
            repo.enable_signed_realization(&bindings)?;
            json!({"profile":"bimv-signed-realization-v3","shared_admission":false})
        }
        Command::BranchWithIdentity {
            path,
            project,
            binding,
            from,
        } => {
            let binding: bimv_core::BranchBinding = public_json(binding, 4096)?;
            let repo = Repository::open(path)?;
            if repo.project() != project {
                return Err("repository does not match the independently expected project".into());
            }
            repo.create_branch_with_identity(binding, from)?;
            json!({"created":true,"shared_admission":false})
        }
        Command::RealizeEdit {
            path,
            authority,
            remembered_policy,
            expected_policy,
            edit,
        } => {
            let request: bimv_core::SignedEditRequest = public_json(edit, 128 << 20)?;
            let store = trust::independent_store(&authority.trust_store, &path)?;
            let repo = Repository::open(path)?;
            let anchor = authority.anchor(&repo)?;
            serde_json::to_value(bimv_trust::repository::realize_edit(
                &store,
                &repo,
                bimv_core::RealizationContext {
                    anchor: &anchor,
                    remembered_policy,
                    expected_policy,
                },
                &request,
            )?)?
        }
        Command::InspectEdit { package } => {
            let package: bimv_core::edit::EditPackage = public_json(package, 32 << 20)?;
            json!({"profile":"opaque-local-edit-v1","package":package.content_id(bimv_core::Limits::default())?,
                "intent":package.edit_intent(bimv_core::Limits::default())?,"model_applied":false,"semantic_dependencies_inferred":false})
        }
        Command::EnableJournal { path } => {
            let repo = Repository::open(path)?;
            repo.enable_authority_journal()?;
            json!({"profile":"bimv-authority-journal-v2","shared_admission":false})
        }
        Command::RegisterAuthority { path, authority } => {
            let store = trust::independent_store(&authority.trust_store, &path)?;
            let repo = Repository::open(path)?;
            let anchor = authority.anchor(&repo)?;
            let receipt = bimv_trust::repository::register_authority(&store, &repo, &anchor)?;
            let current = (|| -> Result<ContentId, Box<dyn std::error::Error>> {
                let guard = store.guard()?;
                trust::check_root(&authority, &guard)?;
                let pin = guard.pin(authority.project, authority.domain)?;
                let advance = repo.authority_checkpoint_advance(&pin, &[])?;
                Ok(guard.advance(&advance)?.checkpoint().head)
            })();
            let head = current.map_err(|error| bimv_trust::repository::CoordinatedError {
                operation: Some(receipt.id),
                repository_error_code: error
                    .downcast_ref::<bimv_core::Error>()
                    .map(bimv_core::Error::code),
                repository_write: bimv_trust::repository::RepositoryWriteStatus::ReturnedSuccess,
                pending_recovery: false,
                retained_result: serde_json::to_value(&receipt).ok(),
                message: format!(
                    "authority registration completed; current policy observation failed: {error}"
                ),
            })?;
            json!({"declared_policy":head,"receipt":receipt,"shared_admission":false})
        }
        Command::AppendControl {
            path,
            authority,
            expected_policy,
            remembered_policy,
            record,
        } => {
            let record: SignedControlRecord = public_json(record, 16 << 10)?;
            let head = record.id()?;
            let store = trust::independent_store(&authority.trust_store, &path)?;
            let repo = Repository::open(path)?;
            let receipt = bimv_trust::repository::append_control(
                &store,
                &repo,
                &authority.anchor(&repo)?,
                remembered_policy,
                expected_policy,
                record,
            )?;
            json!({"retained_control":head,"receipt":receipt,"shared_admission":false})
        }
        Command::RetainAction {
            path,
            authority,
            remembered_policy,
            action,
        } => {
            let action: SignedAction = public_json(action, 16 << 20)?;
            let store = trust::independent_store(&authority.trust_store, &path)?;
            let repo = Repository::open(path)?;
            serde_json::to_value(bimv_trust::repository::retain_action(
                &store,
                &repo,
                &authority.anchor(&repo)?,
                remembered_policy,
                action,
            )?)?
        }
        Command::RetainActions {
            path,
            authority,
            remembered_policy,
            actions,
        } => {
            let actions: Vec<SignedAction> = public_json(actions, 16 << 20)?;
            let store = trust::independent_store(&authority.trust_store, &path)?;
            let repo = Repository::open(path)?;
            serde_json::to_value(bimv_trust::repository::retain_actions(
                &store,
                &repo,
                &authority.anchor(&repo)?,
                remembered_policy,
                &actions,
            )?)?
        }
        Command::RetainedAction {
            path,
            domain,
            action,
        } => {
            let repo = Repository::open(path)?;
            json!({"evidence":repo.retained_action(domain,action)?,"interpretation":"stored-evidence-only","shared_admission":false})
        }
        Command::InspectAction {
            dossier,
            authority,
            remembered_policy,
        } => {
            let store = bimv_trust::TrustStore::open_existing(&authority.trust_store)?;
            let guard = store.guard()?;
            trust::check_root(&authority, &guard)?;
            let dossier: AuthorityDossier = public_json(dossier, 16 << 20)?;
            let pin = guard.pin(authority.project, authority.domain)?;
            let mut floors = vec![pin.checkpoint().head];
            if let Some(extra) = remembered_policy {
                floors.push(extra);
            }
            // Keep verified policy learning independent from action validity.
            let verified = dossier.verify_policy(pin.anchor(), &floors)?;
            trust::observe_policy(&guard, &authority, verified.policy(), remembered_policy)?;
            let evaluation = verified.evaluate_action(&dossier.action)?;
            json!({"evaluation":evaluation,"freshness_scope":"presented-policy-only","independent_policy_floor_enforced":true,"shared_admission":false})
        }
        Command::Verify {
            path,
            revision,
            limits,
        } => {
            let repository = Repository::open(path)?;
            let limits = limits.limits();
            if let Some(revision) = revision {
                json!({
                    "scope": "revision_closure",
                    "revision": revision,
                    "verification": repository.verify_revision(revision, limits)?,
                    "semantically_validated": false,
                    "shared_admission": false,
                })
            } else {
                serde_json::to_value(repository.verify(limits)?)?
            }
        }
        Command::Backup {
            path,
            output,
            include_scenes,
            limits,
        } => {
            if include_scenes {
                serde_json::to_value(scene_backup::export(&path, &output, limits.limits())?)?
            } else {
                serde_json::to_value(
                    Repository::open(path)?.export_backup(output, limits.limits())?,
                )?
            }
        }
        Command::Restore {
            backup,
            destination,
            expected_snapshot,
            expected_scene_index,
            limits,
        } => {
            if std::fs::symlink_metadata(&backup)?.is_dir() {
                serde_json::to_value(scene_backup::restore(
                    &backup,
                    &destination,
                    expected_snapshot,
                    expected_scene_index,
                    limits.limits(),
                )?)?
            } else {
                if expected_scene_index.is_some() {
                    return Err(bimv_core::Error::Invalid(
                        "an expected scene index requires a backup with scenes".into(),
                    )
                    .into());
                }
                let (_repository, report) = Repository::restore_backup(
                    backup,
                    destination,
                    expected_snapshot,
                    limits.limits(),
                )?;
                serde_json::to_value(report)?
            }
        }
        Command::Init { path, project } => {
            let repo = Repository::create(path, project)?;
            json!({"project": repo.project(), "branch":"main", "head":null})
        }
        Command::Head { path, branch } => {
            json!({"branch": branch, "head": Repository::open(path)?.head(&branch)?})
        }
        Command::Commit { path, request, cpu } => {
            let mut bytes = Vec::new();
            File::open(request)?
                .take((32 << 20) + 1)
                .read_to_end(&mut bytes)?;
            if bytes.len() > 32 << 20 {
                return Err("request file exceeds 32 MiB".into());
            }
            let request: CommitRequest = serde_json::from_slice(&bytes)?;
            let mut repository = Repository::open(path)?;
            cpu.configure(&mut repository);
            serde_json::to_value(repository.commit(&request)?)?
        }
        Command::Branches { path, after, limit } => {
            serde_json::to_value(Repository::open(path)?.branch_page(after.as_deref(), limit)?)?
        }
        Command::Branch { path, name, from } => {
            Repository::open(path)?.create_branch(&name, from)?;
            json!({"branch":name,"head":from})
        }
        Command::BranchDelete {
            path,
            name,
            expected_head,
            expected_empty,
            merged_into,
        } => {
            let repo = Repository::open(path)?;
            let mut result = json!({"branch":name,"deleted":true,"history_retained":true,"objects_deleted":false});
            if let Some(target) = merged_into {
                let expected = expected_head.ok_or("--expected-head is required")?;
                let target_head = repo.head(&target)?.ok_or("merge target branch is empty")?;
                let report = repo.delete_merged_branch(
                    &name,
                    expected,
                    &target,
                    target_head,
                    Default::default(),
                )?;
                result["merged_into"] =
                    json!({"branch":target,"head":target_head,"graph_report":report});
            } else {
                let expected = if expected_empty {
                    None
                } else {
                    Some(expected_head.ok_or("--expected-head is required")?)
                };
                repo.delete_branch(&name, expected)?;
            }
            result
        }
        Command::Revision {
            path,
            revision,
            dag,
        } => {
            let repository = Repository::open(path)?;
            if dag {
                let envelope = repository.bounded_revision_envelope(revision)?;
                json!({"revision":revision,"kind":envelope.kind(),
                    "parents":envelope.parents(),"metadata":envelope})
            } else {
                serde_json::to_value(repository.revision(revision)?)?
            }
        }
        Command::HistoryDistance { path, left, right } => {
            let repo = Repository::open(path)?;
            let result = repo.revision_distance(left, right, Default::default())?;
            json!({"left":left,"right":right,"distance":result.value,"graph_report":result.report})
        }
        Command::MergeBases {
            path,
            left,
            right,
            after,
            limit,
        } => {
            let repo = Repository::open(path)?;
            serde_json::to_value(repo.merge_base_page(
                left,
                right,
                after,
                limit,
                Default::default(),
            )?)?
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
    let owns_stdout = matches!(&cli.command, Command::ServeStdio(_))
        || matches!(
            &cli.command,
            Command::Inventory {
                command: inventory::InventoryCommand::Watch(_)
            }
        )
        || matches!(&cli.command, Command::Inventory {command: inventory::InventoryCommand::Log(args)} if args.stream)
        || matches!(&cli.command, Command::Inventory {command: inventory::InventoryCommand::Diff(args)} if args.stream)
        || matches!(&cli.command, Command::Exchange { command } if exchange::owns_stdout(command));
    match run(cli) {
        Ok(result) => {
            if !owns_stdout {
                println!("{}", json!({"api_version":1,"ok":true,"result":result}));
            }
            std::process::ExitCode::SUCCESS
        }
        Err(error) => {
            let mut response = json!({"api_version":1,"ok":false,"error":error.to_string()});
            if let Some(code) = storage::error_code(error.as_ref()) {
                response["code"] = json!(code);
                if code == "storage_uncertain" {
                    response["recovery_required"] = json!(true);
                }
            } else if exchange::is_ssh_interruption(error.as_ref()) {
                response["code"] = json!("ssh_interrupted");
            } else if let Some(native) = error.downcast_ref::<bimv_core::Error>() {
                response["code"] = json!(native.code());
            }
            if let Some(coordination) =
                error.downcast_ref::<bimv_trust::repository::CoordinatedError>()
            {
                if response.get("code").is_none()
                    && let Some(code) = coordination.repository_error_code
                    && code != "storage_uncertain"
                {
                    response["code"] = json!(code);
                }
                response["coordination"] = serde_json::to_value(coordination)
                    .expect("public coordinated-error serialization cannot fail");
            }
            eprintln!("{response}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod maintenance_tests {
    use super::*;
    use clap::Parser;

    const FLAGS: [&str; 9] = [
        "--max-rebase-immutable-fetches",
        "--max-rebase-immutable-bytes",
        "--max-rebase-workspace-revisions",
        "--max-rebase-row-work",
        "--max-rebase-delta-work",
        "--max-rebase-model-edges",
        "--max-rebase-scratch-bytes",
        "--max-rebase-decision-bytes",
        "--max-rebase-seconds",
    ];
    fn fields(limits: bimv_core::RebaseAuditLimits) -> [u64; 9] {
        [
            limits.max_immutable_fetches,
            limits.max_immutable_bytes,
            limits.max_workspace_revisions,
            limits.max_row_work,
            limits.max_delta_work,
            limits.max_model_edges,
            limits.max_scratch_bytes,
            limits.max_decision_bytes,
            limits.max_duration.as_secs(),
        ]
    }
    fn limits(args: Vec<&str>) -> MaintenanceLimits {
        let cli = Cli::try_parse_from(args).unwrap();
        let Command::Verify { limits, .. } = cli.command else {
            panic!("maintenance command")
        };
        limits.limits()
    }
    #[test]
    fn typed_maintenance_defaults_and_all_overrides_preserve_other_caps() {
        let defaults = limits(vec!["bimv", "verify", "unused"]);
        assert_eq!(
            fields(defaults.rebase_audit),
            fields(bimv_core::RebaseAuditLimits::default())
        );
        let mut args = vec!["bimv", "verify", "unused"];
        let values = ["1", "2", "3", "4", "5", "6", "7", "8", "9"];
        for (flag, value) in FLAGS.into_iter().zip(values) {
            args.extend([flag, value]);
        }
        let configured = limits(args);
        assert_eq!(fields(configured.rebase_audit), [1, 2, 3, 4, 5, 6, 7, 8, 9]);
        assert_eq!(configured.max_duration, defaults.max_duration);
        assert_eq!(configured.max_bytes, defaults.max_bytes);
        assert_eq!(configured.max_objects, defaults.max_objects);
        assert_eq!(configured.max_transactions, defaults.max_transactions);
        assert_eq!(configured.max_scratch_bytes, defaults.max_scratch_bytes);
        assert_eq!(configured.max_shape_reads, defaults.max_shape_reads);
    }
    #[test]
    fn typed_maintenance_unsigned_boundaries_and_nested_storage_flags_are_exact() {
        for (index, flag) in FLAGS.into_iter().enumerate() {
            for value in ["0", "18446744073709551615"] {
                assert_eq!(
                    fields(limits(vec!["bimv", "verify", "unused", flag, value]).rebase_audit)
                        [index],
                    value.parse::<u64>().unwrap()
                );
            }
            for value in ["-1", "18446744073709551616"] {
                assert!(Cli::try_parse_from(["bimv", "verify", "unused", flag, value]).is_err());
            }
            assert!(
                Cli::try_parse_from(["bimv", "storage", "enable-ref-events", "unused", flag, "1"])
                    .is_ok()
            );
            assert!(
                Cli::try_parse_from([
                    "bimv",
                    "storage",
                    "recover",
                    "source",
                    "destination",
                    flag,
                    "1"
                ])
                .is_ok()
            );
            assert!(
                Cli::try_parse_from(["bimv", "exchange", "export", "source", "output", flag, "1"])
                    .is_ok()
            );
        }
    }
}
