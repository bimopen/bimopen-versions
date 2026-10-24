// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Selected immutable local-save recovery with an adapter-owned continuation.
use super::{
    JournalLimits, JournaledBatchReceipt, PreparedJournal, VerifiedJournalIntent,
    completion_request, decode_journal, own,
};
use crate::{
    Error, Result,
    repository::session::{
        BaselineSummary, NativeEditSession, PendingUsage, PreparedNativeBatch, SessionLimits,
    },
};
use gitb_core::{ContentId, LocalDraftCapabilities, ProjectId, Repository};

#[derive(Clone, Copy, Debug)]
pub struct SelectedSaveRequest<'a> {
    pub lane: &'a str,
    pub revision: ContentId,
    pub project: ProjectId,
    pub consumer: [u8; 16],
    pub generation: u64,
    pub capabilities: LocalDraftCapabilities,
}
#[derive(Clone, Copy, Debug)]
pub struct SelectedSaveLimits {
    pub journal: JournalLimits,
    pub session: SessionLimits,
    /// Logical recovery buffers plus complete native pending/preimage caps.
    /// Full baseline identity/parser state, core replay/tree scratch, caches
    /// and allocator slack remain separate; this is not total process RSS.
    pub max_staged_bytes: usize,
}
impl Default for SelectedSaveLimits {
    fn default() -> Self {
        Self {
            journal: JournalLimits::default(),
            session: SessionLimits::default(),
            max_staged_bytes: 512 << 20,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectedSaveKind {
    PendingNoModel,
    ModelOnly,
    Completed,
}
/// Historical observations, not editor consumption or atomic-origin proof.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SelectedSaveFacts {
    kind: SelectedSaveKind,
    selected: ContentId,
    stage: ContentId,
    model: Option<ContentId>,
    completion: Option<ContentId>,
    consumer: [u8; 16],
    generation: u64,
}
impl SelectedSaveFacts {
    pub fn kind(self) -> SelectedSaveKind {
        self.kind
    }
    pub fn selected_revision(self) -> ContentId {
        self.selected
    }
    pub fn stage_revision(self) -> ContentId {
        self.stage
    }
    pub fn model_revision(self) -> Option<ContentId> {
        self.model
    }
    pub fn completion_revision(self) -> Option<ContentId> {
        self.completion
    }
    pub fn consumer(self) -> [u8; 16] {
        self.consumer
    }
    pub fn generation(self) -> u64 {
        self.generation
    }
}
/// Owns actual native preparation and verified intent; no mutable session or
/// caller-built evidence escapes. Opening is read-only. Resuming is explicit.
pub struct SelectedNativeSave<'repo> {
    session: NativeEditSession<'repo>,
    prepared: PreparedNativeBatch,
    journal: PreparedJournal,
    intent: VerifiedJournalIntent,
    facts: SelectedSaveFacts,
}
impl<'repo> SelectedNativeSave<'repo> {
    pub fn open(
        repository: &'repo Repository,
        selected: SelectedSaveRequest<'_>,
        limits: SelectedSaveLimits,
    ) -> Result<Self> {
        repository.check_storage_health()?;
        repository.check_local_draft_capabilities(selected.capabilities)?;
        if repository.project() != selected.project {
            return Err(Error::Invalid("selected save project mismatch"));
        }
        repository.head(selected.lane)?;
        let revision = repository.bounded_revision(selected.revision)?;
        if revision.project != selected.project {
            return Err(Error::Invalid("selected save revision project mismatch"));
        }
        // Sixty-four frame widths cover two decoded batches, request copies,
        // canonical encoders and row metadata (minimum eleven framing bytes).
        // A tiny replacement can probe a large old value: reserve the full
        // configured native preimage and outstanding-operation allowances too.
        let native_allowance = limits
            .session
            .max_pending_bytes
            .checked_add(limits.session.max_preimage_bytes)
            .and_then(|n| n.checked_add(64 << 10))
            .ok_or(Error::Limit("selected save staging"))?;
        let allowance = limits
            .max_staged_bytes
            .checked_sub(native_allowance)
            .ok_or(Error::Limit("selected save staging"))?;
        let read_cap = limits.journal.max_envelope_bytes.min(allowance / 64);
        let frame = repository
            .value_bounded(selected.revision, super::KEY, read_cap)?
            .ok_or(Error::Invalid("missing selected save record"))?;
        let staged = frame
            .len()
            .checked_mul(64)
            .and_then(|n| n.checked_add(native_allowance))
            .ok_or(Error::Limit("selected save staging"))?;
        if staged > limits.max_staged_bytes {
            return Err(Error::Limit("selected save staging"));
        }
        let journal_limits = JournalLimits {
            max_envelope_bytes: limits.journal.max_envelope_bytes,
            max_staging_bytes: limits
                .journal
                .max_staging_bytes
                .min(limits.max_staged_bytes),
        };
        let decoded = decode_journal(&frame, journal_limits)?;
        if decoded.plan.branch != selected.lane
            || decoded.plan.consumer != selected.consumer
            || decoded.plan.generation != selected.generation
            || decoded.batch.project != selected.project
        {
            return Err(Error::Invalid("selected save journal context mismatch"));
        }
        let claimed = decoded.model_revision;
        let mut pending = if claimed.is_some() {
            own(&frame[..frame.len() - 32])?
        } else {
            own(&frame)?
        };
        pending[8] = 0; // Complete canonical framing was validated above.
        let session = NativeEditSession::open(
            repository,
            decoded.batch.branch.clone(),
            decoded.batch.expected_head,
            limits.session,
        )?;
        let second = decode_journal(&pending, journal_limits)?;
        let prepared = session.prepare(second.batch)?;
        let journal =
            session.prepare_journal(&prepared, &decoded.batch, decoded.plan, journal_limits)?;
        if journal.envelope() != pending {
            return Err(Error::Invalid("selected save model request mismatch"));
        }
        let intent = session
            .retained_journal_intent(&prepared, &journal)?
            .ok_or(Error::Invalid("missing selected save intent"))?;
        let stage = intent.intent_revision();
        if claimed.is_some() {
            if revision.parent != Some(stage) {
                return Err(Error::Invalid(
                    "selected outcome intent predecessor mismatch",
                ));
            }
        } else if selected.revision != stage {
            return Err(Error::Invalid(
                "selected pending revision is not its intent",
            ));
        }
        let model = session
            .retained_receipt(&prepared)?
            .map(|receipt| receipt.receipt.revision);
        let mut completion = None;
        if let Some(model) = model {
            let request = completion_request(&journal, &intent, model)?;
            if let Some(receipt) =
                repository.retained_draft_receipt_capabilities(&request, selected.capabilities)?
            {
                if let Err(error) = repository.verify_draft_revision(
                    receipt.revision,
                    &request,
                    repository.draft_limits(),
                ) {
                    session.owner.retire();
                    return Err(error.into());
                }
                completion = Some(receipt.revision);
            }
            if let Some(claimed) = claimed
                && (claimed != model
                    || completion != Some(selected.revision)
                    || request.changes[0].value.as_deref() != Some(frame.as_slice()))
            {
                return Err(Error::Invalid(
                    "selected outcome lacks exact native correspondence",
                ));
            }
        } else if claimed.is_some() {
            return Err(Error::Invalid(
                "selected outcome has no verified native model",
            ));
        }
        session.ready()?;
        repository.check_local_draft_capabilities(selected.capabilities)?;
        let kind = if completion.is_some() {
            SelectedSaveKind::Completed
        } else if model.is_some() {
            SelectedSaveKind::ModelOnly
        } else {
            SelectedSaveKind::PendingNoModel
        };
        Ok(Self {
            session,
            prepared,
            journal,
            intent,
            facts: SelectedSaveFacts {
                kind,
                selected: selected.revision,
                stage,
                model,
                completion,
                consumer: selected.consumer,
                generation: selected.generation,
            },
        })
    }
    pub fn facts(&self) -> SelectedSaveFacts {
        self.facts
    }
    pub fn baseline(&self) -> BaselineSummary {
        self.session.baseline()
    }
    pub fn pending(&self) -> Result<PendingUsage> {
        self.session.pending()
    }
    /// Bind this owner to the actual recovering handle and current full format.
    /// Portable capabilities alone never certify original-machine identity.
    pub fn check_context(
        &self,
        repository: &Repository,
        capabilities: LocalDraftCapabilities,
        consumer: [u8; 16],
        generation: u64,
    ) -> Result<()> {
        if !std::ptr::eq(self.session.owner.repository(), repository)
            || self.session.owner.capabilities() != capabilities
            || self.facts.consumer != consumer
            || self.facts.generation != generation
        {
            return Err(Error::Invalid("selected save owner context mismatch"));
        }
        self.session.ready()
    }
    /// Explicitly publish an unresolved pending pair, or verify a historical
    /// completed pair. A model-only state is never silently repaired. A miss
    /// during opening was not a reservation; core admission guards later races.
    pub fn resume_atomic(&mut self) -> Result<JournaledBatchReceipt> {
        let receipt = match self.facts.kind {
            SelectedSaveKind::PendingNoModel => {
                self.session
                    .commit_with_journal(&self.prepared, &self.journal, &self.intent)?
            }
            SelectedSaveKind::ModelOnly | SelectedSaveKind::Completed => self
                .session
                .retained_journal_receipt(&self.prepared, &self.journal, &self.intent)?
                .ok_or(Error::Invalid("selected save historical outcome is absent"))?,
        };
        // Only fixed Copy fields follow a genuine fresh durable ACK. No I/O,
        // allocation, callback or fallible validation is introduced afterward.
        self.facts.kind = SelectedSaveKind::Completed;
        self.facts.model = Some(receipt.model.receipt.revision);
        self.facts.completion = Some(receipt.journal.revision);
        Ok(receipt)
    }
}
