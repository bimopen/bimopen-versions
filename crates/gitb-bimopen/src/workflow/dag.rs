// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Persistent profile-3 integration from completely proved, bounded native deltas.
//!
//! Model results retain both source parent edges. Typed workspace history stays
//! linear and all legacy workflow encodings remain unchanged. Results remain
//! semantically unvalidated.
use super::{FinalizationReceipt, FinalizeIntegration, ResolveIntegration, StartIntegration};
use crate::{
    Error, Result,
    delta_merge::{self, DeltaMergePlan},
    merge::MergeResolution,
    repository::session::{
        NativeEditSession, SessionLimits,
        integration::{
            IntegrationPreviewLimits, IntegrationPreviewWork, PreparedNativeIntegration,
        },
    },
};
use gitb_core::{
    Change, CommitRequest, ContentId, ElementId, MergeCommitRequest, MergeParentLimits, ProjectId,
    Receipt, RecordReadLimits, Repository, TransactionId,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

const HEADER: &[u8] = b"gitb/bimopen-integration/v3\0";
const DECISION: &[u8] = b"gitb/bimopen-resolution/v3\0";
const MAX_STATE: usize = 16 << 10;
const MAX_DECISION: usize = 2048;
const START_MESSAGE: &str = "Begin DAG native integration draft";
const RESOLVE_MESSAGE: &str = "Record DAG native integration resolution";
const FINAL_MESSAGE: &str = "Finalize DAG native integration draft";

#[derive(Clone, Copy, Debug)]
pub struct DagIntegrationLimits {
    pub session: SessionLimits,
    pub preview: IntegrationPreviewLimits,
    /// Complete additional-parent graph/model closure proof before publication.
    pub parents: MergeParentLimits,
    /// Aggregate endpoint ancestry and workspace revision visits in one call.
    pub max_ancestry: usize,
    pub max_workspace_records: usize,
    pub max_workspace_bytes: usize,
    /// Cumulative typed bytes returned by historical workspace point reads.
    pub max_history_bytes: usize,
}
impl Default for DagIntegrationLimits {
    fn default() -> Self {
        Self {
            session: SessionLimits::default(),
            preview: IntegrationPreviewLimits::default(),
            parents: MergeParentLimits::default(),
            max_ancestry: 100_000,
            max_workspace_records: 100_000,
            max_workspace_bytes: 32 << 20,
            max_history_bytes: 128 << 20,
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DagIntegrationMetadata {
    pub profile: u16,
    pub project: ProjectId,
    pub workspace: String,
    pub target: String,
    pub base: ContentId,
    pub ours: ContentId,
    pub theirs: ContentId,
    pub plan: ContentId,
    pub status: DagIntegrationStatus,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "state",
    content = "details",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum DagIntegrationStatus {
    Active,
    Finalized(DagFinalizedIntegration),
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DagFinalizedIntegration {
    pub result: ContentId,
    /// Profile-3 exact-context delta-request commitment, not a snapshot hash.
    pub candidate_request: ContentId,
    pub resolved_head: ContentId,
    pub target_transaction: TransactionId,
    pub transaction: TransactionId,
    pub message: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Decision {
    profile: u16,
    plan: ContentId,
    resolution: MergeResolution,
}
#[derive(Debug, Serialize)]
pub struct DagIntegrationInspection {
    pub workspace_head: ContentId,
    pub metadata: DagIntegrationMetadata,
    pub plan: DeltaMergePlan,
    /// Completed endpoint/logical preview work, excluding typed-history replay.
    pub preview_work: IntegrationPreviewWork,
    /// Aggregate endpoint ancestry plus workspace revision visits.
    pub audit_steps: usize,
    /// Cumulative typed workspace bytes returned by historical point reads.
    pub audit_bytes: usize,
    pub resolutions: Vec<MergeResolution>,
    pub unresolved: usize,
    pub candidate_available: bool,
    pub candidate_error: Option<String>,
    pub semantically_validated: bool,
}
struct RawWorkspace {
    metadata: DagIntegrationMetadata,
    state_bytes: Vec<u8>,
    decisions: BTreeMap<ContentId, MergeResolution>,
    bytes: usize,
}
struct Loaded<'session, 'repo> {
    raw: RawWorkspace,
    session: &'session NativeEditSession<'repo>,
    preview: PreparedNativeIntegration,
    audit_steps: usize,
    audit_bytes: usize,
    repository: &'repo Repository,
    limits: DagIntegrationLimits,
}
impl Loaded<'_, '_> {
    fn preview_limits(&self) -> IntegrationPreviewLimits {
        self.limits.preview
    }
    fn session_repository(&self) -> &Repository {
        self.repository
    }
}
struct AuditBudget {
    steps: usize,
    bytes: usize,
    limits: DagIntegrationLimits,
}
impl AuditBudget {
    fn new(limits: DagIntegrationLimits) -> Result<Self> {
        if limits.max_ancestry == 0
            || limits.max_workspace_records == 0
            || limits.max_workspace_bytes == 0
            || limits.max_history_bytes == 0
        {
            return Err(Error::Limit("DAG integration work limits"));
        }
        Ok(Self {
            steps: 0,
            bytes: 0,
            limits,
        })
    }
    fn step(&mut self) -> Result<()> {
        self.steps = self
            .steps
            .checked_add(1)
            .ok_or(Error::Limit("integration ancestry work"))?;
        if self.steps > self.limits.max_ancestry {
            return Err(Error::Limit("integration ancestry work"));
        }
        Ok(())
    }
    fn value(
        &mut self,
        repository: &Repository,
        revision: ContentId,
        key: ElementId,
        cap: usize,
    ) -> Result<Option<Vec<u8>>> {
        let remaining = self
            .limits
            .max_history_bytes
            .checked_sub(self.bytes)
            .ok_or(Error::Limit("integration history bytes"))?;
        let value = repository.value_bounded(revision, key, cap.min(remaining))?;
        self.bytes = self
            .bytes
            .checked_add(value.as_ref().map_or(0, Vec::len))
            .ok_or(Error::Limit("integration history bytes"))?;
        Ok(value)
    }
}
fn state_id() -> ElementId {
    super::identifier(b"gitb/bimopen-workflow-state-id/v3\0", &[])
}
fn decision_id(conflict: ContentId) -> ElementId {
    super::identifier(
        b"gitb/bimopen-workflow-decision-id/v3\0",
        conflict.as_bytes(),
    )
}
fn target_transaction(project: ProjectId, transaction: TransactionId) -> TransactionId {
    let mut suffix = project.as_bytes().to_vec();
    suffix.extend(transaction.as_bytes());
    TransactionId::from_bytes(
        *super::identifier(b"gitb/bimopen-workflow-target-tx/v3\0", &suffix).as_bytes(),
    )
}
fn resolution_message(conflict: ContentId) -> String {
    format!("{RESOLVE_MESSAGE} {conflict}")
}
fn workspace_limits(
    repository: &Repository,
    limits: DagIntegrationLimits,
) -> Result<gitb_core::Limits> {
    AuditBudget::new(limits)?;
    let configured = repository.draft_limits();
    Ok(gitb_core::Limits {
        max_changes: limits.max_workspace_records.min(configured.max_changes),
        max_value_bytes: MAX_STATE.min(configured.max_value_bytes),
        max_commit_bytes: limits.max_workspace_bytes.min(configured.max_commit_bytes),
        max_message_bytes: 4096.min(configured.max_message_bytes),
    })
}
fn preflight(
    repository: &Repository,
    request: &CommitRequest,
    limits: gitb_core::Limits,
) -> Result<()> {
    gitb_core::draft::request_bytes(repository.project(), request, limits)?;
    Ok(())
}
fn ancestry(
    repository: &Repository,
    base: ContentId,
    tip: ContentId,
    budget: &mut AuditBudget,
) -> Result<()> {
    let mut pending = vec![tip];
    let mut seen = BTreeSet::from([tip]);
    while let Some(id) = pending.pop() {
        budget.step()?;
        let revision = repository.bounded_revision_envelope(id)?;
        if revision.project() != repository.project() {
            return Err(Error::Invalid("foreign integration ancestry"));
        }
        if id == base {
            return Ok(());
        }
        for parent in revision.parents().iter().rev() {
            if !seen.contains(parent) {
                if seen.len() >= budget.limits.max_ancestry {
                    return Err(Error::Limit("integration ancestry work"));
                }
                seen.insert(*parent);
                pending.push(*parent);
            }
        }
    }
    Err(Error::Invalid("declared base is not an ancestor"))
}
fn raw_workspace(
    repository: &Repository,
    workspace: &str,
    revision: ContentId,
    limits: DagIntegrationLimits,
) -> Result<RawWorkspace> {
    workspace_limits(repository, limits)?;
    let rows = repository.records(
        revision,
        RecordReadLimits {
            max_records: limits.max_workspace_records,
            max_total_bytes: limits.max_workspace_bytes,
            max_value_bytes: MAX_STATE,
        },
    )?;
    let mut metadata = None;
    let mut state_bytes = Vec::new();
    let mut decisions = BTreeMap::new();
    let mut bytes = 0usize;
    for (key, value) in rows {
        bytes = bytes
            .checked_add(value.len())
            .ok_or(Error::Limit("integration workspace bytes"))?;
        if key == state_id() {
            if metadata.is_some() {
                return Err(Error::Invalid("duplicate integration state"));
            }
            metadata = Some(super::decode::<DagIntegrationMetadata>(
                &value, HEADER, MAX_STATE,
            )?);
            state_bytes = value;
        } else {
            let decision: Decision = super::decode(&value, DECISION, MAX_DECISION)?;
            if decision.profile != 3
                || key != decision_id(decision.resolution.conflict)
                || key == state_id()
            {
                return Err(Error::Invalid("DAG integration decision identity"));
            }
            if decisions
                .insert(
                    decision.resolution.conflict,
                    (decision.plan, decision.resolution),
                )
                .is_some()
            {
                return Err(Error::Invalid("duplicate integration decision"));
            }
        }
    }
    let metadata = metadata.ok_or(Error::Invalid("missing DAG integration state"))?;
    if metadata.profile != 3
        || metadata.project != repository.project()
        || metadata.workspace != workspace
        || metadata.workspace == metadata.target
    {
        return Err(Error::Invalid("DAG integration context mismatch"));
    }
    let mut checked = BTreeMap::new();
    for (id, (plan, resolution)) in decisions {
        if plan != metadata.plan {
            return Err(Error::Invalid("resolution belongs to another plan"));
        }
        checked.insert(id, resolution);
    }
    Ok(RawWorkspace {
        metadata,
        state_bytes,
        decisions: checked,
        bytes,
    })
}
fn decision_at(
    repository: &Repository,
    revision: ContentId,
    conflict: ContentId,
    plan: ContentId,
    budget: &mut AuditBudget,
) -> Result<Option<Vec<u8>>> {
    let value = budget.value(repository, revision, decision_id(conflict), MAX_DECISION)?;
    if let Some(bytes) = &value {
        let decision: Decision = super::decode(bytes, DECISION, MAX_DECISION)?;
        if decision.profile != 3
            || decision.plan != plan
            || decision.resolution.conflict != conflict
        {
            return Err(Error::Invalid("historical incremental resolution context"));
        }
    }
    Ok(value)
}
fn audit_history(
    repository: &Repository,
    workspace: &str,
    tip: ContentId,
    metadata: &DagIntegrationMetadata,
    conflicts: &BTreeSet<ContentId>,
    budget: &mut AuditBudget,
) -> Result<()> {
    let mut active = metadata.clone();
    active.status = DagIntegrationStatus::Active;
    let active_bytes = super::encode(HEADER, &active, MAX_STATE)?;
    let mut next = tip;
    loop {
        budget.step()?;
        let revision = repository.bounded_revision(next)?;
        let state = budget
            .value(repository, next, state_id(), MAX_STATE)?
            .ok_or(Error::Invalid("missing historical incremental state"))?;
        let observed: DagIntegrationMetadata = super::decode(&state, HEADER, MAX_STATE)?;
        let changes = if next == tip
            && matches!(metadata.status, DagIntegrationStatus::Finalized(_))
        {
            let DagIntegrationStatus::Finalized(finalized) = &metadata.status else {
                unreachable!()
            };
            if observed != *metadata
                || revision.parent != Some(finalized.resolved_head)
                || revision.transaction != finalized.transaction
                || revision.message != FINAL_MESSAGE
            {
                return Err(Error::Invalid(
                    "historical incremental finalization context",
                ));
            }
            if budget
                .value(repository, finalized.resolved_head, state_id(), MAX_STATE)?
                .as_deref()
                != Some(active_bytes.as_slice())
            {
                return Err(Error::Invalid("finalization changed integration context"));
            }
            vec![Change {
                element: state_id(),
                expected: Some(Repository::blob_id(&active_bytes)),
                value: Some(state),
            }]
        } else if revision.parent.is_none() {
            if observed != active || state != active_bytes || revision.message != START_MESSAGE {
                return Err(Error::Invalid("historical incremental start context"));
            }
            vec![Change {
                element: state_id(),
                expected: None,
                value: Some(state),
            }]
        } else {
            if observed != active || state != active_bytes {
                return Err(Error::Invalid("DAG integration source context changed"));
            }
            let text = revision
                .message
                .strip_prefix(RESOLVE_MESSAGE)
                .and_then(|s| s.strip_prefix(' '))
                .ok_or(Error::Invalid("unknown incremental history transition"))?;
            let conflict: ContentId = text
                .parse()
                .map_err(|_| Error::Invalid("historical incremental conflict identity"))?;
            if !conflicts.contains(&conflict) || revision.message != resolution_message(conflict) {
                return Err(Error::Invalid("historical incremental conflict context"));
            }
            let parent = revision
                .parent
                .ok_or(Error::Invalid("missing resolution parent"))?;
            if budget
                .value(repository, parent, state_id(), MAX_STATE)?
                .as_deref()
                != Some(active_bytes.as_slice())
            {
                return Err(Error::Invalid("resolution changed integration context"));
            }
            let before = decision_at(repository, parent, conflict, metadata.plan, budget)?;
            let after = decision_at(repository, next, conflict, metadata.plan, budget)?
                .ok_or(Error::Invalid("missing historical resolution"))?;
            vec![Change {
                element: decision_id(conflict),
                expected: before.as_deref().map(Repository::blob_id),
                value: Some(after),
            }]
        };
        repository.verify_draft_revision(
            next,
            &CommitRequest {
                branch: workspace.into(),
                transaction: revision.transaction,
                expected_head: revision.parent,
                changes,
                message: revision.message,
            },
            workspace_limits(repository, budget.limits)?,
        )?;
        match revision.parent {
            None => return Ok(()),
            Some(parent) => next = parent,
        }
    }
}
fn resolutions(loaded: &Loaded<'_, '_>) -> Vec<MergeResolution> {
    loaded.raw.decisions.values().cloned().collect()
}
struct DagCandidate {
    _lease: crate::repository::session::PendingLease,
    request: MergeCommitRequest,
    commitment: ContentId,
}
impl DagCandidate {
    fn request(&self) -> &MergeCommitRequest {
        &self.request
    }
    fn commitment(&self) -> ContentId {
        self.commitment
    }
}
fn candidate(
    loaded: &Loaded<'_, '_>,
    transaction: TransactionId,
    message: &str,
) -> Result<DagCandidate> {
    if loaded.raw.metadata.ours == loaded.raw.metadata.theirs {
        return Err(Error::Invalid(
            "DAG integration requires distinct source parents",
        ));
    }
    let prepared = loaded.session.prepare_integration_candidate(
        &loaded.preview,
        &resolutions(loaded),
        transaction,
        message,
    )?;
    // The original allowance already charges a complete canonical request
    // buffer. Bound the larger parent list, domain and fixed merge metadata
    // before retaining them; all payloads move rather than being cloned.
    if prepared
        .staging_bytes_charged()
        .checked_add(1024)
        .is_none_or(|n| n > loaded.preview_limits().max_candidate_bytes)
    {
        return Err(Error::Limit("DAG integration candidate bytes"));
    }
    let (mut raw, lease) = prepared.into_request_parts();
    raw.changes.retain(|change| match &change.value {
        Some(value) => change.expected != Some(Repository::blob_id(value)),
        None => change.expected.is_some(),
    });
    let request = MergeCommitRequest {
        branch: raw.branch,
        transaction: raw.transaction,
        expected_head: loaded.raw.metadata.ours,
        additional_parents: vec![loaded.raw.metadata.theirs],
        changes: raw.changes,
        message: raw.message,
    };
    let encoded = gitb_core::merge_commit::request_bytes(
        loaded.session_repository().project(),
        &request,
        loaded.session_repository().draft_limits(),
    )?;
    let mut hash = Sha256::new();
    hash.update(b"gitb/bimopen-dag-candidate/v3\0");
    hash.update(loaded.raw.metadata.project.as_bytes());
    hash.update(loaded.raw.metadata.plan.as_bytes());
    hash.update(&encoded);
    Ok(DagCandidate {
        _lease: lease,
        request,
        commitment: ContentId::from_bytes(hash.finalize().into()),
    })
}
fn loaded<'session, 'repo>(
    integration: &'session DagIntegrationSession<'repo>,
    workspace: &str,
    revision: ContentId,
) -> Result<Loaded<'session, 'repo>> {
    let repository = integration.repository;
    let limits = integration.limits;
    super::local(repository)?;
    let raw = raw_workspace(repository, workspace, revision, limits)?;
    let mut budget = AuditBudget::new(limits)?;
    ancestry(
        repository,
        raw.metadata.base,
        raw.metadata.ours,
        &mut budget,
    )?;
    ancestry(
        repository,
        raw.metadata.base,
        raw.metadata.theirs,
        &mut budget,
    )?;
    if raw.metadata.target != integration.target || raw.metadata.base != integration.base {
        return Err(Error::Invalid(
            "integration session source context mismatch",
        ));
    }
    let session = &integration.session;
    let preview =
        session.prepare_integration(raw.metadata.ours, raw.metadata.theirs, limits.preview)?;
    if preview.plan().id != raw.metadata.plan {
        return Err(Error::Invalid("DAG integration plan commitment mismatch"));
    }
    let decisions: Vec<_> = raw.decisions.values().cloned().collect();
    delta_merge::validate_resolutions(preview.plan(), &decisions)?;
    let conflicts: BTreeSet<_> = preview.plan().conflicts.iter().map(|v| v.id).collect();
    let mut identities = BTreeSet::from([state_id()]);
    for conflict in &conflicts {
        if !identities.insert(decision_id(*conflict)) {
            return Err(Error::Invalid("integration identity collision"));
        }
    }
    audit_history(
        repository,
        workspace,
        revision,
        &raw.metadata,
        &conflicts,
        &mut budget,
    )?;
    let loaded = Loaded {
        raw,
        session,
        preview,
        audit_steps: budget.steps,
        audit_bytes: budget.bytes,
        repository,
        limits,
    };
    if let DagIntegrationStatus::Finalized(finalized) = &loaded.raw.metadata.status {
        validate_finalized(repository, &loaded, revision, finalized, limits)?;
    }
    Ok(loaded)
}
fn validate_finalized(
    repository: &Repository,
    loaded: &Loaded<'_, '_>,
    revision: ContentId,
    finalized: &DagFinalizedIntegration,
    limits: DagIntegrationLimits,
) -> Result<()> {
    if finalized.target_transaction
        != target_transaction(repository.project(), finalized.transaction)
    {
        return Err(Error::Invalid("incremental finalized transaction binding"));
    }
    let prepared = candidate(loaded, finalized.target_transaction, &finalized.message)?;
    if prepared.commitment() != finalized.candidate_request {
        return Err(Error::Invalid("finalized candidate request commitment"));
    }
    repository.verify_merge_revision(
        finalized.result,
        prepared.request(),
        repository.draft_limits(),
    )?;
    let mut active = loaded.raw.metadata.clone();
    active.status = DagIntegrationStatus::Active;
    let previous = super::encode(HEADER, &active, MAX_STATE)?;
    repository.verify_draft_revision(
        revision,
        &CommitRequest {
            branch: loaded.raw.metadata.workspace.clone(),
            transaction: finalized.transaction,
            expected_head: Some(finalized.resolved_head),
            changes: vec![Change {
                element: state_id(),
                expected: Some(Repository::blob_id(&previous)),
                value: Some(loaded.raw.state_bytes.clone()),
            }],
            message: FINAL_MESSAGE.into(),
        },
        workspace_limits(repository, limits)?,
    )?;
    Ok(())
}
fn require_room(steps: usize, limits: DagIntegrationLimits) -> Result<()> {
    if steps.checked_add(1).is_none_or(|n| n > limits.max_ancestry) {
        return Err(Error::Limit("integration ancestry work"));
    }
    Ok(())
}
/// Start a profile-3 typed draft after private complete-baseline/delta validation.
/// A failure after branch creation can leave an empty workspace, as in profile 1.
fn start_with_session(
    integration: &DagIntegrationSession<'_>,
    request: &StartIntegration,
) -> Result<Receipt> {
    let repository = integration.repository;
    let limits = integration.limits;
    super::local(repository)?;
    if request.workspace == request.target || request.expected_target_head != request.ours {
        return Err(Error::Invalid("DAG integration target context"));
    }
    let mut budget = AuditBudget::new(limits)?;
    ancestry(repository, request.base, request.ours, &mut budget)?;
    ancestry(repository, request.base, request.theirs, &mut budget)?;
    require_room(budget.steps, limits)?;
    if request.target != integration.target || request.base != integration.base {
        return Err(Error::Invalid(
            "integration session source context mismatch",
        ));
    }
    if request.ours == request.theirs {
        return Err(Error::Invalid(
            "DAG integration requires distinct source parents",
        ));
    }
    let preview =
        integration
            .session
            .prepare_integration(request.ours, request.theirs, limits.preview)?;
    let metadata = DagIntegrationMetadata {
        profile: 3,
        project: repository.project(),
        workspace: request.workspace.clone(),
        target: request.target.clone(),
        base: request.base,
        ours: request.ours,
        theirs: request.theirs,
        plan: preview.plan().id,
        status: DagIntegrationStatus::Active,
    };
    let bytes = super::encode(HEADER, &metadata, MAX_STATE)?;
    if bytes.len() > limits.max_workspace_bytes || bytes.len() > limits.max_history_bytes {
        return Err(Error::Limit("integration workspace bytes"));
    }
    let commit = CommitRequest {
        branch: request.workspace.clone(),
        transaction: request.transaction,
        expected_head: None,
        changes: vec![Change {
            element: state_id(),
            expected: None,
            value: Some(bytes),
        }],
        message: START_MESSAGE.into(),
    };
    let caps = workspace_limits(repository, limits)?;
    preflight(repository, &commit, caps)?;
    if let Some(receipt) = repository
        .retained_draft_receipt_capabilities(&commit, integration.session.capabilities())?
    {
        repository.verify_draft_revision(receipt.revision, &commit, caps)?;
        return Ok(receipt);
    }
    if repository.head(&request.target)? != Some(request.expected_target_head) {
        return Err(Error::Invalid("DAG integration target head changed"));
    }
    match repository.head(&request.workspace) {
        Err(gitb_core::Error::BranchMissing(_)) => repository
            .create_branch_in_local_draft_capabilities(
                &request.workspace,
                None,
                integration.session.capabilities(),
            )?,
        Ok(None) => {}
        Ok(Some(_)) => return Err(Error::Invalid("integration workspace already has content")),
        Err(error) => return Err(error.into()),
    }
    Ok(repository
        .commit_in_local_draft_capabilities(&commit, integration.session.capabilities())?)
}
fn inspect_with_session(
    integration: &DagIntegrationSession<'_>,
    workspace: &str,
) -> Result<DagIntegrationInspection> {
    let repository = integration.repository;
    let head = repository
        .head(workspace)?
        .ok_or(Error::Invalid("empty DAG integration workspace"))?;
    let loaded = loaded(integration, workspace, head)?;
    let unresolved = loaded
        .preview
        .plan()
        .conflicts
        .len()
        .checked_sub(loaded.raw.decisions.len())
        .ok_or(Error::Invalid("integration resolution accounting"))?;
    let candidate_error = if unresolved == 0 {
        candidate(
            &loaded,
            TransactionId::from_bytes([0; 16]),
            "Inspect incremental candidate",
        )
        .err()
        .map(|e| e.to_string())
    } else {
        None
    };
    Ok(DagIntegrationInspection {
        workspace_head: head,
        metadata: loaded.raw.metadata.clone(),
        plan: loaded.preview.plan().clone(),
        preview_work: loaded.preview.work(),
        audit_steps: loaded.audit_steps,
        audit_bytes: loaded.audit_bytes,
        resolutions: resolutions(&loaded),
        unresolved,
        candidate_available: unresolved == 0 && candidate_error.is_none(),
        candidate_error,
        semantically_validated: false,
    })
}
fn resolve_with_session(
    integration: &DagIntegrationSession<'_>,
    request: &ResolveIntegration,
) -> Result<Receipt> {
    let repository = integration.repository;
    let limits = integration.limits;
    let loaded = loaded(integration, &request.workspace, request.expected_head)?;
    if loaded.raw.metadata.status != DagIntegrationStatus::Active {
        return Err(Error::Invalid("integration is already finalized"));
    }
    if !loaded
        .preview
        .plan()
        .conflicts
        .iter()
        .any(|c| c.id == request.conflict)
    {
        return Err(Error::Invalid("unknown integration conflict"));
    }
    let resolution = MergeResolution {
        conflict: request.conflict,
        choice: request.choice,
    };
    let bytes = super::encode(
        DECISION,
        &Decision {
            profile: 3,
            plan: loaded.preview.plan().id,
            resolution,
        },
        MAX_DECISION,
    )?;
    let old = loaded
        .raw
        .decisions
        .get(&request.conflict)
        .map(|r| {
            super::encode(
                DECISION,
                &Decision {
                    profile: 3,
                    plan: loaded.preview.plan().id,
                    resolution: r.clone(),
                },
                MAX_DECISION,
            )
        })
        .transpose()?;
    let count = loaded
        .raw
        .decisions
        .len()
        .checked_add(1)
        .and_then(|n| n.checked_add(usize::from(old.is_none())))
        .ok_or(Error::Limit("integration workspace records"))?;
    if count > limits.max_workspace_records {
        return Err(Error::Limit("integration workspace records"));
    }
    let total = loaded
        .raw
        .bytes
        .checked_sub(old.as_ref().map_or(0, Vec::len))
        .and_then(|n| n.checked_add(bytes.len()))
        .ok_or(Error::Limit("integration workspace bytes"))?;
    if total > limits.max_workspace_bytes {
        return Err(Error::Limit("integration workspace bytes"));
    }
    let commit = CommitRequest {
        branch: request.workspace.clone(),
        transaction: request.transaction,
        expected_head: Some(request.expected_head),
        changes: vec![Change {
            element: decision_id(request.conflict),
            expected: old.as_deref().map(Repository::blob_id),
            value: Some(bytes),
        }],
        message: resolution_message(request.conflict),
    };
    let caps = workspace_limits(repository, limits)?;
    preflight(repository, &commit, caps)?;
    if let Some(receipt) = repository
        .retained_draft_receipt_capabilities(&commit, integration.session.capabilities())?
    {
        repository.verify_draft_revision(receipt.revision, &commit, caps)?;
        return Ok(receipt);
    }
    require_room(loaded.audit_steps, limits)?;
    let history_extra = loaded
        .raw
        .state_bytes
        .len()
        .checked_mul(2)
        .and_then(|n| n.checked_add(old.as_ref().map_or(0, Vec::len)))
        .and_then(|n| n.checked_add(commit.changes[0].value.as_ref().map_or(0, Vec::len)))
        .ok_or(Error::Limit("integration history bytes"))?;
    history_room(&loaded, history_extra, limits)?;
    let receipt = repository
        .commit_in_local_draft_capabilities(&commit, integration.session.capabilities())?;
    if receipt.replayed {
        repository.verify_draft_revision(receipt.revision, &commit, caps)?;
    }
    Ok(receipt)
}
fn history_room(loaded: &Loaded<'_, '_>, extra: usize, limits: DagIntegrationLimits) -> Result<()> {
    if loaded
        .audit_bytes
        .checked_add(extra)
        .is_none_or(|n| n > limits.max_history_bytes)
    {
        return Err(Error::Limit("integration history bytes"));
    }
    Ok(())
}
fn completion_request(
    loaded: &Loaded<'_, '_>,
    request: &FinalizeIntegration,
    commitment: ContentId,
    transaction: TransactionId,
    result: ContentId,
    limits: DagIntegrationLimits,
) -> Result<CommitRequest> {
    let mut metadata = loaded.raw.metadata.clone();
    metadata.status = DagIntegrationStatus::Finalized(DagFinalizedIntegration {
        result,
        candidate_request: commitment,
        resolved_head: request.expected_head,
        target_transaction: transaction,
        transaction: request.transaction,
        message: request.message.clone(),
    });
    let bytes = super::encode(HEADER, &metadata, MAX_STATE)?;
    let decision_bytes = loaded
        .raw
        .bytes
        .checked_sub(loaded.raw.state_bytes.len())
        .ok_or(Error::Invalid("integration byte accounting"))?;
    if decision_bytes
        .checked_add(bytes.len())
        .is_none_or(|n| n > limits.max_workspace_bytes)
    {
        return Err(Error::Limit("integration workspace bytes"));
    }
    Ok(CommitRequest {
        branch: request.workspace.clone(),
        transaction: request.transaction,
        expected_head: Some(request.expected_head),
        changes: vec![Change {
            element: state_id(),
            expected: Some(Repository::blob_id(&loaded.raw.state_bytes)),
            value: Some(bytes),
        }],
        message: FINAL_MESSAGE.into(),
    })
}
fn pair_preflight(
    repository: &Repository,
    target: &MergeCommitRequest,
    workspace: &CommitRequest,
    limits: DagIntegrationLimits,
) -> Result<()> {
    gitb_core::merge_commit::request_bytes(
        repository.project(),
        target,
        repository.draft_limits(),
    )?;
    preflight(repository, workspace, workspace_limits(repository, limits)?)?;
    let caps = repository.draft_limits();
    if target
        .changes
        .len()
        .checked_add(workspace.changes.len())
        .is_none_or(|n| n > caps.max_changes)
    {
        return Err(Error::Limit("integration paired changes"));
    }
    let bytes = target
        .changes
        .iter()
        .chain(&workspace.changes)
        .try_fold(0usize, |n, change| {
            n.checked_add(change.value.as_ref().map_or(0, Vec::len))
                .ok_or(Error::Limit("integration paired bytes"))
        })?;
    if bytes > caps.max_commit_bytes {
        return Err(Error::Limit("integration paired bytes"));
    }
    Ok(())
}
fn finalize_with_session(
    integration: &DagIntegrationSession<'_>,
    request: &FinalizeIntegration,
) -> Result<FinalizationReceipt> {
    let repository = integration.repository;
    let limits = integration.limits;
    if !request.allow_unvalidated {
        return Err(Error::Invalid(
            "semantic validation is unavailable; explicit unvalidated local integration is required",
        ));
    }
    let loaded = loaded(integration, &request.workspace, request.expected_head)?;
    if loaded.raw.metadata.status != DagIntegrationStatus::Active {
        return Err(Error::Invalid("integration is already finalized"));
    }
    let transaction = target_transaction(repository.project(), request.transaction);
    if transaction == request.transaction {
        return Err(Error::Invalid("integration transaction identity collision"));
    }
    let prepared = candidate(&loaded, transaction, &request.message)?;
    let commitment = prepared.commitment();
    // Every result identifier has the same canonical 64-character encoding.
    // This exact-size placeholder preflights the complete pair BEFORE a writer
    // or a temporary model tree is acquired. The callback checks actual bytes.
    let placeholder = completion_request(
        &loaded,
        request,
        commitment,
        transaction,
        ContentId::from_bytes([0; 32]),
        limits,
    )?;
    pair_preflight(repository, prepared.request(), &placeholder, limits)?;
    if let Some(target) = repository.retained_merge_receipt_capabilities(
        prepared.request(),
        integration.session.capabilities(),
    )? {
        let followup = completion_request(
            &loaded,
            request,
            commitment,
            transaction,
            target.revision,
            limits,
        )?;
        let workspace = repository
            .retained_draft_receipt_capabilities(&followup, integration.session.capabilities())?
            .ok_or(gitb_core::Error::TransactionReused)?;
        repository.verify_merge_revision(
            target.revision,
            prepared.request(),
            repository.draft_limits(),
        )?;
        repository.verify_draft_revision(
            workspace.revision,
            &followup,
            workspace_limits(repository, limits)?,
        )?;
        return Ok(FinalizationReceipt {
            target,
            workspace,
            semantically_validated: false,
        });
    }
    require_room(loaded.audit_steps, limits)?;
    let history_extra = loaded
        .raw
        .state_bytes
        .len()
        .checked_add(placeholder.changes[0].value.as_ref().map_or(0, Vec::len))
        .ok_or(Error::Limit("integration history bytes"))?;
    history_room(&loaded, history_extra, limits)?;
    let mut followup_request = None;
    let parents = repository.prepare_merge_parents_capabilities(
        prepared.request().expected_head,
        &prepared.request().additional_parents,
        limits.parents,
        integration.session.capabilities(),
    )?;
    let (target, workspace) =
        repository.commit_merge_pair(prepared.request(), &parents, |result| {
            let followup =
                completion_request(&loaded, request, commitment, transaction, result, limits)
                    .map_err(|e| gitb_core::Error::Invalid(e.to_string()))?;
            followup_request = Some(followup.clone());
            Ok(followup)
        })?;
    if target.replayed {
        repository.verify_merge_revision(
            target.revision,
            prepared.request(),
            repository.draft_limits(),
        )?;
        repository.verify_draft_revision(
            workspace.revision,
            &followup_request.ok_or(Error::Invalid("missing incremental followup"))?,
            workspace_limits(repository, limits)?,
        )?;
    }
    Ok(FinalizationReceipt {
        target,
        workspace,
        semantically_validated: false,
    })
}

/// Reusable private complete-baseline evidence for profile-3 workflow calls.
/// Opening scans the complete base once. Subsequent methods rederive bounded
/// endpoint deltas and typed history; they never deserialize a baseline proof.
/// The contained native session is not exposed or adopted, so its base remains
/// exact even as target/workspace branches publish new revisions.
pub struct DagIntegrationSession<'repo> {
    repository: &'repo Repository,
    session: NativeEditSession<'repo>,
    target: String,
    base: ContentId,
    limits: DagIntegrationLimits,
}
impl<'repo> DagIntegrationSession<'repo> {
    pub fn open(
        repository: &'repo Repository,
        target: String,
        base: ContentId,
        limits: DagIntegrationLimits,
    ) -> Result<Self> {
        if !repository.supports_merge_dag()? {
            return Err(Error::Invalid(
                "DAG integration requires explicit repository migration",
            ));
        }
        workspace_limits(repository, limits)?;
        let session = NativeEditSession::open(repository, target.clone(), base, limits.session)?;
        Ok(Self {
            repository,
            session,
            target,
            base,
            limits,
        })
    }
    pub fn start(&self, request: &StartIntegration) -> Result<Receipt> {
        start_with_session(self, request)
    }
    pub fn inspect(&self, workspace: &str) -> Result<DagIntegrationInspection> {
        inspect_with_session(self, workspace)
    }
    pub fn resolve(&self, request: &ResolveIntegration) -> Result<Receipt> {
        resolve_with_session(self, request)
    }
    pub fn finalize(&self, request: &FinalizeIntegration) -> Result<FinalizationReceipt> {
        finalize_with_session(self, request)
    }
}
/// Cold-open convenience. Reuse DagIntegrationSession to avoid repeating
/// complete baseline validation between workflow calls.
pub fn start_dag_integration(
    repository: &Repository,
    request: &StartIntegration,
    limits: DagIntegrationLimits,
) -> Result<Receipt> {
    DagIntegrationSession::open(repository, request.target.clone(), request.base, limits)?
        .start(request)
}
fn open_for_workspace<'a>(
    repository: &'a Repository,
    workspace: &str,
    revision: ContentId,
    limits: DagIntegrationLimits,
) -> Result<DagIntegrationSession<'a>> {
    // Public metadata only selects what must be independently fully validated.
    // It cannot mint or replace the private baseline/evidence of an open session.
    let raw = raw_workspace(repository, workspace, revision, limits)?;
    DagIntegrationSession::open(repository, raw.metadata.target, raw.metadata.base, limits)
}
/// Cold-open convenience; all stored evidence is rederived before inspection.
pub fn inspect_dag_integration(
    repository: &Repository,
    workspace: &str,
    limits: DagIntegrationLimits,
) -> Result<DagIntegrationInspection> {
    let head = repository
        .head(workspace)?
        .ok_or(Error::Invalid("empty DAG integration workspace"))?;
    open_for_workspace(repository, workspace, head, limits)?.inspect(workspace)
}
pub fn resolve_dag_integration(
    repository: &Repository,
    request: &ResolveIntegration,
    limits: DagIntegrationLimits,
) -> Result<Receipt> {
    open_for_workspace(
        repository,
        &request.workspace,
        request.expected_head,
        limits,
    )?
    .resolve(request)
}
pub fn finalize_dag_integration(
    repository: &Repository,
    request: &FinalizeIntegration,
    limits: DagIntegrationLimits,
) -> Result<FinalizationReceipt> {
    open_for_workspace(
        repository,
        &request.workspace,
        request.expected_head,
        limits,
    )?
    .finalize(request)
}
