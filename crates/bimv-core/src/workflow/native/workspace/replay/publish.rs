// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Publish an audited Ready workflow and retain the exact local ref event.

use super::*;
use crate::{
    ProjectId, RebaseOperationId,
    native_write::NativeWrite,
    ref_event::{
        MAX_REF_UPDATE_EVENT_BYTES, MAX_REF_UPDATE_REQUEST_BYTES, RefOnto, RefUpdateEvent,
        RefUpdateRequest,
    },
    ref_namespace,
    ref_store::{event_retained, source_guard, stage_reference_publication},
    schema::REF_EVENTS,
    workflow::ReplayPublication,
};

pub(super) const MESSAGE: &str = "Publish workflow replay";
const SCRATCH: u64 =
    (3 * MAX_REF_UPDATE_EVENT_BYTES + 2 * MAX_REF_UPDATE_REQUEST_BYTES + 8192) as u64;

#[derive(Debug)]
pub struct WorkflowReplayPublicationReceipt {
    pub event: ContentId,
    pub workspace: Receipt,
    pub state: ReplayState,
}

impl WorkflowReplayPublicationReceipt {
    pub fn semantically_validated(&self) -> bool {
        false
    }
}

struct Publication {
    event: RefUpdateEvent,
    canonical: Vec<u8>,
    completion: Transition,
}

impl Repository {
    /// Move the original branch to the exact Ready mapped tip, atomically
    /// retaining the ref event and Published workspace. This is local draft
    /// publication and requires explicit acceptance of an unvalidated result.
    pub fn publish_workflow_replay(
        &self,
        at: WorkspaceAt,
        event: TransactionId,
        workspace: TransactionId,
        allow_unvalidated: bool,
        limits: MaintenanceLimits,
        cx: &mut OperationContext<'_>,
    ) -> Result<WorkflowReplayPublicationReceipt> {
        if !allow_unvalidated {
            return Err(invalid("explicit unvalidated local replay opt-in required"));
        }
        self.publish_workflow_replay_observed(at, (event, workspace), limits, cx, || Ok(()))
    }

    pub(in crate::workflow::native) fn publish_workflow_replay_observed(
        &self,
        at: WorkspaceAt,
        transactions: (TransactionId, TransactionId),
        limits: MaintenanceLimits,
        cx: &mut OperationContext<'_>,
        before_writer: impl FnOnce() -> Result<()>,
    ) -> Result<WorkflowReplayPublicationReceipt> {
        let budget = WriterBudget::new(limits, Instant::now())?;
        let (receipt, write) =
            self.audit_workspace(at, limits, cx, &budget, |store, audit, cx| {
                let publication = Publication::build(store, &audit, transactions, cx)?;
                let (receipt, write) = if let Some(id) = publication.retained_at(store, &audit)? {
                    let receipt = publication.verify(store, &audit, id)?;
                    (receipt, None)
                } else {
                    limits.counts(0, 0, 2)?;
                    let refs = store.read.open_table(REFS)?;
                    publication.check_refs(&refs, &budget)?;
                    drop(refs);
                    verify_models(store, &audit, publication.completion.state.mapped_tip, cx)?;
                    let request = &publication.event.request;
                    let RefState::Present(original) = request.expected_source else {
                        unreachable!("checked publication source");
                    };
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
                    let onto = match request.onto {
                        RefOnto::ObservedHead { revision, .. }
                        | RefOnto::PinnedRevision { revision } => revision,
                    };
                    crate::verification::verify_selected_revisions(
                        store.read,
                        self.project(),
                        &[original, publication.completion.state.mapped_tip, onto],
                        closure,
                        budget.started(),
                    )?;
                    cx.check()?;
                    budget.checkpoint()?;
                    before_writer()?;
                    publication.stage(self, store, &audit)?
                };
                publication.release(&budget)?;
                Ok((receipt, write))
            })?;
        budget.finish()?;
        if let Some(write) = write {
            write.commit()?;
        }
        Ok(receipt)
    }
}

impl Publication {
    fn build(
        store: &Store<'_>,
        audit: &Audit<'_>,
        (transaction, completion_transaction): (TransactionId, TransactionId),
        cx: &mut OperationContext<'_>,
    ) -> Result<Self> {
        let State::LinearReplay(ready) = audit.inspection.state else {
            return Err(invalid("workflow publication requires linear replay"));
        };
        if ready.phase != ReplayPhase::Ready {
            return Err(invalid("workflow publication requires Ready state"));
        }
        let (
            Roles::LinearReplay {
                source,
                candidate,
                archive,
                workspace,
            },
            Inputs::LinearReplay(input),
        ) = (audit.plan.context().roles, audit.plan.inputs())
        else {
            return Err(corrupt("workflow publication roles differ"));
        };
        store.budget.reserve(SCRATCH)?;
        let mut read_guards = active_guards(audit.plan, audit.inspection);
        read_guards.retain(|guard| guard.branch != source);
        read_guards.sort_unstable_by(|left, right| left.branch.cmp(&right.branch));
        let at = audit.inspection.at;
        let event = RefUpdateEvent::new(RefUpdateRequest {
            project: store.project,
            transaction,
            operation: RebaseOperationId::from_bytes(*audit.plan.context().operation.as_bytes()),
            source: source.into(),
            expected_source: RefState::Present(input.original_tip),
            replacement_source: RefState::Present(ready.mapped_tip),
            plan_checkpoint: at.genesis,
            mapping_checkpoint: at.checkpoint,
            ownership_checkpoint: at.genesis,
            selected_range_commitment: audit.plan.context().inputs,
            archive: archive.into(),
            archive_head: input.original_tip,
            onto: match input.onto {
                Onto::Observed { branch, revision } => RefOnto::ObservedHead {
                    branch: branch.into(),
                    revision,
                },
                Onto::Pinned(revision) => RefOnto::PinnedRevision { revision },
            },
            candidate: candidate.into(),
            workspace: workspace.into(),
            completion_transaction,
            completion_message: MESSAGE.into(),
            read_guards,
        })?;
        let canonical = event.canonical_bytes()?;
        if canonical.len() as u64 > store.limits.max_object_bytes {
            return Err(Error::Limit("workflow publication event bytes"));
        }
        let event_bytes = 16 + canonical.len() as u64;
        if event_bytes > store.limits.max_bytes {
            return Err(Error::Limit("workflow publication bytes"));
        }
        cx.charge_work(canonical.len())?;
        let state = audit.plan.publish_replay(
            ready,
            ReplayPublication {
                workspace_predecessor: at.checkpoint,
                transaction,
                event: event.id()?,
            },
        )?;
        let key = genesis::workspace_key(b"state");
        let old = store
            .lookup(audit.root, key)?
            .ok_or_else(|| corrupt("workflow publication state preimage is missing"))?;
        let value = encode(Record::State(State::LinearReplay(state)), cx)?;
        if value.len() as u64 + 4 > store.limits.max_object_bytes {
            return Err(Error::Limit("workflow publication state bytes"));
        }
        let request = CommitRequest {
            branch: workspace.into(),
            transaction: completion_transaction,
            expected_head: Some(at.checkpoint),
            changes: vec![Change {
                element: key,
                expected: Some(old),
                value: Some(value),
            }],
            message: MESSAGE.into(),
        };
        let scratch = request_encoder_scratch(&request, store.draft_limits)?;
        store.budget.reserve(scratch)?;
        cx.charge_work(scratch as usize)?;
        let bytes = crate::draft::request_bytes(store.project, &request, store.draft_limits)?;
        let fingerprint = guarded_fingerprint(
            3,
            Kind::LinearReplay,
            audit.inspection.context,
            at.genesis,
            &bytes,
        );
        drop(bytes);
        store.budget.release(scratch)?;
        Ok(Self {
            event,
            canonical,
            completion: Transition {
                request,
                fingerprint,
                state,
            },
        })
    }

    fn rows(
        &self,
        events: &impl ReadableTable<&'static [u8], &'static [u8]>,
        transactions: &impl ReadableTable<&'static [u8], &'static [u8]>,
        budget: &WriterBudget,
    ) -> Result<Option<ContentId>> {
        let event = event_retained(
            events,
            self.event.request.transaction,
            &self.canonical,
            budget,
        )?;
        let workspace = genesis::receipt_id(
            transactions,
            self.completion.request.transaction,
            self.completion.fingerprint,
            budget,
        )?;
        if event != workspace.is_some() {
            return Err(Error::TransactionReused);
        }
        Ok(workspace)
    }

    fn retained_at(&self, store: &Store<'_>, audit: &Audit<'_>) -> Result<Option<ContentId>> {
        ref_namespace::ensure_event_read(
            store.read,
            audit.capabilities.profile,
            self.event.request.transaction,
        )?;
        ref_namespace::ensure_model_read(
            store.read,
            audit.capabilities.profile,
            self.completion.request.transaction,
        )?;
        self.rows(
            &store.read.open_table(REF_EVENTS)?,
            &store.read.open_table(TRANSACTIONS)?,
            store.budget,
        )
    }

    fn verify(
        &self,
        store: &Store<'_>,
        audit: &Audit<'_>,
        id: ContentId,
    ) -> Result<WorkflowReplayPublicationReceipt> {
        let revision = store.revision(id)?;
        verify_transition(store, audit.root, &revision, &self.completion, 1)?;
        Ok(self.receipt(replayed_receipt(id)))
    }

    fn check_refs(
        &self,
        refs: &impl ReadableTable<&'static str, &'static [u8]>,
        budget: &WriterBudget,
    ) -> Result<()> {
        let request = &self.event.request;
        budget.rows(1 + request.read_guards.len() as u64)?;
        source_guard(refs, request)?;
        check_ref_table(refs, &request.read_guards)
    }

    fn stage(
        &self,
        repository: &Repository,
        store: &Store<'_>,
        audit: &Audit<'_>,
    ) -> Result<(WorkflowReplayPublicationReceipt, Option<NativeWrite>)> {
        let budget = store.budget;
        let mut write = repository.db.begin_write()?;
        write.set_durability(Durability::Immediate)?;
        write.set_two_phase_commit(true);
        let profile = genesis::check_writer(repository, &write, audit.capabilities)?;
        let event = &self.event.request;
        ref_namespace::ensure_event_write(&write, profile, event.transaction)?;
        ref_namespace::ensure_model_write(&write, profile, event.completion_transaction)?;
        if let Some(id) = self.rows(
            &write.open_table(REF_EVENTS)?,
            &write.open_table(TRANSACTIONS)?,
            budget,
        )? {
            let read = repository.db.begin_read()?;
            let pinned = Store {
                read: &read,
                objects: read.open_table(OBJECTS)?,
                ..*store
            };
            if self.retained_at(&pinned, audit)? != Some(id) {
                return Err(corrupt("workflow publication raced receipt differs"));
            }
            return Ok((self.verify(&pinned, audit, id)?, None));
        }
        self.check_refs(&write.open_table(REFS)?, budget)?;
        let workspace = stage_workspace(
            repository,
            &write,
            &self.completion.request,
            self.completion.fingerprint,
            budget,
            &mut tree::EditBudget::default(),
        )?;
        if workspace.replayed {
            return Err(corrupt("workflow publication changed inside writer"));
        }
        stage_reference_publication(&write, event, &self.canonical)?;
        Ok((self.receipt(workspace), Some(write)))
    }

    fn receipt(&self, workspace: Receipt) -> WorkflowReplayPublicationReceipt {
        let state = self.completion.state;
        let ReplayPhase::Published(publication) = state.phase else {
            unreachable!("checked publication transition");
        };
        WorkflowReplayPublicationReceipt {
            event: publication.event,
            workspace,
            state,
        }
    }

    fn release(self, budget: &WriterBudget) -> Result<()> {
        drop(self);
        budget.release(SCRATCH)
    }
}

pub(super) fn audit_published(
    store: &Store<'_>,
    audit: &mut Audit<'_>,
    id: ContentId,
    revision: &Revision,
    cx: &mut OperationContext<'_>,
) -> Result<()> {
    let value = store.required_value(
        revision.root,
        genesis::workspace_key(b"state"),
        cx.remaining_input_bytes(),
    )?;
    let Record::State(State::LinearReplay(published)) = decode(&value.value()[4..], cx)? else {
        return Err(corrupt("workflow publication state differs"));
    };
    let ReplayPhase::Published(fields) = published.phase else {
        return Err(corrupt("workflow replay has no published state"));
    };
    let publication =
        Publication::build(store, audit, (fields.transaction, revision.transaction), cx)?;
    let retained = publication
        .retained_at(store, audit)
        .map_err(|error| match error {
            Error::TransactionReused => corrupt("workflow publication event or receipt differs"),
            other => other,
        })?;
    if publication.completion.state != published || retained != Some(id) {
        return Err(corrupt("workflow publication event or receipt differs"));
    }
    verify_transition(store, audit.root, revision, &publication.completion, 1)?;
    publication.release(store.budget)?;
    audit.inspection.state = State::LinearReplay(published);
    Ok(())
}

pub(crate) fn verify_workflow_reference_event(
    read: &ReadTransaction,
    project: ProjectId,
    limits: MaintenanceLimits,
    budget: &WriterBudget,
    event: &RefUpdateEvent,
    cx: &mut OperationContext<'_>,
) -> Result<bool> {
    let store = Store {
        read,
        objects: read.open_table(OBJECTS)?,
        budget,
        limits,
        project,
        // Complete verification has no writer handle or caller draft options.
        // Protocol encoding, the native budget and the operation context bound
        // historic inputs independently of the admission limits used to write.
        draft_limits: crate::Limits {
            max_changes: 3,
            max_value_bytes: usize::MAX,
            max_commit_bytes: usize::MAX,
            max_message_bytes: 4096,
        },
    };
    let request = &event.request;
    budget.reserve(REVISION_SCRATCH)?;
    let genesis = store.revision(request.plan_checkpoint)?;
    let workflow = genesis.message == genesis::MESSAGE;
    drop(genesis);
    budget.release(REVISION_SCRATCH)?;
    if !workflow {
        return Ok(false);
    }
    let (_, completion) = genesis::read_receipt(
        &read.open_table(TRANSACTIONS)?,
        request.completion_transaction,
        budget,
    )?
    .ok_or_else(|| corrupt("workflow publication has no retained completion"))?;
    let at = WorkspaceAt {
        genesis: request.plan_checkpoint,
        checkpoint: completion,
    };
    audit_workspace_at(&store, at, true, cx, |store, audit, cx| {
        let State::LinearReplay(state) = audit.inspection.state else {
            return Err(corrupt("reference event points to another workflow kind"));
        };
        let ReplayPhase::Published(publication) = state.phase else {
            return Err(corrupt("reference event points to an unfinished workflow"));
        };
        if publication.transaction != request.transaction
            || publication.workspace_predecessor != request.mapping_checkpoint
            || publication.event != event.id()?
        {
            return Err(corrupt(
                "reference event points to another workflow publication",
            ));
        }
        verify_models(store, &audit, state.mapped_tip, cx)
    })?;
    Ok(true)
}

fn verify_models(
    store: &Store<'_>,
    audit: &Audit<'_>,
    mapped: ContentId,
    cx: &mut OperationContext<'_>,
) -> Result<()> {
    let Inputs::LinearReplay(input) = audit.plan.inputs() else {
        return Err(corrupt("workflow publication has another kind"));
    };
    let mut models = SelectedModels {
        table: store.read.open_table(OBJECTS)?,
        capabilities: audit.capabilities,
        cx,
        started: store.budget.started(),
        expected_declaration: audit.plan.context().declaration,
        verified_manifest: None,
        audit: Some((store.budget, store.limits.max_object_bytes)),
    };
    models.verify_replay(input)?;
    models.verify_model(mapped)
}
