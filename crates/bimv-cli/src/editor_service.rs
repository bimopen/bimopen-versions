// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! One supervised editor connection with one native repository owner.
#[path = "editor_branches.rs"]
mod branches;
#[path = "editor_cache.rs"]
mod cache_jobs;
#[path = "editor_compare.rs"]
mod comparison;
#[path = "editor_history.rs"]
mod history;
#[path = "editor_integration.rs"]
mod integration;
#[path = "editor_open.rs"]
mod opening;
#[path = "editor_projection.rs"]
mod projection;
#[path = "editor_replay.rs"]
mod replay;
use crate::{
    exchange::{
        ExchangeBudget, TransferBudget, prepare_cached_delta, publish_prepared_delta,
        receive_cached_delta, receive_cached_event,
    },
    scenes::{
        EDITOR_SCENE_PACKAGE_BYTES, EDITOR_SCENE_PACKAGE_SECONDS,
        MAX_FILE_BYTES as SCENE_FILE_BYTES, MAX_PREVIEW_BYTES, SCENE_PACKAGE_REVISION_LIMIT,
        SceneInbox, SceneLevel, SceneOutbox, SceneStatus, UnpackedScenes,
    },
    web::EditorPreview,
};
use bimv_core::{
    ContentId, DeltaBaseOffer, DeltaImport, ElementId, Error, MAX_BRANCH_PAGE_ROWS,
    MAX_VALUE_PAGE_ROWS, MaintenanceLimits, PreparedLocalRevert, ProjectId, Receipt,
    RefEventImportReport, Repository, RepositoryProfile, Result, RevertLimits, RevertPlan,
    RevertRequest, RevertSelection, SelectedValue, TransactionId,
    adapter::{
        AdapterDeclaration, Cancellation, Clock, NeverCancelled, OperationContext, OperationLimits,
        ReconstructionKind, RecordAddress, RecordBatch, RecordChange,
        native::{
            MAX_RECORD_SELECTION, PreparedRecordBatch, RecordEditSession, SelectedRecordChange,
            SnapshotSummary, check_record_comparison_declarations, compare_record_selection,
            read_revision_declaration,
        },
    },
    record_history_data::{MAX_RECORD_HISTORY_ROWS, MAX_RECORD_HISTORY_SCAN, RecordHistoryPage},
    revision_graph::GraphLimits,
    workflow::MAX_EDITOR_WORKSPACE_PAGE_REFS,
};
use bimv_exchange::{
    ExchangeLimits,
    transfer::{
        CacheListReport, CacheObservation, DiscoveryLimits, Limits, PreparedDelta,
        list_cached_model_deltas, list_cached_ref_events, observe_cached_model_deltas,
    },
};
use clap::Args;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    io::{self, BufReader, IsTerminal, Read, Write},
    path::PathBuf,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

const VERSION: u8 = 1;
const FRAME_BYTES: usize = 8 << 20;
const VALUE_BYTES: usize = 1 << 20;
const EDIT_BATCH_FILE_BYTES: usize = 64 << 20;
const PENDING_BYTES: usize = 16 << 20;
const BASELINE_WORK: usize = 2_000_000_000;

#[derive(Args)]
pub(crate) struct ServiceArgs {
    path: PathBuf,
    /// Independently expected project identity.
    #[arg(long)]
    project: ProjectId,
    /// Authorize record batches on this one existing working branch.
    #[arg(long)]
    edit_branch: Option<String>,
    /// Read exact edit batches from a separate private host directory.
    #[arg(long, requires = "edit_branch")]
    edit_batch_inbox: Option<PathBuf>,
    /// Override the per-record encoded size limit for this editor owner.
    #[arg(long, requires = "edit_batch_inbox")]
    edit_batch_max_envelope_bytes: Option<usize>,
    /// Allow explicit creation of ordinary local branches from retained revisions.
    #[arg(long)]
    allow_branch_create: bool,
    /// Allow guarded deletion of ordinary LocalDraft branch names.
    #[arg(long)]
    allow_branch_delete: bool,
    /// Enable verified delta intake from this one private transfer cache.
    #[arg(long)]
    receive_cache: Option<PathBuf>,
    /// Enable scene attachment from this private producer directory.
    #[arg(long)]
    scene_inbox: Option<PathBuf>,
    /// Maximum total GBSC bytes in one spatial attachment from the scene inbox.
    #[arg(long, requires = "scene_inbox")]
    scene_attachment_bytes: Option<usize>,
    /// Cooperative duration for validating a spatial attachment from the scene inbox.
    #[arg(long, requires = "scene_inbox")]
    scene_attachment_seconds: Option<u64>,
    /// Enable explicit scene publication to a private prepared-transfer directory.
    #[arg(long)]
    scene_outbox: Option<PathBuf>,
    /// Enable explicit exports to a private model projection directory.
    #[arg(long)]
    projection_outbox: Option<PathBuf>,
    /// Serve a private read-only browser preview in this process.
    #[arg(long)]
    web_preview: bool,
    #[command(flatten, next_help_heading = "Repository maintenance limits")]
    native: ExchangeBudget,
    #[command(flatten, next_help_heading = "Remote intake limits")]
    transfer: TransferBudget,
    /// Maximum records verified while opening an edit or recovering a receipt.
    #[arg(long, default_value_t = OperationLimits::default().max_records)]
    baseline_records: usize,
    /// Maximum cumulative record bytes for baseline verification.
    #[arg(long, default_value_t = OperationLimits::default().max_record_bytes)]
    baseline_bytes: usize,
    /// Maximum encoded input bytes for baseline verification.
    #[arg(long, default_value_t = OperationLimits::default().max_input_bytes)]
    baseline_input_bytes: usize,
    /// Maximum work units for baseline verification, including hashing.
    #[arg(long, default_value_t = BASELINE_WORK)]
    baseline_work: usize,
    /// Cooperative time limit for baseline verification.
    #[arg(long, default_value_t = OperationLimits::default().max_duration.as_secs())]
    baseline_seconds: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    version: u8,
    id: u64,
    request: Request,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Head {
        branch: String,
    },
    TryHead {
        branch: String,
    },
    Branches {
        after: Option<String>,
        limit: u16,
    },
    ReceivedBranches {
        after: Option<String>,
        limit: u16,
    },
    TryReceivedBranches {
        after: Option<String>,
        limit: u16,
    },
    CreateBranch {
        name: String,
        from: ContentId,
    },
    DeleteBranch {
        name: String,
        #[serde(deserialize_with = "explicit_option")]
        expected_head: Option<ContentId>,
    },
    DeleteMergedBranch {
        name: String,
        expected_head: ContentId,
        target: String,
        expected_target_head: ContentId,
    },
    History {
        tip: ContentId,
        offset: usize,
        limit: u16,
    },
    PreviewReceivedUpdate {
        working_head: ContentId,
        received_head: ContentId,
    },
    HistoryDistance {
        left: ContentId,
        right: ContentId,
    },
    MergeBases {
        left: ContentId,
        right: ContentId,
        after: Option<ContentId>,
        limit: u16,
    },
    RecordHistory {
        tip: ContentId,
        element: ElementId,
        offset: usize,
        scan_limit: u16,
        limit: u16,
    },
    ReadValue {
        revision: ContentId,
        element: ElementId,
    },
    ExportProjection {
        revision: ContentId,
        declaration: ContentId,
    },
    ExportProjectionStart {
        revision: ContentId,
        declaration: ContentId,
    },
    ExportProjectionPoll {
        job: u64,
    },
    ExportProjectionCancel {
        job: u64,
    },
    RevisionDeclaration {
        revision: ContentId,
    },
    SceneStatus {
        revision: ContentId,
        #[serde(default)]
        level: SceneLevel,
    },
    AttachScene {
        revision: ContentId,
        digest: ContentId,
        #[serde(default)]
        level: SceneLevel,
    },
    AttachSceneTiles {
        revision: ContentId,
        digests: Vec<ContentId>,
    },
    PublishSceneTransfer {
        revision: ContentId,
        #[serde(default)]
        include_spatial: bool,
    },
    ImportScenePackage {
        expected_index: ContentId,
        #[serde(default)]
        include_spatial: bool,
    },
    ReadValues {
        revision: ContentId,
        elements: Vec<ElementId>,
    },
    Compare {
        before: ContentId,
        after: ContentId,
    },
    CompareStart {
        before: ContentId,
        after: ContentId,
    },
    CompareOverlayStart {
        before: ContentId,
        after: ContentId,
        declaration_id: ContentId,
    },
    CompareOverlaySelection {
        before: ContentId,
        after: ContentId,
        declaration_id: ContentId,
        elements: Vec<ElementId>,
    },
    ComparePoll {
        job: u64,
        offset: usize,
        limit: u16,
    },
    CompareCancel {
        job: u64,
    },
    CompareDiscard {
        job: u64,
    },
    OfferDelta {
        branches: Vec<String>,
        limit: usize,
    },
    ImportDelta {
        transfer: ContentId,
        checksum: ContentId,
    },
    PrepareDeltaStart {
        transfer: ContentId,
        checksum: ContentId,
        revision: ContentId,
    },
    PrepareDeltaPoll {
        job: u64,
    },
    PrepareDeltaCancel {
        job: u64,
    },
    ImportPreparedDelta {
        job: u64,
    },
    ImportPreparedDeltaStart {
        job: u64,
    },
    ImportPreparedDeltaPoll {
        job: u64,
    },
    DiscardPreparedDelta {
        job: u64,
    },
    ImportRefEvent {
        transfer: ContentId,
        checksum: ContentId,
        event: ContentId,
    },
    RetainedRefEvents {
        after: Option<TransactionId>,
        limit: u16,
    },
    CachedRefEvents {
        after: Option<ContentId>,
        limit: u16,
    },
    CachedDeltas {
        after: Option<ContentId>,
        limit: u16,
    },
    CachedDeltasStart {
        after: Option<ContentId>,
        limit: u16,
    },
    CachedDeltasStatus {
        job: u64,
    },
    CachedDeltasCancel {
        job: u64,
    },
    CachedDeltasPage {
        job: u64,
        after: Option<ContentId>,
        limit: u16,
    },
    Integration {
        command: integration::Request,
    },
    Replay {
        command: replay::Request,
    },
    IntegrationWorkspaces {
        after: Option<String>,
        limit: u16,
    },
    ReplayWorkspaces {
        after: Option<String>,
        limit: u16,
    },
    RevertPreview {
        selection: RevertSelection,
    },
    RevertApply {
        selection: RevertSelection,
        transaction: TransactionId,
        #[serde(default)]
        message: String,
        allow_unvalidated: bool,
    },
    OpenEdit {
        revision: ContentId,
    },
    OpenEditStart {
        revision: ContentId,
    },
    OpenEditPoll {
        job: u64,
    },
    OpenEditCancel {
        job: u64,
    },
    PrepareEdit {
        batch: WireBatch,
    },
    PrepareEditFile {
        digest: ContentId,
    },
    CommitEdit {
        token: u64,
    },
    DiscardEdit {
        token: u64,
    },
    CloseEdit,
    RecoverEdit {
        batch: WireBatch,
    },
    RecoverEditFile {
        digest: ContentId,
    },
    RecoverEditStart {
        batch: WireBatch,
    },
    RecoverEditFileStart {
        digest: ContentId,
        revision: ContentId,
    },
    RecoverEditPoll {
        job: u64,
    },
    RecoverEditCancel {
        job: u64,
    },
    Shutdown,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireBatch {
    base: ContentId,
    declaration: ContentId,
    transaction: TransactionId,
    changes: Vec<WireChange>,
    message: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireChange {
    namespace: Vec<u8>,
    key: Vec<u8>,
    #[serde(deserialize_with = "explicit_option")]
    expected_blob: Option<ContentId>,
    #[serde(deserialize_with = "explicit_option")]
    value: Option<Vec<u8>>,
}
impl WireBatch {
    fn into_batch(self, project: ProjectId, branch: &str) -> RecordBatch {
        RecordBatch {
            project,
            branch: branch.into(),
            base: self.base,
            declaration: self.declaration,
            transaction: self.transaction,
            changes: self
                .changes
                .into_iter()
                .map(|change| RecordChange {
                    address: RecordAddress {
                        namespace: change.namespace,
                        key: change.key,
                    },
                    expected_blob: change.expected_blob,
                    value: change.value,
                })
                .collect(),
            message: self.message,
        }
    }
}

struct BatchFileReader<'a, R> {
    input: R,
    hash: Sha256,
    cancellation: &'a dyn Cancellation,
}

impl<R: Read> Read for BatchFileReader<'_, R> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        if self.cancellation.is_cancelled() {
            return Err(io::Error::other("edit batch file read cancelled"));
        }
        let count = self.input.read(bytes)?;
        self.hash.update(&bytes[..count]);
        Ok(count)
    }
}

fn read_batch_file(
    directory: &std::path::Path,
    digest: ContentId,
    cancellation: &dyn Cancellation,
) -> Result<WireBatch> {
    let label = "edit batch inbox";
    let input_error = |error| match error {
        Error::Io(error) => invalid(&format!("edit batch input: {error}")),
        error => error,
    };
    crate::input::check_private_directory(directory, label).map_err(input_error)?;
    let (file, length) = crate::input::open_regular(
        &directory.join(format!("{digest}.json")),
        EDIT_BATCH_FILE_BYTES,
        "edit batch",
        "edit batch file bytes",
    )
    .map_err(input_error)?;
    let mut reader = BufReader::with_capacity(
        64 << 10,
        BatchFileReader {
            input: file.take(length as u64),
            hash: Sha256::new(),
            cancellation,
        },
    );
    let batch = serde_json::from_reader(&mut reader)
        .map_err(|error| invalid(&format!("invalid edit batch file: {error}")))?;
    let BatchFileReader { input, hash, .. } = reader.into_inner();
    if input.limit() != 0
        || input
            .into_inner()
            .read(&mut [0u8; 1])
            .map_err(|error| input_error(error.into()))?
            != 0
    {
        return Err(invalid("edit batch input changed while reading"));
    }
    if ContentId::from_bytes(hash.finalize().into()) != digest {
        return Err(invalid("edit batch file digest mismatch"));
    }
    Ok(batch)
}

fn explicit_option<'de, T: Deserialize<'de>, D: Deserializer<'de>>(
    input: D,
) -> std::result::Result<Option<T>, D::Error> {
    Option::<T>::deserialize(input)
}

#[derive(Serialize)]
struct EditState {
    revision: ContentId,
    declaration: ContentId,
    records: usize,
    record_bytes: usize,
}
impl EditState {
    fn new(session: &RecordEditSession<'_>) -> Self {
        let SnapshotSummary {
            records,
            record_bytes,
        } = session.summary();
        Self {
            revision: session.revision(),
            declaration: session.declaration_id(),
            records,
            record_bytes,
        }
    }
}

#[derive(Serialize)]
#[serde(untagged)]
enum Reply {
    Head {
        head: Option<ContentId>,
    },
    Branches {
        #[serde(flatten)]
        page: branches::Page,
    },
    CreatedBranch {
        branch: branches::Created,
    },
    DeletedBranch {
        branch: branches::Deleted,
    },
    History {
        history: history::Page,
    },
    ReceivedUpdatePreview {
        working_head: ContentId,
        received_head: ContentId,
        distance: bimv_core::revision_graph::RevisionDistance,
        matching_adapter_declaration: bool,
        prepared_edit: bool,
    },
    HistoryDistance {
        left: ContentId,
        right: ContentId,
        distance: bimv_core::revision_graph::RevisionDistance,
        graph_report: bimv_core::revision_graph::GraphReport,
    },
    MergeBases {
        #[serde(flatten)]
        page: bimv_core::revision_graph::MergeBasePage,
    },
    RecordHistory {
        record_history: RecordHistoryPage,
    },
    Value {
        value: Option<Vec<u8>>,
    },
    Projection(projection::Exported),
    RevisionDeclaration {
        revision: ContentId,
        declaration_id: Option<ContentId>,
        declaration: Option<Box<AdapterDeclaration>>,
    },
    Scene(SceneStatus),
    SceneTiles(crate::scenes::SceneTileReceipt),
    ScenePackage(UnpackedScenes),
    PublishedScene {
        revision: ContentId,
        #[serde(flatten)]
        transfer: crate::scenes::transport::PreparedTransfer,
    },
    Values {
        revision: ContentId,
        values: Vec<SelectedValue>,
        next_index: Option<usize>,
    },
    Comparison {
        #[serde(flatten)]
        comparison: comparison::Comparison,
    },
    CompareJob {
        #[serde(flatten)]
        job: comparison::Info,
    },
    OverlaySelection {
        before: ContentId,
        after: ContentId,
        changes: Vec<SelectedRecordChange>,
    },
    Offer {
        offer: DeltaBaseOffer,
    },
    Imported {
        delta: Box<DeltaImport>,
    },
    RefEventImported {
        transfer: ContentId,
        checksum: ContentId,
        received: RefEventImportReport,
    },
    RetainedRefEvents {
        events: Vec<bimv_core::ref_event::RetainedRefEvent>,
        next: Option<TransactionId>,
    },
    CachedRefEvents {
        cache: CacheListReport,
    },
    CachedDeltas {
        cache: CacheListReport,
    },
    CachedDeltasJob {
        #[serde(flatten)]
        job: cache_jobs::Info,
    },
    Integration {
        integration: serde_json::Value,
        edit_session_closed: bool,
    },
    Replay {
        replay: serde_json::Value,
        edit_session_closed: bool,
    },
    IntegrationWorkspaces {
        workspaces: Vec<serde_json::Value>,
        next_after: Option<String>,
    },
    RevertPreview {
        plan: Box<RevertPlan>,
    },
    Reverted {
        reverted: ContentId,
        receipt: Receipt,
        edit_session_closed: bool,
        semantically_validated: bool,
    },
    Opened {
        session: EditState,
    },
    Opening(opening::Info),
    Prepared {
        token: u64,
    },
    Committed {
        receipt: Receipt,
        session: EditState,
        semantically_validated: bool,
    },
    Recovered {
        receipt: Option<Receipt>,
        semantically_validated: bool,
    },
    Done {},
}

struct Service<'repo> {
    repo: &'repo Repository,
    edit_branch: Option<&'repo str>,
    allow_branch_create: bool,
    allow_branch_delete: bool,
    intake: Option<&'repo Intake>,
    cache_jobs: Option<cache_jobs::Jobs>,
    edit_batch_inbox: Option<PathBuf>,
    scene_inbox: Option<SceneInbox>,
    scene_attachment_limits: crate::scenes::SceneAttachmentLimits,
    projection_outbox: Option<projection::Outbox>,
    scene_outbox: Option<SceneOutbox>,
    maintenance: MaintenanceLimits,
    baseline_limits: OperationLimits,
    history: history::History,
    merge_bases: crate::merge_base_cache::MergeBaseCache,
    comparisons: comparison::Jobs,
    integration_models: crate::workflow::ModelCache<'repo>,
    revert_plan: Option<PreparedLocalRevert<'repo>>,
    session: Option<RecordEditSession<'repo>>,
    opening: Option<opening::Jobs<'repo>>,
    pending: Option<(u64, PreparedRecordBatch)>,
    prepared_delta: Option<(u64, Box<PreparedDelta>)>,
}

struct Intake {
    repo_path: PathBuf,
    cache: PathBuf,
    native: ExchangeLimits,
    transfer: Limits,
}
const MAX_CACHE_PAGE_ROWS: u16 = 100;

fn cache_discovery_error(error: Error) -> Error {
    match error {
        Error::Integrity(detail) => invalid(&format!("transfer cache integrity: {detail}")),
        error => error,
    }
}

impl Intake {
    fn check_cache_location(&self) -> Result<()> {
        let cache = self.cache.canonicalize()?;
        if cache.starts_with(&self.repo_path) || self.repo_path.starts_with(&cache) {
            return Err(invalid("transfer cache and repository must be separate"));
        }
        Ok(())
    }

    fn list(
        &self,
        project: ProjectId,
        after: Option<ContentId>,
        limit: u16,
    ) -> Result<CacheListReport> {
        if !(1..=MAX_CACHE_PAGE_ROWS).contains(&limit) {
            return Err(Error::Limit("cached delta page size"));
        }
        self.check_cache_location()?;
        let discovery = DiscoveryLimits {
            max_output_transfers: usize::from(limit),
            ..DiscoveryLimits::default()
        };
        list_cached_model_deltas(&self.cache, project, self.transfer, discovery, after)
            .map_err(cache_discovery_error)
    }

    fn list_ref_events(
        &self,
        project: ProjectId,
        after: Option<ContentId>,
        limit: u16,
    ) -> Result<CacheListReport> {
        if !(1..=MAX_CACHE_PAGE_ROWS).contains(&limit) {
            return Err(Error::Limit("cached reference-event page size"));
        }
        self.check_cache_location()?;
        let discovery = DiscoveryLimits {
            max_output_transfers: usize::from(limit),
            ..DiscoveryLimits::default()
        };
        list_cached_ref_events(&self.cache, project, self.transfer, discovery, after)
            .map_err(cache_discovery_error)
    }

    fn observe(
        &self,
        project: ProjectId,
        cancellation: &dyn Cancellation,
    ) -> Result<CacheObservation> {
        self.check_cache_location()?;
        observe_cached_model_deltas(
            &self.cache,
            project,
            self.transfer,
            DiscoveryLimits::default(),
            cancellation,
        )
        .map_err(cache_discovery_error)
    }

    fn prepare(
        &self,
        project: ProjectId,
        transfer: ContentId,
        checksum: ContentId,
        cancellation: &dyn Cancellation,
    ) -> Result<PreparedDelta> {
        let started = Instant::now();
        self.check_cache_location()?;
        prepare_cached_delta(
            project,
            &self.cache,
            (transfer, checksum),
            self.native,
            self.transfer,
            started,
            cancellation,
        )
    }

    fn import(
        &self,
        repo: &Repository,
        transfer: ContentId,
        checksum: ContentId,
    ) -> Result<DeltaImport> {
        let started = Instant::now();
        self.check_cache_location()?;
        // Retain the original cache path so the receiver can check for aliases.
        receive_cached_delta(
            repo,
            &self.cache,
            transfer,
            checksum,
            self.native,
            self.transfer,
            started,
        )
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

pub(crate) fn require_incremental(declaration: &AdapterDeclaration) -> Result<()> {
    let adapter = &declaration.descriptor;
    if !adapter.incremental || adapter.reconstruction != ReconstructionKind::ExactRecords {
        return Err(invalid(
            "editor edits require an incremental structured adapter",
        ));
    }
    Ok(())
}

pub(crate) fn require_working_branch(name: &str) -> Result<()> {
    if branches::kind(name) != branches::Kind::Working {
        return Err(invalid("editor edit branch uses a reserved namespace"));
    }
    Ok(())
}

/// Run the same bounded raw-record comparison used by the local editor
/// protocol, returning its exact serialized report for the read-only web view.
pub(crate) fn compare_for_web(
    repo: &Repository,
    before: ContentId,
    after: ContentId,
) -> std::result::Result<Vec<u8>, String> {
    let comparison =
        comparison::synchronous(repo, before, after).map_err(|error| error.to_string())?;
    serde_json::to_vec(&comparison).map_err(|error| error.to_string())
}

impl<'repo> Service<'repo> {
    fn branch(&self) -> Result<&'repo str> {
        self.edit_branch
            .ok_or_else(|| invalid("editor was launched without an edit branch"))
    }

    fn batch(&self, wire: WireBatch) -> Result<RecordBatch> {
        Ok(wire.into_batch(self.repo.project(), self.branch()?))
    }

    fn edit_batch_directory(&self) -> Result<&std::path::Path> {
        self.edit_batch_inbox
            .as_deref()
            .ok_or_else(|| invalid("editor was launched without an edit batch inbox"))
    }

    fn read_batch_file(&self, digest: ContentId) -> Result<WireBatch> {
        read_batch_file(self.edit_batch_directory()?, digest, &NeverCancelled)
    }

    fn take_prepared_delta(&mut self, job: u64) -> Result<Box<PreparedDelta>> {
        if self
            .prepared_delta
            .as_ref()
            .is_none_or(|(id, _)| *id != job)
        {
            return Err(invalid("unknown prepared delta"));
        }
        let (_, prepared) = self.prepared_delta.take().expect("checked prepared delta");
        Ok(prepared)
    }

    fn check_branch_deletion(&self, name: &str) -> Result<()> {
        if !self.allow_branch_delete {
            return Err(invalid(
                "editor was launched without branch deletion permission",
            ));
        }
        if self.edit_branch == Some(name) {
            return Err(invalid("cannot delete the editor's configured edit branch"));
        }
        Ok(())
    }

    fn revert_plan(&mut self, selection: RevertSelection) -> Result<&PreparedLocalRevert<'repo>> {
        if self
            .revert_plan
            .as_ref()
            .is_none_or(|prepared| prepared.plan().selection != selection)
        {
            let limits = RevertLimits {
                graph: crate::workflow::graph_limits(self.maintenance),
                ..RevertLimits::default()
            };
            self.revert_plan = Some(self.repo.prepare_local_revert(selection, limits)?);
        }
        Ok(self.revert_plan.as_ref().expect("selected revert plan"))
    }

    fn scene_inbox(&self) -> Result<&SceneInbox> {
        self.scene_inbox
            .as_ref()
            .ok_or_else(|| invalid("editor was launched without a scene inbox"))
    }

    fn require_edit_slot(&self) -> Result<()> {
        if self.session.is_some() {
            return Err(invalid("an edit session is already open"));
        }
        if self
            .opening
            .as_ref()
            .is_some_and(opening::Jobs::in_progress)
        {
            return Err(invalid("an edit opening is already in progress"));
        }
        Ok(())
    }

    fn request(&mut self, id: u64, request: Request) -> Result<Reply> {
        if self
            .opening
            .as_ref()
            .is_some_and(opening::Jobs::importing_delta)
            && !matches!(
                request,
                Request::Head { .. }
                    | Request::TryHead { .. }
                    | Request::Branches { .. }
                    | Request::ReceivedBranches { .. }
                    | Request::TryReceivedBranches { .. }
                    | Request::ReadValue { .. }
                    | Request::ReadValues { .. }
                    | Request::ImportPreparedDeltaPoll { .. }
                    | Request::Shutdown
            )
        {
            return Err(invalid("collect the background delta import result first"));
        }

        // A running-job observation carries no repository data. The worker's
        // final receipt still passes the storage-health check at collection.
        if let Request::ImportPreparedDeltaPoll { job } = request {
            return Ok(Reply::Opening(
                self.opening
                    .as_mut()
                    .ok_or_else(|| invalid("background delta import unavailable"))?
                    .poll_delta_import(self.repo, job)?,
            ));
        }
        if let Request::TryHead { branch } = request {
            self.comparisons.refresh()?;
            return Ok(Reply::Head {
                head: self.repo.try_head(&branch)?,
            });
        }
        if let Request::TryReceivedBranches { after, limit } = request {
            self.comparisons.refresh()?;
            return Ok(Reply::Branches {
                page: self
                    .repo
                    .try_received_branch_page(after.as_deref(), limit)?
                    .into(),
            });
        }
        self.repo.check_storage_health()?;
        self.comparisons.refresh()?;
        let clock = ProcessClock(Instant::now());
        match request {
            Request::Head { branch } => Ok(Reply::Head {
                head: self.repo.head(&branch)?,
            }),
            Request::TryHead { .. } => unreachable!("observed before blocking storage checks"),
            Request::TryReceivedBranches { .. } => {
                unreachable!("observed before blocking storage checks")
            }
            Request::Branches { after, limit } => Ok(Reply::Branches {
                page: self.repo.branch_page(after.as_deref(), limit)?.into(),
            }),
            Request::ReceivedBranches { after, limit } => Ok(Reply::Branches {
                page: self
                    .repo
                    .received_branch_page(after.as_deref(), limit)?
                    .into(),
            }),
            Request::CreateBranch { name, from } => {
                if !self.allow_branch_create {
                    return Err(invalid(
                        "editor was launched without branch creation permission",
                    ));
                }
                Ok(Reply::CreatedBranch {
                    branch: branches::create(self.repo, name, from)?,
                })
            }
            Request::DeleteBranch {
                name,
                expected_head,
            } => {
                self.check_branch_deletion(&name)?;
                Ok(Reply::DeletedBranch {
                    branch: branches::delete(self.repo, name, expected_head)?,
                })
            }
            Request::DeleteMergedBranch {
                name,
                expected_head,
                target,
                expected_target_head,
            } => {
                self.check_branch_deletion(&name)?;
                Ok(Reply::DeletedBranch {
                    branch: branches::delete_merged(
                        self.repo,
                        name,
                        expected_head,
                        &target,
                        expected_target_head,
                    )?,
                })
            }
            Request::History { tip, offset, limit } => Ok(Reply::History {
                history: self.history.page(self.repo, tip, offset, limit)?,
            }),
            Request::PreviewReceivedUpdate {
                working_head,
                received_head,
            } => {
                let branch = self.branch()?;
                if self.repo.head(branch)? != Some(working_head) {
                    return Err(Error::HeadChanged);
                }
                if self.repo.first_received_delta(&[received_head])? != Some(received_head) {
                    return Err(invalid("revision has no exact received delta receipt"));
                }
                let distance = self
                    .repo
                    .revision_distance(
                        working_head,
                        received_head,
                        crate::workflow::graph_limits(self.maintenance),
                    )?
                    .value;
                let mut cx =
                    OperationContext::new(OperationLimits::default(), &clock, &NeverCancelled)?;
                let working = read_revision_declaration(self.repo, working_head, &mut cx)?;
                let received = read_revision_declaration(self.repo, received_head, &mut cx)?;
                let matching_adapter_declaration = working
                    .as_ref()
                    .is_some_and(|(id, _)| received.as_ref().is_some_and(|(other, _)| id == other));
                if self.repo.head(branch)? != Some(working_head) {
                    return Err(Error::HeadChanged);
                }
                Ok(Reply::ReceivedUpdatePreview {
                    working_head,
                    received_head,
                    distance,
                    matching_adapter_declaration,
                    prepared_edit: self.pending.is_some(),
                })
            }
            Request::HistoryDistance { left, right } => {
                let result = self
                    .repo
                    .revision_distance(left, right, GraphLimits::default())?;
                Ok(Reply::HistoryDistance {
                    left,
                    right,
                    distance: result.value,
                    graph_report: result.report,
                })
            }
            Request::MergeBases {
                left,
                right,
                after,
                limit,
            } => Ok(Reply::MergeBases {
                page: self
                    .merge_bases
                    .page(self.repo, [left, right], after, limit)?,
            }),
            Request::RecordHistory {
                tip,
                element,
                offset,
                scan_limit,
                limit,
            } => Ok(Reply::RecordHistory {
                record_history: self
                    .history
                    .record_page(self.repo, tip, element, offset, scan_limit, limit)?,
            }),
            Request::ReadValue { revision, element } => Ok(Reply::Value {
                value: self.repo.value_bounded(revision, element, VALUE_BYTES)?,
            }),
            Request::ExportProjection {
                revision,
                declaration,
            } => {
                if self
                    .opening
                    .as_ref()
                    .is_some_and(opening::Jobs::in_progress)
                {
                    return Err(invalid("an editor baseline job is already in progress"));
                }
                let outbox = self
                    .projection_outbox
                    .as_ref()
                    .ok_or_else(|| invalid("editor was launched without a projection outbox"))?;
                let exported =
                    outbox.export(self.repo, revision, declaration, self.baseline_limits)?;
                Ok(Reply::Projection(exported))
            }
            Request::ExportProjectionStart {
                revision,
                declaration,
            } => {
                let outbox = self
                    .projection_outbox
                    .as_ref()
                    .ok_or_else(|| invalid("editor was launched without a projection outbox"))?;
                Ok(Reply::Opening(
                    self.opening
                        .as_mut()
                        .ok_or_else(|| invalid("background projection export unavailable"))?
                        .start_export(id, revision, declaration, outbox.clone())?,
                ))
            }
            Request::ExportProjectionPoll { job } => Ok(Reply::Opening(
                self.opening
                    .as_mut()
                    .ok_or_else(|| invalid("background projection export unavailable"))?
                    .poll_export(job)?,
            )),
            Request::ExportProjectionCancel { job } => Ok(Reply::Opening(
                self.opening
                    .as_ref()
                    .ok_or_else(|| invalid("background projection export unavailable"))?
                    .cancel_export(job)?,
            )),
            Request::RevisionDeclaration { revision } => {
                let mut cx =
                    OperationContext::new(OperationLimits::default(), &clock, &NeverCancelled)?;
                let result = read_revision_declaration(self.repo, revision, &mut cx)?;
                let (declaration_id, declaration) = result
                    .map_or((None, None), |(id, declaration)| {
                        (Some(id), Some(Box::new(declaration)))
                    });
                Ok(Reply::RevisionDeclaration {
                    revision,
                    declaration_id,
                    declaration,
                })
            }
            Request::SceneStatus { revision, level } => Ok(Reply::Scene(
                self.scene_inbox()?.status(self.repo, revision, level)?,
            )),
            Request::AttachScene {
                revision,
                digest,
                level,
            } => Ok(Reply::Scene(
                self.scene_inbox()?
                    .attach(self.repo, revision, digest, level)?,
            )),
            Request::AttachSceneTiles { revision, digests } => {
                Ok(Reply::SceneTiles(self.scene_inbox()?.attach_tiles(
                    self.repo,
                    revision,
                    &digests,
                    self.scene_attachment_limits,
                )?))
            }
            Request::PublishSceneTransfer {
                revision,
                include_spatial,
            } => Ok(Reply::PublishedScene {
                revision,
                transfer: self
                    .scene_outbox
                    .as_ref()
                    .ok_or(Error::Invalid("scene publication is unavailable".into()))?
                    .publish(self.repo, revision, include_spatial)?,
            }),
            Request::ImportScenePackage {
                expected_index,
                include_spatial,
            } => Ok(Reply::ScenePackage(self.scene_inbox()?.import_package(
                self.repo,
                expected_index,
                include_spatial,
            )?)),
            Request::ReadValues { revision, elements } => {
                let values = self
                    .repo
                    .value_page_bounded(revision, &elements, VALUE_BYTES)?;
                let next_index = (values.len() < elements.len()).then_some(values.len());
                Ok(Reply::Values {
                    revision,
                    values,
                    next_index,
                })
            }
            Request::Compare { before, after } => Ok(Reply::Comparison {
                comparison: comparison::synchronous(self.repo, before, after)?,
            }),
            Request::CompareStart { before, after } => Ok(Reply::CompareJob {
                job: self.comparisons.start(
                    id,
                    before,
                    after,
                    self.maintenance.max_duration.min(Duration::from_secs(30)),
                )?,
            }),
            Request::CompareOverlayStart {
                before,
                after,
                declaration_id,
            } => {
                let mut cx =
                    OperationContext::new(OperationLimits::default(), &clock, &NeverCancelled)?;
                check_record_comparison_declarations(
                    self.repo,
                    before,
                    after,
                    declaration_id,
                    &mut cx,
                )?;
                Ok(Reply::CompareJob {
                    job: self.comparisons.start(
                        id,
                        before,
                        after,
                        self.maintenance.max_duration.min(Duration::from_secs(30)),
                    )?,
                })
            }
            Request::CompareOverlaySelection {
                before,
                after,
                declaration_id,
                elements,
            } => {
                let mut cx =
                    OperationContext::new(OperationLimits::default(), &clock, &NeverCancelled)?;
                let changes = compare_record_selection(
                    self.repo,
                    before,
                    after,
                    declaration_id,
                    &elements,
                    &mut cx,
                )?;
                Ok(Reply::OverlaySelection {
                    before,
                    after,
                    changes,
                })
            }
            Request::ComparePoll { job, offset, limit } => Ok(Reply::CompareJob {
                job: self.comparisons.poll(job, offset, limit)?,
            }),
            Request::CompareCancel { job } => Ok(Reply::CompareJob {
                job: self.comparisons.cancel(job)?,
            }),
            Request::CompareDiscard { job } => {
                self.comparisons.discard(job)?;
                Ok(Reply::Done {})
            }
            Request::OfferDelta { branches, limit } => {
                let branches = branches.iter().map(String::as_str).collect::<Vec<_>>();
                let result = self.repo.offer_delta_bases_for_branches(
                    &branches,
                    limit,
                    GraphLimits::default(),
                )?;
                Ok(Reply::Offer {
                    offer: result.value,
                })
            }
            Request::ImportDelta { transfer, checksum } => {
                let intake = self
                    .intake
                    .ok_or_else(|| invalid("editor was launched without a receive cache"))?;
                let delta = intake.import(self.repo, transfer, checksum)?;
                Ok(Reply::Imported {
                    delta: Box::new(delta),
                })
            }
            Request::PrepareDeltaStart {
                transfer,
                checksum,
                revision,
            } => {
                if self.prepared_delta.is_some() {
                    return Err(invalid("import or discard the prepared delta first"));
                }
                self.intake
                    .ok_or_else(|| invalid("editor was launched without a receive cache"))?;
                Ok(Reply::Opening(
                    self.opening
                        .as_mut()
                        .ok_or_else(|| invalid("background delta preparation unavailable"))?
                        .start_delta(id, transfer, checksum, revision)?,
                ))
            }
            Request::PrepareDeltaPoll { job } => Ok(Reply::Opening(
                self.opening
                    .as_mut()
                    .ok_or_else(|| invalid("background delta preparation unavailable"))?
                    .poll_delta(job, &mut self.prepared_delta)?,
            )),
            Request::PrepareDeltaCancel { job } => Ok(Reply::Opening(
                self.opening
                    .as_ref()
                    .ok_or_else(|| invalid("background delta preparation unavailable"))?
                    .cancel_delta(job)?,
            )),
            Request::ImportPreparedDelta { job } => {
                let prepared = self.take_prepared_delta(job)?;
                let delta = publish_prepared_delta(*prepared, self.repo)?;
                Ok(Reply::Imported {
                    delta: Box::new(delta),
                })
            }
            Request::ImportPreparedDeltaStart { job } => {
                if self
                    .opening
                    .as_ref()
                    .is_some_and(opening::Jobs::in_progress)
                {
                    return Err(invalid("an editor baseline job is already in progress"));
                }
                let working_head = self
                    .edit_branch
                    .map(|branch| {
                        self.repo
                            .head(branch)
                            .map(|head| opening::WorkingHeadObservation {
                                branch: branch.into(),
                                head,
                            })
                    })
                    .transpose()?;
                let prepared = self.take_prepared_delta(job)?;
                let mut info = self
                    .opening
                    .as_mut()
                    .ok_or_else(|| invalid("background delta import unavailable"))?
                    .start_delta_import(id, prepared)?;
                info.working_head_before_import = working_head;
                Ok(Reply::Opening(info))
            }
            Request::ImportPreparedDeltaPoll { .. } => unreachable!("polled before storage checks"),
            Request::DiscardPreparedDelta { job } => {
                self.take_prepared_delta(job)?;
                Ok(Reply::Done {})
            }
            Request::ImportRefEvent {
                transfer,
                checksum,
                event,
            } => {
                let intake = self
                    .intake
                    .ok_or_else(|| invalid("editor was launched without a receive cache"))?;
                if !self.repo.supports_ref_events()? {
                    return Err(invalid("repository does not retain reference events"));
                }
                let started = Instant::now();
                intake.check_cache_location()?;
                let received = receive_cached_event(
                    self.repo,
                    &intake.cache,
                    transfer,
                    (checksum, event),
                    intake.native,
                    intake.transfer,
                    started,
                )?;
                Ok(Reply::RefEventImported {
                    transfer,
                    checksum,
                    received,
                })
            }
            Request::RetainedRefEvents { after, limit } => {
                let (events, next) = self.repo.retained_ref_events(after, limit)?;
                Ok(Reply::RetainedRefEvents { events, next })
            }
            Request::CachedRefEvents { after, limit } => {
                let intake = self
                    .intake
                    .ok_or_else(|| invalid("editor was launched without a receive cache"))?;
                if !self.repo.supports_ref_events()? {
                    return Err(invalid("repository does not retain reference events"));
                }
                Ok(Reply::CachedRefEvents {
                    cache: intake.list_ref_events(self.repo.project(), after, limit)?,
                })
            }
            Request::CachedDeltas { after, limit } => {
                let intake = self
                    .intake
                    .ok_or_else(|| invalid("editor was launched without a receive cache"))?;
                Ok(Reply::CachedDeltas {
                    cache: intake.list(self.repo.project(), after, limit)?,
                })
            }
            Request::CachedDeltasStart { after, limit } => {
                let jobs = self
                    .cache_jobs
                    .as_mut()
                    .ok_or_else(|| invalid("editor was launched without a receive cache"))?;
                Ok(Reply::CachedDeltasJob {
                    job: jobs.start(id, after, limit)?,
                })
            }
            Request::CachedDeltasStatus { job } => {
                let jobs = self
                    .cache_jobs
                    .as_mut()
                    .ok_or_else(|| invalid("editor was launched without a receive cache"))?;
                Ok(Reply::CachedDeltasJob {
                    job: jobs.status(job)?,
                })
            }
            Request::CachedDeltasPage { job, after, limit } => {
                let jobs = self
                    .cache_jobs
                    .as_mut()
                    .ok_or_else(|| invalid("editor was launched without a receive cache"))?;
                Ok(Reply::CachedDeltasJob {
                    job: jobs.page(job, after, limit)?,
                })
            }
            Request::CachedDeltasCancel { job } => {
                let jobs = self
                    .cache_jobs
                    .as_mut()
                    .ok_or_else(|| invalid("editor was launched without a receive cache"))?;
                Ok(Reply::CachedDeltasJob {
                    job: jobs.cancel(job)?,
                })
            }
            Request::IntegrationWorkspaces { after, limit } => {
                let mut limits = self.baseline_limits;
                limits.max_duration = limits.max_duration.min(self.maintenance.max_duration);
                let mut cx = OperationContext::new(limits, &clock, &NeverCancelled)?;
                let page = self.repo.editor_workspaces(
                    self.branch()?,
                    after.as_deref(),
                    limit,
                    self.maintenance,
                    &mut cx,
                )?;
                Ok(Reply::IntegrationWorkspaces {
                    workspaces: page
                        .workspaces
                        .into_iter()
                        .map(crate::workflow::status)
                        .collect(),
                    next_after: page.next_after,
                })
            }
            Request::ReplayWorkspaces { after, limit } => {
                let mut limits = self.baseline_limits;
                limits.max_duration = limits.max_duration.min(self.maintenance.max_duration);
                let mut cx = OperationContext::new(limits, &clock, &NeverCancelled)?;
                let page = self.repo.editor_replay_workspaces(
                    self.branch()?,
                    after.as_deref(),
                    limit,
                    self.maintenance,
                    &mut cx,
                )?;
                Ok(Reply::IntegrationWorkspaces {
                    workspaces: page
                        .workspaces
                        .into_iter()
                        .map(crate::workflow::status)
                        .collect(),
                    next_after: page.next_after,
                })
            }
            Request::Integration { command } => {
                let mut limits = self.baseline_limits;
                limits.max_duration = limits.max_duration.min(self.maintenance.max_duration);
                let mut cx = OperationContext::new(limits, &clock, &NeverCancelled)?;
                let response = integration::Integration {
                    repo: self.repo,
                    branch: self.branch()?,
                    limits: self.maintenance,
                    has_prepared_edit: self.pending.is_some(),
                }
                .run(command, &mut self.integration_models, &mut cx);
                if matches!(
                    &response,
                    Err(Error::Io(_) | Error::Storage(_) | Error::Missing(_))
                ) {
                    self.integration_models.clear();
                }
                let response = response?;
                let edit_session_closed = response.model_changed && self.session.take().is_some();
                Ok(Reply::Integration {
                    integration: response.result,
                    edit_session_closed,
                })
            }
            Request::Replay { command } => {
                let mut limits = self.baseline_limits;
                limits.max_duration = limits.max_duration.min(self.maintenance.max_duration);
                let mut cx = OperationContext::new(limits, &clock, &NeverCancelled)?;
                let response = replay::Replay {
                    repo: self.repo,
                    branch: self.branch()?,
                    limits: self.maintenance,
                    has_prepared_edit: self.pending.is_some(),
                }
                .run(command, &mut self.integration_models, &mut cx);
                if matches!(
                    &response,
                    Err(Error::Io(_) | Error::Storage(_) | Error::Missing(_))
                ) {
                    self.integration_models.clear();
                }
                let response = response?;
                let edit_session_closed = response.model_changed && self.session.take().is_some();
                Ok(Reply::Replay {
                    replay: response.result,
                    edit_session_closed,
                })
            }
            Request::RevertPreview { selection } => Ok(Reply::RevertPreview {
                plan: Box::new(self.revert_plan(selection)?.plan().clone()),
            }),
            Request::RevertApply {
                selection,
                transaction,
                message,
                allow_unvalidated,
            } => {
                let branch = self.branch()?.into();
                if self.pending.is_some() {
                    return Err(invalid(
                        "finish or discard the prepared edit before applying revert",
                    ));
                }
                if !allow_unvalidated {
                    return Err(invalid(
                        "revert requires explicit acceptance of an unvalidated result",
                    ));
                }
                let repo = self.repo;
                let prepared = self.revert_plan(selection)?;
                let receipt = repo.apply_prepared_local_revert(
                    &RevertRequest {
                        selection,
                        branch,
                        transaction,
                        message,
                        allow_unvalidated,
                    },
                    prepared,
                )?;
                let edit_session_closed = !receipt.replayed && self.session.take().is_some();
                Ok(Reply::Reverted {
                    reverted: selection.revision,
                    receipt,
                    edit_session_closed,
                    semantically_validated: false,
                })
            }
            Request::OpenEdit { revision } => {
                self.require_edit_slot()?;
                let branch = self.branch()?;
                let session = opening::open_edit(
                    self.repo,
                    branch,
                    revision,
                    self.baseline_limits,
                    &NeverCancelled,
                    |_| {},
                )?;
                let state = EditState::new(&session);
                self.session = Some(session);
                Ok(Reply::Opened { session: state })
            }
            Request::OpenEditStart { revision } => {
                self.require_edit_slot()?;
                let branch = self.branch()?;
                if self.repo.head(branch)? != Some(revision) {
                    return Err(Error::HeadChanged);
                }
                Ok(Reply::Opening(
                    self.opening
                        .as_mut()
                        .ok_or_else(|| invalid("background edit opening unavailable"))?
                        .start(id, revision)?,
                ))
            }
            Request::OpenEditPoll { job } => {
                let branch = self
                    .edit_branch
                    .ok_or_else(|| invalid("editor has no working branch"))?;
                Ok(Reply::Opening(
                    self.opening
                        .as_mut()
                        .ok_or_else(|| invalid("background edit opening unavailable"))?
                        .poll(self.repo, branch, job, &mut self.session)?,
                ))
            }
            Request::OpenEditCancel { job } => Ok(Reply::Opening(
                self.opening
                    .as_ref()
                    .ok_or_else(|| invalid("background edit opening unavailable"))?
                    .cancel(job)?,
            )),
            request @ (Request::PrepareEdit { .. } | Request::PrepareEditFile { .. }) => {
                if self.pending.is_some() {
                    return Err(invalid(
                        "discard the retained token before preparing another batch",
                    ));
                }
                let session = self
                    .session
                    .as_ref()
                    .ok_or_else(|| invalid("no edit session is open"))?;
                let mut cx =
                    OperationContext::new(OperationLimits::default(), &clock, &NeverCancelled)?;
                let batch = match request {
                    Request::PrepareEdit { batch } => batch,
                    Request::PrepareEditFile { digest } => self.read_batch_file(digest)?,
                    _ => unreachable!("matched edit preparation"),
                };
                let prepared = session.prepare(&self.batch(batch)?, &mut cx)?;
                self.pending = Some((id, prepared));
                Ok(Reply::Prepared { token: id })
            }
            Request::CommitEdit { token } => {
                let (_, prepared) = self
                    .pending
                    .as_ref()
                    .filter(|(current, _)| *current == token)
                    .ok_or_else(|| invalid("unknown prepared token"))?;
                let session = self
                    .session
                    .as_mut()
                    .ok_or_else(|| invalid("no edit session is open"))?;
                let result = session.commit(prepared)?;
                Ok(Reply::Committed {
                    receipt: result.receipt,
                    session: EditState::new(session),
                    semantically_validated: result.semantically_validated,
                })
            }
            Request::DiscardEdit { token } => {
                if self
                    .pending
                    .as_ref()
                    .is_none_or(|(current, _)| *current != token)
                {
                    return Err(invalid("unknown prepared token"));
                }
                self.pending = None;
                Ok(Reply::Done {})
            }
            Request::CloseEdit => {
                if self
                    .opening
                    .as_ref()
                    .is_some_and(opening::Jobs::in_progress)
                {
                    return Err(invalid(
                        "cancel or collect the background editor baseline job first",
                    ));
                }
                if self.pending.is_some() {
                    return Err(invalid(
                        "discard the retained token before closing the session",
                    ));
                }
                self.session = None;
                Ok(Reply::Done {})
            }
            request @ (Request::RecoverEdit { .. } | Request::RecoverEditFile { .. }) => {
                if self
                    .opening
                    .as_ref()
                    .is_some_and(opening::Jobs::in_progress)
                {
                    return Err(invalid("an editor baseline job is already in progress"));
                }
                let batch = match request {
                    Request::RecoverEdit { batch } => batch,
                    Request::RecoverEditFile { digest } => self.read_batch_file(digest)?,
                    _ => unreachable!("matched edit recovery"),
                };
                let batch = self.batch(batch)?;
                let receipt = opening::recover_edit(
                    self.repo,
                    &batch,
                    self.baseline_limits,
                    &NeverCancelled,
                    |_| {},
                )?;
                Ok(Reply::Recovered {
                    receipt,
                    semantically_validated: false,
                })
            }
            Request::RecoverEditStart { batch } => {
                let batch = self.batch(batch)?;
                Ok(Reply::Opening(
                    self.opening
                        .as_mut()
                        .ok_or_else(|| invalid("background edit recovery unavailable"))?
                        .start_recovery(id, batch)?,
                ))
            }
            Request::RecoverEditFileStart { digest, revision } => {
                let directory = self.edit_batch_directory()?.to_path_buf();
                Ok(Reply::Opening(
                    self.opening
                        .as_mut()
                        .ok_or_else(|| invalid("background edit recovery unavailable"))?
                        .start_file_recovery(id, directory, digest, revision)?,
                ))
            }
            Request::RecoverEditPoll { job } => Ok(Reply::Opening(
                self.opening
                    .as_mut()
                    .ok_or_else(|| invalid("background edit recovery unavailable"))?
                    .poll_recovery(job)?,
            )),
            Request::RecoverEditCancel { job } => Ok(Reply::Opening(
                self.opening
                    .as_ref()
                    .ok_or_else(|| invalid("background edit recovery unavailable"))?
                    .cancel_recovery(job)?,
            )),
            Request::Shutdown => Ok(Reply::Done {}),
        }
    }
}

fn protocol_error(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn read_frame(input: &mut impl Read) -> io::Result<Option<Envelope>> {
    let mut header = [0_u8; 4];
    if input.read(&mut header[..1])? == 0 {
        return Ok(None);
    }
    input.read_exact(&mut header[1..])?;
    let bytes = u32::from_be_bytes(header) as usize;
    if bytes == 0 || bytes > FRAME_BYTES {
        return Err(protocol_error("invalid editor frame size"));
    }
    let mut body = vec![0; bytes];
    input.read_exact(&mut body)?;
    serde_json::from_slice(&body)
        .map(Some)
        .map_err(|_| protocol_error("invalid editor request JSON"))
}

fn write_frame(output: &mut impl Write, frame: &impl Serialize) -> io::Result<()> {
    let bytes = serde_json::to_vec(frame)?;
    if bytes.len() > FRAME_BYTES {
        return Err(protocol_error("editor response exceeds frame size"));
    }
    output.write_all(&(bytes.len() as u32).to_be_bytes())?;
    output.write_all(&bytes)?;
    output.flush()
}

#[derive(Serialize)]
struct Success {
    version: u8,
    id: u64,
    ok: bool,
    result: Reply,
}

fn error_code(error: &Error) -> &'static str {
    match error {
        Error::Io(_) => "io",
        Error::Storage(_) => "storage",
        Error::StorageBusy(_) => "storage_busy",
        Error::StorageQuarantined(_) => "storage_quarantined",
        Error::StorageUncertain(_) => "storage_uncertain",
        Error::LegacyStorageReadOnly => "legacy_storage_read_only",
        Error::Invalid(_) => "invalid",
        Error::Integrity(_) => "integrity",
        Error::Missing(_) => "missing_object",
        Error::BranchMissing(_) => "missing_branch",
        Error::BranchExists(_) => "branch_exists",
        Error::HeadChanged => "head_changed",
        Error::Precondition(_) => "precondition",
        Error::TransactionReused => "transaction_reused",
        Error::Limit(_) => "limit",
    }
}

fn terminal_error(error: &Error) -> bool {
    matches!(
        error,
        Error::StorageQuarantined(_) | Error::StorageUncertain(_) | Error::Integrity(_)
    )
}

pub(crate) fn run(args: ServiceArgs) -> std::result::Result<(), Box<dyn std::error::Error>> {
    let (input, output) = (io::stdin(), io::stdout());
    if input.is_terminal() || output.is_terminal() {
        return Err(protocol_error("serve-stdio requires non-terminal input and output").into());
    }
    let branch = args.edit_branch.as_deref();
    if let Some(branch) = branch {
        require_working_branch(branch)?;
    }
    let mut repo = Repository::open(&args.path)?;
    if let Some(maximum) = args.edit_batch_max_envelope_bytes {
        if !(1..=PENDING_BYTES).contains(&maximum) {
            return Err(Error::Limit("editor projected envelope bytes").into());
        }
        let mut limits = repo.draft_limits();
        limits.max_value_bytes = maximum;
        repo.set_limits(limits)?;
    }
    let repo = Arc::new(repo);
    if repo.project() != args.project || repo.profile()? != RepositoryProfile::LocalDraft {
        return Err(invalid("expected project with the LocalDraft profile").into());
    }
    repo.check_storage_health()?;
    let replica = repo.physical_replica_id()?;
    if let Some(branch) = branch {
        repo.head(branch)?;
    }
    let baseline_limits = OperationLimits {
        max_records: args.baseline_records,
        max_record_bytes: args.baseline_bytes,
        max_input_bytes: args.baseline_input_bytes,
        max_work: args.baseline_work,
        max_duration: Duration::from_secs(args.baseline_seconds),
        ..OperationLimits::default()
    };
    let native = args.native.exchange();
    let intake = if let Some(cache) = args.receive_cache {
        Some(Intake {
            repo_path: args.path.canonicalize()?,
            cache,
            native,
            transfer: args.transfer.limits(native),
        })
    } else {
        None
    };
    let delta_intake = intake.is_some();
    let scene_attachment_limits = crate::scenes::SceneAttachmentLimits::new(
        args.scene_attachment_bytes,
        args.scene_attachment_seconds,
    )?;
    let edit_batch_inbox = args
        .edit_batch_inbox
        .as_deref()
        .map(|directory| {
            crate::input::check_private_directory(directory, "edit batch inbox")?;
            let repository = args.path.canonicalize()?;
            let directory = directory.canonicalize()?;
            if directory.starts_with(&repository) || repository.starts_with(&directory) {
                return Err(invalid("edit batch inbox and repository must be separate"));
            }
            Ok(directory)
        })
        .transpose()?;
    let scene_inbox = args
        .scene_inbox
        .as_deref()
        .map(|inbox| SceneInbox::open(&args.path, inbox))
        .transpose()?;
    let scene_outbox = args
        .scene_outbox
        .as_deref()
        .map(|outbox| SceneOutbox::open(&args.path, outbox, args.transfer.limits(native)))
        .transpose()?;
    let structured_integration = branch.is_some() && repo.supports_merge_dag()?;
    let projection_outbox = args
        .projection_outbox
        .as_deref()
        .map(|outbox| projection::Outbox::open(&args.path, outbox))
        .transpose()?;
    let ref_events = repo.supports_ref_events()?;
    let structured_replay = branch.is_some() && ref_events;
    let preview = args
        .web_preview
        .then(|| EditorPreview::start(&args.path, Arc::clone(&repo)))
        .transpose()?;
    let mut ready = json!({
            "version":VERSION, "event":"ready", "project":repo.project(), "replica":replica,
            "edit_branch":branch, "branch_create":args.allow_branch_create,
            "branch_delete":args.allow_branch_delete,"shared_admission":false,
            "delta_intake":delta_intake,
            "cached_delta_pages":delta_intake,
            "received_branch_pages":true,
            "revision_declarations":true,
            "scene_file_bytes":scene_inbox.as_ref().map(|_| SCENE_FILE_BYTES),
            "preview_scene_file_bytes":scene_inbox.as_ref().map(|_| MAX_PREVIEW_BYTES),
            "web_preview_url":preview.as_ref().map(EditorPreview::url),
            "guarded_overlay_comparison":true,
            "structured_integration":structured_integration,
            "structured_replay":structured_replay,
            "integration_workspace_pages":structured_integration,
            "local_branch_integration":structured_integration,
            "integration_preview":structured_integration,
            "limits":{"frame_bytes":FRAME_BYTES,"value_bytes":VALUE_BYTES,
                      "integration_workspace_page_refs":MAX_EDITOR_WORKSPACE_PAGE_REFS,
                      "overlay_selection_rows":MAX_RECORD_SELECTION,
                      "value_page_rows":MAX_VALUE_PAGE_ROWS,"value_page_bytes":VALUE_BYTES,
                      "compare_changes":comparison::SYNC_ROWS,"history_page_rows":history::PAGE_ROWS,
                      "compare_job_changes":comparison::MAX_CHANGES,
                      "compare_job_page_rows":comparison::PAGE_ROWS,
                      "record_history_page_rows":MAX_RECORD_HISTORY_ROWS,
                      "record_history_scan_revisions":MAX_RECORD_HISTORY_SCAN,
                      "branch_page_rows":MAX_BRANCH_PAGE_ROWS,"pending_bytes":PENDING_BYTES,
                      "baseline_records":args.baseline_records,"baseline_bytes":args.baseline_bytes,
                      "baseline_input_bytes":args.baseline_input_bytes,"baseline_work":args.baseline_work,
                      "baseline_seconds":args.baseline_seconds}
    });
    ready["edit_batch_file_bytes"] =
        json!(edit_batch_inbox.as_ref().map(|_| EDIT_BATCH_FILE_BYTES));
    ready["background_recover_edit_file"] = json!(edit_batch_inbox.is_some());
    ready["edit_batch_max_envelope_bytes"] = json!(
        edit_batch_inbox
            .as_ref()
            .map(|_| repo.draft_limits().max_value_bytes)
    );
    ready["explicit_integration_base"] = json!(structured_integration);
    ready["replay_workspace_pages"] = json!(structured_replay);
    ready["merged_branch_delete"] = json!(args.allow_branch_delete);
    ready["history_distance"] = json!(true);
    ready["merge_bases"] = json!(true);
    let background_projection_export = projection_outbox.is_some();
    ready["projection_export"] = json!(background_projection_export);
    ready["background_projection_export"] = json!(background_projection_export);
    ready["background_delta_preparation"] = json!(delta_intake);
    ready["background_delta_import"] = json!(delta_intake);
    ready["try_head"] = json!(true);
    ready["try_received_branch_pages"] = json!(true);
    ready["received_update_preview"] = json!(branch.is_some());
    ready["retained_ref_event_pages"] = json!(ref_events);
    ready["ref_event_intake"] = json!(delta_intake && ref_events);
    ready["cached_ref_event_pages"] = json!(delta_intake && ref_events);
    ready["background_open_edit"] = json!(branch.is_some());
    ready["background_recover_edit"] = json!(branch.is_some());
    ready["local_revert"] = json!(branch.is_some());
    ready["delta_offers"] = json!(true);
    ready["background_cached_delta_pages"] = json!(delta_intake);
    ready["cancel_cached_delta_pages"] = json!(delta_intake);
    ready["cached_delta_observation_pages"] = json!(delta_intake);
    ready["scene_publication"] = json!(scene_outbox.is_some());
    ready["spatial_scene_packages"] = json!(scene_inbox.is_some() || scene_outbox.is_some());
    ready["spatial_scene_attachment"] = json!(scene_inbox.is_some());
    ready["scene_attachment_limits"] = json!(scene_inbox.as_ref().map(|_| scene_attachment_limits));
    ready["scene_package_limits"] = json!(scene_inbox.as_ref().map(|_| json!({
        "max_bytes": EDITOR_SCENE_PACKAGE_BYTES,
        "max_seconds": EDITOR_SCENE_PACKAGE_SECONDS,
        "max_revisions": SCENE_PACKAGE_REVISION_LIMIT,
    })));
    thread::scope(|scope| {
        let service = Service {
            repo: &repo,
            edit_branch: branch,
            allow_branch_create: args.allow_branch_create,
            allow_branch_delete: args.allow_branch_delete,
            intake: intake.as_ref(),
            cache_jobs: intake
                .as_ref()
                .map(|intake| cache_jobs::Jobs::open(scope, intake, repo.project()))
                .transpose()?,
            projection_outbox,
            edit_batch_inbox,
            scene_inbox,
            scene_attachment_limits,
            scene_outbox,
            maintenance: native.maintenance,
            baseline_limits,
            history: history::History::default(),
            merge_bases: Default::default(),
            comparisons: comparison::Jobs::open(scope, &repo)?,
            integration_models: crate::workflow::ModelCache::new(&repo),
            revert_plan: None,
            session: None,
            opening: (branch.is_some() || background_projection_export || delta_intake)
                .then(|| opening::Jobs::new(scope, &repo, branch, intake.as_ref(), baseline_limits))
                .transpose()?,
            pending: None,
            prepared_delta: None,
        };
        serve(service, input.lock(), output.lock(), ready)
    })
}

fn serve(
    mut service: Service<'_>,
    mut input: impl Read,
    mut output: impl Write,
    ready: serde_json::Value,
) -> std::result::Result<(), Box<dyn std::error::Error>> {
    write_frame(&mut output, &ready)?;
    let mut last_id = 0;
    while let Some(Envelope {
        version,
        id,
        request,
    }) = read_frame(&mut input)?
    {
        if version != VERSION || id <= last_id {
            return Err(
                protocol_error("unsupported editor version or non-increasing request ID").into(),
            );
        }
        last_id = id;
        let shutdown = matches!(request, Request::Shutdown);
        match service.request(id, request) {
            Ok(result) => write_frame(
                &mut output,
                &Success {
                    version: VERSION,
                    id,
                    ok: true,
                    result,
                },
            )?,
            Err(error) => {
                let fatal = terminal_error(&error);
                let message: String = error.to_string().chars().take(1024).collect();
                write_frame(
                    &mut output,
                    &json!({"version":VERSION,"id":id,"ok":false,
                            "code":error_code(&error),"error":message,"terminal":fatal}),
                )?;
                if fatal {
                    return Err(error.into());
                }
            }
        }
        if shutdown {
            break;
        }
    }
    Ok(())
}
