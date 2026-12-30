// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Blocking client for the save and scene lifecycle of a supervised `bimv serve-stdio`
//! process. The host owns the child, its private pipes and the exact batch it
//! must retain for recovery. Use the client from a background worker.

pub use bimv_core::revision_graph::{MAX_MERGE_BASE_PAGE, MergeBasePage};
use bimv_core::{
    ContentId, ElementId, MAX_DELTA_BASE_CANDIDATES, NodeId, ProjectId, TransactionId,
    adapter::{AdapterDeclaration, OperationContext, RecordBatch, codec},
    draft::blob_id,
};
pub use bimv_core::{DeltaBaseOffer, adapter::projection::ExportedProjection};
use serde::{Deserialize, Serialize, de::DeserializeOwned, ser::SerializeSeq};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    io::{self, BufWriter, Read, Write},
    net::{Ipv4Addr, SocketAddrV4},
};

mod integration;
pub use integration::{
    FinalizedIntegration, IntegrationCheckpoint, IntegrationChoice, IntegrationEndpoints,
    IntegrationPhase, IntegrationPreview, IntegrationPreviewCounts, IntegrationPreviewRow,
    IntegrationState, IntegrationWorkspace, IntegrationWorkspacePage, SavedIntegration,
    StartedIntegration, WorkflowConflict, WorkflowConflictAlternative, WorkflowConflictPage,
    WorkflowConflictValues,
};

mod revert;
pub use bimv_core::{RevertPlan, RevertRecord, RevertSelection, RevertStatus};
pub use revert::AppliedRevert;
mod record_history;
pub use bimv_core::record_history_data::{
    RecordHistoryChange, RecordHistoryEdge, RecordHistoryPage, RecordHistoryRow, RecordHistoryScan,
};
pub use record_history::RecordHistoryLimits;
mod replay;
pub use replay::{
    AdvancedReplay, PublishedReplay, ReplayChoice, ReplayOutcome, ReplayPhase, ReplayPreview,
    ReplayPublication, ReplayState, ReplayWorkspace, ReplayWorkspacePage, SavedReplay,
    StartedReplay,
};

pub use bimv_core::revision_graph::RevisionDistance;

const VERSION: u8 = 1;
const MAX_FRAME_BYTES: usize = 8 << 20;
const MAX_EDIT_BATCH_FILE_BYTES: usize = 64 << 20;
const MAX_EDIT_BATCH_ENVELOPE_BYTES: usize = 16 << 20;
const MAX_VALUE_PAGE_ROWS: usize = 256;
const MAX_BRANCH_PAGE_ROWS: u16 = 128;
const MAX_HISTORY_PAGE_ROWS: u16 = 128;
const MAX_COMPARE_PAGE_ROWS: u16 = 1024;
const MAX_COMPARE_CHANGES: usize = 100_000;
const MAX_CACHED_DELTA_ROWS: u16 = 100;
const MAX_VALUE_PAGE_BYTES: usize = 1 << 20;

#[cfg(test)]
mod tests;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Input(&'static str),
    #[error("invalid editor protocol: {0}")]
    Protocol(&'static str),
    #[error("could not verify editor declaration: {0}")]
    DeclarationVerification(#[source] bimv_core::Error),
    #[error("could not write editor batch file: {0}")]
    BatchFileWrite(#[source] io::Error),
    #[error("editor connection is closed")]
    Closed,
    #[error("editor transport: {0}")]
    Transport(#[from] io::Error),
    #[error("editor refused the request ({code}): {message}")]
    Remote {
        code: String,
        message: String,
        terminal: bool,
    },
}

type Result<T> = std::result::Result<T, Error>;

/// The host obtains these independently of the unverified greeting. A
/// physical replica change requires an explicit new target from the host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditTarget {
    pub project: ProjectId,
    pub replica: NodeId,
    pub branch: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct EditSession {
    pub revision: ContentId,
    pub declaration: ContentId,
    pub records: usize,
    pub record_bytes: usize,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum EditOpening {
    Running,
    Cancelling,
    Cancelled,
    Opened { session: EditSession },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditOpeningProgress {
    pub state: EditOpening,
    /// Provisional record count. Older editor services omit it.
    pub verified_records: Option<usize>,
}

#[derive(Deserialize)]
struct OpeningReply<S = EditOpening> {
    job: u64,
    revision: ContentId,
    verified_records: Option<usize>,
    working_head_before_import: Option<WorkingHeadObservation>,
    #[serde(flatten)]
    state: S,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BaselineJobKind {
    Open,
    Recover,
    Export { declaration: ContentId },
}

#[derive(Clone, Copy)]
struct PendingOpening {
    job: u64,
    revision: ContentId,
    cancelling: bool,
    kind: BaselineJobKind,
    verified_records: Option<usize>,
}

impl PendingOpening {
    fn accepts<S>(self, reply: &OpeningReply<S>) -> bool {
        reply.job == self.job
            && reply.revision == self.revision
            && self.verified_records.is_none_or(|previous| {
                reply
                    .verified_records
                    .is_some_and(|records| records >= previous)
            })
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct DraftReceipt {
    pub revision: ContentId,
    pub durability: String,
    pub attribution: String,
    pub replayed: bool,
}

impl DraftReceipt {
    fn is_local_draft_for(&self, base: ContentId) -> bool {
        self.revision != base
            && self.durability == "local-durable"
            && self.attribution == "unattributed-draft"
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct CommittedEdit {
    pub receipt: DraftReceipt,
    pub session: EditSession,
    pub semantically_validated: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct RecoveredEdit {
    #[serde(deserialize_with = "present_option")]
    pub receipt: Option<DraftReceipt>,
    pub semantically_validated: bool,
}

impl RecoveredEdit {
    fn is_valid_for(&self, base: ContentId) -> bool {
        !self.semantically_validated
            && self
                .receipt
                .as_ref()
                .is_none_or(|receipt| receipt.replayed && receipt.is_local_draft_for(base))
    }
}

/// State of a read-only background recovery job.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum EditRecovery {
    Running,
    Cancelling,
    Cancelled,
    Recovered(RecoveredEdit),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditRecoveryProgress {
    pub state: EditRecovery,
    /// Records verified in a complete historical baseline scan. A retained
    /// receipt can be verified without such a scan.
    pub verified_records: usize,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BranchKind {
    Working,
    Received,
    Internal,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct BranchEntry {
    pub name: String,
    #[serde(deserialize_with = "present_option")]
    pub head: Option<ContentId>,
    pub kind: BranchKind,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct BranchPage {
    pub branches: Vec<BranchEntry>,
    #[serde(deserialize_with = "present_option")]
    pub next_after: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct CreatedBranch {
    pub name: String,
    pub head: ContentId,
    pub created: bool,
}

#[derive(Clone, Copy)]
struct BranchCapabilities {
    rows: u16,
    received: bool,
    create: bool,
    delete: bool,
    delete_merged: bool,
}

/// State of an export to the configured private projection outbox.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ProjectionExport {
    Running,
    Cancelling,
    Cancelled,
    Exported { projection: ExportedProjection },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectionExportProgress {
    pub state: ProjectionExport,
    pub verified_records: usize,
}

/// A read-only observation of the exact working and received revisions.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct ReceivedUpdatePreview {
    pub working_head: ContentId,
    pub received_head: ContentId,
    pub distance: bimv_core::revision_graph::RevisionDistance,
    pub matching_adapter_declaration: bool,
    pub prepared_edit: bool,
}

impl ReceivedUpdatePreview {
    /// Whether the working tip is an ancestor of a different received tip.
    /// This concerns graph topology only.
    pub fn working_is_ancestor(&self) -> bool {
        self.distance.left_only == 0 && self.distance.right_only > 0
    }
}

/// Metadata for a retained revision in child-before-parent order.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct HistoryRevision {
    pub revision: ContentId,
    pub parents: Vec<ContentId>,
    #[serde(deserialize_with = "present_option")]
    pub root: Option<ContentId>,
    pub transaction: TransactionId,
    pub message: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct HistoryGraphReport {
    pub revisions: usize,
    pub edges: usize,
    pub revision_bytes: usize,
    pub work: usize,
    pub peak_pending_work: usize,
    pub scratch_bytes: usize,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct HistoryPage {
    pub tip: ContentId,
    pub offset: usize,
    #[serde(deserialize_with = "present_option")]
    pub next_offset: Option<usize>,
    pub total_revisions: usize,
    pub graph_report: HistoryGraphReport,
    pub revisions: Vec<HistoryRevision>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct HistoryDistance {
    pub left: ContentId,
    pub right: ContentId,
    pub distance: RevisionDistance,
    pub graph_report: bimv_core::revision_graph::GraphReport,
}

/// One exact stored record. An absent value has no blob or bytes.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct StoredValue {
    pub element: ElementId,
    #[serde(deserialize_with = "present_option")]
    pub blob: Option<ContentId>,
    #[serde(deserialize_with = "present_option")]
    pub value: Option<Vec<u8>>,
}

/// An ordered prefix of the requested records at one immutable revision.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct ValuePage {
    pub revision: ContentId,
    pub values: Vec<StoredValue>,
    #[serde(deserialize_with = "present_option")]
    pub next_index: Option<usize>,
}

/// Maximum selection and unencoded total payload per request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ValuePageLimits {
    pub rows: usize,
    pub bytes: usize,
}

/// A selected record whose stored value differs between two revisions.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct OverlayChange {
    pub element: ElementId,
    #[serde(deserialize_with = "present_option")]
    pub before: Option<ContentId>,
    #[serde(deserialize_with = "present_option")]
    pub after: Option<ContentId>,
}

#[derive(Deserialize)]
struct OverlaySelection {
    before: ContentId,
    after: ContentId,
    changes: Vec<OverlayChange>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ComparisonState {
    Running,
    Cancelling,
    Cancelled,
    Ready,
    Failed,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct ComparisonFailure {
    pub code: String,
    pub error: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct ComparisonPage {
    pub total_changes: usize,
    pub offset: usize,
    #[serde(deserialize_with = "present_option")]
    pub next_offset: Option<usize>,
    pub changes: Vec<OverlayChange>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct ComparisonStatus {
    pub job: u64,
    pub before: ContentId,
    pub after: ContentId,
    pub state: ComparisonState,
    pub page: Option<ComparisonPage>,
    pub failure: Option<ComparisonFailure>,
}

/// A read-only cache scan. The editor connection owns the job.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CachedDeltaJob {
    id: u64,
    after: Option<ContentId>,
    limit: u16,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct CachedDelta {
    pub id: ContentId,
    pub project: ProjectId,
    pub checksum: ContentId,
    pub delta_head: ContentId,
    pub total_bytes: u64,
    pub total_chunks: usize,
    pub retained_chunks: usize,
    pub missing_chunks: usize,
    pub transport_complete: bool,
    pub assembly_present: bool,
    pub assembly_verified: bool,
}

/// State of one explicitly selected cached delta preparation.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum DeltaPreparation {
    Running,
    Cancelling,
    Cancelled,
    DeltaReady,
}

/// Result of an explicitly started native delta intake.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum DeltaIntake {
    Running,
    DeltaImported { delta: Box<ImportedDelta> },
}

/// The prior committed working head observed when accepting an import.
/// It is not a new disk read or an observation of received references.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct WorkingHeadObservation {
    pub branch: String,
    #[serde(deserialize_with = "present_option")]
    pub head: Option<ContentId>,
}

struct PendingDeltaIntake {
    job: u64,
    cached: CachedDelta,
    working_head_before_import: Option<WorkingHeadObservation>,
}

struct PendingDeltaPreparation {
    job: u64,
    cached: CachedDelta,
    state: DeltaPreparation,
}

/// A verified local draft received without advancing the working branch.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct ImportedDelta {
    pub project: ProjectId,
    pub base: ContentId,
    pub head: ContentId,
    pub checksum: ContentId,
    pub bundle_bytes: u64,
    pub objects: u64,
    pub objects_inserted: u64,
    pub receipts_inserted: u64,
    pub received_ref: String,
    pub ref_created: bool,
}

#[derive(Deserialize)]
struct ImportedDeltaReply {
    delta: ImportedDelta,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct RetainedRefEventPage {
    pub events: Vec<bimv_core::ref_event::RetainedRefEvent>,
    #[serde(deserialize_with = "present_option")]
    pub next: Option<TransactionId>,
}

/// Read-only observation of a selected reference-event transfer.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct CachedRefEvent {
    pub id: ContentId,
    pub project: ProjectId,
    pub checksum: ContentId,
    pub ref_event: ContentId,
    pub total_bytes: u64,
    pub total_chunks: usize,
    pub retained_chunks: usize,
    pub missing_chunks: usize,
    pub transport_complete: bool,
    pub assembly_present: bool,
    pub assembly_verified: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct CachedRefEventPage {
    pub transfers: Vec<CachedRefEvent>,
    #[serde(deserialize_with = "present_option")]
    pub next: Option<ContentId>,
    pub pending_maintenance: bool,
}

/// Identity and counts of the complete retained reference-event capsule.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct RefEventCapsule {
    pub project: ProjectId,
    pub snapshot: ContentId,
    pub event: ContentId,
    pub transaction: TransactionId,
    pub bytes: u64,
    pub objects: u64,
    pub receipts: u64,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct RefEventRetention {
    pub capsule: RefEventCapsule,
    pub objects_inserted: u64,
    pub receipts_inserted: u64,
    pub replayed: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct ImportedRefEvent {
    pub transfer: ContentId,
    /// Checksum of the transfer artifact. A thin transfer reconstructs a
    /// complete capsule whose snapshot has a different checksum.
    pub checksum: ContentId,
    pub received: RefEventRetention,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct CachedDeltaPage {
    pub transfers: Vec<CachedDelta>,
    #[serde(deserialize_with = "present_option")]
    pub next: Option<ContentId>,
    #[serde(deserialize_with = "present_option")]
    pub omitted_pending_transfer: Option<ContentId>,
    pub pending_maintenance: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum CachedDeltaStatus {
    Running,
    Cancelling,
    Cancelled,
    Ready { cache: CachedDeltaPage },
    Failed { code: String, error: String },
}

#[derive(Deserialize)]
struct CachedDeltaReply {
    job: u64,
    #[serde(flatten)]
    status: CachedDeltaStatus,
}

#[derive(Clone, Copy)]
struct ComparisonLimits {
    page_rows: u16,
    changes: usize,
    guarded: bool,
}

#[derive(Clone, Copy)]
struct ActiveComparison {
    id: u64,
    before: ContentId,
    after: ContentId,
}

/// A declaration whose canonical commitment and project were checked locally.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RevisionDeclaration {
    pub id: ContentId,
    pub declaration: AdapterDeclaration,
}

/// Availability of a verified archived scene for one retained revision.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct SceneStatus {
    pub revision: ContentId,
    pub available: bool,
    #[serde(deserialize_with = "present_option")]
    pub scene_bytes: Option<usize>,
}

/// Bounds advertised for scene package verification and preparation.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
pub struct ScenePackageLimits {
    pub max_bytes: u64,
    pub max_seconds: u64,
    pub max_revisions: usize,
}

/// Independent resource limits for one local spatial scene attachment.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
pub struct SceneAttachmentLimits {
    pub max_bytes: u64,
    pub max_seconds: u64,
}

/// Commitment and size of the selected verified scene files.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct ScenePackageSummary {
    pub count: usize,
    pub bytes: u64,
    pub digest: ContentId,
}

/// Commitment and size of the selected verified spatial scene sets.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct SpatialScenePackageSummary {
    pub sets: usize,
    pub tiles: usize,
    pub bytes: u64,
    pub digest: ContentId,
}

/// Receipt for a scene-only operation on an already retained model history.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct ScenePackageReceipt {
    pub version: u8,
    pub project: ProjectId,
    pub revisions: Vec<ContentId>,
    pub scene_index: ContentId,
    pub scenes: ScenePackageSummary,
    pub installed: usize,
    pub already_present: usize,
    pub spatial: Option<SpatialScenePackageSummary>,
    pub spatial_installed: Option<usize>,
}

/// A complete spatial scene set retained for one revision.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct SceneTileReceipt {
    pub revision: ContentId,
    pub tile_count: usize,
    pub tile_bytes: usize,
    pub scene_index: ContentId,
}

/// Prepared scene transfer published under the exact revision in the outbox.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct ScenePublicationReceipt {
    pub project: ProjectId,
    pub revision: ContentId,
    pub scene_index: ContentId,
    pub transfer_id: ContentId,
    pub total_chunks: usize,
    pub total_bytes: u64,
}

/// Limits advertised by an editor with a private edit batch inbox.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EditBatchFileLimits {
    pub max_file_bytes: usize,
    pub max_envelope_bytes: usize,
}

/// Exact description of the bytes encoded for the host-owned inbox.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditBatchFile {
    project: ProjectId,
    branch: String,
    base: ContentId,
    declaration: ContentId,
    digest: ContentId,
    bytes: usize,
}

impl EditBatchFile {
    pub fn digest(&self) -> ContentId {
        self.digest
    }

    pub fn filename(&self) -> String {
        format!("{}.json", self.digest)
    }
}

#[derive(Clone, Copy)]
struct PendingEdit {
    token: u64,
    base: ContentId,
    declaration: ContentId,
    acknowledged: Option<ContentId>,
}

/// One ordered edit connection. Local input errors and nonterminal remote
/// refusals leave it usable. An I/O error, a terminal refusal or an invalid
/// response closes it to further requests. A missing commit reply leaves the
/// result unknown. Reconnect and recover using the retained original batch.
pub struct EditorClient<R, W> {
    input: R,
    output: W,
    target: EditTarget,
    maximum_frame: usize,
    edit_batch_file_limits: Option<EditBatchFileLimits>,
    branches: BranchCapabilities,
    history_page_rows: u16,
    history_distance: bool,
    received_update_preview: bool,
    merge_bases: bool,
    record_history_limits: Option<RecordHistoryLimits>,
    value_page_limits: Option<ValuePageLimits>,
    overlay_selection_rows: Option<usize>,
    comparison_limits: Option<ComparisonLimits>,
    comparison: Option<ActiveComparison>,
    cached_delta_pages: bool,
    background_cached_delta_pages: bool,
    cancel_cached_delta_pages: bool,
    cached_delta_observation_pages: bool,
    delta_offers: bool,
    delta_intake: bool,
    background_delta_preparation: bool,
    background_delta_import: bool,
    try_head: bool,
    try_received_branch_pages: bool,
    delta_import: Option<PendingDeltaIntake>,
    delta_preparation: Option<PendingDeltaPreparation>,
    ref_event_intake: bool,
    retained_ref_event_pages: bool,
    cached_ref_event_pages: bool,
    structured_integration: bool,
    local_branch_integration: bool,
    explicit_integration_base: bool,
    structured_replay: bool,
    replay_workspace_pages: bool,
    integration_workspace_pages: bool,
    integration_preview: bool,
    workflow_conflict_values: bool,
    revision_declarations: bool,
    projection_export: bool,
    background_projection_export: bool,
    scene_file_bytes: Option<usize>,
    preview_scene_file_bytes: Option<usize>,
    scene_package_limits: Option<ScenePackageLimits>,
    scene_publication: bool,
    spatial_scene_packages: bool,
    spatial_scene_attachment: bool,
    scene_attachment_limits: Option<SceneAttachmentLimits>,
    web_preview_url: Option<String>,
    last_id: u64,
    local_revert: bool,
    background_open_edit: bool,
    background_recover_edit: bool,
    background_recover_edit_file: bool,
    opening: Option<PendingOpening>,
    pending: Option<PendingEdit>,
    closed: bool,
}

impl<R: Read, W: Write> EditorClient<R, W> {
    /// `input` reads from the child and `output` writes to the child.
    pub fn connect(mut input: R, output: W, target: EditTarget) -> Result<Self> {
        let greeting: Greeting = read_frame(&mut input, MAX_FRAME_BYTES)?;
        if greeting.version != VERSION || greeting.event != "ready" {
            return Err(Error::Protocol("unsupported editor greeting"));
        }
        if greeting.project != target.project
            || greeting.replica != target.replica
            || greeting.edit_branch.as_deref() != Some(&target.branch)
            || greeting.shared_admission
        {
            return Err(Error::Protocol(
                "editor target does not match expected local replica and branch",
            ));
        }
        let edit_batch_file_limits = match (
            greeting.edit_batch_file_bytes,
            greeting.edit_batch_max_envelope_bytes,
        ) {
            (None, None) => None,
            (Some(max_file_bytes), Some(max_envelope_bytes))
                if (1..=MAX_EDIT_BATCH_FILE_BYTES).contains(&max_file_bytes)
                    && (1..=MAX_EDIT_BATCH_ENVELOPE_BYTES).contains(&max_envelope_bytes) =>
            {
                Some(EditBatchFileLimits {
                    max_file_bytes,
                    max_envelope_bytes,
                })
            }
            _ => return Err(Error::Protocol("invalid editor batch file limits")),
        };
        let maximum_frame = greeting.limits.frame_bytes.min(MAX_FRAME_BYTES);
        if maximum_frame == 0 {
            return Err(Error::Protocol("invalid editor frame limit"));
        }
        if greeting
            .web_preview_url
            .as_deref()
            .is_some_and(|url| !valid_preview_url(url))
        {
            return Err(Error::Protocol("invalid editor web preview URL"));
        }
        if greeting.scene_package_limits.is_some_and(|limits| {
            limits.max_bytes == 0 || limits.max_seconds == 0 || limits.max_revisions == 0
        }) {
            return Err(Error::Protocol("invalid editor scene package limits"));
        }
        if greeting.scene_attachment_limits.is_some_and(|limits| {
            !greeting.spatial_scene_attachment || limits.max_bytes == 0 || limits.max_seconds == 0
        }) {
            return Err(Error::Protocol("invalid editor scene attachment limits"));
        }
        let value_page_limits = match (
            greeting.limits.value_page_rows,
            greeting.limits.value_page_bytes,
        ) {
            (None, None) => None,
            (Some(rows), Some(bytes))
                if (1..=MAX_VALUE_PAGE_ROWS).contains(&rows)
                    && (1..=MAX_VALUE_PAGE_BYTES).contains(&bytes) =>
            {
                Some(ValuePageLimits { rows, bytes })
            }
            _ => return Err(Error::Protocol("invalid editor value page limits")),
        };
        let overlay_selection_rows = match (
            greeting.guarded_overlay_comparison,
            greeting.limits.overlay_selection_rows,
        ) {
            (true, Some(rows)) if (1..=MAX_VALUE_PAGE_ROWS).contains(&rows) => Some(rows),
            (true, Some(_)) => {
                return Err(Error::Protocol("invalid editor overlay selection limit"));
            }
            _ => None,
        };
        let branch_rows = greeting
            .limits
            .branch_page_rows
            .unwrap_or(MAX_BRANCH_PAGE_ROWS);
        if !(1..=MAX_BRANCH_PAGE_ROWS).contains(&branch_rows) {
            return Err(Error::Protocol("invalid editor branch page limit"));
        }
        let history_page_rows = greeting
            .limits
            .history_page_rows
            .unwrap_or(MAX_HISTORY_PAGE_ROWS);
        if !(1..=MAX_HISTORY_PAGE_ROWS).contains(&history_page_rows) {
            return Err(Error::Protocol("invalid editor history page limit"));
        }
        let record_history_limits = RecordHistoryLimits::from_greeting(&greeting.limits)?;
        let comparison_limits = match (
            greeting.limits.compare_job_page_rows,
            greeting.limits.compare_job_changes,
        ) {
            (None, None) => None,
            (Some(page_rows), Some(changes))
                if (1..=MAX_COMPARE_PAGE_ROWS).contains(&page_rows)
                    && (1..=MAX_COMPARE_CHANGES).contains(&changes) =>
            {
                Some(ComparisonLimits {
                    page_rows,
                    changes,
                    guarded: greeting.guarded_overlay_comparison,
                })
            }
            _ => {
                return Err(Error::Protocol(
                    "invalid editor background comparison limits",
                ));
            }
        };
        Ok(Self {
            input,
            output,
            target,
            maximum_frame,
            edit_batch_file_limits,
            history_page_rows,
            history_distance: greeting.history_distance,
            received_update_preview: greeting.received_update_preview,
            merge_bases: greeting.merge_bases,
            record_history_limits,
            branches: BranchCapabilities {
                rows: branch_rows,
                received: greeting.received_branch_pages,
                create: greeting.branch_create,
                delete: greeting.branch_delete,
                delete_merged: greeting.branch_delete && greeting.merged_branch_delete,
            },
            value_page_limits,
            overlay_selection_rows,
            comparison_limits,
            comparison: None,
            cached_delta_pages: greeting.cached_delta_pages,
            background_cached_delta_pages: greeting.background_cached_delta_pages,
            cancel_cached_delta_pages: greeting.background_cached_delta_pages
                && greeting.cancel_cached_delta_pages,
            cached_delta_observation_pages: greeting.background_cached_delta_pages
                && greeting.cached_delta_observation_pages,
            delta_offers: greeting.delta_offers,
            delta_intake: greeting.delta_intake,
            try_head: greeting.try_head,
            try_received_branch_pages: greeting.try_received_branch_pages
                && greeting.received_branch_pages,
            background_delta_preparation: greeting.background_delta_preparation
                && greeting.delta_intake,
            background_delta_import: greeting.background_delta_import
                && greeting.background_delta_preparation
                && greeting.delta_intake,
            delta_import: None,
            delta_preparation: None,
            ref_event_intake: greeting.ref_event_intake,
            retained_ref_event_pages: greeting.retained_ref_event_pages,
            cached_ref_event_pages: greeting.cached_ref_event_pages,
            structured_integration: greeting.structured_integration,
            local_branch_integration: greeting.local_branch_integration,
            explicit_integration_base: greeting.explicit_integration_base,
            structured_replay: greeting.structured_replay,
            replay_workspace_pages: greeting.replay_workspace_pages,
            integration_workspace_pages: greeting.integration_workspace_pages,
            integration_preview: greeting.integration_preview,
            workflow_conflict_values: greeting.workflow_conflict_values,
            revision_declarations: greeting.revision_declarations,
            projection_export: greeting.projection_export,
            background_projection_export: greeting.background_projection_export,
            scene_file_bytes: greeting.scene_file_bytes.filter(|&bytes| bytes > 0),
            preview_scene_file_bytes: greeting.preview_scene_file_bytes.filter(|&bytes| bytes > 0),
            scene_package_limits: greeting.scene_package_limits,
            scene_publication: greeting.scene_publication,
            spatial_scene_packages: greeting.spatial_scene_packages,
            spatial_scene_attachment: greeting.spatial_scene_attachment,
            scene_attachment_limits: greeting.scene_attachment_limits,
            web_preview_url: greeting.web_preview_url,
            last_id: 0,
            local_revert: greeting.local_revert,
            background_open_edit: greeting.background_open_edit,
            background_recover_edit: greeting.background_recover_edit,
            background_recover_edit_file: greeting.background_recover_edit_file,
            opening: None,
            pending: None,
            closed: false,
        })
    }

    pub fn head(&mut self) -> Result<Option<ContentId>> {
        let branch = self.target.branch.clone();
        let reply: Head = self.request(Request::Head { branch: &branch })?;
        Ok(reply.head)
    }

    pub fn try_head_available(&self) -> bool {
        self.try_head
    }

    /// Observe the live head without waiting for a held native storage floor.
    /// A busy floor is reported as a nonterminal `storage_busy` remote error.
    pub fn try_head(&mut self) -> Result<Option<ContentId>> {
        if !self.try_head {
            return Err(Error::Input("nonblocking branch head is unavailable"));
        }
        let branch = self.target.branch.clone();
        let reply: Head = self.request(Request::TryHead { branch: &branch })?;
        Ok(reply.head)
    }

    /// List current branch heads in name order. Pages observe live references.
    pub fn branches(&mut self, after: Option<&str>, limit: u16) -> Result<BranchPage> {
        self.branch_page(after, limit, false, false)
    }

    /// List only incoming references when the local owner supports that scope.
    pub fn received_branches(&mut self, after: Option<&str>, limit: u16) -> Result<BranchPage> {
        self.branch_page(after, limit, true, false)
    }

    pub fn try_received_branches_available(&self) -> bool {
        self.try_received_branch_pages
    }

    /// List incoming references without waiting for a held storage floor.
    /// A busy floor is reported as a nonterminal `storage_busy` remote error.
    pub fn try_received_branches(&mut self, after: Option<&str>, limit: u16) -> Result<BranchPage> {
        if !self.try_received_branches_available() {
            return Err(Error::Input(
                "nonblocking received branch pages are unavailable",
            ));
        }
        self.branch_page(after, limit, true, true)
    }

    fn branch_page(
        &mut self,
        after: Option<&str>,
        limit: u16,
        received: bool,
        nonblocking: bool,
    ) -> Result<BranchPage> {
        if !(1..=self.branches.rows).contains(&limit) {
            return Err(Error::Input("invalid editor branch page size"));
        }
        if received
            && (!self.branches.received || after.is_some_and(|name| !name.starts_with("received/")))
        {
            return Err(Error::Input(
                "editor received branch page is unavailable or has an invalid cursor",
            ));
        }
        let request = if nonblocking {
            Request::TryReceivedBranches { after, limit }
        } else if received {
            Request::ReceivedBranches { after, limit }
        } else {
            Request::Branches { after, limit }
        };
        let page: BranchPage = self.request(request)?;
        if page.branches.len() > usize::from(limit)
            || page.branches.iter().any(|branch| {
                branch.name.is_empty()
                    || after.is_some_and(|boundary| branch.name.as_str() <= boundary)
                    || (received
                        && (branch.kind != BranchKind::Received
                            || !branch.name.starts_with("received/")))
            })
            || page
                .branches
                .windows(2)
                .any(|pair| pair[0].name >= pair[1].name)
            || page.next_after.as_deref().is_some_and(|cursor| {
                page.branches.len() != usize::from(limit)
                    || page.branches.last().map(|branch| branch.name.as_str()) != Some(cursor)
            })
        {
            return self.protocol_error("invalid editor branch page order, scope or cursor");
        }
        Ok(page)
    }

    /// Fork an ordinary branch at an exact retained revision. The current edit
    /// session is still bound to the branch selected when connecting.
    pub fn create_branch(&mut self, name: &str, from: ContentId) -> Result<CreatedBranch> {
        if !self.branches.create {
            return Err(Error::Input("editor branch creation is unavailable"));
        }
        #[derive(Deserialize)]
        struct Reply {
            branch: CreatedBranch,
        }
        let reply: Reply = self.request(Request::CreateBranch { name, from })?;
        if reply.branch.name != name || reply.branch.head != from {
            return self
                .protocol_error("editor branch creation returned an unexpected name or revision");
        }
        Ok(reply.branch)
    }

    /// Whether this connection permits deleting ordinary local branches.
    pub fn branch_deletion_available(&self) -> bool {
        self.branches.delete
    }

    /// Remove an ordinary local branch reference while preserving its history.
    /// Pass the observed head, or `None` only for an observed empty branch.
    /// After an uncertain response, list branches before repeating the request.
    pub fn delete_branch(&mut self, name: &str, expected_head: Option<ContentId>) -> Result<()> {
        if !self.branch_deletion_available() {
            return Err(Error::Input("editor branch deletion is unavailable"));
        }
        self.request_branch_deletion(
            name,
            Request::DeleteBranch {
                name,
                expected_head,
            },
        )
    }

    /// Whether this connection permits deleting branches with an ancestry guard.
    pub fn merged_branch_deletion_available(&self) -> bool {
        self.branches.delete_merged
    }

    /// Remove a branch only if its observed head is in the observed target history.
    /// After an uncertain response, list branches before repeating the request.
    pub fn delete_merged_branch(
        &mut self,
        name: &str,
        expected_head: ContentId,
        target: &str,
        expected_target_head: ContentId,
    ) -> Result<()> {
        if !self.merged_branch_deletion_available() {
            return Err(Error::Input("editor merged branch deletion is unavailable"));
        }
        self.request_branch_deletion(
            name,
            Request::DeleteMergedBranch {
                name,
                expected_head,
                target,
                expected_target_head,
            },
        )
    }

    fn request_branch_deletion(&mut self, name: &str, request: Request<'_>) -> Result<()> {
        #[derive(Deserialize)]
        struct DeletedBranch {
            name: String,
            deleted: bool,
            history_retained: bool,
        }
        #[derive(Deserialize)]
        struct Reply {
            branch: DeletedBranch,
        }
        let Reply { branch } = self.request(request)?;
        if branch.name != name || !branch.deleted || !branch.history_retained {
            return self.protocol_error("invalid editor branch deletion acknowledgement");
        }
        Ok(())
    }

    pub fn projection_export_available(&self) -> bool {
        self.projection_export
    }

    /// Export exact records for a retained revision. The host resolves the
    /// returned filename under the configured outbox and checks its checksum.
    pub fn export_projection(
        &mut self,
        revision: ContentId,
        declaration: ContentId,
    ) -> Result<ExportedProjection> {
        if !self.projection_export {
            return Err(Error::Input("editor projection export is unavailable"));
        }
        let exported: ExportedProjection = self.request(Request::ExportProjection {
            revision,
            declaration,
        })?;
        if !valid_projection(&exported, revision, declaration) {
            return self.protocol_error("invalid editor projection export receipt");
        }
        Ok(exported)
    }

    pub fn background_projection_export_available(&self) -> bool {
        self.background_projection_export
    }

    /// Start writing an exact projection. Poll this job to collect the file
    /// receipt, including after requesting cancellation.
    pub fn start_projection_export(
        &mut self,
        revision: ContentId,
        declaration: ContentId,
    ) -> Result<u64> {
        if !self.background_projection_export {
            return Err(Error::Input(
                "background editor projection export is unavailable",
            ));
        }
        if self.opening.is_some() {
            return Err(Error::Input(
                "an editor baseline job is already in progress",
            ));
        }
        let reply: OpeningReply<ProjectionExport> =
            self.request(Request::ExportProjectionStart {
                revision,
                declaration,
            })?;
        if reply.job != self.last_id
            || reply.revision != revision
            || reply.verified_records.is_none()
            || reply.state != ProjectionExport::Running
        {
            return self.protocol_error("invalid projection export start");
        }
        self.opening = Some(PendingOpening {
            job: reply.job,
            revision,
            cancelling: false,
            kind: BaselineJobKind::Export { declaration },
            verified_records: reply.verified_records,
        });
        Ok(reply.job)
    }

    pub fn poll_projection_export(&mut self, job: u64) -> Result<ProjectionExportProgress> {
        let pending = self.projection_job(job)?;
        let BaselineJobKind::Export { declaration } = pending.kind else {
            unreachable!("selected projection export job");
        };
        let reply: OpeningReply<ProjectionExport> =
            match self.request(Request::ExportProjectionPoll { job }) {
                Ok(reply) => reply,
                Err(error) => {
                    self.opening = None;
                    return Err(error);
                }
            };
        let Some(count) = reply.verified_records.filter(|_| pending.accepts(&reply)) else {
            return self.protocol_error("projection export identity or progress does not match");
        };
        match &reply.state {
            ProjectionExport::Running if !pending.cancelling => {}
            ProjectionExport::Cancelling if pending.cancelling => {}
            ProjectionExport::Cancelled if pending.cancelling => self.opening = None,
            ProjectionExport::Exported { projection }
                if valid_projection(projection, pending.revision, declaration)
                    && projection.records == count as u64 =>
            {
                self.opening = None;
            }
            _ => return self.protocol_error("invalid projection export state"),
        }
        if let Some(opening) = &mut self.opening {
            opening.verified_records = Some(count);
        }
        Ok(ProjectionExportProgress {
            state: reply.state,
            verified_records: count,
        })
    }

    pub fn cancel_projection_export(&mut self, job: u64) -> Result<()> {
        let pending = self.projection_job(job)?;
        let reply: OpeningReply<ProjectionExport> =
            self.request(Request::ExportProjectionCancel { job })?;
        if !pending.accepts(&reply) || reply.state != ProjectionExport::Cancelling {
            return self.protocol_error("invalid projection export cancellation");
        }
        self.opening = Some(PendingOpening {
            cancelling: true,
            verified_records: reply.verified_records,
            ..pending
        });
        Ok(())
    }

    fn projection_job(&self, job: u64) -> Result<PendingOpening> {
        self.opening
            .filter(|pending| {
                pending.job == job && matches!(pending.kind, BaselineJobKind::Export { .. })
            })
            .ok_or(Error::Input("unknown projection export job"))
    }

    pub fn received_update_preview_available(&self) -> bool {
        self.received_update_preview
    }

    /// Observe how an exact received head relates to the current working branch.
    /// A preview is not authority to replace any host state.
    pub fn preview_received_update(
        &mut self,
        working_head: ContentId,
        received_head: ContentId,
    ) -> Result<ReceivedUpdatePreview> {
        if !self.received_update_preview {
            return Err(Error::Input(
                "editor received update preview is unavailable",
            ));
        }
        let preview: ReceivedUpdatePreview = self.request(Request::PreviewReceivedUpdate {
            working_head,
            received_head,
        })?;
        let distance = preview.distance;
        if preview.working_head != working_head
            || preview.received_head != received_head
            || (working_head == received_head)
                != (distance.left_only == 0 && distance.right_only == 0)
            || (distance.shared == 0 && (distance.left_only == 0 || distance.right_only == 0))
        {
            return self.protocol_error("invalid received update preview");
        }
        Ok(preview)
    }

    /// Count revisions unique to either exact tip and shared by both.
    pub fn history_distance(
        &mut self,
        left: ContentId,
        right: ContentId,
    ) -> Result<HistoryDistance> {
        if !self.history_distance {
            return Err(Error::Input("editor history distance is unavailable"));
        }
        let reply: HistoryDistance = self.request(Request::HistoryDistance { left, right })?;
        let distance = reply.distance;
        let total = distance
            .left_only
            .checked_add(distance.right_only)
            .and_then(|only| only.checked_add(distance.shared));
        if reply.left != left
            || reply.right != right
            || reply.graph_report.revisions == 0
            || total != Some(reply.graph_report.revisions)
            || (left == right && (distance.left_only != 0 || distance.right_only != 0))
            || (left != right && distance.left_only == 0 && distance.right_only == 0)
            || (distance.shared == 0 && (distance.left_only == 0 || distance.right_only == 0))
        {
            return self.protocol_error("invalid editor history distance");
        }
        Ok(reply)
    }

    /// Whether this owner can list maximal common ancestors.
    pub fn merge_bases_available(&self) -> bool {
        self.merge_bases
    }

    /// Page maximal common ancestors for the same two immutable tips.
    pub fn merge_bases(
        &mut self,
        left: ContentId,
        right: ContentId,
        after: Option<ContentId>,
        limit: u16,
    ) -> Result<MergeBasePage> {
        if !self.merge_bases_available() || !(1..=MAX_MERGE_BASE_PAGE).contains(&limit) {
            return Err(Error::Input(
                "editor merge base query unavailable or invalid page size",
            ));
        }
        let reply: MergeBasePage = self.request(Request::MergeBases {
            left,
            right,
            after,
            limit,
        })?;
        let count = reply.bases.len();
        let limit = usize::from(limit);
        if reply.left != left
            || reply.right != right
            || reply.graph_report.revisions == 0
            || reply.total_bases > reply.graph_report.revisions
            || count > limit.min(reply.total_bases)
            || (after.is_none() && count != limit.min(reply.total_bases))
            || reply
                .bases
                .first()
                .is_some_and(|first| after.is_some_and(|after| *first <= after))
            || reply.bases.windows(2).any(|pair| pair[0] >= pair[1])
            || reply.next_after.is_some_and(|next| {
                count != limit || count >= reply.total_bases || reply.bases.last() != Some(&next)
            })
            || (after.is_none() && (count < reply.total_bases) != reply.next_after.is_some())
            || (left == right
                && (reply.total_bases != 1
                    || reply.bases.iter().any(|base| *base != left)
                    || (after.is_none_or(|after| after < left) && count != 1)))
        {
            return self.protocol_error("invalid editor merge base page");
        }
        Ok(reply)
    }

    /// Browse an immutable history. Pass the same tip and the returned
    /// offset to continue, even if a branch has advanced in the meantime.
    pub fn history(&mut self, tip: ContentId, offset: usize, limit: u16) -> Result<HistoryPage> {
        if !(1..=self.history_page_rows).contains(&limit) {
            return Err(Error::Input("invalid editor history page size"));
        }
        #[derive(Deserialize)]
        struct Reply {
            history: HistoryPage,
        }
        let page = self
            .request::<Reply>(Request::History { tip, offset, limit })?
            .history;
        if page.tip != tip
            || page.offset != offset
            || page.total_revisions == 0
            || offset > page.total_revisions
            || page.total_revisions != page.graph_report.revisions
        {
            return self.protocol_error("invalid editor history page scope");
        }
        let end = offset
            .saturating_add(usize::from(limit))
            .min(page.total_revisions);
        if page.revisions.len() != end - offset
            || page.next_offset != (end < page.total_revisions).then_some(end)
            || (offset == 0 && page.revisions.first().map(|row| row.revision) != Some(tip))
        {
            return self.protocol_error("invalid editor history page length or cursor");
        }
        let mut seen = std::collections::BTreeSet::new();
        for row in &page.revisions {
            if !seen.insert(row.revision)
                || row.parents.len() > bimv_core::revision::MAX_MERGE_PARENTS
                || row.parents.iter().any(|parent| seen.contains(parent))
            {
                return self.protocol_error("invalid editor history page graph order");
            }
        }
        Ok(page)
    }

    /// Available when the editor advertises bounded record reads.
    pub fn value_page_limits(&self) -> Option<ValuePageLimits> {
        self.value_page_limits
    }

    /// Read an ordered selection without changing the open edit session.
    /// Continue with the unconsumed suffix at the same revision.
    pub fn read_values(
        &mut self,
        revision: ContentId,
        elements: &[ElementId],
    ) -> Result<ValuePage> {
        let limits = self
            .value_page_limits
            .ok_or(Error::Input("editor record reads are unavailable"))?;
        if elements.is_empty() || elements.len() > limits.rows {
            return Err(Error::Input("invalid editor value page selection length"));
        }
        let page: ValuePage = self.request(Request::ReadValues { revision, elements })?;
        let rows = page.values.len();
        if page.revision != revision
            || rows == 0
            || rows > elements.len()
            || page.next_index != (rows < elements.len()).then_some(rows)
        {
            return self.protocol_error("invalid editor value page scope or cursor");
        }
        let mut remaining = limits.bytes;
        for (row, element) in page.values.iter().zip(elements) {
            if row.element != *element {
                return self.protocol_error("editor value page has an unexpected element");
            }
            match (&row.value, row.blob) {
                (None, None) => {}
                (Some(value), Some(blob)) if value.len() <= remaining && blob_id(value) == blob => {
                    remaining -= value.len();
                }
                _ => return self.protocol_error("invalid editor value page payload"),
            }
        }
        Ok(page)
    }

    /// Read and verify the declaration at one retained revision. A returned
    /// absence means the owner found no generic adapter declaration.
    pub fn revision_declaration(
        &mut self,
        revision: ContentId,
        cx: &mut OperationContext<'_>,
    ) -> Result<Option<RevisionDeclaration>> {
        if !self.revision_declarations {
            return Err(Error::Input("editor revision declarations are unavailable"));
        }
        #[derive(Deserialize)]
        struct Reply {
            revision: ContentId,
            #[serde(deserialize_with = "present_option")]
            declaration_id: Option<ContentId>,
            #[serde(deserialize_with = "present_option")]
            declaration: Option<AdapterDeclaration>,
        }
        let reply: Reply = self.request(Request::RevisionDeclaration { revision })?;
        if reply.revision != revision {
            return self.protocol_error("editor declaration returned an unexpected revision");
        }
        match (reply.declaration_id, reply.declaration) {
            (None, None) => Ok(None),
            (Some(id), Some(declaration)) if declaration.project == self.target.project => {
                let canonical = codec::encode_declaration(&declaration, cx)
                    .map_err(Error::DeclarationVerification)?;
                if ContentId::hash(&canonical) != id {
                    return self.protocol_error("editor declaration commitment mismatch");
                }
                Ok(Some(RevisionDeclaration { id, declaration }))
            }
            _ => self.protocol_error("invalid editor declaration fields or project"),
        }
    }

    /// Start an overlay between revisions with identical verified adapter
    /// declarations. The host still interprets element identities and geometry.
    pub fn start_checked_overlay(
        &mut self,
        before: ContentId,
        after: ContentId,
        cx: &mut OperationContext<'_>,
    ) -> Result<ComparisonStatus> {
        if self.comparison.is_some() {
            return Err(Error::Input("discard the current editor comparison first"));
        }
        let first = self
            .revision_declaration(before, cx)?
            .ok_or(Error::Input("before revision has no adapter declaration"))?;
        let descriptor = &first.declaration.descriptor;
        if descriptor.reconstruction != bimv_core::adapter::ReconstructionKind::ExactRecords
            || descriptor.identity == bimv_core::adapter::IdentityKind::RepresentationOnly
        {
            return Err(Error::Input(
                "adapter declaration does not support element overlays",
            ));
        }
        if before != after {
            let second = self
                .revision_declaration(after, cx)?
                .ok_or(Error::Input("after revision has no adapter declaration"))?;
            if first != second {
                return Err(Error::Input(
                    "revisions have different adapter declarations",
                ));
            }
        }
        self.start_comparison(before, after, Some(first.id))
    }

    /// Start a background comparison. Supply the exact expected declaration
    /// for an overlay. Omitting it requests a raw stored-record comparison.
    pub fn start_comparison(
        &mut self,
        before: ContentId,
        after: ContentId,
        declaration_id: Option<ContentId>,
    ) -> Result<ComparisonStatus> {
        let limits = self
            .comparison_limits
            .ok_or(Error::Input("editor background comparison is unavailable"))?;
        if self.comparison.is_some() {
            return Err(Error::Input("discard the current editor comparison first"));
        }
        let request = match declaration_id {
            Some(declaration_id) if limits.guarded => Request::CompareOverlayStart {
                before,
                after,
                declaration_id,
            },
            Some(_) => return Err(Error::Input("editor guarded comparison is unavailable")),
            None => Request::CompareStart { before, after },
        };
        let status: ComparisonStatus = self.request(request)?;
        let job = ActiveComparison {
            id: self.last_id,
            before,
            after,
        };
        if status.state != ComparisonState::Running {
            return self.protocol_error("editor comparison did not start in the running state");
        }
        self.validate_comparison(&status, job, None)?;
        self.comparison = Some(job);
        Ok(status)
    }

    /// Poll the active comparison and retrieve an ordered page when ready.
    pub fn poll_comparison(&mut self, offset: usize, limit: u16) -> Result<ComparisonStatus> {
        let job = self
            .comparison
            .ok_or(Error::Input("no active editor comparison"))?;
        let limits = self
            .comparison_limits
            .expect("active comparison has negotiated limits");
        if !(1..=limits.page_rows).contains(&limit) || offset > limits.changes {
            return Err(Error::Input("invalid editor comparison page bounds"));
        }
        let status: ComparisonStatus = self.request(Request::ComparePoll {
            job: job.id,
            offset,
            limit,
        })?;
        self.validate_comparison(&status, job, Some((offset, limit)))?;
        Ok(status)
    }

    /// Request cancellation and poll until the worker reaches a terminal state.
    pub fn cancel_comparison(&mut self) -> Result<ComparisonStatus> {
        let job = self
            .comparison
            .ok_or(Error::Input("no active editor comparison"))?;
        let status: ComparisonStatus = self.request(Request::CompareCancel { job: job.id })?;
        if status.state == ComparisonState::Running {
            return self.protocol_error("editor did not acknowledge comparison cancellation");
        }
        self.validate_comparison(&status, job, None)?;
        Ok(status)
    }

    /// Release a completed, failed or cancelled comparison.
    pub fn discard_comparison(&mut self) -> Result<()> {
        let job = self
            .comparison
            .ok_or(Error::Input("no active editor comparison"))?;
        let _: Done = self.request(Request::CompareDiscard { job: job.id })?;
        self.comparison = None;
        Ok(())
    }

    fn validate_comparison(
        &mut self,
        status: &ComparisonStatus,
        job: ActiveComparison,
        poll: Option<(usize, u16)>,
    ) -> Result<()> {
        if status.job != job.id
            || status.before != job.before
            || status.after != job.after
            || status.failure.is_some() != (status.state == ComparisonState::Failed)
            || status.page.is_some() != (status.state == ComparisonState::Ready && poll.is_some())
        {
            return self.protocol_error("invalid editor comparison scope or state");
        }
        if let (Some(page), Some((offset, limit))) = (&status.page, poll) {
            let maximum = self
                .comparison_limits
                .expect("comparison has negotiated limits")
                .changes;
            let end = offset
                .saturating_add(usize::from(limit))
                .min(page.total_changes);
            if page.offset != offset
                || offset > page.total_changes
                || page.total_changes > maximum
                || page.changes.len() != end.saturating_sub(offset)
                || page.next_offset != (end < page.total_changes).then_some(end)
                || page
                    .changes
                    .windows(2)
                    .any(|pair| pair[0].element >= pair[1].element)
                || page.changes.iter().any(|row| row.before == row.after)
                || (job.before == job.after && page.total_changes != 0)
            {
                return self.protocol_error("invalid editor comparison page");
            }
        }
        Ok(())
    }

    /// Compare selected record commitments using the exact adapter declaration
    /// at both revisions. The host can fetch changed values with `read_values`.
    pub fn compare_overlay_selection(
        &mut self,
        before: ContentId,
        after: ContentId,
        declaration_id: ContentId,
        elements: &[ElementId],
    ) -> Result<Vec<OverlayChange>> {
        let limit = self
            .overlay_selection_rows
            .ok_or(Error::Input("editor overlay selection is unavailable"))?;
        if elements.is_empty() || elements.len() > limit {
            return Err(Error::Input("invalid editor overlay selection length"));
        }
        let reply: OverlaySelection = self.request(Request::CompareOverlaySelection {
            before,
            after,
            declaration_id,
            elements,
        })?;
        if reply.before != before || reply.after != after || reply.changes.len() > elements.len() {
            return self.protocol_error("invalid editor overlay selection scope");
        }
        let mut by_element = std::collections::BTreeMap::new();
        for row in &reply.changes {
            let pair = (row.before, row.after);
            if row.before == row.after
                || by_element
                    .insert(row.element, pair)
                    .is_some_and(|old| old != pair)
            {
                return self.protocol_error("inconsistent editor overlay change");
            }
        }
        if !elements
            .iter()
            .filter(|element| by_element.contains_key(element))
            .copied()
            .eq(reply.changes.iter().map(|row| row.element))
        {
            return self.protocol_error("editor overlay changes do not match selection order");
        }
        if before == after && !reply.changes.is_empty() {
            return self.protocol_error("editor reported changes within one revision");
        }
        Ok(reply.changes)
    }

    /// Whether this owner can synchronously discover cached model deltas.
    pub fn cached_delta_pages_available(&self) -> bool {
        self.cached_delta_pages
    }

    /// Scan one page synchronously. Separate calls observe the cache afresh.
    pub fn cached_deltas(
        &mut self,
        after: Option<ContentId>,
        limit: u16,
    ) -> Result<CachedDeltaPage> {
        if !self.cached_delta_pages_available() {
            return Err(Error::Input("editor cache discovery is unavailable"));
        }
        if !(1..=MAX_CACHED_DELTA_ROWS).contains(&limit) {
            return Err(Error::Input("invalid cached delta page size"));
        }
        #[derive(Deserialize)]
        struct Reply {
            cache: CachedDeltaPage,
        }
        let Reply { cache } = self.request(Request::CachedDeltas { after, limit })?;
        self.validate_cached_delta_page(after, limit, &cache)?;
        Ok(cache)
    }

    pub fn background_cached_delta_pages(&self) -> bool {
        self.background_cached_delta_pages
    }

    /// Begin a verified read-only scan of the configured transfer cache.
    pub fn start_cached_delta_page(
        &mut self,
        after: Option<ContentId>,
        limit: u16,
    ) -> Result<CachedDeltaJob> {
        if !self.background_cached_delta_pages {
            return Err(Error::Input(
                "editor background cache discovery is unavailable",
            ));
        }
        if !(1..=MAX_CACHED_DELTA_ROWS).contains(&limit) {
            return Err(Error::Input("invalid cached delta page size"));
        }
        let reply: CachedDeltaReply = self.request(Request::CachedDeltasStart { after, limit })?;
        if reply.job != self.last_id || reply.status != CachedDeltaStatus::Running {
            return self.protocol_error("invalid cached delta job acknowledgement");
        }
        Ok(CachedDeltaJob {
            id: reply.job,
            after,
            limit,
        })
    }

    /// Read the current result. The host can issue other requests between polls.
    pub fn cached_delta_status(&mut self, job: CachedDeltaJob) -> Result<CachedDeltaStatus> {
        if !self.background_cached_delta_pages {
            return Err(Error::Input(
                "editor background cache discovery is unavailable",
            ));
        }
        let reply = self.request(Request::CachedDeltasStatus { job: job.id })?;
        self.validate_cached_delta(job, reply)
    }

    /// Whether this connection supports cancelling background cache discovery.
    pub fn cached_delta_cancellation_available(&self) -> bool {
        self.cancel_cached_delta_pages
    }

    /// Request cancellation of a scan. Poll until the worker has released its slot.
    pub fn cancel_cached_delta_page(&mut self, job: CachedDeltaJob) -> Result<CachedDeltaStatus> {
        if !self.cached_delta_cancellation_available() {
            return Err(Error::Input(
                "editor cache discovery cancellation is unavailable",
            ));
        }
        let reply = self.request(Request::CachedDeltasCancel { job: job.id })?;
        self.validate_cached_delta(job, reply)
    }

    /// Whether a completed background scan can be paged without rescanning.
    pub fn cached_delta_observation_pages_available(&self) -> bool {
        self.cached_delta_observation_pages
    }

    /// Retrieve another page of the completed job without rereading the cache.
    /// The page is an observation of the original scan, and intake verifies current bytes.
    pub fn cached_delta_page(
        &mut self,
        job: CachedDeltaJob,
        after: Option<ContentId>,
        limit: u16,
    ) -> Result<CachedDeltaPage> {
        if !self.cached_delta_observation_pages_available() {
            return Err(Error::Input(
                "editor retained cache observation pages are unavailable",
            ));
        }
        if !(1..=MAX_CACHED_DELTA_ROWS).contains(&limit) {
            return Err(Error::Input("invalid cached delta page size"));
        }
        let reply = self.request(Request::CachedDeltasPage {
            job: job.id,
            after,
            limit,
        })?;
        match self.validate_cached_delta(
            CachedDeltaJob {
                id: job.id,
                after,
                limit,
            },
            reply,
        )? {
            CachedDeltaStatus::Ready { cache } => Ok(cache),
            _ => self.protocol_error("invalid retained cache observation reply"),
        }
    }

    fn validate_cached_delta(
        &mut self,
        job: CachedDeltaJob,
        reply: CachedDeltaReply,
    ) -> Result<CachedDeltaStatus> {
        if reply.job != job.id {
            return self.protocol_error("unexpected cached delta job");
        }
        if let CachedDeltaStatus::Ready { cache } = &reply.status {
            self.validate_cached_delta_page(job.after, job.limit, cache)?;
        }
        Ok(reply.status)
    }

    fn validate_cached_delta_page(
        &mut self,
        after: Option<ContentId>,
        limit: u16,
        cache: &CachedDeltaPage,
    ) -> Result<()> {
        let mut previous = after;
        for row in &cache.transfers {
            if row.project != self.target.project
                || previous.is_some_and(|id| row.id <= id)
                || row.total_chunks == 0
                || row.retained_chunks.checked_add(row.missing_chunks) != Some(row.total_chunks)
                || row.transport_complete != (row.missing_chunks == 0)
                || (row.assembly_verified && !row.assembly_present)
            {
                return self.protocol_error("invalid cached delta row");
            }
            previous = Some(row.id);
        }
        if cache.transfers.len() > usize::from(limit)
            || cache.next.is_some_and(|next| {
                cache.transfers.len() != usize::from(limit) || Some(next) != previous
            })
        {
            return self.protocol_error("invalid cached delta pagination");
        }
        Ok(())
    }

    /// Select retained revision hints for an incremental model download.
    /// The result can be serialized directly as an SSH offer file.
    pub fn offer_delta_bases(&mut self, branches: &[&str], limit: usize) -> Result<DeltaBaseOffer> {
        if !self.delta_offers {
            return Err(Error::Input("editor delta offers are unavailable"));
        }
        if !(1..=MAX_DELTA_BASE_CANDIDATES).contains(&branches.len())
            || !(1..=MAX_DELTA_BASE_CANDIDATES).contains(&limit)
            || branches
                .iter()
                .any(|name| name.is_empty() || name.len() > 128)
        {
            return Err(Error::Input("invalid delta offer selection"));
        }
        #[derive(Deserialize)]
        struct Reply {
            offer: DeltaBaseOffer,
        }
        let Reply { offer } = self.request(Request::OfferDelta { branches, limit })?;
        if offer.project != self.target.project
            || offer.version != 1
            || offer.candidates.is_empty()
            || offer.candidates.len() > limit
            || offer.candidates.iter().collect::<BTreeSet<_>>().len() != offer.candidates.len()
        {
            return self.protocol_error("invalid delta base offer");
        }
        Ok(offer)
    }

    pub fn delta_intake(&self) -> bool {
        self.delta_intake
    }

    pub fn background_delta_preparation_available(&self) -> bool {
        self.background_delta_preparation
    }

    /// Assemble and verify the exact cached artifact without importing it.
    pub fn start_delta_preparation(&mut self, cached: &CachedDelta) -> Result<u64> {
        self.require_complete_delta(cached)?;
        if !self.background_delta_preparation {
            return Err(Error::Input("background delta preparation is unavailable"));
        }
        if self.opening.is_some() || self.delta_preparation.is_some() {
            return Err(Error::Input(
                "finish the current editor job or prepared delta first",
            ));
        }
        let reply: OpeningReply<DeltaPreparation> = self.request(Request::PrepareDeltaStart {
            transfer: cached.id,
            checksum: cached.checksum,
            revision: cached.delta_head,
        })?;
        if reply.job != self.last_id
            || reply.revision != cached.delta_head
            || reply.verified_records != Some(0)
            || reply.state != DeltaPreparation::Running
        {
            return self.protocol_error("invalid delta preparation start");
        }
        self.delta_preparation = Some(PendingDeltaPreparation {
            job: reply.job,
            cached: cached.clone(),
            state: reply.state,
        });
        Ok(reply.job)
    }

    pub fn poll_delta_preparation(&mut self, job: u64) -> Result<DeltaPreparation> {
        let pending = self.delta_preparation(job)?;
        if pending.state == DeltaPreparation::DeltaReady {
            return Ok(DeltaPreparation::DeltaReady);
        }
        let revision = pending.cached.delta_head;
        let state = pending.state;
        let reply: OpeningReply<DeltaPreparation> =
            match self.request(Request::PrepareDeltaPoll { job }) {
                Ok(reply) => reply,
                Err(error) => {
                    self.delta_preparation = None;
                    return Err(error);
                }
            };
        let valid_transition = matches!(
            (state, reply.state),
            (
                DeltaPreparation::Running,
                DeltaPreparation::Running | DeltaPreparation::DeltaReady
            ) | (
                DeltaPreparation::Cancelling,
                DeltaPreparation::Cancelling | DeltaPreparation::Cancelled
            )
        );
        if reply.job != job
            || reply.revision != revision
            || reply.verified_records != Some(0)
            || !valid_transition
        {
            return self.protocol_error("invalid delta preparation progress");
        }
        if reply.state == DeltaPreparation::Cancelled {
            self.delta_preparation = None;
        } else if let Some(pending) = &mut self.delta_preparation {
            pending.state = reply.state;
        }
        Ok(reply.state)
    }

    /// Request cancellation, then poll until the worker has released its slot.
    pub fn cancel_delta_preparation(&mut self, job: u64) -> Result<()> {
        let pending = self.delta_preparation(job)?;
        if pending.state == DeltaPreparation::DeltaReady {
            return Err(Error::Input("discard the collected delta instead"));
        }
        let revision = pending.cached.delta_head;
        let reply: OpeningReply<DeltaPreparation> =
            self.request(Request::PrepareDeltaCancel { job })?;
        if reply.job != job
            || reply.revision != revision
            || reply.verified_records != Some(0)
            || reply.state != DeltaPreparation::Cancelling
        {
            return self.protocol_error("invalid delta preparation cancellation");
        }
        if let Some(pending) = &mut self.delta_preparation {
            pending.state = reply.state;
        }
        Ok(())
    }

    /// Consume the collected delta and retain its exact revision. An unknown
    /// outcome can be reconciled with `import_cached_delta` and the original row.
    pub fn import_prepared_delta(&mut self, job: u64) -> Result<ImportedDelta> {
        let cached = self.prepared_delta(job)?.cached.clone();
        let reply = self.request(Request::ImportPreparedDelta { job });
        self.delta_preparation = None;
        let ImportedDeltaReply { delta } = reply?;
        self.validate_delta_receipt(&cached, &delta)?;
        Ok(delta)
    }

    pub fn background_delta_import_available(&self) -> bool {
        self.background_delta_import
    }

    /// Consume the collected preparation and start atomic intake. Keep the
    /// original cache row to reconcile an unknown outcome after reconnection.
    pub fn start_prepared_delta_import(&mut self, job: u64) -> Result<u64> {
        if !self.background_delta_import {
            return Err(Error::Input("background delta import is unavailable"));
        }
        let cached = self.prepared_delta(job)?.cached.clone();
        if self.opening.is_some() || self.delta_import.is_some() {
            return Err(Error::Input("finish the current editor job first"));
        }
        let reply: OpeningReply<DeltaIntake> =
            self.request(Request::ImportPreparedDeltaStart { job })?;
        if reply.job != self.last_id
            || reply.job == job
            || reply.revision != cached.delta_head
            || reply.verified_records != Some(0)
            || reply.state != DeltaIntake::Running
            || reply
                .working_head_before_import
                .as_ref()
                .is_some_and(|observation| observation.branch != self.target.branch)
        {
            return self.protocol_error("invalid background delta import start");
        }
        self.delta_preparation = None;
        self.delta_import = Some(PendingDeltaIntake {
            job: reply.job,
            cached,
            working_head_before_import: reply.working_head_before_import,
        });
        Ok(reply.job)
    }

    pub fn working_head_before_delta_import(
        &self,
        job: u64,
    ) -> Result<Option<&WorkingHeadObservation>> {
        Ok(self
            .pending_delta_intake(job)?
            .working_head_before_import
            .as_ref())
    }

    fn pending_delta_intake(&self, job: u64) -> Result<&PendingDeltaIntake> {
        self.ensure_open()?;
        self.delta_import
            .as_ref()
            .filter(|pending| pending.job == job)
            .ok_or(Error::Input("unknown background delta import job"))
    }

    pub fn poll_prepared_delta_import(&mut self, job: u64) -> Result<DeltaIntake> {
        let revision = self.pending_delta_intake(job)?.cached.delta_head;
        let reply: OpeningReply<DeltaIntake> =
            match self.request(Request::ImportPreparedDeltaPoll { job }) {
                Ok(reply) => reply,
                Err(error) => {
                    self.delta_import = None;
                    return Err(error);
                }
            };
        if reply.job != job || reply.revision != revision || reply.verified_records != Some(0) {
            return self.protocol_error("invalid background delta import progress");
        }
        if let DeltaIntake::DeltaImported { delta } = &reply.state {
            let pending = self.delta_import.take().expect("checked delta import job");
            self.validate_delta_receipt(&pending.cached, delta)?;
        }
        Ok(reply.state)
    }

    pub fn discard_prepared_delta(&mut self, job: u64) -> Result<()> {
        self.prepared_delta(job)?;
        let _: Done = self.request(Request::DiscardPreparedDelta { job })?;
        self.delta_preparation = None;
        Ok(())
    }

    fn delta_preparation(&self, job: u64) -> Result<&PendingDeltaPreparation> {
        self.ensure_open()?;
        self.delta_preparation
            .as_ref()
            .filter(|pending| pending.job == job)
            .ok_or(Error::Input("unknown delta preparation job"))
    }

    fn prepared_delta(&self, job: u64) -> Result<&PendingDeltaPreparation> {
        let pending = self.delta_preparation(job)?;
        if pending.state != DeltaPreparation::DeltaReady {
            return Err(Error::Input("delta has not been collected"));
        }
        Ok(pending)
    }

    /// Retain the selected cache artifact and reconcile an uncertain outcome
    /// by repeating the same request. The server verifies the artifact again.
    pub fn import_cached_delta(&mut self, cached: &CachedDelta) -> Result<ImportedDelta> {
        self.require_complete_delta(cached)?;
        let ImportedDeltaReply { delta } = self.request(Request::ImportDelta {
            transfer: cached.id,
            checksum: cached.checksum,
        })?;
        self.validate_delta_receipt(cached, &delta)?;
        Ok(delta)
    }

    fn require_complete_delta(&self, cached: &CachedDelta) -> Result<()> {
        self.ensure_open()?;
        if !self.delta_intake {
            return Err(Error::Input("editor delta intake is unavailable"));
        }
        if cached.project != self.target.project
            || !cached.transport_complete
            || cached.missing_chunks != 0
            || cached.total_chunks == 0
            || cached.retained_chunks != cached.total_chunks
        {
            return Err(Error::Input(
                "cached delta is incomplete or belongs to another project",
            ));
        }
        Ok(())
    }

    fn validate_delta_receipt(
        &mut self,
        cached: &CachedDelta,
        delta: &ImportedDelta,
    ) -> Result<()> {
        if delta.project != cached.project
            || delta.head != cached.delta_head
            || delta.checksum != cached.checksum
            || delta.bundle_bytes != cached.total_bytes
            || delta.objects_inserted > delta.objects
            || delta.received_ref != format!("received/closure/{}", delta.head)
        {
            return self.protocol_error("invalid cached delta import receipt");
        }
        Ok(())
    }

    pub fn retained_ref_event_pages_available(&self) -> bool {
        self.retained_ref_event_pages
    }

    /// List immutable event metadata already retained by the local repository.
    pub fn retained_ref_events(
        &mut self,
        after: Option<TransactionId>,
        limit: u16,
    ) -> Result<RetainedRefEventPage> {
        if !self.retained_ref_event_pages {
            return Err(Error::Input(
                "editor retained reference-event pages are unavailable",
            ));
        }
        if !(1..=bimv_core::ref_event::MAX_RETAINED_REF_EVENT_ROWS).contains(&limit) {
            return Err(Error::Input("invalid retained reference-event page size"));
        }
        let result: RetainedRefEventPage =
            self.request(Request::RetainedRefEvents { after, limit })?;
        let mut previous = after;
        for row in &result.events {
            if previous.is_some_and(|id| row.transaction <= id)
                || row.source.is_empty()
                || row.source.len() > 128
            {
                return self.protocol_error("invalid retained reference-event row");
            }
            previous = Some(row.transaction);
        }
        if result.events.len() > usize::from(limit)
            || result.next.is_some_and(|next| {
                result.events.len() != usize::from(limit) || Some(next) != previous
            })
        {
            return self.protocol_error("invalid retained reference-event pagination");
        }
        Ok(result)
    }

    pub fn cached_ref_event_pages_available(&self) -> bool {
        self.cached_ref_event_pages
    }

    /// Scan one event page synchronously. Separate calls observe the cache afresh.
    pub fn cached_ref_events(
        &mut self,
        after: Option<ContentId>,
        limit: u16,
    ) -> Result<CachedRefEventPage> {
        if !self.cached_ref_event_pages {
            return Err(Error::Input(
                "editor reference-event cache discovery is unavailable",
            ));
        }
        if !(1..=MAX_CACHED_DELTA_ROWS).contains(&limit) {
            return Err(Error::Input("invalid cached reference-event page size"));
        }
        #[derive(Deserialize)]
        struct Reply {
            cache: CachedRefEventPage,
        }
        let Reply { cache } = self.request(Request::CachedRefEvents { after, limit })?;
        let mut previous = after;
        for row in &cache.transfers {
            if row.project != self.target.project
                || previous.is_some_and(|id| row.id <= id)
                || row.total_bytes == 0
                || row.total_chunks == 0
                || row.retained_chunks.checked_add(row.missing_chunks) != Some(row.total_chunks)
                || row.transport_complete != (row.missing_chunks == 0)
                || (row.assembly_verified && !row.assembly_present)
            {
                return self.protocol_error("invalid cached reference-event row");
            }
            previous = Some(row.id);
        }
        if cache.transfers.len() > usize::from(limit)
            || cache.next.is_some_and(|next| {
                cache.transfers.len() != usize::from(limit) || Some(next) != previous
            })
        {
            return self.protocol_error("invalid cached reference-event pagination");
        }
        Ok(cache)
    }

    pub fn ref_event_intake(&self) -> bool {
        self.ref_event_intake
    }

    /// Retain the exact selected event and its dependencies from the local
    /// receive cache. Use the same identifiers to retry an uncertain outcome.
    pub fn import_cached_ref_event(
        &mut self,
        transfer: ContentId,
        checksum: ContentId,
        event: ContentId,
    ) -> Result<ImportedRefEvent> {
        if !self.ref_event_intake {
            return Err(Error::Input("editor reference-event intake is unavailable"));
        }
        let reply: ImportedRefEvent = self.request(Request::ImportRefEvent {
            transfer,
            checksum,
            event,
        })?;
        let received = &reply.received;
        let capsule = &received.capsule;
        if reply.transfer != transfer
            || reply.checksum != checksum
            || capsule.project != self.target.project
            || capsule.event != event
            || capsule.bytes == 0
            || received.objects_inserted > capsule.objects
            || received.receipts_inserted > capsule.receipts
            || (received.replayed
                && (received.objects_inserted != 0 || received.receipts_inserted != 0))
        {
            return self.protocol_error("invalid cached reference-event import receipt");
        }
        Ok(reply)
    }

    pub fn background_open_edit_available(&self) -> bool {
        self.background_open_edit
    }

    /// Start verification without installing an edit session. Poll to collect
    /// the verified session, or cancel and poll until cancellation completes.
    pub fn start_open_edit(&mut self, revision: ContentId) -> Result<u64> {
        if !self.background_open_edit {
            return Err(Error::Input("background edit opening is unavailable"));
        }
        if self.opening.is_some() {
            return Err(Error::Input("an edit opening is already in progress"));
        }
        let reply: OpeningReply = self.request(Request::OpenEditStart { revision })?;
        if reply.job != self.last_id
            || reply.revision != revision
            || reply.state != EditOpening::Running
        {
            return self.protocol_error("invalid edit opening start");
        }
        self.opening = Some(PendingOpening {
            job: reply.job,
            revision,
            cancelling: false,
            kind: BaselineJobKind::Open,
            verified_records: reply.verified_records,
        });
        Ok(reply.job)
    }

    pub fn poll_open_edit(&mut self, job: u64) -> Result<EditOpening> {
        Ok(self.poll_open_edit_progress(job)?.state)
    }

    pub fn poll_open_edit_progress(&mut self, job: u64) -> Result<EditOpeningProgress> {
        let pending = self
            .opening
            .filter(|pending| pending.job == job && pending.kind == BaselineJobKind::Open)
            .ok_or(Error::Input("unknown edit opening job"))?;
        let reply: OpeningReply = match self.request(Request::OpenEditPoll { job }) {
            Ok(reply) => reply,
            Err(error) => {
                self.opening = None;
                return Err(error);
            }
        };
        if !pending.accepts(&reply) {
            return self.protocol_error("edit opening identity or progress does not match");
        }
        if let Some(opening) = &mut self.opening {
            opening.verified_records = reply.verified_records;
        }
        match &reply.state {
            EditOpening::Running if !pending.cancelling => {}
            EditOpening::Cancelling if pending.cancelling => {}
            EditOpening::Cancelled if pending.cancelling => self.opening = None,
            EditOpening::Opened { session }
                if !pending.cancelling
                    && session.revision == pending.revision
                    && reply
                        .verified_records
                        .is_none_or(|count| count == session.records) =>
            {
                self.opening = None;
            }
            _ => return self.protocol_error("invalid edit opening state"),
        }
        Ok(EditOpeningProgress {
            state: reply.state,
            verified_records: reply.verified_records,
        })
    }

    pub fn cancel_open_edit(&mut self, job: u64) -> Result<()> {
        let pending = self
            .opening
            .filter(|pending| pending.job == job && pending.kind == BaselineJobKind::Open)
            .ok_or(Error::Input("unknown edit opening job"))?;
        let reply: OpeningReply = self.request(Request::OpenEditCancel { job })?;
        if !pending.accepts(&reply) || reply.state != EditOpening::Cancelling {
            return self.protocol_error("invalid edit opening cancellation");
        }
        self.opening = Some(PendingOpening {
            cancelling: true,
            verified_records: reply.verified_records,
            ..pending
        });
        Ok(())
    }

    pub fn open_edit(&mut self, revision: ContentId) -> Result<EditSession> {
        let reply: Opened = self.request(Request::OpenEdit { revision })?;
        if reply.session.revision != revision {
            return self.protocol_error("opened an unexpected revision");
        }
        Ok(reply.session)
    }

    pub fn background_recover_edit_file_available(&self) -> bool {
        self.background_recover_edit_file
    }

    /// Read and verify the retained inbox file on the same worker as
    /// inline recovery. Collect or cancel it with the recovery job API.
    pub fn start_recover_edit_file(&mut self, file: &EditBatchFile) -> Result<u64> {
        self.require_batch_file(file)?;
        if !self.background_recover_edit_file {
            return Err(Error::Input(
                "background batch file recovery is unavailable",
            ));
        }
        self.start_recover_request(
            Request::RecoverEditFileStart {
                digest: file.digest,
                revision: file.base,
            },
            file.base,
        )
    }

    pub fn edit_batch_file_limits(&self) -> Option<EditBatchFileLimits> {
        self.edit_batch_file_limits
    }

    /// Encode exact bytes for the host to publish under the returned filename
    /// in its private inbox. Keep those bytes and their descriptor for recovery.
    pub fn encode_edit_batch_file(&self, batch: &RecordBatch) -> Result<(EditBatchFile, Vec<u8>)> {
        let mut bytes = Vec::new();
        let file = self.write_edit_batch_file(batch, &mut bytes)?;
        Ok((file, bytes))
    }

    /// Stream exact JSON to an unpublished host-owned output. The host can
    /// publish it under the returned filename after flushing and syncing
    /// its storage. On error, discard any partial output.
    pub fn write_edit_batch_file(
        &self,
        batch: &RecordBatch,
        output: impl Write,
    ) -> Result<EditBatchFile> {
        self.require_target(batch)?;
        let limits = self
            .edit_batch_file_limits
            .ok_or(Error::Input("editor batch file input is unavailable"))?;
        for change in &batch.changes {
            if let Some(value) = &change.value {
                let size = codec::record_envelope_len(
                    change.address.namespace.len(),
                    change.address.key.len(),
                    value.len(),
                );
                if !size.is_ok_and(|bytes| bytes <= limits.max_envelope_bytes) {
                    return Err(Error::Input("editor record exceeds envelope size"));
                }
            }
        }
        let mut writer = BatchFileWriter {
            output,
            hash: Sha256::new(),
            bytes: 0,
            maximum: limits.max_file_bytes,
            exceeds_limit: false,
        };
        let written = {
            let mut buffered = BufWriter::with_capacity(64 << 10, &mut writer);
            serde_json::to_writer(&mut buffered, &BatchRef::from(batch))
                .map_err(io::Error::other)
                .and_then(|()| buffered.flush())
        };
        if writer.exceeds_limit {
            return Err(Error::Input("editor batch exceeds file size"));
        }
        written.map_err(Error::BatchFileWrite)?;
        Ok(EditBatchFile {
            project: batch.project,
            branch: batch.branch.clone(),
            base: batch.base,
            declaration: batch.declaration,
            digest: ContentId::from_bytes(writer.hash.finalize().into()),
            bytes: writer.bytes,
        })
    }

    /// Prepare a batch whose exact bytes the host has published in the inbox.
    pub fn prepare_edit_file(&mut self, file: &EditBatchFile) -> Result<()> {
        self.require_batch_file(file)?;
        self.prepare_edit_request(
            Request::PrepareEditFile {
                digest: file.digest,
            },
            file.base,
            file.declaration,
        )
    }

    /// Look up the original transaction through its retained inbox file.
    pub fn recover_edit_file(&mut self, file: &EditBatchFile) -> Result<RecoveredEdit> {
        self.require_batch_file(file)?;
        self.recover_edit_request(
            Request::RecoverEditFile {
                digest: file.digest,
            },
            file.base,
        )
    }

    /// The caller retains the exact batch for retries and acknowledgement
    /// recovery. Preparing stages the batch. It does not publish a revision.
    pub fn prepare_edit(&mut self, batch: &RecordBatch) -> Result<()> {
        self.require_target(batch)?;
        self.prepare_edit_request(
            Request::PrepareEdit {
                batch: batch.into(),
            },
            batch.base,
            batch.declaration,
        )
    }

    fn prepare_edit_request(
        &mut self,
        request: Request<'_>,
        base: ContentId,
        declaration: ContentId,
    ) -> Result<()> {
        if self.pending.is_some() {
            return Err(Error::Input(
                "discard the retained edit before preparing another",
            ));
        }
        let reply: Prepared = self.request(request)?;
        if reply.token != self.last_id {
            return self.protocol_error("prepared token does not match its request");
        }
        self.pending = Some(PendingEdit {
            token: reply.token,
            base,
            declaration,
            acknowledged: None,
        });
        Ok(())
    }

    /// Commit the current prepared batch. Repeating this call while the
    /// connection survives asks for the existing receipt. The host must
    /// handle an unknown outcome before sending any replacement edit.
    pub fn commit_edit(&mut self) -> Result<CommittedEdit> {
        let mut pending = self.pending_edit()?;
        let reply: CommittedEdit = self.request(Request::CommitEdit {
            token: pending.token,
        })?;
        let receipt = &reply.receipt;
        if reply.semantically_validated
            || !receipt.is_local_draft_for(pending.base)
            || reply.session.declaration != pending.declaration
            || (!receipt.replayed && reply.session.revision != receipt.revision)
            || pending
                .acknowledged
                .is_some_and(|revision| !receipt.replayed || revision != receipt.revision)
        {
            return self.protocol_error("invalid local edit acknowledgement");
        }
        pending.acknowledged = Some(receipt.revision);
        self.pending = Some(pending);
        Ok(reply)
    }

    /// Release the retained batch and token, including after a durable commit.
    pub fn discard_edit(&mut self) -> Result<()> {
        let token = self.pending_edit()?.token;
        let _: Done = self.request(Request::DiscardEdit { token })?;
        self.pending = None;
        Ok(())
    }

    pub fn close_edit(&mut self) -> Result<()> {
        let _: Done = self.request(Request::CloseEdit)?;
        Ok(())
    }

    /// Look up the exact saved batch. A verified miss leaves reconciliation
    /// and any subsequent attempt to the host.
    pub fn recover_edit(&mut self, batch: &RecordBatch) -> Result<RecoveredEdit> {
        self.require_target(batch)?;
        self.recover_edit_request(
            Request::RecoverEdit {
                batch: batch.into(),
            },
            batch.base,
        )
    }

    fn recover_edit_request(
        &mut self,
        request: Request<'_>,
        base: ContentId,
    ) -> Result<RecoveredEdit> {
        let reply: RecoveredEdit = self.request(request)?;
        if !reply.is_valid_for(base) {
            return self.protocol_error("invalid local edit recovery acknowledgement");
        }
        Ok(reply)
    }

    pub fn background_recover_edit_available(&self) -> bool {
        self.background_recover_edit
    }

    /// Start verification without blocking other editor requests. Collect the
    /// result with `poll_recover_edit`, including after asking to cancel.
    pub fn start_recover_edit(&mut self, batch: &RecordBatch) -> Result<u64> {
        self.require_target(batch)?;
        if !self.background_recover_edit {
            return Err(Error::Input("background edit recovery is unavailable"));
        }
        self.start_recover_request(
            Request::RecoverEditStart {
                batch: batch.into(),
            },
            batch.base,
        )
    }

    fn start_recover_request(&mut self, request: Request<'_>, revision: ContentId) -> Result<u64> {
        if self.opening.is_some() {
            return Err(Error::Input(
                "an editor baseline job is already in progress",
            ));
        }
        let reply: OpeningReply<EditRecovery> = self.request(request)?;
        if reply.job != self.last_id
            || reply.revision != revision
            || reply.verified_records.is_none()
            || reply.state != EditRecovery::Running
        {
            return self.protocol_error("invalid edit recovery start");
        }
        self.opening = Some(PendingOpening {
            job: reply.job,
            revision,
            cancelling: false,
            kind: BaselineJobKind::Recover,
            verified_records: reply.verified_records,
        });
        Ok(reply.job)
    }

    pub fn poll_recover_edit(&mut self, job: u64) -> Result<EditRecoveryProgress> {
        let pending = self
            .opening
            .filter(|pending| pending.job == job && pending.kind == BaselineJobKind::Recover)
            .ok_or(Error::Input("unknown edit recovery job"))?;
        let reply: OpeningReply<EditRecovery> = match self.request(Request::RecoverEditPoll { job })
        {
            Ok(reply) => reply,
            Err(error) => {
                self.opening = None;
                return Err(error);
            }
        };
        if !pending.accepts(&reply) {
            return self.protocol_error("edit recovery identity or progress does not match");
        }
        match &reply.state {
            EditRecovery::Running if !pending.cancelling => {}
            EditRecovery::Cancelling if pending.cancelling => {}
            EditRecovery::Cancelled if pending.cancelling => self.opening = None,
            EditRecovery::Recovered(receipt)
                if !pending.cancelling && receipt.is_valid_for(pending.revision) =>
            {
                self.opening = None;
            }
            _ => return self.protocol_error("invalid edit recovery state"),
        }
        if let Some(opening) = &mut self.opening {
            opening.verified_records = reply.verified_records;
        }
        Ok(EditRecoveryProgress {
            state: reply.state,
            verified_records: reply
                .verified_records
                .expect("validated recovery record count"),
        })
    }

    pub fn cancel_recover_edit(&mut self, job: u64) -> Result<()> {
        let pending = self
            .opening
            .filter(|pending| pending.job == job && pending.kind == BaselineJobKind::Recover)
            .ok_or(Error::Input("unknown edit recovery job"))?;
        let reply: OpeningReply<EditRecovery> = self.request(Request::RecoverEditCancel { job })?;
        if !pending.accepts(&reply) || reply.state != EditRecovery::Cancelling {
            return self.protocol_error("invalid edit recovery cancellation");
        }
        self.opening = Some(PendingOpening {
            cancelling: true,
            verified_records: reply.verified_records,
            ..pending
        });
        Ok(())
    }

    /// Private loopback URL advertised by a child launched with preview enabled.
    /// The URL contains a session token and should not be logged or shared.
    pub fn web_preview_url(&self) -> Option<&str> {
        self.web_preview_url.as_deref()
    }

    /// Maximum GBSC file size if the child has a configured scene inbox.
    pub fn scene_file_limit(&self) -> Option<usize> {
        self.scene_file_bytes
    }

    /// Maximum GBSC file size for an optional coarse scene.
    pub fn preview_scene_file_limit(&self) -> Option<usize> {
        self.preview_scene_file_bytes
    }

    pub fn scene_status(&mut self, revision: ContentId) -> Result<SceneStatus> {
        self.request_scene(
            revision,
            Request::SceneStatus {
                revision,
                level: None,
            },
            self.scene_file_bytes,
        )
    }

    pub fn preview_scene_status(&mut self, revision: ContentId) -> Result<SceneStatus> {
        self.request_scene(
            revision,
            Request::SceneStatus {
                revision,
                level: Some("preview"),
            },
            self.preview_scene_file_bytes,
        )
    }

    /// The host publishes the complete GBSC as `<digest>.gbsc` in the
    /// configured inbox. Keep those bytes until the reply or an exact retry.
    pub fn attach_scene(&mut self, revision: ContentId, digest: ContentId) -> Result<SceneStatus> {
        self.attach_scene_level(revision, digest, None, self.scene_file_bytes)
    }

    pub fn attach_preview_scene(
        &mut self,
        revision: ContentId,
        digest: ContentId,
    ) -> Result<SceneStatus> {
        self.attach_scene_level(
            revision,
            digest,
            Some("preview"),
            self.preview_scene_file_bytes,
        )
    }

    pub fn spatial_scene_attachment(&self) -> bool {
        self.spatial_scene_attachment
    }

    /// Limits negotiated for local scene tiles. Older services reuse package limits.
    pub fn scene_attachment_limits(&self) -> Option<SceneAttachmentLimits> {
        if !self.spatial_scene_attachment {
            return None;
        }
        self.scene_attachment_limits.or_else(|| {
            self.scene_package_limits
                .map(|limits| SceneAttachmentLimits {
                    max_bytes: limits.max_bytes,
                    max_seconds: limits.max_seconds,
                })
        })
    }

    /// Archive a complete region set from digest-named GBSC files in the inbox.
    pub fn attach_scene_tiles(
        &mut self,
        revision: ContentId,
        digests: &[ContentId],
    ) -> Result<SceneTileReceipt> {
        self.ensure_open()?;
        let limits = self.scene_attachment_limits().ok_or(Error::Input(
            "editor spatial scene attachment is unavailable",
        ))?;
        if !(1..=1024).contains(&digests.len())
            || digests
                .iter()
                .copied()
                .collect::<std::collections::BTreeSet<_>>()
                .len()
                != digests.len()
        {
            return Err(Error::Input("invalid scene tile digest set"));
        }
        let receipt: SceneTileReceipt =
            self.request(Request::AttachSceneTiles { revision, digests })?;
        if receipt.revision != revision
            || receipt.tile_count != digests.len()
            || !(1..=limits.max_bytes).contains(&(receipt.tile_bytes as u64))
        {
            return self.protocol_error("invalid scene tile attachment receipt");
        }
        Ok(receipt)
    }

    fn attach_scene_level(
        &mut self,
        revision: ContentId,
        digest: ContentId,
        level: Option<&str>,
        limit: Option<usize>,
    ) -> Result<SceneStatus> {
        let reply = self.request_scene(
            revision,
            Request::AttachScene {
                revision,
                digest,
                level,
            },
            limit,
        )?;
        if !reply.available {
            return self.protocol_error("scene attachment did not report an archived scene");
        }
        Ok(reply)
    }

    fn request_scene(
        &mut self,
        revision: ContentId,
        request: Request<'_>,
        limit: Option<usize>,
    ) -> Result<SceneStatus> {
        self.ensure_open()?;
        let limit = limit.ok_or(Error::Input("editor scene level is unavailable"))?;
        let reply: SceneStatus = self.request(request)?;
        if reply.revision != revision
            || reply.available != reply.scene_bytes.is_some()
            || reply
                .scene_bytes
                .is_some_and(|size| !(1..=limit).contains(&size))
        {
            return self.protocol_error("invalid scene status");
        }
        Ok(reply)
    }

    /// The package is installed from `<index>/` within the configured scene inbox.
    pub fn import_scene_package(
        &mut self,
        expected_index: ContentId,
    ) -> Result<ScenePackageReceipt> {
        self.import_scene_package_inner(expected_index, false)
    }

    /// Whether this service accepts explicit spatial scene package operations.
    pub fn spatial_scene_packages(&self) -> bool {
        self.spatial_scene_packages
    }

    /// Install a package that may contain version-2 spatial scene sets.
    pub fn import_spatial_scene_package(
        &mut self,
        expected_index: ContentId,
    ) -> Result<ScenePackageReceipt> {
        self.import_scene_package_inner(expected_index, true)
    }

    fn import_scene_package_inner(
        &mut self,
        expected_index: ContentId,
        include_spatial: bool,
    ) -> Result<ScenePackageReceipt> {
        self.ensure_open()?;
        let limits = self
            .scene_package_limits
            .ok_or(Error::Input("editor scene package intake is unavailable"))?;
        if include_spatial && !self.spatial_scene_packages {
            return Err(Error::Input(
                "editor spatial scene package intake is unavailable",
            ));
        }
        let receipt: ScenePackageReceipt = self.request(Request::ImportScenePackage {
            expected_index,
            include_spatial: include_spatial.then_some(true),
        })?;
        let spatial_sets = receipt.spatial.as_ref().map_or(0, |report| report.sets);
        let spatial_bytes = receipt.spatial.as_ref().map_or(0, |report| report.bytes);
        let valid_version = match (receipt.version, &receipt.spatial, receipt.spatial_installed) {
            (1, None, None) => true,
            (2, Some(report), Some(installed)) if include_spatial => {
                (1..=receipt.revisions.len()).contains(&report.sets)
                    && installed <= report.sets
                    && (report.sets..=16_384).contains(&report.tiles)
                    && report.bytes > 0
            }
            _ => false,
        };
        if !valid_version
            || receipt.scene_index != expected_index
            || receipt.project != self.target.project
            || !(1..=limits.max_revisions).contains(&receipt.revisions.len())
            || !receipt.revisions.windows(2).all(|pair| pair[0] < pair[1])
            || receipt.scenes.count > receipt.revisions.len().saturating_mul(2)
            || receipt.scenes.count.saturating_add(spatial_sets) < receipt.revisions.len()
            || (receipt.scenes.count == 0) != (receipt.scenes.bytes == 0)
            || receipt.installed.checked_add(receipt.already_present) != Some(receipt.scenes.count)
            || receipt
                .scenes
                .bytes
                .checked_add(spatial_bytes)
                .is_none_or(|bytes| !(1..=limits.max_bytes).contains(&bytes))
        {
            return self.protocol_error("invalid scene package receipt");
        }
        Ok(receipt)
    }

    pub fn scene_publication(&self) -> bool {
        self.scene_publication
    }

    /// Publish the verified archived scene for a retained revision.
    pub fn publish_scene_transfer(
        &mut self,
        revision: ContentId,
    ) -> Result<ScenePublicationReceipt> {
        self.publish_scene_transfer_inner(revision, false)
    }

    /// Publish a retained revision's spatial and ordinary archived scenes.
    pub fn publish_spatial_scene_transfer(
        &mut self,
        revision: ContentId,
    ) -> Result<ScenePublicationReceipt> {
        self.publish_scene_transfer_inner(revision, true)
    }

    fn publish_scene_transfer_inner(
        &mut self,
        revision: ContentId,
        include_spatial: bool,
    ) -> Result<ScenePublicationReceipt> {
        self.ensure_open()?;
        if !self.scene_publication {
            return Err(Error::Input("editor scene publication is unavailable"));
        }
        if include_spatial && !self.spatial_scene_packages {
            return Err(Error::Input(
                "editor spatial scene publication is unavailable",
            ));
        }
        let receipt: ScenePublicationReceipt = self.request(Request::PublishSceneTransfer {
            revision,
            include_spatial: include_spatial.then_some(true),
        })?;
        if receipt.project != self.target.project
            || receipt.revision != revision
            || receipt.total_bytes == 0
            || receipt.total_chunks == 0
        {
            return self.protocol_error("invalid scene publication receipt");
        }
        Ok(receipt)
    }

    pub fn scene_package_limits(&self) -> Option<ScenePackageLimits> {
        self.scene_package_limits
    }

    pub fn shutdown(mut self) -> Result<()> {
        let _: Done = self.request(Request::Shutdown)?;
        Ok(())
    }

    fn pending_edit(&self) -> Result<PendingEdit> {
        self.ensure_open()?;
        self.pending.ok_or(Error::Input("no prepared editor batch"))
    }

    fn require_target(&self, batch: &RecordBatch) -> Result<()> {
        self.ensure_open()?;
        if batch.project != self.target.project || batch.branch != self.target.branch {
            return Err(Error::Input("batch targets another project or branch"));
        }
        Ok(())
    }

    fn require_batch_file(&self, file: &EditBatchFile) -> Result<()> {
        self.ensure_open()?;
        let limits = self
            .edit_batch_file_limits
            .ok_or(Error::Input("editor batch file input is unavailable"))?;
        if file.project != self.target.project || file.branch != self.target.branch {
            return Err(Error::Input("batch file targets another project or branch"));
        }
        if file.bytes > limits.max_file_bytes {
            return Err(Error::Input("editor batch exceeds file size"));
        }
        Ok(())
    }

    fn ensure_open(&self) -> Result<()> {
        if self.closed {
            Err(Error::Closed)
        } else {
            Ok(())
        }
    }

    fn protocol_error<T>(&mut self, message: &'static str) -> Result<T> {
        self.closed = true;
        Err(Error::Protocol(message))
    }

    fn request<T: DeserializeOwned>(&mut self, request: Request<'_>) -> Result<T> {
        self.ensure_open()?;
        let id = self
            .last_id
            .checked_add(1)
            .ok_or(Error::Input("editor request IDs exhausted"))?;
        let body = encode_frame(
            &Envelope {
                version: VERSION,
                id,
                request,
            },
            self.maximum_frame,
        )?;
        // A partial frame write or a lost reply ends this connection. The
        // caller keeps the batch and can recover an uncertain commit later.
        self.closed = true;
        self.last_id = id;
        self.output.write_all(&(body.len() as u32).to_be_bytes())?;
        self.output.write_all(&body)?;
        self.output.flush()?;
        let reply: Reply<T> = read_frame(&mut self.input, self.maximum_frame)?;
        if reply.version != VERSION || reply.id != id {
            return Err(Error::Protocol("response does not match the request"));
        }
        match (
            reply.ok,
            reply.result,
            reply.code,
            reply.error,
            reply.terminal,
        ) {
            (true, Some(result), None, None, None) => {
                self.closed = false;
                Ok(result)
            }
            (false, None, Some(code), Some(message), Some(terminal)) => {
                self.closed = terminal;
                Err(Error::Remote {
                    code,
                    message,
                    terminal,
                })
            }
            _ => Err(Error::Protocol("invalid response outcome")),
        }
    }
}

#[derive(Deserialize)]
struct Greeting {
    version: u8,
    event: String,
    project: ProjectId,
    replica: NodeId,
    edit_branch: Option<String>,
    shared_admission: bool,
    edit_batch_file_bytes: Option<usize>,
    edit_batch_max_envelope_bytes: Option<usize>,
    #[serde(default)]
    history_distance: bool,
    #[serde(default)]
    received_update_preview: bool,
    #[serde(default)]
    merge_bases: bool,
    #[serde(default)]
    guarded_overlay_comparison: bool,
    #[serde(default)]
    cached_delta_pages: bool,
    #[serde(default)]
    background_cached_delta_pages: bool,
    #[serde(default)]
    cancel_cached_delta_pages: bool,
    #[serde(default)]
    cached_delta_observation_pages: bool,
    #[serde(default)]
    delta_offers: bool,
    #[serde(default)]
    delta_intake: bool,
    #[serde(default)]
    background_delta_preparation: bool,
    #[serde(default)]
    background_delta_import: bool,
    #[serde(default)]
    try_head: bool,
    #[serde(default)]
    try_received_branch_pages: bool,
    #[serde(default)]
    ref_event_intake: bool,
    #[serde(default)]
    retained_ref_event_pages: bool,
    #[serde(default)]
    cached_ref_event_pages: bool,
    #[serde(default)]
    structured_integration: bool,
    #[serde(default)]
    local_branch_integration: bool,
    #[serde(default)]
    explicit_integration_base: bool,
    #[serde(default)]
    structured_replay: bool,
    #[serde(default)]
    replay_workspace_pages: bool,
    #[serde(default)]
    integration_workspace_pages: bool,
    #[serde(default)]
    integration_preview: bool,
    #[serde(default)]
    workflow_conflict_values: bool,
    #[serde(default)]
    revision_declarations: bool,
    #[serde(default)]
    projection_export: bool,
    #[serde(default)]
    background_projection_export: bool,
    #[serde(default)]
    received_branch_pages: bool,
    #[serde(default)]
    branch_create: bool,
    #[serde(default)]
    branch_delete: bool,
    #[serde(default)]
    merged_branch_delete: bool,
    #[serde(default)]
    local_revert: bool,
    #[serde(default)]
    background_open_edit: bool,
    #[serde(default)]
    background_recover_edit: bool,
    #[serde(default)]
    background_recover_edit_file: bool,
    limits: GreetingLimits,
    scene_file_bytes: Option<usize>,
    preview_scene_file_bytes: Option<usize>,
    scene_package_limits: Option<ScenePackageLimits>,
    #[serde(default)]
    scene_publication: bool,
    #[serde(default)]
    spatial_scene_packages: bool,
    #[serde(default)]
    spatial_scene_attachment: bool,
    scene_attachment_limits: Option<SceneAttachmentLimits>,
    web_preview_url: Option<String>,
}

fn valid_preview_url(url: &str) -> bool {
    let Some((address, token)) = url
        .strip_prefix("http://")
        .and_then(|rest| rest.split_once("/#"))
    else {
        return false;
    };
    address
        .parse::<SocketAddrV4>()
        .is_ok_and(|address| *address.ip() == Ipv4Addr::LOCALHOST && address.port() != 0)
        && token.len() == 64
        && token
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

#[derive(Deserialize)]
struct GreetingLimits {
    frame_bytes: usize,
    branch_page_rows: Option<u16>,
    history_page_rows: Option<u16>,
    record_history_page_rows: Option<u16>,
    record_history_scan_revisions: Option<u16>,
    compare_job_page_rows: Option<u16>,
    compare_job_changes: Option<usize>,
    value_page_rows: Option<usize>,
    value_page_bytes: Option<usize>,
    overlay_selection_rows: Option<usize>,
}

#[derive(Deserialize)]
struct Reply<T> {
    version: u8,
    id: u64,
    ok: bool,
    result: Option<T>,
    code: Option<String>,
    error: Option<String>,
    terminal: Option<bool>,
}

#[derive(Deserialize)]
struct Head {
    #[serde(deserialize_with = "present_option")]
    head: Option<ContentId>,
}

#[derive(Deserialize)]
struct Opened {
    session: EditSession,
}

#[derive(Deserialize)]
struct Prepared {
    token: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Done {}

fn valid_projection(
    receipt: &ExportedProjection,
    revision: ContentId,
    declaration: ContentId,
) -> bool {
    receipt.revision == revision
        && receipt.declaration == declaration
        && receipt.file == format!("{revision}.bimvprj")
        && receipt.bytes >= 20
        && receipt.records <= (receipt.bytes as u64 - 20) / 4
        && !receipt.semantically_validated
}

fn present_option<'de, T: Deserialize<'de>, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<T>, D::Error> {
    Option::<T>::deserialize(deserializer)
}

#[derive(Serialize)]
struct Envelope<'a> {
    version: u8,
    id: u64,
    request: Request<'a>,
}

#[derive(Serialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Request<'a> {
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
    CompareStart {
        before: ContentId,
        after: ContentId,
    },
    CompareOverlayStart {
        before: ContentId,
        after: ContentId,
        declaration_id: ContentId,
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
    History {
        tip: ContentId,
        offset: usize,
        limit: u16,
    },
    Branches {
        after: Option<&'a str>,
        limit: u16,
    },
    ReceivedBranches {
        after: Option<&'a str>,
        limit: u16,
    },
    TryReceivedBranches {
        after: Option<&'a str>,
        limit: u16,
    },
    CreateBranch {
        name: &'a str,
        from: ContentId,
    },
    DeleteBranch {
        name: &'a str,
        expected_head: Option<ContentId>,
    },
    DeleteMergedBranch {
        name: &'a str,
        expected_head: ContentId,
        target: &'a str,
        expected_target_head: ContentId,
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
    RevertPreview {
        selection: RevertSelection,
    },
    RevertApply {
        selection: RevertSelection,
        transaction: TransactionId,
        message: &'a str,
        allow_unvalidated: bool,
    },
    CompareOverlaySelection {
        before: ContentId,
        after: ContentId,
        declaration_id: ContentId,
        elements: &'a [ElementId],
    },
    ReadValues {
        revision: ContentId,
        elements: &'a [ElementId],
    },
    Head {
        branch: &'a str,
    },
    TryHead {
        branch: &'a str,
    },
    SceneStatus {
        revision: ContentId,
        #[serde(skip_serializing_if = "Option::is_none")]
        level: Option<&'a str>,
    },
    AttachScene {
        revision: ContentId,
        digest: ContentId,
        #[serde(skip_serializing_if = "Option::is_none")]
        level: Option<&'a str>,
    },
    AttachSceneTiles {
        revision: ContentId,
        digests: &'a [ContentId],
    },
    PublishSceneTransfer {
        revision: ContentId,
        #[serde(skip_serializing_if = "Option::is_none")]
        include_spatial: Option<bool>,
    },
    ImportScenePackage {
        expected_index: ContentId,
        #[serde(skip_serializing_if = "Option::is_none")]
        include_spatial: Option<bool>,
    },
    Integration {
        command: integration::Command<'a>,
    },
    Replay {
        command: replay::Command<'a>,
    },
    ReplayWorkspaces {
        after: Option<&'a str>,
        limit: u16,
    },
    IntegrationWorkspaces {
        after: Option<&'a str>,
        limit: u16,
    },
    OfferDelta {
        branches: &'a [&'a str],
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
        batch: BatchRef<'a>,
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
        batch: BatchRef<'a>,
    },
    RecoverEditFile {
        digest: ContentId,
    },
    RecoverEditStart {
        batch: BatchRef<'a>,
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

#[derive(Serialize)]
struct BatchRef<'a> {
    base: ContentId,
    declaration: ContentId,
    transaction: TransactionId,
    changes: ChangesRef<'a>,
    message: &'a str,
}

impl<'a> From<&'a RecordBatch> for BatchRef<'a> {
    fn from(batch: &'a RecordBatch) -> Self {
        Self {
            base: batch.base,
            declaration: batch.declaration,
            transaction: batch.transaction,
            changes: ChangesRef(&batch.changes),
            message: &batch.message,
        }
    }
}

struct ChangesRef<'a>(&'a [bimv_core::adapter::RecordChange]);

impl Serialize for ChangesRef<'_> {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        let mut sequence = serializer.serialize_seq(Some(self.0.len()))?;
        for change in self.0 {
            sequence.serialize_element(&ChangeRef {
                namespace: &change.address.namespace,
                key: &change.address.key,
                expected_blob: change.expected_blob,
                value: change.value.as_deref(),
            })?;
        }
        sequence.end()
    }
}

#[derive(Serialize)]
struct ChangeRef<'a> {
    namespace: &'a [u8],
    key: &'a [u8],
    expected_blob: Option<ContentId>,
    value: Option<&'a [u8]>,
}

struct BatchFileWriter<W> {
    output: W,
    hash: Sha256,
    bytes: usize,
    maximum: usize,
    exceeds_limit: bool,
}

impl<W: Write> Write for BatchFileWriter<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.maximum - self.bytes {
            self.exceeds_limit = true;
            return Err(io::Error::other("editor batch exceeds file size"));
        }
        let written = self.output.write(bytes)?;
        self.hash.update(&bytes[..written]);
        self.bytes += written;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.output.flush()
    }
}

fn read_frame<T: DeserializeOwned>(input: &mut impl Read, maximum: usize) -> Result<T> {
    let mut prefix = [0; 4];
    input.read_exact(&mut prefix)?;
    let size = u32::from_be_bytes(prefix) as usize;
    if !(1..=maximum).contains(&size) {
        return Err(Error::Protocol("invalid frame size"));
    }
    let mut bytes = vec![0; size];
    input.read_exact(&mut bytes)?;
    serde_json::from_slice(&bytes).map_err(|_| Error::Protocol("invalid response JSON"))
}

fn encode_frame(frame: &Envelope<'_>, maximum: usize) -> Result<Vec<u8>> {
    encode_bounded(frame, maximum, "editor request exceeds frame size")
}

fn encode_bounded(
    value: &impl Serialize,
    maximum: usize,
    limit_error: &'static str,
) -> Result<Vec<u8>> {
    struct BoundedBody {
        bytes: Vec<u8>,
        maximum: usize,
    }
    impl Write for BoundedBody {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if bytes.len() > self.maximum - self.bytes.len() {
                return Err(io::Error::other(
                    "encoded editor input exceeds its byte limit",
                ));
            }
            self.bytes.extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut body = BoundedBody {
        bytes: Vec::new(),
        maximum,
    };
    serde_json::to_writer(&mut body, value).map_err(|_| Error::Input(limit_error))?;
    Ok(body.bytes)
}
