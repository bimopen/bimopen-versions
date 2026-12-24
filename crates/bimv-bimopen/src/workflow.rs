// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Persistent integration drafts on dedicated local branches.
//!
//! Native model revisions keep their original projection and single parent.
//! Typed workflow records retain both inputs, the base and every decision;
//! final model/status publication is one atomic pair of local draft commits.
use crate::{
    AdapterLimits, Error, NativeSnapshot, Result,
    merge::{self, MergePlan, MergeResolution, ResolutionChoice},
    repository::{self, ImportRequest},
};
use bimv_core::{
    Change, CommitRequest, ContentId, ElementId, ProjectId, Receipt, RecordReadLimits, Repository,
    RepositoryProfile, TransactionId,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
pub mod dag;
pub mod edited;
pub mod history;
pub mod incremental;

const HEADER: &[u8] = b"bimv/bimopen-integration/v1\0";
const DECISION: &[u8] = b"bimv/bimopen-resolution/v1\0";
const MAX_STATE: usize = 16 << 10;
const MAX_DECISION: usize = 2048;
const START_MESSAGE: &str = "Begin native integration draft";
const RESOLVE_MESSAGE: &str = "Record native integration resolution";
const FINAL_MESSAGE: &str = "Finalize native integration draft";

fn preflight_request(
    repository: &Repository,
    request: &CommitRequest,
    limits: bimv_core::Limits,
) -> Result<()> {
    bimv_core::draft::request_bytes(repository.project(), request, limits)?;
    Ok(())
}

fn bounded_workspace_limits(
    repository: &Repository,
    max_records: usize,
    max_workspace_bytes: usize,
    max_value_bytes: usize,
) -> Result<bimv_core::Limits> {
    let configured = repository.draft_limits();
    Ok(bimv_core::Limits {
        max_changes: max_records.min(configured.max_changes),
        max_value_bytes: max_value_bytes.min(configured.max_value_bytes),
        max_commit_bytes: max_workspace_bytes.min(configured.max_commit_bytes),
        max_message_bytes: 4096.min(configured.max_message_bytes),
    })
}

#[derive(Clone, Copy, Debug)]
pub struct IntegrationLimits {
    pub adapter: AdapterLimits,
    pub max_ancestry: usize,
    pub max_workspace_records: usize,
    pub max_workspace_bytes: usize,
}
impl Default for IntegrationLimits {
    fn default() -> Self {
        Self {
            adapter: AdapterLimits::default(),
            max_ancestry: 100_000,
            max_workspace_records: 100_000,
            max_workspace_bytes: 32 << 20,
        }
    }
}
#[derive(Clone, Debug)]
pub struct StartIntegration {
    pub workspace: String,
    pub target: String,
    pub base: ContentId,
    pub ours: ContentId,
    pub theirs: ContentId,
    pub expected_target_head: ContentId,
    pub transaction: TransactionId,
}
#[derive(Clone, Debug)]
pub struct ResolveIntegration {
    pub workspace: String,
    pub expected_head: ContentId,
    pub conflict: ContentId,
    pub choice: ResolutionChoice,
    pub transaction: TransactionId,
}
#[derive(Clone, Debug)]
pub struct FinalizeIntegration {
    pub workspace: String,
    pub expected_head: ContentId,
    pub transaction: TransactionId,
    pub allow_unvalidated: bool,
    pub message: String,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IntegrationMetadata {
    pub profile: u16,
    pub project: ProjectId,
    pub workspace: String,
    pub target: String,
    pub base: ContentId,
    pub ours: ContentId,
    pub theirs: ContentId,
    pub plan: ContentId,
    pub status: IntegrationStatus,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "state",
    content = "details",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum IntegrationStatus {
    Active,
    Finalized(FinalizedIntegration),
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FinalizedIntegration {
    pub result: ContentId,
    pub candidate: ContentId,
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
pub struct IntegrationInspection {
    pub workspace_head: ContentId,
    pub metadata: IntegrationMetadata,
    pub plan: MergePlan,
    pub resolutions: Vec<MergeResolution>,
    pub unresolved: usize,
    pub candidate_available: bool,
    pub candidate_error: Option<String>,
    pub semantically_validated: bool,
}
#[derive(Debug, Serialize)]
pub struct FinalizationReceipt {
    pub target: Receipt,
    pub workspace: Receipt,
    pub semantically_validated: bool,
}
struct RawWorkspace {
    metadata: IntegrationMetadata,
    state_bytes: Vec<u8>,
    decisions: BTreeMap<ContentId, MergeResolution>,
}
struct Loaded {
    raw: RawWorkspace,
    plan: MergePlan,
    base: NativeSnapshot,
    ours: NativeSnapshot,
    theirs: NativeSnapshot,
    history_revisions: usize,
}
fn identifier(domain: &[u8], suffix: &[u8]) -> ElementId {
    let mut bytes = domain.to_vec();
    bytes.extend(suffix);
    ElementId::from_bytes(
        ContentId::hash(&bytes).as_bytes()[..16]
            .try_into()
            .expect("fixed hash"),
    )
}
fn state_id() -> ElementId {
    identifier(b"bimv/bimopen-workflow-state-id/v1\0", &[])
}
fn decision_id(conflict: ContentId) -> ElementId {
    identifier(
        b"bimv/bimopen-workflow-decision-id/v1\0",
        conflict.as_bytes(),
    )
}
fn target_transaction(project: ProjectId, transaction: TransactionId) -> TransactionId {
    let mut suffix = project.as_bytes().to_vec();
    suffix.extend(transaction.as_bytes());
    TransactionId::from_bytes(
        *identifier(b"bimv/bimopen-workflow-target-tx/v1\0", &suffix).as_bytes(),
    )
}
fn encode<T: Serialize>(prefix: &[u8], value: &T, limit: usize) -> Result<Vec<u8>> {
    let mut bytes = prefix.to_vec();
    bytes.extend(serde_json::to_vec(value).map_err(|_| Error::Invalid("workflow encoding"))?);
    if bytes.len() > limit {
        return Err(Error::Limit("workflow record bytes"));
    }
    Ok(bytes)
}
fn decode<T: serde::de::DeserializeOwned + Serialize>(
    bytes: &[u8],
    prefix: &[u8],
    limit: usize,
) -> Result<T> {
    if bytes.len() > limit {
        return Err(Error::Limit("workflow record bytes"));
    }
    let json = bytes
        .strip_prefix(prefix)
        .ok_or(Error::Invalid("unsupported workflow record"))?;
    let value: T =
        serde_json::from_slice(json).map_err(|_| Error::Invalid("invalid workflow record"))?;
    if encode(prefix, &value, limit)? != bytes {
        return Err(Error::Invalid("noncanonical workflow record"));
    }
    Ok(value)
}
fn local(repository: &Repository) -> Result<()> {
    if repository.profile()? != RepositoryProfile::LocalDraft {
        return Err(Error::Invalid("integration requires local draft profile"));
    }
    Ok(())
}
fn workspace_limits(limits: IntegrationLimits) -> Result<bimv_core::Limits> {
    if limits.max_workspace_records == 0 || limits.max_ancestry == 0 {
        return Err(Error::Limit(
            "integration limits require nonzero record and ancestry bounds",
        ));
    }
    Ok(bimv_core::Limits {
        max_changes: limits.max_workspace_records,
        max_value_bytes: MAX_STATE,
        max_commit_bytes: limits.max_workspace_bytes,
        max_message_bytes: 4096,
    })
}
fn ancestor(repository: &Repository, base: ContentId, tip: ContentId, limit: usize) -> Result<()> {
    let mut pending = vec![tip];
    let mut seen = BTreeSet::from([tip]);
    let mut visited = 0usize;
    while let Some(id) = pending.pop() {
        if visited >= limit {
            return Err(Error::Limit("integration ancestry revisions"));
        }
        visited += 1;
        let revision = repository.bounded_revision_envelope(id)?;
        if revision.project() != repository.project() {
            return Err(Error::Invalid("foreign integration ancestry"));
        }
        if id == base {
            return Ok(());
        }
        for parent in revision.parents().iter().rev() {
            if !seen.contains(parent) {
                if seen.len() >= limit {
                    return Err(Error::Limit("integration ancestry revisions"));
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
    limits: IntegrationLimits,
) -> Result<RawWorkspace> {
    workspace_limits(limits)?;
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
    for (key, bytes) in rows {
        if key == state_id() {
            if metadata.is_some() {
                return Err(Error::Invalid("duplicate integration state"));
            }
            metadata = Some(decode::<IntegrationMetadata>(&bytes, HEADER, MAX_STATE)?);
            state_bytes = bytes;
        } else {
            let decision: Decision = decode(&bytes, DECISION, MAX_DECISION)?;
            if decision.profile != 1
                || key != decision_id(decision.resolution.conflict)
                || key == state_id()
            {
                return Err(Error::Invalid("integration decision identity"));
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
    let metadata = metadata.ok_or(Error::Invalid("missing integration state"))?;
    if metadata.profile != 1
        || metadata.project != repository.project()
        || metadata.workspace != workspace
        || metadata.workspace == metadata.target
    {
        return Err(Error::Invalid("integration context mismatch"));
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
    })
}
fn loaded(
    repository: &Repository,
    workspace: &str,
    revision: ContentId,
    limits: IntegrationLimits,
) -> Result<Loaded> {
    local(repository)?;
    let raw = raw_workspace(repository, workspace, revision, limits)?;
    let metadata = &raw.metadata;
    ancestor(
        repository,
        metadata.base,
        metadata.ours,
        limits.max_ancestry,
    )?;
    ancestor(
        repository,
        metadata.base,
        metadata.theirs,
        limits.max_ancestry,
    )?;
    let base = repository::load_snapshot(repository, metadata.base, limits.adapter)?;
    let ours = repository::load_snapshot(repository, metadata.ours, limits.adapter)?;
    let theirs = repository::load_snapshot(repository, metadata.theirs, limits.adapter)?;
    let plan = merge::plan_three_way(&base, &ours, &theirs, limits.adapter)?;
    if plan.id != metadata.plan {
        return Err(Error::Invalid("integration plan commitment mismatch"));
    }
    let ids: BTreeSet<_> = plan.conflicts.iter().map(|conflict| conflict.id).collect();
    if raw.decisions.keys().any(|id| !ids.contains(id)) {
        return Err(Error::Invalid("unknown integration conflict decision"));
    }
    let history_revisions =
        audit_history(repository, workspace, revision, &raw.metadata, &ids, limits)?;
    let loaded = Loaded {
        raw,
        plan,
        base,
        ours,
        theirs,
        history_revisions,
    };
    if let IntegrationStatus::Finalized(finalized) = &loaded.raw.metadata.status {
        validate_finalized(repository, &loaded, revision, finalized, limits)?;
    }
    Ok(loaded)
}
fn resolution_message(conflict: ContentId) -> String {
    format!("{RESOLVE_MESSAGE} {conflict}")
}
fn decision_at(
    repository: &Repository,
    revision: ContentId,
    conflict: ContentId,
    plan: ContentId,
) -> Result<Option<Vec<u8>>> {
    let value = repository.value_bounded(revision, decision_id(conflict), MAX_DECISION)?;
    if let Some(bytes) = &value {
        let decision: Decision = decode(bytes, DECISION, MAX_DECISION)?;
        if decision.profile != 1
            || decision.plan != plan
            || decision.resolution.conflict != conflict
        {
            return Err(Error::Invalid("historical resolution context"));
        }
    }
    Ok(value)
}
fn audit_history(
    repository: &Repository,
    workspace: &str,
    tip: ContentId,
    metadata: &IntegrationMetadata,
    conflicts: &BTreeSet<ContentId>,
    limits: IntegrationLimits,
) -> Result<usize> {
    let mut active = metadata.clone();
    active.status = IntegrationStatus::Active;
    let active_bytes = encode(HEADER, &active, MAX_STATE)?;
    let mut next = tip;
    for count in 1..=limits.max_ancestry {
        let revision = repository.bounded_revision(next)?;
        let state = repository
            .value_bounded(next, state_id(), MAX_STATE)?
            .ok_or(Error::Invalid("missing historical integration state"))?;
        let observed: IntegrationMetadata = decode(&state, HEADER, MAX_STATE)?;
        let changes = if next == tip && matches!(metadata.status, IntegrationStatus::Finalized(_)) {
            let IntegrationStatus::Finalized(finalized) = &metadata.status else {
                unreachable!()
            };
            if observed != *metadata
                || revision.parent != Some(finalized.resolved_head)
                || revision.transaction != finalized.transaction
                || revision.message != FINAL_MESSAGE
            {
                return Err(Error::Invalid("historical finalization context"));
            }
            let previous =
                repository.value_bounded(finalized.resolved_head, state_id(), MAX_STATE)?;
            if previous.as_deref() != Some(active_bytes.as_slice()) {
                return Err(Error::Invalid("finalization changed integration context"));
            }
            vec![Change {
                element: state_id(),
                expected: Some(Repository::blob_id(&active_bytes)),
                value: Some(state),
            }]
        } else if revision.parent.is_none() {
            if observed != active || state != active_bytes || revision.message != START_MESSAGE {
                return Err(Error::Invalid("historical integration start context"));
            }
            vec![Change {
                element: state_id(),
                expected: None,
                value: Some(state),
            }]
        } else {
            if observed != active || state != active_bytes {
                return Err(Error::Invalid("integration source context changed"));
            }
            let text = revision
                .message
                .strip_prefix(RESOLVE_MESSAGE)
                .and_then(|s| s.strip_prefix(' '))
                .ok_or(Error::Invalid("unknown integration history transition"))?;
            let conflict: ContentId = text
                .parse()
                .map_err(|_| Error::Invalid("historical conflict identity"))?;
            if !conflicts.contains(&conflict) || revision.message != resolution_message(conflict) {
                return Err(Error::Invalid("historical conflict context"));
            }
            let parent = revision
                .parent
                .ok_or(Error::Invalid("missing resolution parent"))?;
            let previous_state = repository.value_bounded(parent, state_id(), MAX_STATE)?;
            if previous_state.as_deref() != Some(active_bytes.as_slice()) {
                return Err(Error::Invalid("resolution changed integration context"));
            }
            let before = decision_at(repository, parent, conflict, metadata.plan)?;
            let after = decision_at(repository, next, conflict, metadata.plan)?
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
            workspace_limits(limits)?,
        )?;
        match revision.parent {
            None => return Ok(count),
            Some(parent) => next = parent,
        }
    }
    Err(Error::Limit("integration workspace history revisions"))
}
fn workspace_bytes(loaded: &Loaded) -> Result<usize> {
    let mut total = loaded.raw.state_bytes.len();
    for resolution in loaded.raw.decisions.values() {
        total = total
            .checked_add(
                encode(
                    DECISION,
                    &Decision {
                        profile: 1,
                        plan: loaded.plan.id,
                        resolution: resolution.clone(),
                    },
                    MAX_DECISION,
                )?
                .len(),
            )
            .ok_or(Error::Limit("integration workspace bytes"))?;
    }
    Ok(total)
}
fn resolutions(loaded: &Loaded) -> Vec<MergeResolution> {
    loaded.raw.decisions.values().cloned().collect()
}
fn candidate(loaded: &Loaded, limits: IntegrationLimits) -> Result<NativeSnapshot> {
    merge::apply_resolutions(
        &loaded.base,
        &loaded.ours,
        &loaded.theirs,
        &resolutions(loaded),
        limits.adapter,
    )
}
fn request_for_result(
    repository: &Repository,
    loaded: &Loaded,
    candidate: &NativeSnapshot,
    transaction: TransactionId,
    message: &str,
    limits: IntegrationLimits,
) -> Result<CommitRequest> {
    repository::prepare_import(
        repository,
        candidate,
        &ImportRequest {
            branch: loaded.raw.metadata.target.clone(),
            transaction,
            expected_head: Some(loaded.raw.metadata.ours),
            message: message.into(),
        },
        limits.adapter,
        true,
    )?
    .ok_or(Error::Invalid("missing explicit integration revision"))
}
fn validate_finalized(
    repository: &Repository,
    loaded: &Loaded,
    revision: ContentId,
    finalized: &FinalizedIntegration,
    limits: IntegrationLimits,
) -> Result<()> {
    let current = repository.bounded_revision(revision)?;
    if current.parent != Some(finalized.resolved_head)
        || current.transaction != finalized.transaction
        || current.message != FINAL_MESSAGE
    {
        return Err(Error::Invalid("finalized workflow revision context"));
    }
    let previous = raw_workspace(
        repository,
        &loaded.raw.metadata.workspace,
        finalized.resolved_head,
        limits,
    )?;
    let mut expected = loaded.raw.metadata.clone();
    expected.status = IntegrationStatus::Active;
    if previous.metadata != expected || previous.decisions != loaded.raw.decisions {
        return Err(Error::Invalid("finalization changed its resolved draft"));
    }
    if finalized.target_transaction
        != target_transaction(repository.project(), finalized.transaction)
    {
        return Err(Error::Invalid("finalized transaction binding"));
    }
    let candidate = candidate(loaded, limits)?;
    if merge::snapshot_id(&candidate, limits.adapter)? != finalized.candidate {
        return Err(Error::Invalid("finalized candidate commitment"));
    }
    let result = repository::load_snapshot(repository, finalized.result, limits.adapter)?;
    if result != candidate {
        return Err(Error::Invalid(
            "finalized model differs from resolved candidate",
        ));
    }
    let target = repository.bounded_revision(finalized.result)?;
    let request = request_for_result(
        repository,
        loaded,
        &candidate,
        finalized.target_transaction,
        &finalized.message,
        limits,
    )?;
    let fingerprint = ContentId::hash(&bimv_core::draft::request_bytes(
        repository.project(),
        &request,
        repository::import_limits(limits.adapter)?,
    )?);
    if target.project != repository.project()
        || target.parent != Some(loaded.raw.metadata.ours)
        || target.transaction != finalized.target_transaction
        || target.message != finalized.message
        || target.request != fingerprint
    {
        return Err(Error::Invalid("finalized result revision context"));
    }
    let followup = CommitRequest {
        branch: loaded.raw.metadata.workspace.clone(),
        transaction: finalized.transaction,
        expected_head: Some(finalized.resolved_head),
        changes: vec![Change {
            element: state_id(),
            expected: Some(Repository::blob_id(&previous.state_bytes)),
            value: Some(loaded.raw.state_bytes.clone()),
        }],
        message: FINAL_MESSAGE.into(),
    };
    let fingerprint = ContentId::hash(&bimv_core::draft::request_bytes(
        repository.project(),
        &followup,
        workspace_limits(limits)?,
    )?);
    if current.request != fingerprint {
        return Err(Error::Invalid("finalized workflow request context"));
    }
    Ok(())
}
/// Start a separate draft branch after all input/ancestry checks. A failure
/// after branch creation may leave an empty branch; the same exact start can
/// safely reuse that empty branch. No receipt is returned before state commit.
pub fn start_integration(
    repository: &mut Repository,
    request: &StartIntegration,
    limits: IntegrationLimits,
) -> Result<Receipt> {
    local(repository)?;
    if request.workspace == request.target || request.expected_target_head != request.ours {
        return Err(Error::Invalid("integration target context"));
    }
    ancestor(repository, request.base, request.ours, limits.max_ancestry)?;
    ancestor(
        repository,
        request.base,
        request.theirs,
        limits.max_ancestry,
    )?;
    let base = repository::load_snapshot(repository, request.base, limits.adapter)?;
    let ours = repository::load_snapshot(repository, request.ours, limits.adapter)?;
    let theirs = repository::load_snapshot(repository, request.theirs, limits.adapter)?;
    let plan = merge::plan_three_way(&base, &ours, &theirs, limits.adapter)?;
    let metadata = IntegrationMetadata {
        profile: 1,
        project: repository.project(),
        workspace: request.workspace.clone(),
        target: request.target.clone(),
        base: request.base,
        ours: request.ours,
        theirs: request.theirs,
        plan: plan.id,
        status: IntegrationStatus::Active,
    };
    let bytes = encode(HEADER, &metadata, MAX_STATE)?;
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
    repository.set_limits(workspace_limits(limits)?)?;
    if let Some(receipt) = repository.retained_draft_receipt(&commit)? {
        repository.verify_draft_revision(receipt.revision, &commit, workspace_limits(limits)?)?;
        return Ok(receipt);
    }
    if repository.head(&request.target)? != Some(request.expected_target_head) {
        return Err(Error::Invalid("integration target head changed"));
    }
    match repository.head(&request.workspace) {
        Err(bimv_core::Error::BranchMissing(_)) => {
            repository.create_branch(&request.workspace, None)?
        }
        Ok(None) => {}
        Ok(Some(_)) => return Err(Error::Invalid("integration workspace already has content")),
        Err(error) => return Err(error.into()),
    }
    Ok(repository.commit(&commit)?)
}
pub fn inspect_integration(
    repository: &Repository,
    workspace: &str,
    limits: IntegrationLimits,
) -> Result<IntegrationInspection> {
    let head = repository
        .head(workspace)?
        .ok_or(Error::Invalid("empty integration workspace"))?;
    inspect_at(repository, workspace, head, limits)
}
pub(super) fn inspect_at(
    repository: &Repository,
    workspace: &str,
    head: ContentId,
    limits: IntegrationLimits,
) -> Result<IntegrationInspection> {
    let loaded = loaded(repository, workspace, head, limits)?;
    let unresolved = loaded.plan.conflicts.len() - loaded.raw.decisions.len();
    let candidate_error = if unresolved == 0 {
        candidate(&loaded, limits).err().map(|e| e.to_string())
    } else {
        None
    };
    Ok(IntegrationInspection {
        workspace_head: head,
        metadata: loaded.raw.metadata.clone(),
        plan: loaded.plan.clone(),
        resolutions: resolutions(&loaded),
        unresolved,
        candidate_available: unresolved == 0 && candidate_error.is_none(),
        candidate_error,
        semantically_validated: false,
    })
}
pub fn resolve_integration(
    repository: &mut Repository,
    request: &ResolveIntegration,
    limits: IntegrationLimits,
) -> Result<Receipt> {
    let loaded = loaded(
        repository,
        &request.workspace,
        request.expected_head,
        limits,
    )?;
    if loaded.raw.metadata.status != IntegrationStatus::Active {
        return Err(Error::Invalid("integration is already finalized"));
    }
    if !loaded
        .plan
        .conflicts
        .iter()
        .any(|conflict| conflict.id == request.conflict)
    {
        return Err(Error::Invalid("unknown integration conflict"));
    }
    if loaded.history_revisions >= limits.max_ancestry {
        return Err(Error::Limit("integration workspace history revisions"));
    }
    let id = decision_id(request.conflict);
    if id == state_id() {
        return Err(Error::Invalid("integration identity collision"));
    }
    let decision = Decision {
        profile: 1,
        plan: loaded.plan.id,
        resolution: MergeResolution {
            conflict: request.conflict,
            choice: request.choice,
        },
    };
    let bytes = encode(DECISION, &decision, MAX_DECISION)?;
    let old = loaded
        .raw
        .decisions
        .get(&request.conflict)
        .map(|resolution| {
            encode(
                DECISION,
                &Decision {
                    profile: 1,
                    plan: loaded.plan.id,
                    resolution: resolution.clone(),
                },
                MAX_DECISION,
            )
        })
        .transpose()?;
    let mut raw_records = loaded.raw.decisions.len() + 1;
    if old.is_none() {
        raw_records = raw_records
            .checked_add(1)
            .ok_or(Error::Limit("integration workspace records"))?;
    }
    if raw_records > limits.max_workspace_records {
        return Err(Error::Limit("integration workspace records"));
    }
    let mut total = loaded.raw.state_bytes.len();
    for resolution in loaded.raw.decisions.values() {
        total = total
            .checked_add(
                encode(
                    DECISION,
                    &Decision {
                        profile: 1,
                        plan: loaded.plan.id,
                        resolution: resolution.clone(),
                    },
                    MAX_DECISION,
                )?
                .len(),
            )
            .ok_or(Error::Limit("integration workspace bytes"))?;
    }
    total = total
        .checked_sub(old.as_ref().map_or(0, Vec::len))
        .and_then(|n| n.checked_add(bytes.len()))
        .ok_or(Error::Limit("integration workspace bytes"))?;
    if total > limits.max_workspace_bytes {
        return Err(Error::Limit("integration workspace bytes"));
    }
    repository.set_limits(workspace_limits(limits)?)?;
    let commit = CommitRequest {
        branch: request.workspace.clone(),
        transaction: request.transaction,
        expected_head: Some(request.expected_head),
        changes: vec![Change {
            element: id,
            expected: old.as_deref().map(Repository::blob_id),
            value: Some(bytes),
        }],
        message: resolution_message(request.conflict),
    };
    let receipt = repository.commit(&commit)?;
    if receipt.replayed {
        repository.verify_draft_revision(receipt.revision, &commit, workspace_limits(limits)?)?;
    }
    Ok(receipt)
}
pub fn finalize_integration(
    repository: &mut Repository,
    request: &FinalizeIntegration,
    limits: IntegrationLimits,
) -> Result<FinalizationReceipt> {
    if !request.allow_unvalidated {
        return Err(Error::Invalid(
            "semantic validation is unavailable; explicit unvalidated local integration is required",
        ));
    }
    local(repository)?;
    let expected_capabilities = repository.local_draft_capabilities()?;
    let loaded = loaded(
        repository,
        &request.workspace,
        request.expected_head,
        limits,
    )?;
    if loaded.raw.metadata.status != IntegrationStatus::Active {
        return Err(Error::Invalid("integration is already finalized"));
    }
    if loaded.history_revisions >= limits.max_ancestry {
        return Err(Error::Limit("integration workspace history revisions"));
    }
    let candidate = candidate(&loaded, limits)?;
    let candidate_id = merge::snapshot_id(&candidate, limits.adapter)?;
    let target_transaction = target_transaction(repository.project(), request.transaction);
    if target_transaction == request.transaction {
        return Err(Error::Invalid("integration transaction identity collision"));
    }
    let target_request = request_for_result(
        repository,
        &loaded,
        &candidate,
        target_transaction,
        &request.message,
        limits,
    )?;
    let model_caps = repository::import_limits(limits.adapter)?;
    let mut caps = model_caps;
    caps.max_value_bytes = caps.max_value_bytes.max(MAX_STATE);
    caps.max_commit_bytes = caps
        .max_commit_bytes
        .checked_add(MAX_STATE)
        .ok_or(Error::Limit("integration pair bytes"))?;
    caps.max_changes = caps
        .max_changes
        .checked_add(1)
        .ok_or(Error::Limit("integration pair changes"))?;
    repository.set_limits(caps)?;
    let expected = Repository::blob_id(&loaded.raw.state_bytes);
    let decision_bytes = workspace_bytes(&loaded)?
        .checked_sub(loaded.raw.state_bytes.len())
        .ok_or(Error::Invalid("integration byte accounting"))?;
    // Keep the original profile-1 history and writer-entry ordering. All host
    // serialization now finishes before the native transaction is opened.
    let completion = |result: ContentId| -> bimv_core::Result<CommitRequest> {
        let mut metadata = loaded.raw.metadata.clone();
        metadata.status = IntegrationStatus::Finalized(FinalizedIntegration {
            result,
            candidate: candidate_id,
            resolved_head: request.expected_head,
            target_transaction,
            transaction: request.transaction,
            message: request.message.clone(),
        });
        let bytes = encode(HEADER, &metadata, MAX_STATE)
            .map_err(|e| bimv_core::Error::Invalid(e.to_string()))?;
        if decision_bytes
            .checked_add(bytes.len())
            .is_none_or(|total| total > limits.max_workspace_bytes)
        {
            return Err(bimv_core::Error::Limit("integration workspace bytes"));
        }
        Ok(CommitRequest {
            branch: request.workspace.clone(),
            transaction: request.transaction,
            expected_head: Some(request.expected_head),
            changes: vec![Change {
                element: state_id(),
                expected: Some(expected),
                value: Some(bytes),
            }],
            message: FINAL_MESSAGE.into(),
        })
    };
    let frames = bimv_core::adapter::session::FixedRevisionFollowup::from_hex_templates(
        completion(ContentId::from_bytes([0; 32]))?,
        completion(ContentId::from_bytes([255; 32]))?,
        workspace_limits(limits)?,
    )?;
    let owner = bimv_core::adapter::session::SessionOwner::capture_history(
        repository,
        target_request.branch.clone(),
        Default::default(),
    )?;
    if owner.capabilities() != expected_capabilities {
        return Err(Error::Invalid(
            "integration format changed during preparation",
        ));
    }
    let (target, workspace) = owner.publish_pair_bounded(
        &target_request,
        frames,
        model_caps,
        workspace_limits(limits)?,
    )?;
    Ok(FinalizationReceipt {
        target,
        workspace,
        semantically_validated: false,
    })
}
