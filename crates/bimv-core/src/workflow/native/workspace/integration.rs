// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Commit an integration result and its exact terminal workspace together.

use super::*;
use crate::{
    MergeParentLimits,
    adapter::session::{RevisionSlot, followup},
    merge_commit::{self, ModelRequest},
    workflow::{IntegrationCompletion, IntegrationPhase, ModelCommit, encode},
};
use std::mem::size_of;

#[path = "integration_retained.rs"]
mod retained;

pub(super) const COMPLETION_MESSAGE: &str = "Finalize workflow integration";
const STATE_KEY: &[u8] = b"state";

#[derive(Clone, Copy, Debug, Default)]
pub struct WorkflowIntegrationLimits {
    /// Bounds workspace reconstruction, publication and retained replay.
    pub history: MaintenanceLimits,
    /// Bounds complete parent verification before fresh publication.
    pub parents: MergeParentLimits,
}

#[derive(Debug)]
pub struct WorkflowIntegrationReceipt {
    pub model: Receipt,
    pub workspace: Receipt,
}

impl WorkflowIntegrationReceipt {
    pub fn semantically_validated(&self) -> bool {
        false
    }
}

struct Pending {
    completion: Completion,
    capabilities: LocalDraftCapabilities,
    predecessor_root: Option<ContentId>,
    guards: Vec<RefGuard>,
}

enum Publication {
    Retained(WorkflowIntegrationReceipt),
    Fresh(Pending),
}

struct Completion {
    request: CommitRequest,
    slot: RevisionSlot,
    context: ContentId,
    genesis: ContentId,
    charge: u64,
}

impl Completion {
    fn prepare(
        store: &Store<'_>,
        audit: &Audit<'_>,
        transaction: TransactionId,
        model: ModelCommit,
        choices: ContentId,
        cx: &mut OperationContext<'_>,
    ) -> Result<Self> {
        let State::Integration(active) = audit.inspection.state else {
            return Err(invalid("workflow completion requires an integration"));
        };
        if transaction == model.transaction {
            return Err(Error::TransactionReused);
        }
        let state = audit.plan.finalize_integration(
            active,
            IntegrationCompletion {
                workspace_predecessor: audit.inspection.at.checkpoint,
                choices,
                model: ModelCommit {
                    revision: ContentId::from_bytes([0; 32]),
                    ..model
                },
            },
        )?;
        let key = genesis::workspace_key(STATE_KEY);
        let old = store
            .lookup(audit.root, key)?
            .ok_or_else(|| corrupt("missing workflow state preimage"))?;
        let value = encode(Record::State(State::Integration(state)), cx)?;
        if (value.len() as u64) + 4 > store.limits.max_object_bytes {
            return Err(Error::Limit("workflow completion value bytes"));
        }
        let slot = RevisionSlot {
            change_index: 0,
            byte_offset: value.len() - 32,
        };
        let request = CommitRequest {
            branch: workspace(audit.plan).into(),
            transaction,
            expected_head: Some(audit.inspection.at.checkpoint),
            message: COMPLETION_MESSAGE.into(),
            changes: vec![Change {
                element: key,
                expected: Some(old),
                value: Some(value),
            }],
        };
        slot.check(&request)?;
        let limits = store.draft_limits;
        let (owned, _) = followup::request_size(&request, limits)?;
        let scratch = request_encoder_scratch(&request, limits)?;
        let charge = (owned as u64)
            .checked_add(scratch)
            .and_then(|n| n.checked_add((size_of::<Pending>() + 512) as u64))
            .ok_or(Error::Limit("workflow completion staging"))?;
        store.budget.reserve(charge)?;
        cx.charge_work(scratch as usize)?;
        Ok(Self {
            request,
            slot,
            context: audit.inspection.context,
            genesis: audit.inspection.at.genesis,
            charge,
        })
    }

    fn bind(
        &mut self,
        project: crate::ProjectId,
        limits: crate::Limits,
        revision: ContentId,
    ) -> Result<ContentId> {
        self.slot.stamp_binary(&mut self.request, revision);
        let bytes = crate::draft::request_bytes(project, &self.request, limits)?;
        Ok(guarded_fingerprint(
            2,
            Kind::Integration,
            self.context,
            self.genesis,
            &bytes,
        ))
    }

    fn release(self, budget: &WriterBudget) -> Result<()> {
        let charge = self.charge;
        drop(self);
        budget.release(charge)
    }
}

impl Repository {
    pub(crate) fn complete_workflow_integration(
        &self,
        prepared: &PreparedWorkflowCandidate,
        transaction: TransactionId,
        capabilities: LocalDraftCapabilities,
        current: ContentId,
        limits: WorkflowIntegrationLimits,
        cx: &mut OperationContext<'_>,
    ) -> Result<WorkflowIntegrationReceipt> {
        self.complete_workflow_integration_observed(
            prepared,
            transaction,
            (capabilities, current),
            limits,
            cx,
            || Ok(()),
        )
    }

    pub(in crate::workflow::native) fn complete_workflow_integration_observed(
        &self,
        prepared: &PreparedWorkflowCandidate,
        transaction: TransactionId,
        (capabilities, current): (LocalDraftCapabilities, ContentId),
        limits: WorkflowIntegrationLimits,
        cx: &mut OperationContext<'_>,
        before_writer: impl FnOnce() -> Result<()>,
    ) -> Result<WorkflowIntegrationReceipt> {
        let selected = prepared.workspace();
        let Step::Integration(endpoints) = selected.step else {
            return Err(invalid("prepared candidate belongs to a replay"));
        };
        let candidate = prepared.model_candidate();
        let model = ModelRequest::from(candidate.workflow_model_request());
        if model.transaction == transaction {
            return Err(Error::TransactionReused);
        }
        let additional = [endpoints.theirs];
        let budget = WriterBudget::new(limits.history, Instant::now())?;
        let fingerprint = model_fingerprint(self, model, &additional, limits.history, &budget, cx)?;
        let publication = self.audit_workspace(
            selected.at,
            limits.history,
            cx,
            &budget,
            |store, audit, cx| {
                capabilities.check(audit.capabilities.project, audit.capabilities.profile)?;
                ensure_active(audit.inspection.state)?;
                if audit.inspection != selected
                    || candidate.context().declaration != audit.plan.context().declaration
                    || candidate.context().project != self.project()
                {
                    return Err(invalid(
                        "workflow candidate does not match the audited checkpoint",
                    ));
                }
                let (branch, [base, ours, theirs]) =
                    model_endpoints(audit.plan, audit.inspection.step)?;
                if model.branch != branch
                    || model.expected_head != Some(ours)
                    || candidate.context().base != base
                    || candidate.context().theirs != theirs
                {
                    return Err(invalid(
                        "workflow candidate does not match the selected integration endpoints",
                    ));
                }
                let mut completion = Completion::prepare(
                    store,
                    &audit,
                    transaction,
                    ModelCommit {
                        transaction: model.transaction,
                        request: fingerprint,
                        revision: endpoints.ours,
                    },
                    prepared.choice_digest(),
                    cx,
                )?;
                followup::check_pair_parts(
                    model.branch,
                    model.transaction,
                    model.changes,
                    &completion.request,
                    self.draft_limits(),
                )?;
                let pending = retained_pair_at(
                    self.project(),
                    store.read,
                    capabilities.profile,
                    model.transaction,
                    transaction,
                    &budget,
                )?;
                if let Some(pair) = pending {
                    let receipt = verify_pair(
                        self,
                        store.read,
                        &mut completion,
                        PairModel {
                            request: model,
                            fingerprint,
                            additional: &additional,
                        },
                        audit.root,
                        pair,
                        (limits.history, &budget),
                    )?;
                    completion.release(&budget)?;
                    return Ok(Publication::Retained(receipt));
                }
                if current != endpoints.ours {
                    return Err(Error::HeadChanged);
                }
                budget.reserve(GUARD_SCRATCH)?;
                let guards = active_guards(audit.plan, audit.inspection);
                budget.rows(guards.len() as u64)?;
                check_ref_table(&store.read.open_table(REFS)?, &guards)?;
                Ok(Publication::Fresh(Pending {
                    completion,
                    capabilities,
                    predecessor_root: audit.root,
                    guards,
                }))
            },
        )?;

        let mut pending = match publication {
            Publication::Retained(receipt) => {
                budget.finish()?;
                return Ok(receipt);
            }
            Publication::Fresh(pending) => pending,
        };
        let mut parents = limits.parents;
        let available = budget
            .typed_limits()
            .max_duration
            .checked_sub(budget.started().elapsed())
            .filter(|remaining| !remaining.is_zero())
            .ok_or(Error::Limit("workflow integration duration"))?
            .min(cx.remaining_duration()?);
        parents.graph.max_duration = parents.graph.max_duration.min(available);
        parents.closure.max_duration = parents.closure.max_duration.min(available);
        let parents = self.prepare_merge_parents_capabilities(
            endpoints.ours,
            &additional,
            parents,
            capabilities,
        )?;
        cx.check()?;
        budget.checkpoint()?;
        before_writer()?;
        let mut write = self.db.begin_write()?;
        write.set_durability(Durability::Immediate)?;
        write.set_two_phase_commit(true);
        let profile = genesis::check_writer(self, &write, pending.capabilities)?;
        crate::ref_namespace::ensure_model_write(&write, profile, model.transaction)?;
        crate::ref_namespace::ensure_model_write(&write, profile, transaction)?;
        if let Some(pair) = pair_rows(
            &write.open_table(TRANSACTIONS)?,
            model.transaction,
            transaction,
            &budget,
        )? {
            let read = self.db.begin_read()?;
            let checked = retained_pair_at(
                self.project(),
                &read,
                profile,
                model.transaction,
                transaction,
                &budget,
            )?;
            if checked != Some(pair) {
                return Err(corrupt("workflow retained pair changed in writer"));
            }
            let receipt = verify_pair(
                self,
                &read,
                &mut pending.completion,
                PairModel {
                    request: model,
                    fingerprint,
                    additional: &additional,
                },
                pending.predecessor_root,
                pair,
                (limits.history, &budget),
            )?;
            pending.release(&budget)?;
            budget.finish()?;
            return Ok(receipt);
        }

        self.check_merge_parents_at(&write, endpoints.ours, &additional, &parents)?;
        budget.rows(pending.guards.len() as u64)?;
        check_guards(&write, &pending.guards)?;
        let mut shape = tree::EditBudget::default();
        let model = self.merge_in_transaction_budgeted(
            &write,
            model,
            fingerprint,
            parents.parents(),
            &mut shape,
            &budget,
        )?;
        if model.replayed {
            return Err(corrupt(
                "workflow integration model receipt changed in writer",
            ));
        }
        let fp = pending
            .completion
            .bind(self.project(), self.draft_limits(), model.revision)?;
        let workspace = stage_workspace(
            self,
            &write,
            &pending.completion.request,
            fp,
            &budget,
            &mut shape,
        )?;
        if workspace.replayed {
            return Err(corrupt(
                "workflow integration completion receipt changed in writer",
            ));
        }
        pending.release(&budget)?;
        budget.finish()?;
        write.commit()?;
        Ok(WorkflowIntegrationReceipt { model, workspace })
    }
}

impl Pending {
    fn release(self, budget: &WriterBudget) -> Result<()> {
        let Self {
            completion, guards, ..
        } = self;
        drop(guards);
        budget.release(GUARD_SCRATCH)?;
        completion.release(budget)
    }
}

fn model_fingerprint(
    repository: &Repository,
    model: ModelRequest<'_>,
    additional: &[ContentId],
    limits: MaintenanceLimits,
    budget: &WriterBudget,
    cx: &mut OperationContext<'_>,
) -> Result<ContentId> {
    let mut bytes = 512usize
        .checked_add(model.branch.len())
        .and_then(|n| n.checked_add(model.message.len()))
        .ok_or(Error::Limit("workflow model request bytes"))?;
    for change in model.changes {
        cx.check()?;
        let value = change.value.as_ref().map_or(0, Vec::len);
        if (value as u64) + 4 > limits.max_object_bytes {
            return Err(Error::Limit("workflow model value bytes"));
        }
        bytes = bytes
            .checked_add(64)
            .and_then(|n| n.checked_add(value))
            .ok_or(Error::Limit("workflow model request bytes"))?;
    }
    let charge = bytes
        .checked_mul(3)
        .ok_or(Error::Limit("workflow model request staging"))?;
    budget.reserve(charge as u64)?;
    cx.charge_work(bytes)?;
    let encoded = merge_commit::request_bytes_parts(
        repository.project(),
        model,
        additional,
        repository.draft_limits(),
    )?;
    let fingerprint = ContentId::hash(&encoded);
    drop(encoded);
    budget.release(charge as u64)?;
    cx.check()?;
    Ok(fingerprint)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PairRows {
    model: (ContentId, ContentId),
    workspace: (ContentId, ContentId),
}

fn pair_rows(
    table: &impl ReadableTable<&'static [u8], &'static [u8]>,
    model: TransactionId,
    workspace: TransactionId,
    budget: &WriterBudget,
) -> Result<Option<PairRows>> {
    match (
        genesis::read_receipt(table, model, budget)?,
        genesis::read_receipt(table, workspace, budget)?,
    ) {
        (None, None) => Ok(None),
        (Some(model), Some(workspace)) => Ok(Some(PairRows { model, workspace })),
        _ => Err(Error::TransactionReused),
    }
}

fn retained_pair_at(
    project: crate::ProjectId,
    read: &ReadTransaction,
    profile: Profile,
    model: TransactionId,
    workspace: TransactionId,
    budget: &WriterBudget,
) -> Result<Option<PairRows>> {
    let actual = schema::read_profile(read)?;
    LocalDraftCapabilities { project, profile }.check(project, actual)?;
    if read
        .open_table(META)?
        .get("project")?
        .is_none_or(|row| row.value() != project.as_bytes())
    {
        return Err(corrupt("workflow retained integration project mismatch"));
    }
    crate::ref_namespace::ensure_model_read(read, profile, model)?;
    crate::ref_namespace::ensure_model_read(read, profile, workspace)?;
    pair_rows(&read.open_table(TRANSACTIONS)?, model, workspace, budget)
}

struct PairModel<'a> {
    request: ModelRequest<'a>,
    fingerprint: ContentId,
    additional: &'a [ContentId],
}

fn verify_pair(
    repository: &Repository,
    read: &ReadTransaction,
    completion: &mut Completion,
    model: PairModel<'_>,
    predecessor_root: Option<ContentId>,
    pair: PairRows,
    bounds: (MaintenanceLimits, &WriterBudget),
) -> Result<WorkflowIntegrationReceipt> {
    let (limits, budget) = bounds;
    let (actual, model_id) = pair.model;
    let (workspace_fp, workspace_id) = pair.workspace;
    if actual != model.fingerprint
        || workspace_fp
            != completion.bind(repository.project(), repository.draft_limits(), model_id)?
    {
        return Err(Error::TransactionReused);
    }
    repository.verify_model_revision_at(
        read,
        model_id,
        model.request,
        model.fingerprint,
        Some(model.additional),
        crate::draft_replay::DraftProof::Writer(budget, limits.max_object_bytes),
    )?;
    let objects = read.open_table(OBJECTS)?;
    let workspace = verify_workspace_receipt(
        repository.project(),
        objects,
        workspace_id,
        predecessor_root,
        (&completion.request, workspace_fp),
        bounds,
        1,
    )?;
    Ok(WorkflowIntegrationReceipt {
        model: replayed_receipt(model_id),
        workspace,
    })
}

pub(super) fn audit_completion(
    store: &Store<'_>,
    audit: &mut Audit<'_>,
    at: WorkspaceAt,
    revision: &Revision,
    cx: &mut OperationContext<'_>,
) -> Result<()> {
    store.budget.workspace_revision()?;
    store.budget.model_edges(1)?;
    let state = store.required_value(
        revision.root,
        genesis::workspace_key(STATE_KEY),
        cx.remaining_input_bytes(),
    )?;
    let Record::State(State::Integration(finalized)) = decode(&state.value()[4..], cx)? else {
        return Err(corrupt("workflow completion state has another kind"));
    };
    let IntegrationPhase::Finalized(fields) = finalized.phase else {
        return Err(corrupt("workflow completion state is not finalized"));
    };
    if fields.workspace_predecessor != audit.inspection.at.checkpoint {
        return Err(corrupt("workflow completion predecessor differs"));
    }
    let choices = audited_choices_digest(store, audit, cx)?;
    if choices != fields.choices {
        return Err(corrupt("workflow completion choice digest differs"));
    }
    let mut completion = Completion::prepare(
        store,
        audit,
        revision.transaction,
        fields.model,
        choices,
        cx,
    )?;
    let fp = completion.bind(store.project, store.draft_limits, fields.model.revision)?;
    if completion.request.changes[0].value.as_deref() != Some(&state.value()[4..]) {
        return Err(corrupt("workflow completion state bytes differ"));
    }
    let pair = retained_pair_at(
        store.project,
        store.read,
        audit.capabilities.profile,
        fields.model.transaction,
        revision.transaction,
        store.budget,
    )?
    .ok_or_else(|| corrupt("workflow completion is missing its retained pair"))?;
    if pair.model != (fields.model.request, fields.model.revision)
        || pair.workspace != (fp, at.checkpoint)
    {
        return Err(corrupt("workflow completion pair differs"));
    }
    let Step::Integration(endpoints) = audit.inspection.step else {
        return Err(corrupt("workflow completion has replay endpoints"));
    };
    let scratch = (2 * MAX_REVISION_BYTES) as u64;
    store.budget.reserve(scratch)?;
    store.budget.fetch(0)?;
    let model = revision_bytes_preflight(
        &store.objects,
        fields.model.revision,
        true,
        MAX_REVISION_BYTES
            .min(usize::try_from(store.limits.max_object_bytes).unwrap_or(usize::MAX)),
        |bytes| store.budget.immutable_bytes(bytes as u64),
    )?;
    let model = RevisionEnvelope::decode(&model)?;
    if model.project() != store.project
        || model.transaction() != fields.model.transaction
        || model.request() != fields.model.request
        || model.first_parent() != Some(endpoints.ours)
        || model.additional_parents() != [endpoints.theirs]
    {
        return Err(corrupt(
            "workflow completion model parents or receipt differ",
        ));
    }
    if let Some(root) = model.root() {
        let node = store.object(root, tree::MAX_NODE_BYTES)?;
        tree::Node::decode(node.value())?;
    }
    drop(model);
    store.budget.release(scratch)?;
    check_workspace_revision(revision, &completion.request, fp)?;
    verify_workspace_update(
        store.read.open_table(OBJECTS)?,
        audit.root,
        revision.root,
        &completion.request,
        store.budget,
        1,
    )?;
    completion.release(store.budget)?;
    audit.inspection.at = at;
    audit.inspection.state = State::Integration(finalized);
    audit.root = revision.root;
    Ok(())
}

struct WorkspaceNodes<'a, 'tx>(&'a Store<'tx>);
impl tree::Objects for WorkspaceNodes<'_, '_> {
    fn get(&mut self, id: ContentId) -> Result<Vec<u8>> {
        Ok(self.0.object(id, tree::MAX_NODE_BYTES)?.value().to_vec())
    }
    fn put(&mut self, _: &[u8]) -> Result<ContentId> {
        Err(corrupt("unexpected workspace digest write"))
    }
}

fn audited_choices_digest(
    store: &Store<'_>,
    audit: &Audit<'_>,
    cx: &mut OperationContext<'_>,
) -> Result<ContentId> {
    let count = usize::try_from(audit.inspection.choices)
        .map_err(|_| Error::Limit("workflow retained choices"))?;
    let initial = cx.work().staging_bytes;
    let result = (|| {
        let metadata = count
            .checked_mul(
                size_of::<(ElementId, AccessGuard<'_, &'static [u8]>)>()
                    + size_of::<(RecordChoice<'_>, &[u8])>(),
            )
            .ok_or(Error::Limit("workflow retained choice staging"))?;
        cx.reserve_staging(metadata)?;
        let mut values = Vec::new();
        values
            .try_reserve_exact(count)
            .map_err(|_| Error::Limit("workflow retained choice staging"))?;
        let reserved = [b"context".as_slice(), b"inputs", b"state"].map(genesis::workspace_key);
        let mut input = 0usize;
        tree::visit_in_order(
            &mut WorkspaceNodes(store),
            audit.root,
            count
                .checked_add(3)
                .ok_or(Error::Limit("workflow retained choices"))?,
            |_, key, blob| {
                cx.check()?;
                store.budget.rows(1)?;
                if !reserved.contains(&key) {
                    if values.len() >= count {
                        return Err(corrupt("workflow retained choice count differs"));
                    }
                    let cap = cx
                        .remaining_input_bytes()
                        .checked_sub(input)
                        .ok_or(Error::Limit("workflow retained choice bytes"))?;
                    let value = store.blob(blob, cap)?;
                    let size = value.value().len() - 4;
                    cx.reserve_staging(size)?;
                    input += size;
                    values.push((key, value));
                }
                Ok(())
            },
        )?;
        if values.len() != count {
            return Err(corrupt("workflow retained choice count differs"));
        }
        choice_set_digest(audit, &values, cx)
    })();
    cx.release_staging(cx.work().staging_bytes - initial)?;
    result
}
