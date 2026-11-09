// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Shared guarded replay for historical native decision codecs.
//!
//! This adapter checks native envelopes, placement and quotas. It does not check
//! geometry, model references, permanent identity, or establish author identity.
//! Core preparation still verifies complete selected immutable history. An old
//! checkpoint retry fully opens its historical native baseline, sharing the
//! live session's pending budget; it never rewinds the current native cursor.
use crate::{
    Error, Result,
    delta_merge::DeltaMergePlan,
    reference_index::{IndexLimits, ReferenceIndex},
    repository::session::{
        BaselineSummary, NativeEditSession, PendingLease, PendingUsage, SessionLimits,
        integration::{
            IntegrationPreviewLimits, IntegrationPreviewWork, PreparedNativeIntegration,
            RebaseIntegrationCandidate,
        },
        rebase_index::MappedRebaseIndex,
    },
};
use gitb_core::{
    ContentId, MaintenanceLimits, PreparedRebaseWorkspace, Receipt, Repository, TransactionId,
    rebase_data::{RebaseDecision, RebaseMode, RebasePhase, RebasePlan, RebaseStepContext},
};
use std::{marker::PhantomData, mem::size_of, sync::Arc};
pub(crate) mod history;
mod policy;
use policy::Policy;
pub(crate) use policy::{Edited, Legacy};

#[derive(Clone, Copy, Debug)]
pub(crate) struct DriverLimits {
    pub session: SessionLimits,
    pub preview: IntegrationPreviewLimits,
    /// Full core history/closure bounds, separate from native delta work.
    pub maintenance: MaintenanceLimits,
    pub max_decision_choices: usize,
    pub max_decision_bytes: usize,
}
struct Association;

/// A privately prepared native plan, tied to this exact facade and core handle.
/// Its public reports cannot be imported as native validation evidence.
pub(crate) struct Step<'repo> {
    association: Arc<Association>,
    core: PreparedRebaseWorkspace<'repo>,
    _core_lease: PendingLease,
    preview: PreparedNativeIntegration,
    context: RebaseStepContext,
}
impl Step<'_> {
    pub(crate) fn plan(&self) -> &DeltaMergePlan {
        self.preview.plan()
    }
    /// Endpoint context for inspection. The adapter hash identifies the preview;
    /// a recorded decision binds its canonical choices and introduction instead.
    pub(crate) fn context(&self) -> &RebaseStepContext {
        &self.context
    }
    pub(crate) fn work(&self) -> IntegrationPreviewWork {
        self.preview.work()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Disposition {
    Applied,
    Skipped,
}

#[derive(Debug)]
pub(crate) struct Outcome {
    pub disposition: Disposition,
    pub model: Option<Receipt>,
    pub completion: Receipt,
    pub checkpoint: ContentId,
    pub semantically_validated: bool,
}

/// Audited, bounded user choices, held under the shared pending budget.
/// Their content remains input to native candidate validation, not a certificate.
pub(crate) struct Choices<P: Policy> {
    _lease: PendingLease,
    plan: ContentId,
    resolutions: Vec<P::Resolution>,
}
impl<P: Policy> Choices<P> {
    pub(crate) fn resolutions(&self) -> &[P::Resolution] {
        &self.resolutions
    }
}

pub(crate) struct Driver<'repo, P: Policy> {
    repository: &'repo Repository,
    genesis: ContentId,
    plan: ContentId,
    next_index: u32,
    native: NativeEditSession<'repo>,
    mapped: Option<MappedRebaseIndex>,
    association: Arc<Association>,
    limits: DriverLimits,
    _policy: PhantomData<P>,
}

fn supported<P: Policy>(plan: &RebasePlan) -> Result<()> {
    if plan.adapter_profile != P::ADAPTER_PROFILE
        || plan.native_codec != 2
        || plan.projection != 1
        || plan.replay_mode != RebaseMode::LinearSource
    {
        return Err(Error::Invalid("unsupported native rebase profile"));
    }
    Ok(())
}

fn check_retained_context<P: Policy>(
    genesis: ContentId,
    mut expected: RebaseStepContext,
    decision: &RebaseDecision,
) -> Result<()> {
    // The core audit proves the decision's original introduction. It can
    // precede the checkpoint from which the retained choice is read.
    expected.workspace_predecessor = decision.context.workspace_predecessor;
    if expected != decision.context
        || P::context_commitment(genesis, &decision.context, &decision.payload)?
            != decision.context.adapter_context_commitment
    {
        return Err(Error::Invalid("native rebase retained context mismatch"));
    }
    Ok(())
}

fn checked_add(a: usize, b: usize) -> Result<usize> {
    a.checked_add(b)
        .ok_or(Error::Limit("native rebase decision staging"))
}

impl<'repo, P: Policy> Driver<'repo, P> {
    pub(crate) fn open_inner(
        repository: &'repo Repository,
        genesis: ContentId,
        checkpoint: ContentId,
        mut limits: DriverLimits,
        mut indexed: Option<IndexLimits>,
    ) -> Result<Self> {
        if let Some(index) = indexed.as_mut() {
            let native = limits.session.adapter;
            let reference = index.references.adapter;
            let effective = crate::AdapterLimits {
                max_records: native.max_records.min(reference.max_records),
                max_record_bytes: native.max_record_bytes.min(reference.max_record_bytes),
                max_total_bytes: native.max_total_bytes.min(reference.max_total_bytes),
                max_key_bytes: native.max_key_bytes.min(reference.max_key_bytes),
                max_file_bytes: native.max_file_bytes.min(reference.max_file_bytes),
            };
            limits.session.adapter = effective;
            index.references.adapter = effective;
        }
        if limits.max_decision_choices > P::MAX_CHOICES
            || limits.max_decision_bytes > P::MAX_PAYLOAD_BYTES
        {
            return Err(Error::Limit("native rebase decision limits"));
        }
        let core = repository.prepare_rebase_workspace(genesis, checkpoint, limits.maintenance)?;
        supported::<P>(core.plan())?;
        let context = core.step_context(ContentId::from_bytes([0; 32]))?;
        let native = NativeEditSession::open(
            repository,
            core.plan().candidate.clone(),
            context.original_parent,
            limits.session,
        )?;
        native.check_rebase_ready()?;
        let mapped = indexed
            .map(|index| MappedRebaseIndex::open(&native, context.mapped_parent, index))
            .transpose()?;
        Ok(Self {
            repository,
            genesis,
            plan: context.plan,
            next_index: context.index,
            native,
            mapped,
            association: Arc::new(Association),
            limits,
            _policy: PhantomData,
        })
    }
    pub(crate) fn baseline(&self) -> BaselineSummary {
        self.native.baseline()
    }
    pub(crate) fn pending(&self) -> Result<PendingUsage> {
        self.native.pending()
    }

    pub(crate) fn candidate_revision(&self) -> Result<ContentId> {
        self.native.check_rebase_ready()?;
        Ok(self
            .mapped
            .as_ref()
            .expect("indexed rebase owner")
            .revision())
    }
    pub(crate) fn candidate_index(&self) -> Result<&ReferenceIndex> {
        self.native.check_rebase_ready()?;
        Ok(self.mapped.as_ref().expect("indexed rebase owner").index())
    }

    fn prepare_core(&self, checkpoint: ContentId) -> Result<PreparedRebaseWorkspace<'repo>> {
        self.native.check_rebase_ready()?;
        let core = self.repository.prepare_rebase_workspace(
            self.genesis,
            checkpoint,
            self.limits.maintenance,
        )?;
        supported::<P>(core.plan())?;
        if core.state().phase != RebasePhase::Active || core.state().plan != self.plan {
            return Err(Error::Invalid("native rebase session operation mismatch"));
        }
        if core.state().next_index > self.next_index {
            return Err(Error::Invalid(
                "native rebase cursor requires verified reopening",
            ));
        }
        Ok(core)
    }

    fn retain_core(&self, core: &PreparedRebaseWorkspace<'repo>) -> Result<PendingLease> {
        // Core preparation has its own per-call bounds. Charge its retained
        // plan/state/decision before returning an additional long-lived token.
        let plan = core.plan();
        let mut bytes = checked_add(
            size_of::<Step<'_>>(),
            plan.sources
                .len()
                .checked_mul(size_of::<ContentId>())
                .ok_or(Error::Limit("native rebase retained plan staging"))?,
        )?;
        for name in [
            &plan.source,
            &plan.candidate,
            &plan.archive,
            &plan.workspace,
        ] {
            bytes = checked_add(bytes, name.len())?;
        }
        if let gitb_core::ref_event::RefOnto::ObservedHead { branch, .. } = &plan.onto {
            bytes = checked_add(bytes, branch.len())?;
        }
        if let Some(decision) = core.retained_decision() {
            bytes = checked_add(bytes, decision.payload.len())?;
        }
        self.native.reserve_rebase_bytes(bytes)
    }

    pub(crate) fn prepare_step(&self, checkpoint: ContentId) -> Result<Step<'repo>> {
        let core = self.prepare_core(checkpoint)?;
        let core_lease = self.retain_core(&core)?;
        let mut context = core.step_context(ContentId::from_bytes([0; 32]))?;
        let preview = if context.index == self.next_index {
            if context.original_parent != self.native.baseline().revision {
                return Err(Error::Invalid("native rebase baseline mismatch"));
            }
            self.native.prepare_integration(
                context.mapped_parent,
                context.original,
                self.limits.preview,
            )?
        } else {
            let historical = self.native.open_rebase_history(context.original_parent)?;
            historical.prepare_integration(
                context.mapped_parent,
                context.original,
                self.limits.preview,
            )?
        };
        context.adapter_context_commitment = preview.plan().id;
        Ok(Step {
            association: Arc::clone(&self.association),
            core,
            _core_lease: core_lease,
            preview,
            context,
        })
    }

    /// Persist a complete replacement set of known conflict choices. A partial
    /// set is allowed, but completion refuses until every conflict is resolved.
    /// Keep the original prepared step and transaction for an exact old retry.
    pub(crate) fn record_decision(
        &self,
        prepared: &Step<'repo>,
        resolutions: &[P::Resolution],
        transaction: TransactionId,
    ) -> Result<Receipt> {
        self.native.check_rebase_ready()?;
        if !Arc::ptr_eq(&self.association, &prepared.association) {
            return Err(Error::Invalid("foreign native rebase step"));
        }
        let count = resolutions.len();
        if count > self.limits.max_decision_choices || count > prepared.plan().conflicts.len() {
            return Err(Error::Limit("native rebase decision choices"));
        }
        let bytes = P::encoded_len(resolutions)?;
        self.check_decision_bytes(bytes)?;
        // Cover sorted choices, validation sets, canonical payload and outer
        // decision framing before any input-sized adapter allocation.
        let staging = P::decision_staging(bytes, count, prepared.plan().conflicts.len())?;
        let _lease = self.native.reserve_rebase_bytes(staging)?;
        P::validate(&prepared.preview, resolutions)?;
        let mut choices = resolutions.to_vec();
        choices.sort_by_key(P::conflict);
        let payload = P::encode(prepared.plan().id, &choices)?;
        let mut context = prepared.core.step_context(ContentId::from_bytes([0; 32]))?;
        context.adapter_context_commitment =
            P::context_commitment(self.genesis, &context, &payload)?;
        let decision = RebaseDecision {
            context,
            decision_profile: P::DECISION_PROFILE,
            payload,
        };
        Ok(self
            .repository
            .record_rebase_decision(&prepared.core, &decision, transaction)?)
    }

    fn check_decision_bytes(&self, bytes: usize) -> Result<()> {
        if bytes > self.limits.max_decision_bytes
            || bytes as u64 > self.limits.maintenance.rebase_audit.max_decision_bytes
            || (bytes as u64)
                .checked_add(308)
                .is_none_or(|n| n > self.limits.maintenance.max_object_bytes)
        {
            return Err(Error::Limit("native rebase decision bytes"));
        }
        Ok(())
    }

    /// Read the retained partial/full choice set only after rederiving its native
    /// plan. None means no decision has been recorded at this exact checkpoint.
    pub(crate) fn retained_choices(&self, prepared: &Step<'repo>) -> Result<Option<Choices<P>>> {
        self.native.check_rebase_ready()?;
        if !Arc::ptr_eq(&self.association, &prepared.association) {
            return Err(Error::Invalid("foreign native rebase step"));
        }
        if prepared.core.retained_decision().is_none() {
            return Ok(None);
        }
        let choices = self.decode_retained(&prepared.core)?;
        if choices.plan != prepared.plan().id {
            return Err(Error::Invalid("native rebase retained plan mismatch"));
        }
        let bytes =
            P::validation_staging(prepared.plan().conflicts.len(), choices.resolutions.len())?;
        let _validation = self.native.reserve_rebase_bytes(bytes)?;
        P::validate(&prepared.preview, &choices.resolutions)?;
        Ok(Some(choices))
    }

    fn decode_retained(&self, core: &PreparedRebaseWorkspace<'repo>) -> Result<Choices<P>> {
        let decision = core.retained_decision().ok_or(Error::Invalid(
            "native rebase step has no retained decision",
        ))?;
        if decision.decision_profile != P::DECISION_PROFILE {
            return Err(Error::Invalid("unsupported native rebase decision profile"));
        }
        self.check_decision_bytes(decision.payload.len())?;
        check_retained_context::<P>(
            core.genesis(),
            core.step_context(decision.context.adapter_context_commitment)?,
            decision,
        )?;
        let payload_bytes = decision.payload.len();
        let staging = checked_add(
            checked_add(payload_bytes, size_of::<Choices<P>>())?,
            self.limits
                .max_decision_choices
                .min(payload_bytes / 33)
                .checked_mul(size_of::<P::Resolution>() + 128)
                .ok_or(Error::Limit("native rebase choice staging"))?,
        )?;
        let lease = self.native.reserve_rebase_bytes(staging)?;
        let (plan, resolutions) = P::decode(
            &decision.payload,
            self.limits.max_decision_choices,
            self.limits.max_decision_bytes,
        )?;
        Ok(Choices {
            _lease: lease,
            plan,
            resolutions,
        })
    }

    /// Rebuild the exact native plan from audited retained choices, then publish
    /// the model and mapping atomically, or prove a genuinely empty result and
    /// append only a Skip. Explicit structural-only acceptance is mandatory.
    /// Exact retries reuse all arguments and the pre-completion checkpoint.
    pub(crate) fn complete_step(
        &mut self,
        checkpoint: ContentId,
        model_transaction: TransactionId,
        completion_transaction: TransactionId,
        message: String,
        allow_unvalidated: bool,
    ) -> Result<Outcome> {
        if !allow_unvalidated {
            return Err(Error::Invalid(
                "native replay requires explicit unvalidated acceptance",
            ));
        }
        let core = self.prepare_core(checkpoint)?;
        let _core_lease = self.retain_core(&core)?;
        let expected = core.step_context(ContentId::from_bytes([0; 32]))?;
        let decoded = self.decode_retained(&core)?;
        let advance_main = expected.index == self.next_index;
        // A historical retry proves its own immutable result without staging an
        // old patch against this facade's newer mapped candidate. A reopened
        // owner at the retained predecessor still advances its logical step once.
        let mapped = self.mapped.as_ref().filter(|_| advance_main);
        let mut historical = if advance_main {
            None
        } else {
            Some(self.native.open_rebase_history(expected.original_parent)?)
        };
        let session = historical.as_mut().unwrap_or(&mut self.native);
        if session.baseline().revision != expected.original_parent {
            return Err(Error::Invalid("native rebase baseline mismatch"));
        }
        let preview = session.prepare_integration(
            expected.mapped_parent,
            expected.original,
            self.limits.preview,
        )?;
        if decoded.plan != preview.plan().id {
            return Err(Error::Invalid("native rebase retained plan mismatch"));
        }
        // Endpoint producers finish under the owning preview's retained lease.
        // Reserve index work separately before its borrowed delta metadata;
        // core, choices, preview and candidate retain their own shared charges.
        let _index_lease = mapped
            .map(|index| {
                index.reserve(
                    session,
                    expected.mapped_parent,
                    self.limits.preview.max_candidate_changes,
                )
            })
            .transpose()?;
        let (candidate, patch) = P::candidate(
            &preview,
            session,
            &decoded.resolutions,
            model_transaction,
            &message,
            mapped,
        )?;
        let advance = preview.prepare_rebase_advance(session)?;
        let result: Result<Outcome> = match candidate {
            RebaseIntegrationCandidate::Changed(candidate) => {
                // Retain both native leases until the atomic writer returns.
                self.repository
                    .apply_rebase_step(&core, candidate.request(), completion_transaction)
                    .map(|(model, completion)| Outcome {
                        disposition: Disposition::Applied,
                        checkpoint: completion.revision,
                        model: Some(model),
                        completion,
                        semantically_validated: false,
                    })
                    .map_err(Error::from)
            }
            RebaseIntegrationCandidate::Empty(_evidence) => self
                .repository
                .skip_rebase_step(&core, completion_transaction)
                .map(|completion| Outcome {
                    disposition: Disposition::Skipped,
                    checkpoint: completion.revision,
                    model: None,
                    completion,
                    semantically_validated: false,
                })
                .map_err(Error::from),
        };
        let result = match result {
            Ok(result) => result,
            Err(error) => {
                if matches!(error, Error::Core(gitb_core::Error::StorageUncertain(_))) {
                    advance.retire();
                }
                return Err(error);
            }
        };
        // All fallible validation precedes the durable acknowledgement. The
        // private handoff carries exact endpoint evidence, not public summaries.
        advance.acknowledge();
        if advance_main {
            if let (Some(patch), Some(model)) = (patch, &result.model) {
                self.mapped
                    .as_mut()
                    .expect("indexed main step owns its mapped index")
                    .acknowledge(patch, model.revision);
            }
            // A genuine Skip does not create a model revision or change
            // the mapped source. Its staged empty overlay is discarded.
            self.next_index += 1;
        }
        Ok(result)
    }
}
