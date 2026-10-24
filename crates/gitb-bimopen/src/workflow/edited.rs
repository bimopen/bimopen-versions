// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Persistent profile-4 integration from completely proved, bounded native deltas.
//!
//! Model results retain both source parent edges. Typed workspace history stays
//! linear and all legacy workflow encodings remain unchanged. Results remain
//! semantically unvalidated.
use super::{FinalizationReceipt, FinalizeIntegration, StartIntegration};
use crate::{
    Error, Result,
    delta_merge::DeltaMergePlan,
    repository::session::{
        NativeEditSession, SessionLimits,
        integration::{
            IntegrationPreviewLimits, IntegrationPreviewWork, PreparedNativeIntegration,
        },
    },
    resolution::{RecordResolution, RecordResolutionChoice},
};
use gitb_core::{
    Change, CommitRequest, ContentId, ElementId, MergeCommitRequest, MergeParentLimits, ProjectId,
    Receipt, RecordReadLimits, Repository, TransactionId,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

const HEADER: &[u8] = b"gitb/bimopen-integration/v4\0";
const DECISION: &[u8] = b"gitb/bimopen-resolution/v4\0";
const MAX_STATE: usize = 16 << 10;

const START_MESSAGE: &str = "Begin edited native integration draft";
const RESOLVE_MESSAGE: &str = "Record edited native integration resolution";
const FINAL_MESSAGE: &str = "Finalize edited native integration draft";

#[derive(Clone, Copy, Debug)]
pub struct EditedIntegrationLimits {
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
    /// One encoded owned-resolution row, including the versioned prefix.
    pub max_decision_bytes: usize,
    /// Cumulative owned workspace/history-copy admission for one operation.
    /// This is a shared-session lease, not a process-wide RSS bound.
    pub max_owned_bytes: usize,
}
impl Default for EditedIntegrationLimits {
    fn default() -> Self {
        Self {
            session: SessionLimits::default(),
            preview: IntegrationPreviewLimits::default(),
            parents: MergeParentLimits::default(),
            max_ancestry: 100_000,
            max_workspace_records: 100_000,
            max_workspace_bytes: 32 << 20,
            max_history_bytes: 128 << 20,
            max_decision_bytes: 16 << 20,
            max_owned_bytes: 64 << 20,
        }
    }
}
/// A profile-4 owned whole-record decision. Bytes are validated before the
/// decision is persisted; final combined overlay admission is separate.
#[derive(Clone, Debug)]
pub struct ResolveEditedIntegration {
    pub workspace: String,
    pub expected_head: ContentId,
    pub conflict: ContentId,
    pub choice: RecordResolutionChoice,
    pub transaction: TransactionId,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EditedIntegrationMetadata {
    pub profile: u16,
    pub project: ProjectId,
    pub workspace: String,
    pub target: String,
    pub base: ContentId,
    pub ours: ContentId,
    pub theirs: ContentId,
    pub plan: ContentId,
    pub status: EditedIntegrationStatus,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "state",
    content = "details",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum EditedIntegrationStatus {
    Active,
    Finalized(EditedFinalizedIntegration),
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EditedFinalizedIntegration {
    pub result: ContentId,
    /// Profile-4 exact-context delta-request commitment, not a snapshot hash.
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
    resolution: RecordResolution,
}
#[derive(Debug, Serialize)]
pub struct EditedIntegrationInspection {
    pub workspace_head: ContentId,
    pub metadata: EditedIntegrationMetadata,
    pub plan: DeltaMergePlan,
    /// Completed endpoint/logical preview work, excluding typed-history replay.
    pub preview_work: IntegrationPreviewWork,
    /// Aggregate endpoint ancestry plus workspace revision visits.
    pub audit_steps: usize,
    /// Cumulative typed workspace bytes returned by historical point reads.
    pub audit_bytes: usize,
    pub resolutions: Vec<RecordResolution>,
    pub unresolved: usize,
    pub candidate_available: bool,
    pub candidate_error: Option<String>,
    pub semantically_validated: bool,
}
struct RawWorkspace {
    metadata: EditedIntegrationMetadata,
    state_bytes: Vec<u8>,
    decisions: BTreeMap<ContentId, RecordResolution>,
    bytes: usize,
    owned: usize,
}
struct Loaded<'session, 'repo> {
    raw: RawWorkspace,
    session: &'session NativeEditSession<'repo>,
    preview: PreparedNativeIntegration,
    audit_steps: usize,
    audit_bytes: usize,
    repository: &'repo Repository,
    limits: EditedIntegrationLimits,
    _lease: crate::repository::session::PendingLease,
    owned: std::cell::Cell<usize>,
}
impl Loaded<'_, '_> {
    fn charge(&self, bytes: usize) -> Result<()> {
        let next = self
            .owned
            .get()
            .checked_add(bytes)
            .ok_or(Error::Limit("edited integration owned bytes"))?;
        if next > self.limits.max_owned_bytes {
            return Err(Error::Limit("edited integration owned bytes"));
        }
        self.owned.set(next);
        Ok(())
    }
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
    owned: usize,
    limits: EditedIntegrationLimits,
}
impl AuditBudget {
    fn new(limits: EditedIntegrationLimits) -> Result<Self> {
        if limits.max_ancestry == 0
            || limits.max_workspace_records == 0
            || limits.max_workspace_bytes == 0
            || limits.max_history_bytes == 0
            || limits.max_decision_bytes == 0
            || limits.max_owned_bytes == 0
        {
            return Err(Error::Limit("edited integration work limits"));
        }
        Ok(Self {
            steps: 0,
            bytes: 0,
            owned: 0,
            limits,
        })
    }
    fn charge(&mut self, bytes: usize) -> Result<()> {
        self.owned = self
            .owned
            .checked_add(bytes)
            .ok_or(Error::Limit("edited integration owned bytes"))?;
        if self.owned > self.limits.max_owned_bytes {
            return Err(Error::Limit("edited integration owned bytes"));
        }
        Ok(())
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
        // Returned bytes plus bounded decoded/canonical/request copies are
        // admitted before the core provider can allocate its owned value.
        let owned_remaining = self.limits.max_owned_bytes.saturating_sub(self.owned);
        let cap = cap.min(remaining).min(owned_remaining / 4);
        let value = repository.value_bounded(revision, key, cap)?;
        self.charge(
            value
                .as_ref()
                .map_or(0, Vec::len)
                .checked_mul(4)
                .ok_or(Error::Limit("edited integration owned bytes"))?,
        )?;
        self.bytes = self
            .bytes
            .checked_add(value.as_ref().map_or(0, Vec::len))
            .ok_or(Error::Limit("integration history bytes"))?;
        Ok(value)
    }
}
fn decision_cap(limits: EditedIntegrationLimits) -> usize {
    limits
        .max_decision_bytes
        .min(limits.max_workspace_bytes)
        .min(limits.max_history_bytes)
}
struct CountJson {
    count: usize,
    limit: usize,
}
impl std::io::Write for CountJson {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.count = self
            .count
            .checked_add(bytes.len())
            .filter(|n| *n <= self.limit)
            .ok_or_else(|| std::io::Error::other("edited workflow encoding limit"))?;
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
fn encode<T: Serialize>(prefix: &[u8], value: &T, limit: usize) -> Result<Vec<u8>> {
    encode_charged(prefix, value, limit, |_| Ok(()))
}
fn encode_charged<T: Serialize>(
    prefix: &[u8],
    value: &T,
    limit: usize,
    charge: impl FnOnce(usize) -> Result<()>,
) -> Result<Vec<u8>> {
    let mut count = CountJson {
        count: prefix.len(),
        limit,
    };
    if count.count > limit {
        return Err(Error::Limit("edited workflow record bytes"));
    }
    serde_json::to_writer(&mut count, value)
        .map_err(|_| Error::Limit("edited workflow record bytes"))?;
    charge(count.count)?;
    let mut encoded = Vec::new();
    encoded
        .try_reserve_exact(count.count)
        .map_err(|_| Error::Limit("edited workflow allocation"))?;
    encoded.extend(prefix);
    serde_json::to_writer(&mut encoded, value)
        .map_err(|_| Error::Invalid("edited workflow encoding"))?;
    Ok(encoded)
}
#[derive(Serialize)]
struct DecisionRef<'a> {
    profile: u16,
    plan: ContentId,
    resolution: &'a RecordResolution,
}
fn decision_bytes(loaded: &Loaded<'_, '_>, resolution: &RecordResolution) -> Result<Vec<u8>> {
    encode_charged(
        DECISION,
        &DecisionRef {
            profile: 4,
            plan: loaded.preview.plan().id,
            resolution,
        },
        decision_cap(loaded.limits),
        |bytes| loaded.charge(bytes),
    )
}
fn charge_request(loaded: &Loaded<'_, '_>, request: &CommitRequest) -> Result<()> {
    let mut bytes = request
        .branch
        .len()
        .checked_add(request.message.len())
        .and_then(|n| n.checked_add(256))
        .ok_or(Error::Limit("edited integration owned bytes"))?;
    for change in &request.changes {
        bytes = bytes
            .checked_add(64)
            .and_then(|n| n.checked_add(change.value.as_ref().map_or(0, Vec::len)))
            .ok_or(Error::Limit("edited integration owned bytes"))?;
    }
    loaded.charge(bytes)
}

fn decode<T: serde::de::DeserializeOwned + Serialize>(
    bytes: &[u8],
    prefix: &[u8],
    limit: usize,
) -> Result<T> {
    if bytes.len() > limit {
        return Err(Error::Limit("edited workflow record bytes"));
    }
    let raw = bytes
        .strip_prefix(prefix)
        .ok_or(Error::Invalid("unsupported edited workflow record"))?;
    let value: T = serde_json::from_slice(raw)
        .map_err(|_| Error::Invalid("invalid edited workflow record"))?;
    if encode(prefix, &value, limit)? != bytes {
        return Err(Error::Invalid("noncanonical edited workflow record"));
    }
    Ok(value)
}

fn state_id() -> ElementId {
    super::identifier(b"gitb/bimopen-workflow-state-id/v4\0", &[])
}
fn decision_id(conflict: ContentId) -> ElementId {
    super::identifier(
        b"gitb/bimopen-workflow-decision-id/v4\0",
        conflict.as_bytes(),
    )
}
fn target_transaction(project: ProjectId, transaction: TransactionId) -> TransactionId {
    let mut suffix = project.as_bytes().to_vec();
    suffix.extend(transaction.as_bytes());
    TransactionId::from_bytes(
        *super::identifier(b"gitb/bimopen-workflow-target-tx/v4\0", &suffix).as_bytes(),
    )
}
fn resolution_message(conflict: ContentId) -> String {
    format!("{RESOLVE_MESSAGE} {conflict}")
}
fn workspace_limits(
    repository: &Repository,
    limits: EditedIntegrationLimits,
) -> Result<gitb_core::Limits> {
    AuditBudget::new(limits)?;
    let configured = repository.draft_limits();
    Ok(gitb_core::Limits {
        max_changes: limits.max_workspace_records.min(configured.max_changes),
        max_value_bytes: MAX_STATE
            .max(decision_cap(limits))
            .min(configured.max_value_bytes),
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
    budget.charge(std::mem::size_of::<ContentId>() * 3)?;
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
                budget.charge(std::mem::size_of::<ContentId>() * 3)?;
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
    limits: EditedIntegrationLimits,
) -> Result<RawWorkspace> {
    workspace_limits(repository, limits)?;
    let mut owned = AuditBudget::new(limits)?;
    owned.charge(
        limits
            .max_workspace_bytes
            .checked_add(
                limits
                    .max_workspace_records
                    .checked_mul(std::mem::size_of::<(ElementId, Vec<u8>)>())
                    .ok_or(Error::Limit("edited integration owned bytes"))?,
            )
            .ok_or(Error::Limit("edited integration owned bytes"))?,
    )?;
    let rows = repository.records(
        revision,
        RecordReadLimits {
            max_records: limits.max_workspace_records,
            max_total_bytes: limits.max_workspace_bytes,
            max_value_bytes: MAX_STATE.max(decision_cap(limits)),
        },
    )?;
    let mut metadata = None;
    let mut state_bytes = Vec::new();
    let mut decisions = BTreeMap::new();
    let mut bytes = 0usize;
    for (key, value) in rows {
        owned.charge(
            value
                .len()
                .checked_mul(3)
                .and_then(|n| n.checked_add(std::mem::size_of::<Decision>() * 2 + 128))
                .ok_or(Error::Limit("edited integration owned bytes"))?,
        )?;
        bytes = bytes
            .checked_add(value.len())
            .ok_or(Error::Limit("integration workspace bytes"))?;
        if key == state_id() {
            if metadata.is_some() {
                return Err(Error::Invalid("duplicate integration state"));
            }
            metadata = Some(decode::<EditedIntegrationMetadata>(
                &value, HEADER, MAX_STATE,
            )?);
            state_bytes = value;
        } else {
            let decision: Decision = decode(&value, DECISION, decision_cap(limits))?;
            if decision.profile != 4
                || key != decision_id(decision.resolution.conflict)
                || key == state_id()
            {
                return Err(Error::Invalid("edited integration decision identity"));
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
    let metadata = metadata.ok_or(Error::Invalid("missing edited integration state"))?;
    if metadata.profile != 4
        || metadata.project != repository.project()
        || metadata.workspace != workspace
        || metadata.workspace == metadata.target
    {
        return Err(Error::Invalid("edited integration context mismatch"));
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
        owned: owned.owned,
    })
}
fn decision_at(
    repository: &Repository,
    revision: ContentId,
    conflict: ContentId,
    plan: ContentId,
    budget: &mut AuditBudget,
    preview: &PreparedNativeIntegration,
) -> Result<Option<Vec<u8>>> {
    let value = budget.value(
        repository,
        revision,
        decision_id(conflict),
        decision_cap(budget.limits),
    )?;
    if let Some(bytes) = &value {
        let decision: Decision = decode(bytes, DECISION, decision_cap(budget.limits))?;
        budget.charge(
            preview
                .plan()
                .conflicts
                .len()
                .checked_mul(64)
                .and_then(|n| n.checked_add(128))
                .ok_or(Error::Limit("edited integration owned bytes"))?,
        )?;
        preview.validate_record_resolutions(std::slice::from_ref(&decision.resolution))?;
        if decision.profile != 4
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
    metadata: &EditedIntegrationMetadata,
    conflicts: &BTreeSet<ContentId>,
    preview: &PreparedNativeIntegration,
    budget: &mut AuditBudget,
) -> Result<()> {
    let mut active = metadata.clone();
    active.status = EditedIntegrationStatus::Active;
    let active_bytes = encode(HEADER, &active, MAX_STATE)?;
    let mut next = tip;
    loop {
        budget.step()?;
        let revision = repository.bounded_revision(next)?;
        let state = budget
            .value(repository, next, state_id(), MAX_STATE)?
            .ok_or(Error::Invalid("missing historical incremental state"))?;
        let observed: EditedIntegrationMetadata = decode(&state, HEADER, MAX_STATE)?;
        let changes = if next == tip
            && matches!(metadata.status, EditedIntegrationStatus::Finalized(_))
        {
            let EditedIntegrationStatus::Finalized(finalized) = &metadata.status else {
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
                return Err(Error::Invalid("edited integration source context changed"));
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
            let before = decision_at(repository, parent, conflict, metadata.plan, budget, preview)?;
            let after = decision_at(repository, next, conflict, metadata.plan, budget, preview)?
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
fn resolutions(loaded: &Loaded<'_, '_>) -> Result<Vec<RecordResolution>> {
    let bytes = loaded
        .raw
        .decisions
        .values()
        .try_fold(0usize, |sum, value| {
            sum.checked_add(std::mem::size_of::<RecordResolution>())
                .and_then(|n| {
                    value
                        .choice
                        .owned_bytes()
                        .ok()
                        .and_then(|m| n.checked_add(m))
                })
                .ok_or(Error::Limit("edited integration owned bytes"))
        })?;
    loaded.charge(bytes)?;
    Ok(loaded.raw.decisions.values().cloned().collect())
}
struct EditedCandidate {
    _lease: crate::repository::session::PendingLease,
    request: MergeCommitRequest,
    commitment: ContentId,
}
impl EditedCandidate {
    fn request(&self) -> &MergeCommitRequest {
        &self.request
    }
    fn commitment(&self) -> ContentId {
        self.commitment
    }
}
fn raw_request_bytes(request: &MergeCommitRequest) -> Result<usize> {
    request.changes.iter().try_fold(
        request
            .branch
            .len()
            .checked_add(request.message.len())
            .and_then(|n| n.checked_add(1024))
            .ok_or(Error::Limit("edited integration owned bytes"))?,
        |sum, change| {
            sum.checked_add(64)
                .and_then(|n| n.checked_add(change.value.as_ref().map_or(0, Vec::len)))
                .ok_or(Error::Limit("edited integration owned bytes"))
        },
    )
}

fn candidate(
    loaded: &Loaded<'_, '_>,
    transaction: TransactionId,
    message: &str,
) -> Result<EditedCandidate> {
    if loaded.raw.metadata.ours == loaded.raw.metadata.theirs {
        return Err(Error::Invalid(
            "edited integration requires distinct source parents",
        ));
    }
    let choices = resolutions(loaded)?;
    let prepared =
        loaded
            .preview
            .prepare_record_candidate(loaded.session, &choices, transaction, message)?;
    // The original allowance already charges a complete canonical request
    // buffer. Bound the larger parent list, domain and fixed merge metadata
    // before retaining them; all payloads move rather than being cloned.
    if prepared
        .staging_bytes_charged()
        .checked_add(1024)
        .is_none_or(|n| n > loaded.preview_limits().max_candidate_bytes)
    {
        return Err(Error::Limit("edited integration candidate bytes"));
    }
    let alternatives = prepared.commitment();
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
    loaded.charge(raw_request_bytes(&request)?)?;
    let encoded = gitb_core::merge_commit::request_bytes(
        loaded.session_repository().project(),
        &request,
        loaded.session_repository().draft_limits(),
    )?;
    let mut hash = Sha256::new();
    hash.update(b"gitb/bimopen-edited-dag-candidate/v4\0");
    hash.update(alternatives.as_bytes());
    hash.update(loaded.raw.metadata.project.as_bytes());
    hash.update(loaded.raw.metadata.plan.as_bytes());
    hash.update(&encoded);
    Ok(EditedCandidate {
        _lease: lease,
        request,
        commitment: ContentId::from_bytes(hash.finalize().into()),
    })
}
fn loaded<'session, 'repo>(
    integration: &'session EditedIntegrationSession<'repo>,
    workspace: &str,
    revision: ContentId,
) -> Result<Loaded<'session, 'repo>> {
    let repository = integration.repository;
    let limits = integration.limits;
    super::local(repository)?;
    let lease = integration
        .session
        .reserve_rebase_bytes(limits.max_owned_bytes)?;
    let raw = raw_workspace(repository, workspace, revision, limits)?;
    let mut budget = AuditBudget::new(limits)?;
    budget.owned = raw.owned;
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
        return Err(Error::Invalid(
            "edited integration plan commitment mismatch",
        ));
    }
    let copied = raw.decisions.values().try_fold(0usize, |sum, value| {
        sum.checked_add(std::mem::size_of::<RecordResolution>())
            .and_then(|n| {
                value
                    .choice
                    .owned_bytes()
                    .ok()
                    .and_then(|m| n.checked_add(m))
            })
            .ok_or(Error::Limit("edited integration owned bytes"))
    })?;
    budget.charge(copied)?;
    budget.charge(
        preview
            .plan()
            .conflicts
            .len()
            .checked_mul(128)
            .ok_or(Error::Limit("edited integration owned bytes"))?,
    )?;
    let decisions: Vec<_> = raw.decisions.values().cloned().collect();
    preview.validate_record_resolutions(&decisions)?;
    drop(decisions);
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
        &preview,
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
        _lease: lease,
        owned: std::cell::Cell::new(budget.owned),
    };
    if let EditedIntegrationStatus::Finalized(finalized) = &loaded.raw.metadata.status {
        validate_finalized(repository, &loaded, revision, finalized, limits)?;
    }
    Ok(loaded)
}
fn validate_finalized(
    repository: &Repository,
    loaded: &Loaded<'_, '_>,
    revision: ContentId,
    finalized: &EditedFinalizedIntegration,
    limits: EditedIntegrationLimits,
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
    active.status = EditedIntegrationStatus::Active;
    let previous = encode(HEADER, &active, MAX_STATE)?;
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
fn require_room(steps: usize, limits: EditedIntegrationLimits) -> Result<()> {
    if steps.checked_add(1).is_none_or(|n| n > limits.max_ancestry) {
        return Err(Error::Limit("integration ancestry work"));
    }
    Ok(())
}
/// Start a profile-4 typed draft after private complete-baseline/delta validation.
/// A failure after branch creation can leave an empty workspace, as in profile 1.
fn start_with_session(
    integration: &EditedIntegrationSession<'_>,
    request: &StartIntegration,
) -> Result<Receipt> {
    let repository = integration.repository;
    let limits = integration.limits;
    super::local(repository)?;
    if request.workspace == request.target || request.expected_target_head != request.ours {
        return Err(Error::Invalid("edited integration target context"));
    }
    let _lease = integration
        .session
        .reserve_rebase_bytes(limits.max_owned_bytes)?;
    let mut budget = AuditBudget::new(limits)?;
    budget.charge(
        request
            .workspace
            .len()
            .checked_add(request.target.len())
            .and_then(|n| n.checked_add(request.workspace.len()))
            .and_then(|n| n.checked_add(4096))
            .ok_or(Error::Limit("edited integration owned bytes"))?,
    )?;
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
            "edited integration requires distinct source parents",
        ));
    }
    let preview =
        integration
            .session
            .prepare_integration(request.ours, request.theirs, limits.preview)?;
    let metadata = EditedIntegrationMetadata {
        profile: 4,
        project: repository.project(),
        workspace: request.workspace.clone(),
        target: request.target.clone(),
        base: request.base,
        ours: request.ours,
        theirs: request.theirs,
        plan: preview.plan().id,
        status: EditedIntegrationStatus::Active,
    };
    let bytes = encode_charged(HEADER, &metadata, MAX_STATE, |bytes| budget.charge(bytes))?;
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
    budget.charge(
        commit.changes[0]
            .value
            .as_ref()
            .map_or(0, Vec::len)
            .checked_add(commit.branch.len())
            .and_then(|n| n.checked_add(commit.message.len()))
            .and_then(|n| n.checked_add(256))
            .ok_or(Error::Limit("edited integration owned bytes"))?,
    )?;
    preflight(repository, &commit, caps)?;
    if let Some(receipt) = repository
        .retained_draft_receipt_capabilities(&commit, integration.session.capabilities())?
    {
        repository.verify_draft_revision(receipt.revision, &commit, caps)?;
        return Ok(receipt);
    }
    if repository.head(&request.target)? != Some(request.expected_target_head) {
        return Err(Error::Invalid("edited integration target head changed"));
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
    integration: &EditedIntegrationSession<'_>,
    workspace: &str,
) -> Result<EditedIntegrationInspection> {
    let repository = integration.repository;
    let head = repository
        .head(workspace)?
        .ok_or(Error::Invalid("empty edited integration workspace"))?;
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
    Ok(EditedIntegrationInspection {
        workspace_head: head,
        metadata: loaded.raw.metadata.clone(),
        plan: loaded.preview.plan().clone(),
        preview_work: loaded.preview.work(),
        audit_steps: loaded.audit_steps,
        audit_bytes: loaded.audit_bytes,
        resolutions: resolutions(&loaded)?,
        unresolved,
        candidate_available: unresolved == 0 && candidate_error.is_none(),
        candidate_error,
        semantically_validated: false,
    })
}
fn resolve_with_session(
    integration: &EditedIntegrationSession<'_>,
    request: &ResolveEditedIntegration,
) -> Result<Receipt> {
    let repository = integration.repository;
    let limits = integration.limits;
    let loaded = loaded(integration, &request.workspace, request.expected_head)?;
    if loaded.raw.metadata.status != EditedIntegrationStatus::Active {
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
    // Count payloads and the encoded input before cloning the caller's bytes.
    let choice_bytes = request.choice.owned_bytes()?;
    if choice_bytes > limits.preview.max_candidate_bytes {
        return Err(Error::Limit("integration candidate bytes"));
    }
    if let RecordResolutionChoice::Edited { key, raw } = &request.choice
        && (raw.len() > limits.session.adapter.max_record_bytes
            || key.key_len() > limits.session.adapter.max_key_bytes)
    {
        return Err(Error::Limit("edited integration input bytes"));
    }
    loaded.charge(
        choice_bytes
            .checked_add(std::mem::size_of::<RecordResolution>())
            .ok_or(Error::Limit("edited integration owned bytes"))?,
    )?;
    let resolution = RecordResolution {
        conflict: request.conflict,
        choice: request.choice.clone(),
    };
    loaded
        .preview
        .validate_record_resolutions(std::slice::from_ref(&resolution))?;
    let bytes = decision_bytes(&loaded, &resolution)?;
    let old = loaded
        .raw
        .decisions
        .get(&request.conflict)
        .map(|prior| decision_bytes(&loaded, prior))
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
    charge_request(&loaded, &commit)?;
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
fn history_room(
    loaded: &Loaded<'_, '_>,
    extra: usize,
    limits: EditedIntegrationLimits,
) -> Result<()> {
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
    limits: EditedIntegrationLimits,
) -> Result<CommitRequest> {
    loaded.charge(
        MAX_STATE
            .checked_mul(3)
            .ok_or(Error::Limit("edited integration owned bytes"))?,
    )?;
    let mut metadata = loaded.raw.metadata.clone();
    metadata.status = EditedIntegrationStatus::Finalized(EditedFinalizedIntegration {
        result,
        candidate_request: commitment,
        resolved_head: request.expected_head,
        target_transaction: transaction,
        transaction: request.transaction,
        message: request.message.clone(),
    });
    let bytes = encode_charged(HEADER, &metadata, MAX_STATE, |bytes| loaded.charge(bytes))?;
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
    limits: EditedIntegrationLimits,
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
    integration: &EditedIntegrationSession<'_>,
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
    if loaded.raw.metadata.status != EditedIntegrationStatus::Active {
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

/// Reusable private complete-baseline evidence for profile-4 workflow calls.
/// Opening scans the complete base once. Subsequent methods rederive bounded
/// endpoint deltas and typed history; they never deserialize a baseline proof.
/// The contained native session is not exposed or adopted, so its base remains
/// exact even as target/workspace branches publish new revisions.
pub struct EditedIntegrationSession<'repo> {
    repository: &'repo Repository,
    session: NativeEditSession<'repo>,
    target: String,
    base: ContentId,
    limits: EditedIntegrationLimits,
}
impl<'repo> EditedIntegrationSession<'repo> {
    pub fn open(
        repository: &'repo Repository,
        target: String,
        base: ContentId,
        limits: EditedIntegrationLimits,
    ) -> Result<Self> {
        if !repository.supports_merge_dag()? {
            return Err(Error::Invalid(
                "edited integration requires explicit repository migration",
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
    pub fn inspect(&self, workspace: &str) -> Result<EditedIntegrationInspection> {
        inspect_with_session(self, workspace)
    }
    pub fn resolve(&self, request: &ResolveEditedIntegration) -> Result<Receipt> {
        resolve_with_session(self, request)
    }
    pub fn finalize(&self, request: &FinalizeIntegration) -> Result<FinalizationReceipt> {
        finalize_with_session(self, request)
    }
}
/// Cold-open convenience. Reuse EditedIntegrationSession to avoid repeating
/// complete baseline validation between workflow calls.
pub fn start_edited_integration(
    repository: &Repository,
    request: &StartIntegration,
    limits: EditedIntegrationLimits,
) -> Result<Receipt> {
    EditedIntegrationSession::open(repository, request.target.clone(), request.base, limits)?
        .start(request)
}
fn open_for_workspace<'a>(
    repository: &'a Repository,
    workspace: &str,
    revision: ContentId,
    limits: EditedIntegrationLimits,
) -> Result<EditedIntegrationSession<'a>> {
    // Public metadata only selects what must be independently fully validated.
    // It cannot mint or replace the private baseline/evidence of an open session.
    let raw = raw_workspace(repository, workspace, revision, limits)?;
    EditedIntegrationSession::open(repository, raw.metadata.target, raw.metadata.base, limits)
}
/// Cold-open convenience; all stored evidence is rederived before inspection.
pub fn inspect_edited_integration(
    repository: &Repository,
    workspace: &str,
    limits: EditedIntegrationLimits,
) -> Result<EditedIntegrationInspection> {
    let head = repository
        .head(workspace)?
        .ok_or(Error::Invalid("empty edited integration workspace"))?;
    open_for_workspace(repository, workspace, head, limits)?.inspect(workspace)
}
pub fn resolve_edited_integration(
    repository: &Repository,
    request: &ResolveEditedIntegration,
    limits: EditedIntegrationLimits,
) -> Result<Receipt> {
    open_for_workspace(
        repository,
        &request.workspace,
        request.expected_head,
        limits,
    )?
    .resolve(request)
}
pub fn finalize_edited_integration(
    repository: &Repository,
    request: &FinalizeIntegration,
    limits: EditedIntegrationLimits,
) -> Result<FinalizationReceipt> {
    open_for_workspace(
        repository,
        &request.workspace,
        request.expected_head,
        limits,
    )?
    .finalize(request)
}
