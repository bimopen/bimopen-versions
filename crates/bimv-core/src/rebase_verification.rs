// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Read-only retained typed rebase inspection and exact guarded cancellation.
//!
//! A completed inspection proves immutable generic correspondence, not native
//! model semantics, reference ownership, fresh guards, atomic origin or identity.
//! Future event publication must not accept this public report as a proof.
use crate::{
    Change, CommitRequest, ContentId, ElementId, Error, MaintenanceLimits, ProjectId,
    RebaseAuditLimits, RebaseAuditReport, Repository, Result, Revision, RevisionEnvelope,
    VerificationReport, codec,
    rebase_audit_limits::Budget,
    rebase_data::{
        self, MappingOutcome, OriginalDeltaEntry, RebaseDecision, RebaseMapping, RebasePhase,
        RebasePlan, RebaseState,
    },
    rebase_guarded::{GuardedRebaseContext, RebasePurpose},
    rebase_request::{self, DecisionPreimage},
    ref_event::RefUpdateEvent,
    repository::{META, OBJECTS, TRANSACTIONS},
    schema::{Profile, REF_EVENTS},
    tree::{self, Objects},
};
use serde::Serialize;
use std::{
    cell::RefCell,
    collections::BTreeSet,
    mem::size_of,
    rc::{Rc, Weak},
    time::Instant,
};

/// A completed read-only observation, deliberately constructible public data.
/// Generic selected closure and typed work have separate counters/allowances;
/// their combined wall clock is bounded by the audit duration. No BIM validity,
/// skipped native outcome, ownership, fresh guard or shared admission is proved.
#[derive(Clone, Debug, Serialize)]
pub struct RebaseWorkspaceInspection {
    pub project: ProjectId,
    pub genesis: ContentId,
    pub checkpoint: ContentId,
    pub plan: RebasePlan,
    pub state: RebaseState,
    pub decisions: u64,
    pub mappings: u64,
    pub applied: u64,
    pub skipped: u64,
    pub work: RebaseAuditReport,
    pub selected_closure: VerificationReport,
}
fn invalid(message: &'static str) -> Error {
    Error::Integrity(message.into())
}
fn amount(value: usize) -> Result<u64> {
    u64::try_from(value).map_err(|_| Error::Limit("rebase audit allocation"))
}
fn sum(a: usize, b: usize) -> Result<usize> {
    a.checked_add(b)
        .ok_or(Error::Limit("rebase audit allocation"))
}

struct ReadStore {
    objects: redb::ReadOnlyTable<&'static [u8], &'static [u8]>,
    transactions: redb::ReadOnlyTable<&'static [u8], &'static [u8]>,
    project: ProjectId,
    limits: RebaseAuditLimits,
    object_cap: usize,
    budget: Rc<RefCell<Budget>>,
}
impl Objects for ReadStore {
    // The sole tree-provider allocation is one <=118-byte node buffer. The
    // caller reserves that fixed slot for the entire audit; tree walkers decode
    // and drop it before requesting the next node. Model values use blob().
    fn get(&mut self, id: ContentId) -> Result<Vec<u8>> {
        self.budget.borrow_mut().fetch()?;
        let row = self
            .objects
            .get(id.as_bytes().as_slice())?
            .ok_or(Error::Missing(id))?;
        let bytes = row.value();
        if bytes.len() > 118 || bytes.len() > self.object_cap {
            return Err(Error::Limit("rebase audit node bytes"));
        }
        self.budget
            .borrow_mut()
            .immutable_bytes(amount(bytes.len())?)?;
        if bytes.get(..4) != Some(&[b'G', b'B', 1, codec::NODE]) || ContentId::hash(bytes) != id {
            return Err(invalid("invalid rebase audit tree object"));
        }
        Ok(bytes.to_vec())
    }
    fn put(&mut self, _: &[u8]) -> Result<ContentId> {
        Err(Error::Invalid("read-only rebase inspection".into()))
    }
}
impl ReadStore {
    fn revision(&mut self, id: ContentId) -> Result<(RevisionEnvelope, u64)> {
        self.budget.borrow_mut().fetch()?;
        let row = self
            .objects
            .get(id.as_bytes().as_slice())?
            .ok_or(Error::Missing(id))?;
        let bytes = row.value();
        if bytes.len() > crate::revision::MAX_REVISION_BYTES || bytes.len() > self.object_cap {
            return Err(Error::Limit("rebase audit revision bytes"));
        }
        self.budget
            .borrow_mut()
            .immutable_bytes(amount(bytes.len())?)?;
        if ContentId::hash(bytes) != id {
            return Err(invalid("rebase revision hash mismatch"));
        }
        // Conservative retained decoded metadata plus the chain slot. Allocator
        // overhead is excluded; this reservation precedes owned message/parents.
        let charge = amount(sum(
            bytes.len(),
            size_of::<(ContentId, RevisionEnvelope)>(),
        )?)?;
        self.budget.borrow_mut().reserve_scratch(charge)?;
        let revision = RevisionEnvelope::decode(bytes)?;
        if revision.project() != self.project {
            return Err(invalid("foreign rebase revision"));
        }
        self.budget
            .borrow_mut()
            .model_edges(amount(revision.parents().len())?)?;
        self.budget.borrow_mut().rows(1)?;
        let receipt = self
            .transactions
            .get(revision.transaction().as_bytes().as_slice())?
            .ok_or_else(|| invalid("missing rebase revision transaction"))?;
        let receipt = receipt.value();
        if receipt.len() != 64
            || &receipt[..32] != revision.request().as_bytes()
            || &receipt[32..] != id.as_bytes()
        {
            return Err(invalid("rebase revision transaction mismatch"));
        }
        Ok((revision, charge))
    }
    fn blob(&mut self, id: ContentId, cap: usize) -> Result<Vec<u8>> {
        self.budget.borrow_mut().fetch()?;
        let row = self
            .objects
            .get(id.as_bytes().as_slice())?
            .ok_or(Error::Missing(id))?;
        let bytes = row.value();
        if bytes.len() > cap.saturating_add(4) || bytes.len() > self.object_cap {
            return Err(Error::Limit("rebase audit blob bytes"));
        }
        self.budget
            .borrow_mut()
            .immutable_bytes(amount(bytes.len())?)?;
        if bytes.get(..4) != Some(&[b'G', b'B', 1, codec::BLOB]) || ContentId::hash(bytes) != id {
            return Err(invalid("invalid rebase audit blob"));
        }
        let payload = &bytes[4..];
        self.budget
            .borrow_mut()
            .reserve_scratch(amount(payload.len())?)?;
        let mut owned = Vec::new();
        owned
            .try_reserve_exact(payload.len())
            .map_err(|_| Error::Limit("rebase blob allocation"))?;
        owned.extend_from_slice(payload);
        Ok(owned)
    }
    fn state(&mut self, id: ContentId) -> Result<RebaseState> {
        let bytes = self.blob(id, rebase_data::MAX_SMALL_RECORD_BYTES)?;
        let result = RebaseState::decode(&bytes)?;
        let charge = amount(bytes.len())?;
        drop(bytes);
        self.budget.borrow_mut().release_scratch(charge)?;
        Ok(result)
    }
    fn mapping(&mut self, id: ContentId) -> Result<RebaseMapping> {
        let bytes = self.blob(id, rebase_data::MAX_SMALL_RECORD_BYTES)?;
        let result = RebaseMapping::decode(&bytes)?;
        let charge = amount(bytes.len())?;
        drop(bytes);
        self.budget.borrow_mut().release_scratch(charge)?;
        Ok(result)
    }
    fn decision(&mut self, id: ContentId) -> Result<RebaseDecision> {
        let bytes = self.blob(id, rebase_data::MAX_DECISION_BYTES)?;
        self.budget
            .borrow_mut()
            .retain_decision(amount(bytes.len().saturating_sub(304))?)?;
        self.budget
            .borrow_mut()
            .reserve_scratch(amount(size_of::<RebaseDecision>())?)?;
        let result = RebaseDecision::decode_with_payload_limit(
            &bytes,
            usize::try_from(self.limits.max_decision_bytes)
                .unwrap_or(usize::MAX)
                .min(rebase_data::MAX_DECISION_PAYLOAD_BYTES),
        )?;
        let charge = amount(bytes.len())?;
        drop(bytes);
        self.budget.borrow_mut().release_scratch(charge)?;
        Ok(result)
    }
    fn release_decision(&mut self, decision: RebaseDecision) -> Result<()> {
        let payload = amount(decision.payload.len())?;
        drop(decision);
        self.budget.borrow_mut().release_decision(payload)?;
        self.budget
            .borrow_mut()
            .release_scratch(amount(size_of::<RebaseDecision>())?)
    }
    fn delta(
        &mut self,
        before: Option<ContentId>,
        after: Option<ContentId>,
    ) -> Result<Vec<OriginalDeltaEntry>> {
        // Reserve a conservative upper bound for portable comparison tasks. Its
        // fixed count is not silently widened when the caller supplies less.
        const TASK_SCRATCH: u64 = 2048 * 512;
        self.budget.borrow_mut().reserve_scratch(TASK_SCRATCH)?;
        let used = self.budget.borrow_mut().report();
        let work = self.limits.max_delta_work.saturating_sub(used.delta_work);
        let limits = tree::ChangeLimits {
            max_node_reads: self
                .limits
                .max_immutable_fetches
                .saturating_sub(used.immutable_fetches),
            max_read_bytes: self
                .limits
                .max_immutable_bytes
                .saturating_sub(used.immutable_bytes),
            max_changes: usize::try_from(work).unwrap_or(usize::MAX),
            max_work: work,
            max_pending_work: 2048,
        };
        let mut entries = Vec::new();
        let budget = self.budget.clone();
        let report = tree::visit_changes(self, before, after, limits, |element, old, new| {
            budget.borrow_mut().rows(1)?;
            budget
                .borrow_mut()
                .reserve_scratch(amount(size_of::<OriginalDeltaEntry>())?)?;
            entries
                .try_reserve(1)
                .map_err(|_| Error::Limit("rebase delta allocation"))?;
            entries.push(OriginalDeltaEntry { element, old, new });
            Ok(())
        })?;
        self.budget.borrow_mut().deltas(report.work)?;
        self.budget.borrow_mut().release_scratch(TASK_SCRATCH)?;
        Ok(entries)
    }
    fn release_delta(&mut self, entries: Vec<OriginalDeltaEntry>) -> Result<()> {
        let charge = amount(
            entries
                .len()
                .checked_mul(size_of::<OriginalDeltaEntry>())
                .ok_or(Error::Limit("rebase delta allocation"))?,
        )?;
        drop(entries);
        self.budget.borrow_mut().release_scratch(charge)
    }
    fn exact_request(
        &mut self,
        revision: &Revision,
        request: &CommitRequest,
        actual: &[OriginalDeltaEntry],
        guarded: Option<&GuardedRebaseContext>,
    ) -> Result<()> {
        if revision.parent != request.expected_head
            || revision.transaction != request.transaction
            || revision.message != request.message
            || actual.len() != request.changes.len()
        {
            return Err(invalid("rebase workspace request context mismatch"));
        }
        self.budget.borrow_mut().rows(amount(actual.len())?)?;
        for (entry, change) in actual.iter().zip(&request.changes) {
            if entry.element != change.element
                || entry.old != change.expected
                || entry.new != change.value.as_deref().map(crate::draft::blob_id)
            {
                return Err(invalid("rebase workspace hidden or changed row"));
            }
        }
        if self.fingerprint_for(request, guarded)? != revision.request {
            return Err(invalid("rebase request fingerprint mismatch"));
        }
        Ok(())
    }
    fn fingerprint(&mut self, request: &CommitRequest) -> Result<ContentId> {
        self.fingerprint_for(request, None)
    }
    fn fingerprint_for(
        &mut self,
        request: &CommitRequest,
        guarded: Option<&GuardedRebaseContext>,
    ) -> Result<ContentId> {
        let total = request
            .changes
            .iter()
            .try_fold(0usize, |n, c| sum(n, c.value.as_ref().map_or(0, Vec::len)))?;
        let maximum = request
            .changes
            .iter()
            .filter_map(|c| c.value.as_ref().map(Vec::len))
            .max()
            .unwrap_or(0);
        // Profile-1 framing + ordered pointer/key scratch, charged before the
        // encoder allocates. Payload copies are already retained by the request.
        let mut encoded = sum(
            b"bimv/local-draft-request/v1\0".len() + 16 + 16 + 8 + 1 + 8 + 8,
            sum(request.branch.len(), request.message.len())?,
        )?;
        if request.expected_head.is_some() {
            encoded = sum(encoded, 32)?;
        }
        for change in &request.changes {
            encoded = sum(encoded, 18 + if change.expected.is_some() { 32 } else { 0 })?;
            if let Some(value) = &change.value {
                encoded = sum(encoded, sum(8, value.len())?)?;
            }
        }
        let charge = amount(sum(
            sum(encoded, if guarded.is_some() { 256 } else { 0 })?,
            request
                .changes
                .len()
                .checked_mul(size_of::<ElementId>() + size_of::<&Change>())
                .ok_or(Error::Limit("rebase request allocation"))?,
        )?)?;
        self.budget.borrow_mut().reserve_scratch(charge)?;
        let limits = crate::Limits {
            max_changes: request.changes.len(),
            max_value_bytes: maximum,
            max_commit_bytes: total,
            max_message_bytes: 4096,
        };
        let fingerprint = if let Some(context) = guarded {
            crate::rebase_guarded::guarded_request_commitment(context, request, limits)?
        } else {
            let bytes = crate::draft::request_bytes(self.project, request, limits)?;
            ContentId::hash(&bytes)
        };
        self.budget.borrow_mut().release_scratch(charge)?;
        Ok(fingerprint)
    }
    fn template_allowance(&mut self, plan: &RebasePlan, payload: usize) -> Result<u64> {
        // Temporary key universe, values, and one potential blob-hash preimage.
        // Conservative reservation includes two payload-sized encoded buffers.
        let keys = (3 + 2 * plan.sources.len())
            .checked_mul(size_of::<ElementId>())
            .ok_or(Error::Limit("rebase keys"))?;
        let bytes = sum(
            sum(
                keys,
                payload
                    .checked_mul(2)
                    .ok_or(Error::Limit("rebase template"))?,
            )?,
            4096,
        )?;
        let charge = amount(bytes)?;
        self.budget.borrow_mut().reserve_scratch(charge)?;
        Ok(charge)
    }
    fn verify_sources(&mut self, plan: &RebasePlan) -> Result<()> {
        plan.validate()?;
        if plan.project != self.project {
            return Err(invalid("foreign rebase source plan"));
        }
        // The excluded boundary may itself be a merge. It must nevertheless
        // exist in this project; its complete graph is checked separately.
        let (boundary, charge) = self.revision(plan.boundary)?;
        drop(boundary);
        self.budget.borrow_mut().release_scratch(charge)?;
        let mut predecessor = plan.boundary;
        for original in &plan.sources {
            let (revision, charge) = self.revision(*original)?;
            if revision.is_merge() || revision.first_parent() != Some(predecessor) {
                return Err(invalid(
                    "rebase source is not the exact selected linear interval",
                ));
            }
            drop(revision);
            self.budget.borrow_mut().release_scratch(charge)?;
            predecessor = *original;
        }
        Ok(())
    }
    fn original_delta(&mut self, plan: &RebasePlan, index: u32) -> Result<ContentId> {
        let original = plan.sources[index as usize];
        let parent = if index == 0 {
            plan.boundary
        } else {
            plan.sources[index as usize - 1]
        };
        let (before, bcharge) = self.revision(parent)?;
        let (after, acharge) = self.revision(original)?;
        let entries = self.delta(before.root(), after.root())?;
        let digest = rebase_data::original_delta_commitment(
            self.project,
            parent,
            original,
            &entries,
            entries.len(),
        )?;
        self.release_delta(entries)?;
        drop(before);
        drop(after);
        self.budget
            .borrow_mut()
            .release_scratch(bcharge + acharge)?;
        Ok(digest)
    }
    fn applied(&mut self, plan: &RebasePlan, mapping: &RebaseMapping) -> Result<()> {
        let MappingOutcome::Applied {
            result_revision,
            model_transaction,
            request_commitment,
        } = mapping.outcome
        else {
            return Ok(());
        };
        let (parent, pcharge) = self.revision(mapping.mapped_parent)?;
        let (result, rcharge) = self.revision(result_revision)?;
        let RevisionEnvelope::Linear(result) = result else {
            return Err(invalid("applied rebase result must be linear"));
        };
        if result.parent != Some(mapping.mapped_parent)
            || result.transaction != model_transaction
            || result.request != request_commitment
        {
            return Err(invalid("applied rebase model context mismatch"));
        }
        let entries = self.delta(parent.root(), result.root)?;
        if entries.is_empty() {
            return Err(invalid(
                "applied rebase requires an actual changed-only delta",
            ));
        }
        let mut changes = Vec::new();
        self.budget.borrow_mut().reserve_scratch(amount(
            entries
                .len()
                .checked_mul(size_of::<Change>())
                .ok_or(Error::Limit("rebase changes"))?,
        )?)?;
        changes
            .try_reserve_exact(entries.len())
            .map_err(|_| Error::Limit("rebase changes"))?;
        let mut payload = 0u64;
        for entry in &entries {
            let value = match entry.new {
                None => None,
                Some(id) => {
                    let bytes = self.blob(id, self.object_cap.saturating_sub(4))?;
                    payload = payload
                        .checked_add(amount(bytes.len())?)
                        .ok_or(Error::Limit("rebase values"))?;
                    Some(bytes)
                }
            };
            changes.push(Change {
                element: entry.element,
                expected: entry.old,
                value,
            });
        }
        let metadata_charge = amount(sum(
            sum(plan.candidate.len(), result.message.len())?,
            size_of::<CommitRequest>(),
        )?)?;
        self.budget.borrow_mut().reserve_scratch(metadata_charge)?;
        let request = CommitRequest {
            branch: plan.candidate.clone(),
            transaction: model_transaction,
            expected_head: Some(mapping.mapped_parent),
            changes,
            message: result.message.clone(),
        };
        if self.fingerprint(&request)? != request_commitment {
            return Err(invalid(
                "applied rebase request is not its complete changed-only delta",
            ));
        }
        drop(request);
        self.budget.borrow_mut().release_scratch(
            metadata_charge + payload + amount(entries.len() * size_of::<Change>())?,
        )?;
        self.release_delta(entries)?;
        drop(parent);
        drop(result);
        self.budget
            .borrow_mut()
            .release_scratch(pcharge + rcharge)?;
        Ok(())
    }
}
/// Only crate-private typed correspondence. This value is not ownership,
/// adapter validity, historical atomic origin or fresh publication permission.
pub(crate) struct CheckedRebaseWorkspace<'tx> {
    pub(crate) project: ProjectId,
    pub(crate) genesis: ContentId,
    pub(crate) checkpoint: ContentId,
    pub(crate) plan: RebasePlan,
    pub(crate) state: RebaseState,
    pub(crate) decisions: u64,
    pub(crate) mappings: u64,
    pub(crate) applied: u64,
    pub(crate) skipped: u64,
    retained_charge: u64,
    snapshot: &'tx redb::ReadTransaction,
    issuer: Weak<RefCell<Budget>>,
    mode: WorkspaceRequestMode,
}
impl CheckedRebaseWorkspace<'_> {
    pub(crate) fn roots(&self) -> [ContentId; 4] {
        [
            self.checkpoint,
            self.plan.original_tip,
            self.plan.onto_revision(),
            self.state.mapped_tip,
        ]
    }
}
#[derive(Clone, Copy)]
pub(crate) enum WorkspaceRequestMode {
    Legacy,
    GuardedPurpose,
}
impl WorkspaceRequestMode {
    fn context(
        self,
        purpose: RebasePurpose,
        plan: &RebasePlan,
        genesis: ContentId,
        predecessor: Option<ContentId>,
    ) -> Result<Option<GuardedRebaseContext>> {
        match self {
            Self::Legacy => Ok(None),
            Self::GuardedPurpose => Ok(Some(GuardedRebaseContext {
                purpose,
                project: plan.project,
                operation: plan.operation,
                plan: plan.id()?,
                genesis: if matches!(purpose, RebasePurpose::Start) {
                    None
                } else {
                    Some(genesis)
                },
                workspace_predecessor: predecessor,
            })),
        }
    }
}
/// One caller-owned immutable snapshot and one aggregate typed budget. No
/// helper opens a second native snapshot or accepts a public closure report.
pub(crate) struct RebaseAudit<'tx> {
    tx: &'tx redb::ReadTransaction,
    store: ReadStore,
    shared: bool,
}
impl<'tx> RebaseAudit<'tx> {
    pub(crate) fn new(
        tx: &'tx redb::ReadTransaction,
        project: ProjectId,
        limits: RebaseAuditLimits,
        object_cap: u64,
        start: Instant,
    ) -> Result<Self> {
        if tx
            .open_table(META)?
            .get("project")?
            .is_none_or(|row| row.value() != project.as_bytes())
        {
            return Err(invalid("rebase inspection project mismatch"));
        }
        let budget = Rc::new(RefCell::new(Budget::new_at(limits, start)));
        budget.borrow().remaining_duration()?;
        budget.borrow_mut().reserve_scratch(118)?;
        Ok(Self {
            tx,
            shared: false,
            store: ReadStore {
                objects: tx.open_table(OBJECTS)?,
                transactions: tx.open_table(TRANSACTIONS)?,
                project,
                limits,
                object_cap: usize::try_from(object_cap).unwrap_or(usize::MAX),
                budget,
            },
        })
    }
    /// Shares the exact writer counter set and original clock. No public report
    /// or caller-selected replacement allowance can authorize this context.
    pub(crate) fn with_writer_budget(
        tx: &'tx redb::ReadTransaction,
        project: ProjectId,
        object_cap: u64,
        writer: &crate::rebase_writer_limits::WriterBudget,
    ) -> Result<Self> {
        writer.checkpoint()?;
        if tx
            .open_table(META)?
            .get("project")?
            .is_none_or(|row| row.value() != project.as_bytes())
        {
            return Err(invalid("rebase inspection project mismatch"));
        }
        let objects = tx.open_table(OBJECTS)?;
        let transactions = tx.open_table(TRANSACTIONS)?;
        let budget = writer.shared_budget();
        budget.borrow_mut().reserve_scratch(118)?;
        Ok(Self {
            tx,
            shared: true,
            store: ReadStore {
                objects,
                transactions,
                project,
                limits: writer.typed_limits(),
                object_cap: usize::try_from(object_cap).unwrap_or(usize::MAX),
                budget,
            },
        })
    }
    /// Close a shared audit before the writer's final quota check. All checked
    /// workspace retention must first be released through release_workspace.
    pub(crate) fn finish_shared(self) -> Result<()> {
        if !self.shared || Rc::weak_count(&self.store.budget) != 0 {
            return Err(invalid(
                "shared audit still has checked workspace retention",
            ));
        }
        let ReadStore {
            objects,
            transactions,
            budget,
            ..
        } = self.store;
        drop(objects);
        drop(transactions);
        budget.borrow_mut().release_scratch(118)?;
        budget.borrow().remaining_duration()?;
        Ok(())
    }
    pub(crate) fn transaction(&self) -> &redb::ReadTransaction {
        self.tx
    }
    pub(crate) fn remaining_duration(&self) -> Result<std::time::Duration> {
        self.store.budget.borrow().remaining_duration()
    }
    pub(crate) fn charge_event(&mut self, bytes: u64) -> Result<()> {
        self.store.budget.borrow_mut().rows(1)?;
        self.store.budget.borrow_mut().immutable_bytes(bytes)
    }
    /// Locate the root of a legacy rebase workspace under the caller's audit budget.
    pub(crate) fn discover_workspace_genesis(
        &mut self,
        checkpoint: ContentId,
    ) -> Result<Option<ContentId>> {
        let mut current = checkpoint;
        let mut initial = true;
        loop {
            self.store.budget.borrow_mut().workspace_revision()?;
            let (revision, charge) = self.store.revision(current)?;
            if initial
                && tree::get(&mut self.store, revision.root(), rebase_data::plan_key())?.is_none()
            {
                self.release_scratch(charge)?;
                return Ok(None);
            }
            initial = false;
            let RevisionEnvelope::Linear(revision) = revision else {
                return Err(invalid("rebase workspace cannot hide merge parents"));
            };
            let parent = revision.parent;
            drop(revision);
            self.release_scratch(charge)?;
            let Some(parent) = parent else {
                return Ok(Some(current));
            };
            current = parent;
        }
    }

    /// A publication row selects a candidate event. The caller must verify the
    /// exact Published transition before returning either decoded value.
    pub(crate) fn publication_at(
        &mut self,
        genesis: ContentId,
        checkpoint: ContentId,
        profile: Profile,
        limits: MaintenanceLimits,
    ) -> Result<Option<(RebaseState, RefUpdateEvent)>> {
        let (revision, charge) = self.store.revision(checkpoint)?;
        let root = revision.root();
        let parent = revision.first_parent();
        let completion_transaction = revision.transaction();
        drop(revision);
        self.release_scratch(charge)?;
        if tree::get(&mut self.store, root, rebase_data::publication_key())?.is_none() {
            return Ok(None);
        }
        self.store.budget.borrow_mut().workspace_revision()?;
        let state_id = tree::get(&mut self.store, root, rebase_data::state_key())?
            .ok_or_else(|| invalid("rebase publication has no state"))?;
        let state = self.store.state(state_id)?;
        let RebasePhase::Published {
            event_transaction, ..
        } = state.phase
        else {
            return Err(invalid("rebase publication requires Published state"));
        };
        self.store.budget.borrow_mut().fetch()?;
        let events = self.tx.open_table(REF_EVENTS)?;
        let row = events
            .get(event_transaction.as_bytes().as_slice())?
            .ok_or_else(|| invalid("rebase publication has no retained reference event"))?;
        if 16 + row.value().len() as u64 > limits.max_bytes {
            return Err(Error::Limit("maintenance reference-event bytes"));
        }
        let (event, _) = crate::ref_verification::decode_retained_event(
            self,
            self.store.project,
            profile,
            event_transaction,
            row.value(),
            limits.max_object_bytes,
        )?;
        if event.request.plan_checkpoint != genesis
            || Some(event.request.mapping_checkpoint) != parent
            || event.request.completion_transaction != completion_transaction
        {
            return Err(invalid("rebase event does not match selected completion"));
        }
        Ok(Some((state, event)))
    }
    pub(crate) fn audit_workspace_at(
        &mut self,
        genesis: ContentId,
        checkpoint: ContentId,
        mode: WorkspaceRequestMode,
    ) -> Result<CheckedRebaseWorkspace<'tx>> {
        let project = self.store.project;
        let store = &mut self.store;
        let mut chain = Vec::new();
        let mut chain_charge = 0u64;
        let mut seen = BTreeSet::new();
        let mut next = checkpoint;
        loop {
            store.budget.borrow_mut().workspace_revision()?;
            store.budget.borrow_mut().reserve_scratch(32)?;
            if !seen.insert(next) {
                return Err(invalid("cyclic rebase workspace history"));
            }
            let (revision, charge) = store.revision(next)?;
            chain_charge = chain_charge
                .checked_add(charge)
                .and_then(|n| n.checked_add(32))
                .ok_or(Error::Limit("rebase chain scratch"))?;
            let RevisionEnvelope::Linear(revision) = revision else {
                return Err(invalid("rebase workspace cannot hide merge parents"));
            };
            let parent = revision.parent;
            chain
                .try_reserve(1)
                .map_err(|_| Error::Limit("rebase workspace allocation"))?;
            chain.push((next, revision));
            if next == genesis {
                if parent.is_some() {
                    return Err(invalid("rebase genesis must have no parent"));
                }
                break;
            }
            next =
                parent.ok_or_else(|| invalid("rebase checkpoint does not descend from genesis"))?;
        }
        chain.reverse();
        let initial = &chain[0].1;
        let plan_id = tree::get(store, initial.root, rebase_data::plan_key())?
            .ok_or_else(|| invalid("missing rebase PLAN"))?;
        let bytes = store.blob(plan_id, rebase_data::MAX_PLAN_BYTES)?;
        let plan_charge = amount(sum(bytes.len(), size_of::<RebasePlan>())?)?;
        store.budget.borrow_mut().reserve_scratch(plan_charge)?;
        let plan = RebasePlan::decode(&bytes)?;
        let plan_bytes_len = bytes.len();
        drop(bytes);
        store
            .budget
            .borrow_mut()
            .release_scratch(amount(plan_bytes_len)?)?;
        if plan.project != project {
            return Err(invalid("foreign rebase plan"));
        }
        let reservation = store.template_allowance(&plan, plan_bytes_len + 512)?;
        let begin = rebase_request::genesis_request(&plan, initial.transaction)?;
        let rows_charge = amount(2 * size_of::<OriginalDeltaEntry>())?;
        store.budget.borrow_mut().reserve_scratch(rows_charge)?;
        let mut rows = Vec::new();
        rows.try_reserve_exact(2)
            .map_err(|_| Error::Limit("rebase genesis rows"))?;
        tree::visit_in_order(store, initial.root, 2, |store, key, value| {
            store.budget.borrow_mut().rows(1)?;
            rows.push(OriginalDeltaEntry {
                element: key,
                old: None,
                new: Some(value),
            });
            Ok(())
        })?;
        let context = mode.context(RebasePurpose::Start, &plan, genesis, None)?;
        store.exact_request(initial, &begin, &rows, context.as_ref())?;
        drop(rows);
        drop(begin);
        store.budget.borrow_mut().release_scratch(rows_charge)?;
        store.budget.borrow_mut().release_scratch(reservation)?;
        let state_id = tree::get(store, initial.root, rebase_data::state_key())?
            .ok_or_else(|| invalid("missing rebase STATE"))?;
        let mut state = store.state(state_id)?;
        state.validate_for(&plan)?;
        store.verify_sources(&plan)?;
        let mut decision: Option<(ContentId, RebaseDecision)> = None;
        let mut old_delta = None;
        let mut decisions = 0;
        let mut mappings = 0;
        let mut applied = 0;
        let mut skipped = 0;
        for pair in chain.windows(2) {
            if !matches!(state.phase, RebasePhase::Active | RebasePhase::Ready) {
                return Err(invalid("rebase terminal history cannot be extended"));
            }
            let (previous_id, previous) = &pair[0];
            let (_, current) = &pair[1];
            let actual = store.delta(previous.root, current.root)?;
            // Ready may have next_index==4096; inspect cancellation before
            // deriving an indexed decision/mapping key beyond that profile.
            if actual.len() == 1 && actual[0].element == rebase_data::state_key() {
                if !matches!(mode, WorkspaceRequestMode::GuardedPurpose) {
                    return Err(invalid("legacy rebase history cannot certify cancellation"));
                }
                let reservation = store.template_allowance(&plan, 512)?;
                let request = rebase_request::cancellation_request(
                    &plan,
                    &state,
                    *previous_id,
                    current.transaction,
                )?;
                let context = mode.context(
                    RebasePurpose::CancelCompletion,
                    &plan,
                    genesis,
                    Some(*previous_id),
                )?;
                store.exact_request(current, &request, &actual, context.as_ref())?;
                state.phase = RebasePhase::Cancelled { reason: 0 };
                drop(request);
                store.budget.borrow_mut().release_scratch(reservation)?;
                store.release_delta(actual)?;
                continue;
            }
            if !matches!(state.phase, RebasePhase::Active) {
                return Err(invalid(
                    "Ready rebase history accepts only exact cancellation",
                ));
            }
            let decision_key = rebase_data::decision_key(state.next_index)?;
            let mapping_key = rebase_data::mapping_key(state.next_index)?;
            if actual.len() == 1 && actual[0].element == decision_key {
                let blob = actual[0]
                    .new
                    .ok_or_else(|| invalid("rebase decision cannot be deleted"))?;
                let replacement = store.decision(blob)?;
                let expected_delta = match old_delta {
                    Some(id) => id,
                    None => {
                        let id = store.original_delta(&plan, state.next_index)?;
                        old_delta = Some(id);
                        id
                    }
                };
                if replacement.context.old_delta_commitment != expected_delta {
                    return Err(invalid("rebase decision omits or changes original delta"));
                }
                let reservation = store.template_allowance(
                    &plan,
                    replacement.payload.len()
                        + 304
                        + decision
                            .as_ref()
                            .map_or(0, |(_, old)| old.payload.len() + 304),
                )?;
                let input = decision
                    .as_ref()
                    .map(|(predecessor, decision)| DecisionPreimage {
                        predecessor: *predecessor,
                        decision,
                    });
                let request = rebase_request::decision_update_request(
                    &plan,
                    &state,
                    *previous_id,
                    input,
                    &replacement,
                    current.transaction,
                )?;
                let context =
                    mode.context(RebasePurpose::Decision, &plan, genesis, Some(*previous_id))?;
                store.exact_request(current, &request, &actual, context.as_ref())?;
                drop(request);
                store.budget.borrow_mut().release_scratch(reservation)?;
                if let Some((_, old)) = decision.take() {
                    store.release_decision(old)?;
                }
                decision = Some((*previous_id, replacement));
                decisions += 1;
            } else if actual.len() == 2
                && actual.iter().any(|row| row.element == mapping_key)
                && actual
                    .iter()
                    .any(|row| row.element == rebase_data::state_key())
            {
                let (introduced, decision) = decision
                    .take()
                    .ok_or_else(|| invalid("rebase mapping has no current decision"))?;
                let id = actual
                    .iter()
                    .find(|row| row.element == mapping_key)
                    .and_then(|row| row.new)
                    .ok_or_else(|| invalid("rebase mapping cannot be deleted"))?;
                let mapping = store.mapping(id)?;
                let reservation =
                    store.template_allowance(&plan, decision.payload.len() + 304 + 512)?;
                let request = rebase_request::mapping_completion_request(
                    &plan,
                    &state,
                    *previous_id,
                    DecisionPreimage {
                        predecessor: introduced,
                        decision: &decision,
                    },
                    &mapping,
                    current.transaction,
                )?;
                let purpose = match mapping.outcome {
                    MappingOutcome::Applied { .. } => RebasePurpose::AppliedCompletion,
                    MappingOutcome::Skipped { .. } => RebasePurpose::SkippedCompletion,
                };
                let context = mode.context(purpose, &plan, genesis, Some(*previous_id))?;
                store.exact_request(current, &request, &actual, context.as_ref())?;
                drop(request);
                store.budget.borrow_mut().release_scratch(reservation)?;
                store.applied(&plan, &mapping)?;
                state = mapping.next_state(&plan, &state)?;
                match mapping.outcome {
                    MappingOutcome::Applied { .. } => applied += 1,
                    MappingOutcome::Skipped { .. } => skipped += 1,
                };
                store.release_decision(decision)?;
                old_delta = None;
                mappings += 1;
            } else {
                return Err(invalid(
                    "unrecognized or hidden rebase workspace transition",
                ));
            }
            store.release_delta(actual)?;
        }
        if let Some((_, decision)) = decision {
            store.release_decision(decision)?;
        }
        drop(chain);
        drop(seen);
        store.budget.borrow_mut().release_scratch(chain_charge)?;
        Ok(CheckedRebaseWorkspace {
            project,
            genesis,
            checkpoint,
            plan,
            state,
            decisions,
            mappings,
            applied,
            skipped,
            retained_charge: plan_charge,
            snapshot: self.tx,
            issuer: Rc::downgrade(&store.budget),
            mode,
        })
    }
    fn check_workspace(&self, checked: &CheckedRebaseWorkspace<'_>) -> Result<()> {
        if !std::ptr::eq(checked.snapshot, self.tx)
            || checked.project != self.store.project
            || !Weak::ptr_eq(&checked.issuer, &Rc::downgrade(&self.store.budget))
        {
            return Err(invalid(
                "checked rebase workspace belongs to another audit/snapshot/project",
            ));
        }
        Ok(())
    }
    /// Direct source-interval facts share this caller's fetch/byte/edge clock.
    /// The excluded boundary may be a merge; complete closure is separate.
    pub(crate) fn verify_sources_at(&mut self, plan: &RebasePlan) -> Result<()> {
        self.store.verify_sources(plan)
    }
    fn check_guarded_workspace(&self, checked: &CheckedRebaseWorkspace<'_>) -> Result<()> {
        self.check_workspace(checked)?;
        if !matches!(checked.mode, WorkspaceRequestMode::GuardedPurpose) {
            return Err(invalid(
                "native rebase preparation requires a guarded-purpose workspace audit",
            ));
        }
        Ok(())
    }
    pub(crate) fn original_delta_at(
        &mut self,
        checked: &CheckedRebaseWorkspace<'_>,
    ) -> Result<ContentId> {
        self.check_guarded_workspace(checked)?;
        if !matches!(checked.state.phase, RebasePhase::Active) {
            return Err(invalid("original delta requires an Active rebase step"));
        }
        self.store
            .original_delta(&checked.plan, checked.state.next_index)
    }
    /// The returned decision stays charged until audit completion; callers may
    /// retain it only after completing their same-snapshot selected closure.
    pub(crate) fn current_decision_at(
        &mut self,
        checked: &CheckedRebaseWorkspace<'_>,
    ) -> Result<Option<RebaseDecision>> {
        self.check_guarded_workspace(checked)?;
        if !matches!(checked.state.phase, RebasePhase::Active) {
            return Err(invalid("current decision requires an Active rebase step"));
        }
        let (revision, charge) = self.store.revision(checked.checkpoint)?;
        let id = tree::get(
            &mut self.store,
            revision.root(),
            rebase_data::decision_key(checked.state.next_index)?,
        )?;
        drop(revision);
        self.store.budget.borrow_mut().release_scratch(charge)?;
        id.map(|id| self.store.decision(id)).transpose()
    }
    /// Verify a present revision against this snapshot, including its ordinary
    /// transaction link. A caller-owned full generic proof supplies descendants.
    pub(crate) fn require_revision(&mut self, id: ContentId) -> Result<()> {
        let (revision, charge) = self.store.revision(id)?;
        drop(revision);
        self.store.budget.borrow_mut().release_scratch(charge)
    }
    pub(crate) fn reserve_scratch(&mut self, bytes: u64) -> Result<()> {
        self.store.budget.borrow_mut().reserve_scratch(bytes)
    }
    pub(crate) fn release_scratch(&mut self, bytes: u64) -> Result<()> {
        self.store.budget.borrow_mut().release_scratch(bytes)
    }
    /// Exact purpose-aware Published completion, never arbitrary terminal edits.
    /// The checked Ready history and every lookup share the same read context.
    pub(crate) fn verify_published_at(
        &mut self,
        event: &crate::ref_event::RefUpdateEvent,
        checked: &CheckedRebaseWorkspace<'_>,
        completion: ContentId,
    ) -> Result<()> {
        self.check_workspace(checked)?;
        if !matches!(checked.mode, WorkspaceRequestMode::GuardedPurpose) {
            return Err(invalid(
                "reference publication requires a guarded-purpose workspace audit",
            ));
        }
        if !matches!(checked.state.phase, RebasePhase::Ready) {
            return Err(invalid(
                "reference publication requires an audited Ready checkpoint",
            ));
        }
        let reservation = self.store.template_allowance(&checked.plan, 1024)?;
        let request = rebase_data::publication_completion_request(
            &checked.plan,
            checked.genesis,
            &checked.state,
            checked.checkpoint,
            event,
        )?;
        let (before, bcharge) = self.store.revision(checked.checkpoint)?;
        let (after, acharge) = self.store.revision(completion)?;
        let RevisionEnvelope::Linear(after) = after else {
            return Err(invalid(
                "reference completion cannot hide additional parents",
            ));
        };
        let actual = self.store.delta(before.root(), after.root)?;
        let context = WorkspaceRequestMode::GuardedPurpose.context(
            RebasePurpose::PublishCompletion,
            &checked.plan,
            checked.genesis,
            Some(checked.checkpoint),
        )?;
        self.store
            .exact_request(&after, &request, &actual, context.as_ref())?;
        drop(request);
        self.store
            .budget
            .borrow_mut()
            .release_scratch(reservation)?;
        self.store.release_delta(actual)?;
        drop(before);
        drop(after);
        self.store
            .budget
            .borrow_mut()
            .release_scratch(bcharge + acharge)
    }
    pub(crate) fn release_workspace(&mut self, checked: CheckedRebaseWorkspace<'tx>) -> Result<()> {
        self.check_workspace(&checked)?;
        let charge = checked.retained_charge;
        drop(checked);
        self.store.budget.borrow_mut().release_scratch(charge)
    }
    pub(crate) fn finish(self) -> Result<RebaseAuditReport> {
        if self.shared {
            return Err(invalid("shared audit requires finish_shared"));
        }
        Rc::try_unwrap(self.store.budget)
            .map_err(|_| invalid("unexpected retained audit budget owner"))?
            .into_inner()
            .finish()
    }
}
impl Repository {
    /// Inspect retained Active/Ready data correspondence in one healthy pinned
    /// local-Draft DAG snapshot. Legacy request identity and public scope remain
    /// unchanged; no reference writer or private native proof is enabled.
    pub fn inspect_rebase_workspace(
        &self,
        genesis: ContentId,
        checkpoint: ContentId,
        limits: RebaseAuditLimits,
        mut closure_limits: MaintenanceLimits,
    ) -> Result<RebaseWorkspaceInspection> {
        let start = Instant::now();
        let tx = self.db.begin_read()?;
        let profile = crate::schema::read_profile(&tx)?;
        if profile.base() != crate::schema::Profile::Draft || !profile.has_dag() {
            return Err(Error::Invalid(
                "rebase inspection requires operational local DAG storage".into(),
            ));
        }
        let mut audit = RebaseAudit::new(
            &tx,
            self.project,
            limits,
            closure_limits.max_object_bytes,
            start,
        )?;
        let checked =
            audit.audit_workspace_at(genesis, checkpoint, WorkspaceRequestMode::Legacy)?;
        let mut roots = checked.roots();
        roots.sort_unstable();
        let mut count = 0;
        for i in 0..roots.len() {
            if i == 0 || roots[i] != roots[i - 1] {
                roots[count] = roots[i];
                count += 1;
            }
        }
        closure_limits.max_duration = closure_limits.max_duration.min(audit.remaining_duration()?);
        let selected_closure = crate::verification::verify_selected_revisions(
            &tx,
            self.project,
            &roots[..count],
            closure_limits,
            Instant::now(),
        )?;
        let work = audit.finish()?;
        Ok(RebaseWorkspaceInspection {
            project: checked.project,
            genesis: checked.genesis,
            checkpoint: checked.checkpoint,
            plan: checked.plan,
            state: checked.state,
            decisions: checked.decisions,
            mappings: checked.mappings,
            applied: checked.applied,
            skipped: checked.skipped,
            work,
            selected_closure,
        })
    }
}

#[cfg(test)]
#[path = "rebase_verification_tests.rs"]
mod tests;
