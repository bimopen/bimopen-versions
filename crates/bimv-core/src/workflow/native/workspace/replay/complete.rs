// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Atomically apply or skip a prepared linear-replay step.

use super::*;
use crate::{adapter::session::followup, native_write::NativeWrite, workflow::ModelCommit};

#[derive(Debug)]
pub struct WorkflowReplayReceipt {
    /// Model transaction assigned to the prepared candidate. It is not
    /// recorded when the candidate is empty and the source is skipped.
    pub model_transaction: TransactionId,
    /// Workspace transaction that records the Apply/Skip mapping.
    pub workspace_transaction: TransactionId,
    /// None for a verified empty step. The mapped model stays at its parent.
    pub model: Option<Receipt>,
    pub workspace: Receipt,
    pub state: ReplayState,
}

impl WorkflowReplayReceipt {
    pub fn semantically_validated(&self) -> bool {
        false
    }
}

struct StepRequest<'a> {
    model: &'a CommitRequest,
    fingerprint: Option<ContentId>,
    transaction: TransactionId,
    choices: ContentId,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Rows {
    model: Option<(ContentId, ContentId)>,
    workspace: (ContentId, ContentId),
}

impl Repository {
    pub(crate) fn complete_workflow_replay(
        &self,
        prepared: &PreparedWorkflowCandidate,
        transaction: TransactionId,
        owner: (LocalDraftCapabilities, ContentId),
        limits: MaintenanceLimits,
        cx: &mut OperationContext<'_>,
    ) -> Result<WorkflowReplayReceipt> {
        self.complete_workflow_replay_observed(prepared, transaction, owner, limits, cx, || Ok(()))
    }

    pub(in crate::workflow::native) fn complete_workflow_replay_observed(
        &self,
        prepared: &PreparedWorkflowCandidate,
        transaction: TransactionId,
        (capabilities, current): (LocalDraftCapabilities, ContentId),
        limits: MaintenanceLimits,
        cx: &mut OperationContext<'_>,
        before_writer: impl FnOnce() -> Result<()>,
    ) -> Result<WorkflowReplayReceipt> {
        let selected = prepared.workspace();
        let candidate = prepared.model_candidate();
        let model = candidate.workflow_model_request();
        let budget = WriterBudget::new(limits, Instant::now())?;
        let (receipt, write) =
            self.audit_workspace(selected.at, limits, cx, &budget, |store, audit, cx| {
                capabilities.check(audit.capabilities.project, audit.capabilities.profile)?;
                active_state(&audit)?;
                let (branch, [base, ours, theirs]) = model_endpoints(audit.plan, selected.step)?;
                let context = candidate.context();
                if selected != audit.inspection
                    || context.project != self.project()
                    || context.declaration != audit.plan.context().declaration
                    || context.base != base
                    || context.ours != ours
                    || context.theirs != theirs
                    || model.branch != branch
                    || model.expected_head != Some(ours)
                {
                    return Err(invalid(
                        "workflow replay candidate has another checkpoint or model",
                    ));
                }
                let fingerprint = if model.changes.is_empty() {
                    None
                } else {
                    if transaction == model.transaction {
                        return Err(Error::TransactionReused);
                    }
                    Some(model_fingerprint(self, store, model, cx)?)
                };
                let step = StepRequest {
                    model,
                    fingerprint,
                    transaction,
                    choices: prepared.choice_digest(),
                };
                if let Some(rows) = step.read_rows(store, capabilities.profile)? {
                    return Ok((step.verify(self, store, &audit, rows, cx)?, None));
                }
                if current != ours {
                    return Err(Error::HeadChanged);
                }
                let placeholder = fingerprint.map(|request| ModelCommit {
                    transaction: model.transaction,
                    request,
                    revision: [0, 1, 2]
                        .map(|n| ContentId::from_bytes([n; 32]))
                        .into_iter()
                        .find(|id| *id != ours && *id != theirs)
                        .expect("three distinct placeholder CIDs"),
                });
                let transition = step.transition(self, store, &audit, placeholder, cx)?;
                budget.reserve(GUARD_SCRATCH)?;
                let guards = active_guards(audit.plan, audit.inspection);
                budget.rows(guards.len() as u64)?;
                check_ref_table(&store.read.open_table(REFS)?, &guards)?;
                let mut closure = limits;
                closure.max_duration = closure
                    .max_duration
                    .min(budget.typed_limits().max_duration)
                    .min(
                        budget
                            .started()
                            .elapsed()
                            .saturating_add(cx.remaining_duration()?),
                    );
                crate::verification::verify_selected_revisions(
                    store.read,
                    self.project(),
                    &[base, ours, theirs],
                    closure,
                    budget.started(),
                )?;
                cx.check()?;
                budget.checkpoint()?;
                before_writer()?;
                let publication = step.stage(self, store, &audit, &guards, transition, cx)?;
                drop(guards);
                budget.release(GUARD_SCRATCH)?;
                Ok(publication)
            })?;
        budget.finish()?;
        if let Some(write) = write {
            write.commit()?;
        }
        Ok(receipt)
    }
}

impl StepRequest<'_> {
    fn rows(
        &self,
        table: &impl ReadableTable<&'static [u8], &'static [u8]>,
        budget: &WriterBudget,
    ) -> Result<Option<Rows>> {
        let workspace = genesis::read_receipt(table, self.transaction, budget)?;
        if self.fingerprint.is_none() {
            return Ok(workspace.map(|workspace| Rows {
                workspace,
                model: None,
            }));
        }
        let model = genesis::read_receipt(table, self.model.transaction, budget)?;
        match (workspace, model) {
            (None, None) => Ok(None),
            (Some(workspace), Some(model)) => Ok(Some(Rows {
                workspace,
                model: Some(model),
            })),
            _ => Err(Error::TransactionReused),
        }
    }

    fn read_rows(&self, store: &Store<'_>, profile: Profile) -> Result<Option<Rows>> {
        crate::ref_namespace::ensure_model_read(store.read, profile, self.transaction)?;
        if self.fingerprint.is_some() {
            crate::ref_namespace::ensure_model_read(store.read, profile, self.model.transaction)?;
        }
        self.rows(&store.read.open_table(TRANSACTIONS)?, store.budget)
    }

    fn transition(
        &self,
        repository: &Repository,
        store: &Store<'_>,
        audit: &Audit<'_>,
        model: Option<ModelCommit>,
        cx: &mut OperationContext<'_>,
    ) -> Result<Transition> {
        let transition = Transition::build(
            store,
            audit,
            self.transaction,
            self.choices,
            model.map_or(ReplayOutcome::Skipped, ReplayOutcome::Applied),
            cx,
        )?;
        if model.is_some() {
            followup::check_pair(self.model, &transition.request, repository.draft_limits())?;
        }
        Ok(transition)
    }

    fn verify(
        &self,
        repository: &Repository,
        store: &Store<'_>,
        audit: &Audit<'_>,
        rows: Rows,
        cx: &mut OperationContext<'_>,
    ) -> Result<WorkflowReplayReceipt> {
        let model = match (rows.model, self.fingerprint) {
            (Some((request, revision)), Some(expected)) if request == expected => {
                Some(ModelCommit {
                    transaction: self.model.transaction,
                    request,
                    revision,
                })
            }
            (None, None) => None,
            _ => return Err(Error::TransactionReused),
        };
        let transition = self.transition(repository, store, audit, model, cx)?;
        if rows.workspace.0 != transition.fingerprint {
            return Err(Error::TransactionReused);
        }
        if let Some(saved) = model {
            repository.verify_model_revision_at(
                store.read,
                saved.revision,
                self.model.into(),
                saved.request,
                None,
                crate::draft_replay::DraftProof::Writer(
                    store.budget,
                    store.limits.max_object_bytes,
                ),
            )?;
        }
        let revision = store.revision(rows.workspace.1)?;
        verify_transition(store, audit.root, &revision, &transition, 2)?;
        let state = transition.state;
        transition.release(store.budget)?;
        Ok(WorkflowReplayReceipt {
            model_transaction: self.model.transaction,
            workspace_transaction: self.transaction,
            model: model.map(|saved| replayed_receipt(saved.revision)),
            workspace: replayed_receipt(rows.workspace.1),
            state,
        })
    }

    fn stage(
        &self,
        repository: &Repository,
        store: &Store<'_>,
        audit: &Audit<'_>,
        guards: &[RefGuard],
        mut transition: Transition,
        cx: &mut OperationContext<'_>,
    ) -> Result<(WorkflowReplayReceipt, Option<NativeWrite>)> {
        let budget = store.budget;
        let mut write = repository.db.begin_write()?;
        write.set_durability(Durability::Immediate)?;
        write.set_two_phase_commit(true);
        let profile = genesis::check_writer(repository, &write, audit.capabilities)?;
        crate::ref_namespace::ensure_model_write(&write, profile, self.transaction)?;
        if self.fingerprint.is_some() {
            crate::ref_namespace::ensure_model_write(&write, profile, self.model.transaction)?;
        }
        if let Some(rows) = self.rows(&write.open_table(TRANSACTIONS)?, budget)? {
            transition.release(budget)?;
            let read = repository.db.begin_read()?;
            let pinned = Store {
                read: &read,
                objects: read.open_table(OBJECTS)?,
                ..*store
            };
            if self.read_rows(&pinned, profile)? != Some(rows) {
                return Err(corrupt("workflow replay raced receipt differs"));
            }
            return Ok((self.verify(repository, &pinned, audit, rows, cx)?, None));
        }
        budget.rows(guards.len() as u64)?;
        check_guards(&write, guards)?;
        let mut shape = tree::EditBudget::default();
        let model = if let Some(fingerprint) = self.fingerprint {
            let receipt = repository.draft_in_transaction_budgeted(
                &write,
                self.model,
                fingerprint,
                &mut shape,
                budget,
            )?;
            if receipt.replayed {
                return Err(corrupt("workflow replay model changed in writer"));
            }
            transition.release(budget)?;
            transition = self.transition(
                repository,
                store,
                audit,
                Some(ModelCommit {
                    transaction: self.model.transaction,
                    request: fingerprint,
                    revision: receipt.revision,
                }),
                cx,
            )?;
            Some(receipt)
        } else {
            None
        };
        let workspace = stage_workspace(
            repository,
            &write,
            &transition.request,
            transition.fingerprint,
            budget,
            &mut shape,
        )?;
        if workspace.replayed {
            return Err(corrupt("workflow replay workspace changed in writer"));
        }
        let state = transition.state;
        transition.release(budget)?;
        Ok((
            WorkflowReplayReceipt {
                model_transaction: self.model.transaction,
                workspace_transaction: self.transaction,
                model,
                workspace,
                state,
            },
            Some(write),
        ))
    }
}

fn model_fingerprint(
    repository: &Repository,
    store: &Store<'_>,
    model: &CommitRequest,
    cx: &mut OperationContext<'_>,
) -> Result<ContentId> {
    for change in &model.changes {
        cx.check()?;
        if change
            .value
            .as_ref()
            .is_some_and(|value| value.len() as u64 + 4 > store.limits.max_object_bytes)
        {
            return Err(Error::Limit("workflow replay model value bytes"));
        }
    }
    let limits = repository.draft_limits();
    let scratch = request_encoder_scratch(model, limits)?;
    store.budget.reserve(scratch)?;
    cx.charge_work(scratch as usize)?;
    let encoded = crate::draft::request_bytes(repository.project(), model, limits)?;
    let fingerprint = ContentId::hash(&encoded);
    drop(encoded);
    store.budget.release(scratch)?;
    Ok(fingerprint)
}
