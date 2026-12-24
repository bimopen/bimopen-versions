// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Audit exact native linear-replay steps in their original order.

use super::*;
use crate::workflow::{ReplayMapping, ReplayOutcome, ReplayPhase, ReplayState, encode};
use std::mem::size_of;

mod complete;
mod driver;
mod publish;
pub use complete::WorkflowReplayReceipt;
pub use driver::{WorkflowReplayRunFailure, WorkflowReplayRunOutcome, WorkflowReplayRunProgress};
pub use publish::WorkflowReplayPublicationReceipt;
pub(crate) use publish::verify_workflow_reference_event;

const ADVANCE_MESSAGE: &str = "Advance workflow replay";
const COMPLETION_SCRATCH: u64 = 8 << 10;
const HISTORY_ENTRY: u64 = 128;
const CHOICE_ENTRY: u64 = 64;

pub(super) fn audit_history(
    store: &Store<'_>,
    audit: &mut Audit<'_>,
    tip: ContentId,
    cx: &mut OperationContext<'_>,
) -> Result<()> {
    let mut history = Vec::new();
    let mut id = tip;
    while id != audit.inspection.at.genesis {
        cx.check()?;
        store.budget.workspace_revision()?;
        store.budget.model_edges(1)?;
        let revision = store.revision(id)?;
        store.budget.reserve(HISTORY_ENTRY)?;
        history
            .try_reserve(1)
            .map_err(|_| Error::Limit("workflow replay history"))?;
        history.push(id);
        id = revision
            .parent
            .ok_or_else(|| corrupt("workflow replay missed the selected genesis"))?;
    }

    let mut keys = Vec::new();
    for &id in history.iter().rev() {
        cx.check()?;
        let revision = store.revision(id)?;
        if revision.parent != Some(audit.inspection.at.checkpoint) {
            return Err(corrupt("workflow replay history has another predecessor"));
        }
        if revision.message == publish::MESSAGE {
            publish::audit_published(store, audit, id, &revision, cx)?;
        } else if revision.message == cancel::MESSAGE {
            cancel::audit_cancelled(store, audit, id, &revision, cx)?;
        } else if revision.message == ADVANCE_MESSAGE {
            audit_advance(store, audit, id, &revision, &keys, cx)?;
            release_choices(store.budget, std::mem::take(&mut keys))?;
        } else {
            let (key, introduced) = audit_choice_transition(store, audit, id, &revision, cx)?;
            if introduced {
                store.budget.reserve(CHOICE_ENTRY)?;
                keys.try_reserve(1)
                    .map_err(|_| Error::Limit("workflow replay choice index"))?;
                keys.push(key);
            }
            audit.inspection.choices = keys.len() as u64;
        }
        audit.inspection.at.checkpoint = id;
        audit.root = revision.root;
    }
    release_choices(store.budget, keys)?;
    let charge = history.len() as u64 * HISTORY_ENTRY;
    drop(history);
    store.budget.release(charge)
}

fn release_choices(budget: &WriterBudget, keys: Vec<ElementId>) -> Result<()> {
    let charge = keys.len() as u64 * CHOICE_ENTRY;
    drop(keys);
    budget.release(charge)
}

fn audit_advance(
    store: &Store<'_>,
    audit: &mut Audit<'_>,
    id: ContentId,
    revision: &Revision,
    keys: &[ElementId],
    cx: &mut OperationContext<'_>,
) -> Result<()> {
    let current = active_state(audit)?;
    let value = store.required_value(
        revision.root,
        mapping_key(current.next_index),
        cx.remaining_input_bytes(),
    )?;
    let Record::ReplayMapping(mapping) = decode(&value.value()[4..], cx)? else {
        return Err(corrupt("workflow replay has no typed mapping"));
    };
    let digest = audited_digest(store, audit, keys, cx)?;
    let transition = Transition::build(
        store,
        audit,
        revision.transaction,
        digest,
        mapping.outcome,
        cx,
    )?;
    if transition.request.changes[0].value.as_deref() != Some(&value.value()[4..]) {
        return Err(corrupt("workflow replay mapping differs"));
    }
    check_receipt(
        store,
        audit,
        revision.transaction,
        (transition.fingerprint, id),
    )?;
    if let ReplayOutcome::Applied(model) = mapping.outcome {
        if model.transaction == revision.transaction {
            return Err(corrupt("workflow replay reused a transaction"));
        }
        check_receipt(
            store,
            audit,
            model.transaction,
            (model.request, model.revision),
        )?;
        store.budget.model_edges(1)?;
        let saved = store.revision(model.revision)?;
        if saved.parent != Some(current.mapped_tip)
            || saved.transaction != model.transaction
            || saved.request != model.request
        {
            return Err(corrupt("workflow replay applied model receipt differs"));
        }
        let Some(root) = saved.root else {
            return Err(corrupt("workflow replay lost the adapter declaration"));
        };
        tree::Node::decode(store.object(root, tree::MAX_NODE_BYTES)?.value())?;
    }
    verify_transition(store, audit.root, revision, &transition, 2)?;
    let next = transition.state;
    transition.release(store.budget)?;
    if next.phase == ReplayPhase::Active {
        audit.inspection.step = audit.plan.replay_step(next.next_index, next.mapped_tip)?;
    }
    audit.inspection.state = State::LinearReplay(next);
    audit.inspection.choices = 0;
    Ok(())
}

fn active_state(audit: &Audit<'_>) -> Result<ReplayState> {
    match audit.inspection.state {
        State::LinearReplay(state) if state.phase == ReplayPhase::Active => Ok(state),
        _ => Err(invalid("workflow replay workspace is not active")),
    }
}

fn mapping_key(index: u32) -> ElementId {
    let mut tag = *b"mapping/\0\0\0\0";
    tag[8..].copy_from_slice(&index.to_be_bytes());
    genesis::workspace_key(&tag)
}

struct Transition {
    request: CommitRequest,
    fingerprint: ContentId,
    state: ReplayState,
}

impl Transition {
    fn build(
        store: &Store<'_>,
        audit: &Audit<'_>,
        transaction: TransactionId,
        choices: ContentId,
        outcome: ReplayOutcome,
        cx: &mut OperationContext<'_>,
    ) -> Result<Self> {
        let current = active_state(audit)?;
        let Step::LinearReplay {
            source_index,
            original_parent,
            original_revision,
            mapped_parent,
        } = audit.inspection.step
        else {
            return Err(corrupt("workflow replay has an integration step"));
        };
        let key = mapping_key(source_index);
        let state_key = genesis::workspace_key(b"state");
        if store.lookup(audit.root, key)?.is_some() {
            return Err(corrupt("workflow replay mapping key is already occupied"));
        }
        let previous = store
            .lookup(audit.root, state_key)?
            .ok_or_else(|| corrupt("workflow replay state preimage is missing"))?;
        store.budget.reserve(COMPLETION_SCRATCH)?;
        let checkpoint = audit.inspection.at.checkpoint;
        let mapping = encode(
            Record::ReplayMapping(ReplayMapping {
                context: audit.inspection.context,
                source_index,
                original_parent,
                original_revision,
                mapped_parent,
                workspace_predecessor: checkpoint,
                choices,
                outcome,
            }),
            cx,
        )?;
        let state = audit
            .plan
            .advance_replay(current, &mapping, checkpoint, cx)?;
        let state_bytes = encode(Record::State(State::LinearReplay(state)), cx)?;
        if mapping.len().max(state_bytes.len()) as u64 + 4 > store.limits.max_object_bytes {
            return Err(Error::Limit("workflow replay completion value bytes"));
        }
        let request = CommitRequest {
            branch: workspace(audit.plan).into(),
            transaction,
            expected_head: Some(checkpoint),
            message: ADVANCE_MESSAGE.into(),
            changes: vec![
                Change {
                    element: key,
                    expected: None,
                    value: Some(mapping),
                },
                Change {
                    element: state_key,
                    expected: Some(previous),
                    value: Some(state_bytes),
                },
            ],
        };
        let limits = store.draft_limits;
        let scratch = request_encoder_scratch(&request, limits)?;
        store.budget.reserve(scratch)?;
        cx.charge_work(scratch as usize)?;
        let bytes = crate::draft::request_bytes(store.project, &request, limits)?;
        let fingerprint = guarded_fingerprint(
            2,
            Kind::LinearReplay,
            audit.inspection.context,
            audit.inspection.at.genesis,
            &bytes,
        );
        drop(bytes);
        store.budget.release(scratch)?;
        Ok(Self {
            request,
            fingerprint,
            state,
        })
    }

    fn release(self, budget: &WriterBudget) -> Result<()> {
        drop(self);
        budget.release(COMPLETION_SCRATCH)
    }
}

fn check_receipt(
    store: &Store<'_>,
    audit: &Audit<'_>,
    transaction: TransactionId,
    expected: (ContentId, ContentId),
) -> Result<()> {
    crate::ref_namespace::ensure_model_read(store.read, audit.capabilities.profile, transaction)?;
    if genesis::read_receipt(
        &store.read.open_table(TRANSACTIONS)?,
        transaction,
        store.budget,
    )? != Some(expected)
    {
        return Err(corrupt("workflow replay receipt is missing or differs"));
    }
    Ok(())
}

fn verify_transition(
    store: &Store<'_>,
    predecessor_root: Option<ContentId>,
    revision: &Revision,
    transition: &Transition,
    width: usize,
) -> Result<()> {
    check_workspace_revision(revision, &transition.request, transition.fingerprint)?;
    verify_workspace_update(
        store.read.open_table(OBJECTS)?,
        predecessor_root,
        revision.root,
        &transition.request,
        store.budget,
        width,
    )
}

fn audited_digest(
    store: &Store<'_>,
    audit: &Audit<'_>,
    keys: &[ElementId],
    cx: &mut OperationContext<'_>,
) -> Result<ContentId> {
    let initial = cx.work().staging_bytes;
    let result = (|| {
        let metadata = keys
            .len()
            .checked_mul(
                size_of::<(ElementId, AccessGuard<'_, &'static [u8]>)>()
                    + size_of::<(RecordChoice<'_>, &[u8])>(),
            )
            .ok_or(Error::Limit("workflow replay choice staging"))?;
        cx.reserve_staging(metadata)?;
        let mut values = Vec::new();
        values
            .try_reserve_exact(keys.len())
            .map_err(|_| Error::Limit("workflow replay choice staging"))?;
        let mut input = 0;
        for &key in keys {
            let cap = cx
                .remaining_input_bytes()
                .checked_sub(input)
                .ok_or(Error::Limit("workflow replay choice input"))?;
            let value = store.required_value(audit.root, key, cap)?;
            let size = value.value().len() - 4;
            cx.reserve_staging(size)?;
            input += size;
            values.push((key, value));
        }
        choice_set_digest(audit, &values, cx)
    })();
    cx.release_staging(cx.work().staging_bytes - initial)?;
    result
}
