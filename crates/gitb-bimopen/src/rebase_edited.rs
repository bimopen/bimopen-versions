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
    Result,
    delta_merge::DeltaMergePlan,
    rebase_driver::{self as driver, Edited},
    reference_index::{IndexLimits, ReferenceIndex},
    repository::session::{
        BaselineSummary, PendingUsage, SessionLimits,
        integration::{IntegrationPreviewLimits, IntegrationPreviewWork},
    },
    resolution::RecordResolution,
};
use gitb_core::{
    ContentId, MaintenanceLimits, Receipt, Repository, TransactionId,
    rebase_data::RebaseStepContext,
};
use serde::Serialize;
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

/// Privately prepared native replay, bound to this exact facade and handle.
pub struct PreparedNativeRebaseStep<'repo> {
    inner: driver::Step<'repo>,
}
impl PreparedNativeRebaseStep<'_> {
    pub fn plan(&self) -> &DeltaMergePlan {
        self.inner.plan()
    }
    pub fn context(&self) -> &RebaseStepContext {
        self.inner.context()
    }
    pub fn work(&self) -> IntegrationPreviewWork {
        self.inner.work()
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

/// Audited native choices, retained under the shared pending budget.
pub struct PreparedNativeRebaseChoices {
    inner: driver::Choices<Edited>,
}
impl PreparedNativeRebaseChoices {
    pub fn resolutions(&self) -> &[RecordResolution] {
        self.inner.resolutions()
    }
}

pub struct NativeRebaseSession<'repo> {
    driver: driver::Driver<'repo, Edited>,
}
impl<'repo> NativeRebaseSession<'repo> {
    /// Open an Active checkpoint; native tuple and complete baseline are checked.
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
        limits: NativeRebaseLimits,
        indexed: Option<IndexLimits>,
    ) -> Result<Self> {
        Ok(Self {
            driver: driver::Driver::open_inner(
                repository,
                genesis,
                checkpoint,
                driver::DriverLimits {
                    session: limits.session,
                    preview: limits.preview,
                    maintenance: limits.maintenance,
                    max_decision_choices: limits.max_decision_choices,
                    max_decision_bytes: limits.max_decision_bytes,
                },
                indexed,
            )?,
        })
    }
    pub fn baseline(&self) -> BaselineSummary {
        self.driver.baseline()
    }
    pub fn pending(&self) -> Result<PendingUsage> {
        self.driver.pending()
    }
    pub fn prepare_step(&self, checkpoint: ContentId) -> Result<PreparedNativeRebaseStep<'repo>> {
        self.driver
            .prepare_step(checkpoint)
            .map(|inner| PreparedNativeRebaseStep { inner })
    }
    /// Persist partial/full choices; retain original input for an exact old retry.
    pub fn record_decision(
        &self,
        prepared: &PreparedNativeRebaseStep<'repo>,
        resolutions: &[RecordResolution],
        transaction: TransactionId,
    ) -> Result<Receipt> {
        self.driver
            .record_decision(&prepared.inner, resolutions, transaction)
    }
    /// Rederive the private native plan before exposing retained choice input.
    pub fn retained_choices(
        &self,
        prepared: &PreparedNativeRebaseStep<'repo>,
    ) -> Result<Option<PreparedNativeRebaseChoices>> {
        self.driver
            .retained_choices(&prepared.inner)
            .map(|rows| rows.map(|inner| PreparedNativeRebaseChoices { inner }))
    }
    /// Atomically apply the exact candidate or append a genuine empty-result Skip.
    /// Structural-only acceptance is explicit; historical retries never rewind.
    pub fn complete_step(
        &mut self,
        checkpoint: ContentId,
        model_transaction: TransactionId,
        completion_transaction: TransactionId,
        message: String,
        allow_unvalidated: bool,
    ) -> Result<NativeRebaseOutcome> {
        self.driver
            .complete_step(
                checkpoint,
                model_transaction,
                completion_transaction,
                message,
                allow_unvalidated,
            )
            .map(|outcome| NativeRebaseOutcome {
                disposition: match outcome.disposition {
                    driver::Disposition::Applied => NativeRebaseDisposition::Applied,
                    driver::Disposition::Skipped => NativeRebaseDisposition::Skipped,
                },
                model: outcome.model,
                completion: outcome.completion,
                checkpoint: outcome.checkpoint,
                semantically_validated: outcome.semantically_validated,
            })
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
        self.inner.driver.candidate_revision()
    }
    /// Incomplete dependency diagnostics; this does not certify model semantics.
    pub fn candidate_index(&self) -> Result<&ReferenceIndex> {
        self.inner.driver.candidate_index()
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
