// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Guarded linear replay with durable edited whole-record conflict choices.
//!
//! This adapter checks native envelopes, placement and quotas. It does not check
//! geometry, model references, permanent identity, or establish author identity.
//! Core preparation still verifies complete selected immutable history. An old
//! checkpoint retry fully opens its historical native baseline, sharing the
//! live session's pending budget; it never rewinds the current native cursor.
use crate::{
    Error, Result,
    delta_merge::DeltaMergePlan,
    rebase_edited_decision as rebase_decision,
    reference_index::{IndexLimits, ReferenceIndex},
    repository::session::{
        BaselineSummary, NativeEditSession, PendingLease, PendingUsage, SessionLimits,
        integration::{
            IntegrationPreviewLimits, IntegrationPreviewWork, PreparedNativeIntegration,
            RebaseIntegrationCandidate,
        },
        rebase_index::MappedRebaseIndex,
    },
    resolution::RecordResolution,
};
use gitb_core::{
    ContentId, MaintenanceLimits, PreparedRebaseWorkspace, Receipt, Repository, TransactionId,
    rebase_data::{RebaseDecision, RebaseMode, RebasePhase, RebasePlan, RebaseStepContext},
};
use serde::Serialize;
use std::{mem::size_of, sync::Arc};

pub const NATIVE_REBASE_ADAPTER_PROFILE: u16 = 2;

#[derive(Clone, Copy, Debug)]
pub struct NativeRebaseLimits {
    pub session: SessionLimits,
    pub preview: IntegrationPreviewLimits,
    /// Full core history/closure bounds, separate from native delta work.
    pub maintenance: MaintenanceLimits,
    pub max_decision_choices: usize,
    pub max_decision_bytes: usize,
}
impl Default for NativeRebaseLimits {
    fn default() -> Self {
        Self {
            session: SessionLimits::default(),
            preview: IntegrationPreviewLimits::default(),
            maintenance: MaintenanceLimits::default(),
            max_decision_choices: 10_000,
            max_decision_bytes: 1 << 20,
        }
    }
}
struct Association;

/// A privately prepared native plan, tied to this exact facade and core handle.
/// Its public reports cannot be imported as native validation evidence.
pub struct PreparedNativeRebaseStep<'repo> {
    association: Arc<Association>,
    core: PreparedRebaseWorkspace<'repo>,
    _core_lease: PendingLease,
    preview: PreparedNativeIntegration,
    context: RebaseStepContext,
}
impl PreparedNativeRebaseStep<'_> {
    pub fn plan(&self) -> &DeltaMergePlan {
        self.preview.plan()
    }
    /// Endpoint context for inspection. The adapter hash identifies the preview;
    /// a recorded decision binds its canonical choices and introduction instead.
    pub fn context(&self) -> &RebaseStepContext {
        &self.context
    }
    pub fn work(&self) -> IntegrationPreviewWork {
        self.preview.work()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NativeRebaseDisposition {
    Applied,
    Skipped,
}

#[derive(Debug, Serialize)]
pub struct NativeRebaseOutcome {
    pub disposition: NativeRebaseDisposition,
    pub model: Option<Receipt>,
    pub completion: Receipt,
    pub checkpoint: ContentId,
    pub semantically_validated: bool,
}

/// Audited, bounded user choices, held under the shared pending budget.
/// Their content remains input to native candidate validation, not a certificate.
pub struct PreparedNativeRebaseChoices {
    _lease: PendingLease,
    plan: ContentId,
    resolutions: Vec<RecordResolution>,
}
impl PreparedNativeRebaseChoices {
    pub fn resolutions(&self) -> &[RecordResolution] {
        &self.resolutions
    }
}

pub struct NativeRebaseSession<'repo> {
    repository: &'repo Repository,
    genesis: ContentId,
    plan: ContentId,
    next_index: u32,
    native: NativeEditSession<'repo>,
    mapped: Option<MappedRebaseIndex>,
    association: Arc<Association>,
    limits: NativeRebaseLimits,
}

fn supported(plan: &RebasePlan) -> Result<()> {
    if plan.adapter_profile != NATIVE_REBASE_ADAPTER_PROFILE
        || plan.native_codec != 2
        || plan.projection != 1
        || plan.replay_mode != RebaseMode::LinearSource
    {
        return Err(Error::Invalid("unsupported native rebase profile"));
    }
    Ok(())
}
fn checked_add(a: usize, b: usize) -> Result<usize> {
    a.checked_add(b)
        .ok_or(Error::Limit("native rebase decision staging"))
}

impl<'repo> NativeRebaseSession<'repo> {
    /// Open an already started generic guarded operation at an Active checkpoint.
    /// The native format tuple is checked before opening its complete baseline.
    pub fn open(
        repository: &'repo Repository,
        genesis: ContentId,
        checkpoint: ContentId,
        limits: NativeRebaseLimits,
    ) -> Result<Self> {
        Self::open_inner(repository, genesis, checkpoint, limits, None)
    }

    fn open_inner(
        repository: &'repo Repository,
        genesis: ContentId,
        checkpoint: ContentId,
        mut limits: NativeRebaseLimits,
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
        if limits.max_decision_choices > rebase_decision::MAX_CHOICES
            || limits.max_decision_bytes > rebase_decision::MAX_PAYLOAD_BYTES
        {
            return Err(Error::Limit("native rebase decision limits"));
        }
        let core = repository.prepare_rebase_workspace(genesis, checkpoint, limits.maintenance)?;
        supported(core.plan())?;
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
        })
    }
    pub fn baseline(&self) -> BaselineSummary {
        self.native.baseline()
    }
    pub fn pending(&self) -> Result<PendingUsage> {
        self.native.pending()
    }

    fn prepare_core(&self, checkpoint: ContentId) -> Result<PreparedRebaseWorkspace<'repo>> {
        self.native.check_rebase_ready()?;
        let core = self.repository.prepare_rebase_workspace(
            self.genesis,
            checkpoint,
            self.limits.maintenance,
        )?;
        supported(core.plan())?;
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
            size_of::<PreparedNativeRebaseStep<'_>>(),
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

    pub fn prepare_step(&self, checkpoint: ContentId) -> Result<PreparedNativeRebaseStep<'repo>> {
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
        Ok(PreparedNativeRebaseStep {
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
    pub fn record_decision(
        &self,
        prepared: &PreparedNativeRebaseStep<'repo>,
        resolutions: &[RecordResolution],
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
        let bytes = rebase_decision::encoded_len(resolutions)?;
        self.check_decision_bytes(bytes)?;
        // Cover sorted choices, validation sets, canonical payload and outer
        // decision framing before any input-sized adapter allocation.
        let staging = checked_add(
            checked_add(
                checked_add(
                    bytes
                        .checked_mul(2)
                        .ok_or(Error::Limit("native rebase decision staging"))?,
                    304,
                )?,
                count
                    .checked_mul(size_of::<RecordResolution>() + 128)
                    .ok_or(Error::Limit("native rebase choice staging"))?,
            )?,
            prepared
                .plan()
                .conflicts
                .len()
                .checked_mul(size_of::<ContentId>() * 2)
                .ok_or(Error::Limit("native rebase conflict staging"))?,
        )?;
        let _lease = self.native.reserve_rebase_bytes(staging)?;
        prepared.preview.validate_record_resolutions(resolutions)?;
        let mut choices = resolutions.to_vec();
        choices.sort_by_key(|choice| choice.conflict);
        let payload = rebase_decision::encode(prepared.plan().id, &choices)?;
        let mut context = prepared.core.step_context(ContentId::from_bytes([0; 32]))?;
        context.adapter_context_commitment =
            rebase_decision::context_commitment(self.genesis, &context, &payload)?;
        let decision = RebaseDecision {
            context,
            decision_profile: rebase_decision::DECISION_PROFILE,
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
    pub fn retained_choices(
        &self,
        prepared: &PreparedNativeRebaseStep<'repo>,
    ) -> Result<Option<PreparedNativeRebaseChoices>> {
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
        let bytes = checked_add(
            prepared
                .plan()
                .conflicts
                .len()
                .checked_mul(size_of::<ContentId>() * 2)
                .ok_or(Error::Limit("native rebase conflict staging"))?,
            choices
                .resolutions
                .len()
                .checked_mul(size_of::<ContentId>())
                .ok_or(Error::Limit("native rebase conflict staging"))?,
        )?;
        let _validation = self.native.reserve_rebase_bytes(bytes)?;
        prepared
            .preview
            .validate_record_resolutions(&choices.resolutions)?;
        Ok(Some(choices))
    }

    fn decode_retained(
        &self,
        core: &PreparedRebaseWorkspace<'repo>,
    ) -> Result<PreparedNativeRebaseChoices> {
        let decision = core.retained_decision().ok_or(Error::Invalid(
            "native rebase step has no retained decision",
        ))?;
        if decision.decision_profile != rebase_decision::DECISION_PROFILE {
            return Err(Error::Invalid("unsupported native rebase decision profile"));
        }
        self.check_decision_bytes(decision.payload.len())?;
        let mut expected = core.step_context(decision.context.adapter_context_commitment)?;
        // The core audit proves the retained decision's actual introduction.
        // It is intentionally older than this post-decision checkpoint.
        expected.workspace_predecessor = decision.context.workspace_predecessor;
        if expected != decision.context
            || rebase_decision::context_commitment(
                self.genesis,
                &decision.context,
                &decision.payload,
            )? != decision.context.adapter_context_commitment
        {
            return Err(Error::Invalid("native rebase retained context mismatch"));
        }
        let payload_bytes = decision.payload.len();
        let staging = checked_add(
            checked_add(payload_bytes, size_of::<PreparedNativeRebaseChoices>())?,
            self.limits
                .max_decision_choices
                .min(payload_bytes / 33)
                .checked_mul(size_of::<RecordResolution>() + 128)
                .ok_or(Error::Limit("native rebase choice staging"))?,
        )?;
        let lease = self.native.reserve_rebase_bytes(staging)?;
        let decoded = rebase_decision::decode(
            &decision.payload,
            self.limits.max_decision_choices,
            self.limits.max_decision_bytes,
        )?;
        Ok(PreparedNativeRebaseChoices {
            _lease: lease,
            plan: decoded.plan,
            resolutions: decoded.resolutions,
        })
    }

    /// Rebuild the exact native plan from audited retained choices, then publish
    /// the model and mapping atomically, or prove a genuinely empty result and
    /// append only a Skip. Explicit structural-only acceptance is mandatory.
    /// Exact retries reuse all arguments and the pre-completion checkpoint.
    pub fn complete_step(
        &mut self,
        checkpoint: ContentId,
        model_transaction: TransactionId,
        completion_transaction: TransactionId,
        message: String,
        allow_unvalidated: bool,
    ) -> Result<NativeRebaseOutcome> {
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
        let (candidate, patch) = if let Some(index) = mapped {
            preview.prepare_edited_rebase_candidate_observed(
                session,
                &decoded.resolutions,
                model_transaction,
                &message,
                |changes| index.stage(changes).map(Some),
            )?
        } else {
            (
                preview.prepare_edited_rebase_candidate(
                    session,
                    &decoded.resolutions,
                    model_transaction,
                    &message,
                )?,
                None,
            )
        };
        let advance = preview.prepare_rebase_advance(session)?;
        let result: Result<NativeRebaseOutcome> = match candidate {
            RebaseIntegrationCandidate::Changed(candidate) => {
                // Retain both native leases until the atomic writer returns.
                self.repository
                    .apply_rebase_step(&core, candidate.request(), completion_transaction)
                    .map(|(model, completion)| NativeRebaseOutcome {
                        disposition: NativeRebaseDisposition::Applied,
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
                .map(|completion| NativeRebaseOutcome {
                    disposition: NativeRebaseDisposition::Skipped,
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

/// Guarded replay with a diagnostic recognized-reference index of the mapped
/// candidate. The original source cursor and the candidate are distinct model
/// lineages. No mutable native escape or public imported proof is exposed.
pub struct IndexedNativeRebaseSession<'repo> {
    inner: NativeRebaseSession<'repo>,
}
impl<'repo> IndexedNativeRebaseSession<'repo> {
    /// Open an Active logical checkpoint. Both original-parent and mapped-parent
    /// snapshots are fully validated; the candidate index is built only once.
    /// Historical checkpoints support exact retained completion recognition.
    pub fn open(
        repository: &'repo Repository,
        genesis: ContentId,
        checkpoint: ContentId,
        limits: NativeRebaseLimits,
        index: IndexLimits,
    ) -> Result<Self> {
        Ok(Self {
            inner: NativeRebaseSession::open_inner(
                repository,
                genesis,
                checkpoint,
                limits,
                Some(index),
            )?,
        })
    }
    /// Original-parent baseline used to reconstruct the next source change.
    pub fn source_baseline(&self) -> BaselineSummary {
        self.inner.baseline()
    }
    /// Exact mapped candidate acknowledged by this logical owner, without a
    /// promise of continuous physical branch-head freshness.
    pub fn candidate_revision(&self) -> Result<ContentId> {
        self.inner.native.check_rebase_ready()?;
        Ok(self
            .inner
            .mapped
            .as_ref()
            .expect("indexed rebase owner")
            .revision())
    }
    /// Incomplete dependency diagnostics; this does not certify model semantics.
    pub fn candidate_index(&self) -> Result<&ReferenceIndex> {
        self.inner.native.check_rebase_ready()?;
        Ok(self
            .inner
            .mapped
            .as_ref()
            .expect("indexed rebase owner")
            .index())
    }
    pub fn pending(&self) -> Result<PendingUsage> {
        self.inner.pending()
    }
    pub fn prepare_step(&self, checkpoint: ContentId) -> Result<PreparedNativeRebaseStep<'repo>> {
        self.inner.prepare_step(checkpoint)
    }
    pub fn record_decision(
        &self,
        prepared: &PreparedNativeRebaseStep<'repo>,
        resolutions: &[RecordResolution],
        transaction: TransactionId,
    ) -> Result<Receipt> {
        self.inner
            .record_decision(prepared, resolutions, transaction)
    }
    pub fn retained_choices(
        &self,
        prepared: &PreparedNativeRebaseStep<'repo>,
    ) -> Result<Option<PreparedNativeRebaseChoices>> {
        self.inner.retained_choices(prepared)
    }
    /// Stage the complete resolved candidate's index before atomic Apply/Skip.
    /// Native cursor and index handoffs after acknowledgment are infallible.
    pub fn complete_step(
        &mut self,
        checkpoint: ContentId,
        model_transaction: TransactionId,
        completion_transaction: TransactionId,
        message: String,
        allow_unvalidated: bool,
    ) -> Result<NativeRebaseOutcome> {
        self.inner.complete_step(
            checkpoint,
            model_transaction,
            completion_transaction,
            message,
            allow_unvalidated,
        )
    }
}
