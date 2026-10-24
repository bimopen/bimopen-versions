// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Typed single-use local native-save journal templates. No editor-consumption,
//! lane ownership, semantic-validity or historical atomic-origin certification.
#[path = "journal_codec.rs"]
mod codec;
#[cfg(test)]
#[path = "journal_intent_tests.rs"]
mod intent_tests;
#[path = "journal_recovery.rs"]
pub mod recovery;
use super::owner_error;
use super::{
    Association, BatchReceipt, NativeBatch, NativeEditSession, PendingLease, PreparedNativeBatch,
    add, fatal_core_error, validate_key,
};
use crate::{Error, Result};
use gitb_core::{Change, CommitRequest, ContentId, ElementId, Receipt, TransactionId};
use sha2::{Digest, Sha256};
use std::mem::size_of;

const KEY: ElementId = ElementId::from_bytes(*b"GB-native-save01");
const INTENT_MESSAGE: &str = "Record local native save intent";
const COMPLETION_MESSAGE: &str = "Record local native save outcome";

#[derive(Clone, Debug)]
pub struct JournalPlan {
    pub branch: String,
    pub intent_transaction: TransactionId,
    pub completion_transaction: TransactionId,
    pub consumer: [u8; 16],
    pub generation: u64,
}
#[derive(Clone, Copy, Debug)]
pub struct JournalLimits {
    pub max_envelope_bytes: usize,
    /// Logical retained and transient payload/metadata allowance, not allocator
    /// slack, caller buffers, native writer memory, caches or process RSS.
    pub max_staging_bytes: usize,
}
impl Default for JournalLimits {
    fn default() -> Self {
        Self {
            max_envelope_bytes: 16 << 20,
            max_staging_bytes: 256 << 20,
        }
    }
}
/// Bounded decoded data. Public fields are diagnostics, never admission proof.
#[derive(Debug)]
pub struct DecodedJournal {
    pub plan: JournalPlan,
    pub batch: NativeBatch,
    pub model_request: ContentId,
    pub model_revision: Option<ContentId>,
}
/// Decode canonical profile-1 pending/completed bytes without repository access.
/// All variable lengths, ordering and aggregate owned output are checked before
/// allocation. This does not establish a genuine stored intent or model result.
pub fn decode_journal(bytes: &[u8], limits: JournalLimits) -> Result<DecodedJournal> {
    codec::decode(bytes, limits)
}

pub struct PreparedJournal {
    association: Association,
    model_request: ContentId,
    binding: ContentId,
    plan: JournalPlan,
    stage: CommitRequest,
    completion: Vec<u8>,
    _lease: PendingLease,
}
impl PreparedJournal {
    pub fn plan(&self) -> &JournalPlan {
        &self.plan
    }
    pub fn commitment(&self) -> ContentId {
        self.binding
    }
    pub fn envelope(&self) -> &[u8] {
        self.stage.changes[0]
            .value
            .as_deref()
            .expect("private journal intent")
    }
}
impl std::fmt::Debug for PreparedJournal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreparedJournal")
            .field("commitment", &self.binding)
            .field("plan", &self.plan)
            .finish_non_exhaustive()
    }
}
pub struct VerifiedJournalIntent {
    association: Association,
    binding: ContentId,
    intent_revision: ContentId,
    consumer: [u8; 16],
    generation: u64,
    _lease: PendingLease,
}
impl VerifiedJournalIntent {
    pub fn intent_revision(&self) -> ContentId {
        self.intent_revision
    }
    pub fn consumer(&self) -> [u8; 16] {
        self.consumer
    }
    pub fn generation(&self) -> u64 {
        self.generation
    }
}
impl std::fmt::Debug for VerifiedJournalIntent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VerifiedJournalIntent")
            .field("intent_revision", &self.intent_revision)
            .field("commitment", &self.binding)
            .finish_non_exhaustive()
    }
}
#[derive(Debug, serde::Serialize)]
pub struct JournaledBatchReceipt {
    pub model: BatchReceipt,
    pub journal: Receipt,
    pub intent_revision: ContentId,
    pub consumer: [u8; 16],
    pub generation: u64,
}
fn own(bytes: &[u8]) -> Result<Vec<u8>> {
    let mut value = Vec::new();
    value
        .try_reserve_exact(bytes.len())
        .map_err(|_| Error::Limit("native journal allocation"))?;
    value.extend_from_slice(bytes);
    Ok(value)
}
fn text(value: &str) -> Result<String> {
    String::from_utf8(own(value.as_bytes())?).map_err(|_| Error::Invalid("native journal UTF-8"))
}
fn request(
    branch: &str,
    transaction: TransactionId,
    expected_head: Option<ContentId>,
    expected: Option<ContentId>,
    value: Vec<u8>,
    message: &str,
) -> Result<CommitRequest> {
    let mut changes = Vec::new();
    changes
        .try_reserve_exact(1)
        .map_err(|_| Error::Limit("native journal request allocation"))?;
    changes.push(Change {
        element: KEY,
        expected,
        value: Some(value),
    });
    Ok(CommitRequest {
        branch: text(branch)?,
        transaction,
        expected_head,
        changes,
        message: text(message)?,
    })
}
fn request_size(request: &CommitRequest) -> Result<usize> {
    let mut n = add(
        b"gitb/local-draft-request/v1\0".len() + 16 + 16 + 8 + 33 + 8 + 8,
        add(
            request.branch.len(),
            request.message.len(),
            "native journal staging",
        )?,
        "native journal staging",
    )?;
    for c in &request.changes {
        n = add(n, 16 + 33 + 1, "native journal staging")?;
        if let Some(v) = &c.value {
            n = add(
                n,
                add(8, v.len(), "native journal staging")?,
                "native journal staging",
            )?;
        }
    }
    Ok(n)
}
fn check_limits(
    model: &CommitRequest,
    completion_len: usize,
    core: gitb_core::Limits,
) -> Result<()> {
    if core.max_message_bytes > 4096 {
        return Err(Error::Invalid("unsupported journal core message limit"));
    }
    if INTENT_MESSAGE.len().max(COMPLETION_MESSAGE.len()) > core.max_message_bytes
        || model.message.len() > core.max_message_bytes
    {
        return Err(Error::Limit("native journal message"));
    }
    if completion_len > core.max_value_bytes {
        return Err(Error::Limit("native journal value bytes"));
    }
    if add(model.changes.len(), 1, "native journal paired changes")? > core.max_changes {
        return Err(Error::Limit("native journal paired changes"));
    }
    let mut bytes = completion_len;
    for change in &model.changes {
        if let Some(value) = &change.value {
            if value.len() > core.max_value_bytes {
                return Err(Error::Limit("native journal model value bytes"));
            }
            bytes = add(bytes, value.len(), "native journal paired bytes")?;
        }
    }
    if bytes > core.max_commit_bytes {
        return Err(Error::Limit("native journal paired bytes"));
    }
    Ok(())
}
fn fingerprint(
    session: &NativeEditSession<'_>,
    prepared: &PreparedNativeBatch,
) -> Result<ContentId> {
    Ok(ContentId::hash(&gitb_core::draft::request_bytes(
        session.current.project,
        &prepared.request,
        session.core_limits,
    )?))
}
fn check_prepared(
    session: &NativeEditSession<'_>,
    prepared: &PreparedNativeBatch,
    journal: &PreparedJournal,
) -> Result<()> {
    session.ready()?;
    if !session.owner.association().same_as(&prepared.association)
        || !session.owner.association().same_as(&journal.association)
    {
        return Err(Error::Invalid("native journal belongs to another session"));
    }
    if fingerprint(session, prepared)? != journal.model_request {
        return Err(Error::Invalid("native journal model request mismatch"));
    }
    Ok(())
}
pub(super) fn validate_binding(
    session: &NativeEditSession<'_>,
    prepared: &PreparedNativeBatch,
    journal: &PreparedJournal,
    intent: &VerifiedJournalIntent,
) -> Result<()> {
    check_prepared(session, prepared, journal)?;
    if !session.owner.association().same_as(&intent.association)
        || intent.binding != journal.binding
        || intent.consumer != journal.plan.consumer
        || intent.generation != journal.plan.generation
    {
        return Err(Error::Invalid("native journal intent binding mismatch"));
    }
    Ok(())
}
/// Exactly two copies may coexist during an exclusive mutable session call:
/// one for the pure writer callback and one for raced-retention verification.
/// Their payloads and canonical scratch are prepaid by the template's lease.
pub(super) fn completion_request(
    journal: &PreparedJournal,
    intent: &VerifiedJournalIntent,
    model: ContentId,
) -> Result<CommitRequest> {
    if journal.binding != intent.binding || !journal.association.same_as(&intent.association) {
        return Err(Error::Invalid("native journal completion binding"));
    }
    let mut result = request(
        &journal.plan.branch,
        journal.plan.completion_transaction,
        Some(intent.intent_revision),
        Some(gitb_core::Repository::blob_id(journal.envelope())),
        own(&journal.completion)?,
        COMPLETION_MESSAGE,
    )?;
    stamp_model(&mut result, model);
    Ok(result)
}
/// Private fixed-width stamp: no host callback, allocation, I/O or new framing.
pub(super) fn stamp_model(request: &mut CommitRequest, model: ContentId) {
    let bytes = request.changes[0]
        .value
        .as_mut()
        .expect("private journal completion");
    let start = bytes.len() - 32;
    bytes[start..].copy_from_slice(model.as_bytes());
}
impl NativeEditSession<'_> {
    pub fn prepare_journal(
        &self,
        prepared: &PreparedNativeBatch,
        batch: &NativeBatch,
        plan: JournalPlan,
        limits: JournalLimits,
    ) -> Result<PreparedJournal> {
        self.ready()?;
        if !self.owner.matches(&prepared.association) {
            return Err(Error::Invalid(
                "prepared operation belongs to another native session",
            ));
        }
        if batch.project != prepared.base.project
            || batch.expected_head != prepared.base.revision
            || batch.branch != prepared.request.branch
            || batch.transaction != prepared.request.transaction
            || batch.message != prepared.request.message
            || batch.changes.len() != prepared.request.changes.len()
        {
            return Err(Error::Invalid("native journal batch context"));
        }
        if plan.branch == batch.branch
            || plan.intent_transaction == batch.transaction
            || plan.completion_transaction == batch.transaction
            || plan.intent_transaction == plan.completion_transaction
        {
            return Err(Error::Invalid(
                "native journal distinct branches/transactions",
            ));
        }
        let envelope_len = codec::encoded_len(batch, &plan, limits)?;
        let completed_len = add(envelope_len, 32, "native journal completion bytes")?;
        check_limits(
            &prepared.request,
            completed_len,
            self.owner.repository().draft_limits(),
        )?;
        // A conservative complete logical allowance: sixteen envelope copies
        // covers retained pending/completion frames, two per-call completion
        // requests, projected comparison temporaries, canonical encoders and
        // bounded decode/reconstruction. Metadata and branch/message copies are
        // additional. Caller buffers, allocator slack and core writer RSS are
        // outside this payload accounting. No input-dependent allocation above.
        let branches = add(
            add(
                batch.branch.len(),
                plan.branch.len(),
                "native journal staging",
            )?,
            batch.message.len(),
            "native journal staging",
        )?;
        let staging = completed_len
            .checked_mul(16)
            .and_then(|n| {
                batch
                    .changes
                    .len()
                    .checked_mul(128)
                    .and_then(|m| n.checked_add(m))
            })
            .and_then(|n| branches.checked_mul(8).and_then(|m| n.checked_add(m)))
            .and_then(|n| n.checked_add(64 << 10))
            .ok_or(Error::Limit("native journal staging bytes"))?;
        let staging = add(
            staging,
            request_size(&prepared.request)?,
            "native journal staging bytes",
        )?;
        if staging > limits.max_staging_bytes {
            return Err(Error::Limit("native journal staging bytes"));
        }
        let lease = self.owner.reserve(staging).map_err(owner_error)?;
        // Exact comparison to the existing private native request, rather than
        // trusting a separately supplied envelope or re-running full admission.
        let mut projected = Vec::new();
        projected
            .try_reserve_exact(batch.changes.len())
            .map_err(|_| Error::Limit("native journal binding allocation"))?;
        for change in &batch.changes {
            validate_key(&change.key, self.limits.adapter)?;
            let (id, value) = super::super::encoded(
                &change.key,
                change.replacement.as_deref().unwrap_or_default(),
            )?;
            projected.push((
                id,
                change.expected_record,
                change.replacement.as_ref().map(|_| value),
            ));
        }
        projected.sort_unstable_by_key(|row| row.0);
        if projected.windows(2).any(|p| p[0].0 == p[1].0) {
            return Err(Error::Invalid("native journal duplicate projected key"));
        }
        if projected
            .iter()
            .zip(&prepared.request.changes)
            .any(|((id, expected, value), actual)| {
                *id != actual.element
                    || *expected != actual.expected
                    || value.as_deref() != actual.value.as_deref()
            })
        {
            return Err(Error::Invalid("native journal differs from prepared batch"));
        }
        drop(projected);
        let model_request = fingerprint(self, prepared)?;
        let pending = codec::encode(batch, &plan, model_request, limits)?;
        let completion = codec::completion(&pending)?;
        let stage = request(
            &plan.branch,
            plan.intent_transaction,
            None,
            None,
            pending,
            INTENT_MESSAGE,
        )?;
        let canonical = gitb_core::draft::request_bytes(
            self.current.project,
            &stage,
            self.owner.repository().draft_limits(),
        )?;
        let mut hash = Sha256::new();
        hash.update(b"gitb/native-save-journal-template/v1\0");
        hash.update(canonical);
        let binding = ContentId::from_bytes(hash.finalize().into());
        // Placeholder length/preconditions are identical to the eventual
        // completion. The actual model CID changes only its fixed final slot.
        let probe = request(
            &plan.branch,
            plan.completion_transaction,
            Some(ContentId::from_bytes([0; 32])),
            Some(gitb_core::Repository::blob_id(
                stage.changes[0].value.as_ref().expect("private intent"),
            )),
            own(&completion)?,
            COMPLETION_MESSAGE,
        )?;
        gitb_core::draft::request_bytes(
            self.current.project,
            &probe,
            self.owner.repository().draft_limits(),
        )?;
        self.owner.repository().head(&plan.branch)?; // existence only; never create a lane
        self.ready()?;
        Ok(PreparedJournal {
            association: self.owner.association(),
            model_request,
            binding,
            plan,
            stage,
            completion,
            _lease: lease,
        })
    }
    /// Read only: verify an exact previously admitted intent without creating
    /// it on a miss. The token must bind this private prepared native operation;
    /// public decoded journal fields and receipts cannot mint admission proof.
    /// Neither model/journal heads nor the cached cursor constrain a historical
    /// hit. Both hit and miss finish with a health/full-format check.
    ///
    /// A returned token owns one fixed shared pending lease. A miss or error
    /// releases its provisional reservation. Observed absence is not a stage
    /// transaction reservation, cancellation grant, or editor acknowledgment.
    pub fn retained_journal_intent(
        &self,
        prepared: &PreparedNativeBatch,
        journal: &PreparedJournal,
    ) -> Result<Option<VerifiedJournalIntent>> {
        check_prepared(self, prepared, journal)?;
        let mut token = pending_intent_token(self, journal)?;
        let retained = self
            .owner
            .repository()
            .retained_draft_receipt_capabilities(&journal.stage, self.owner.capabilities())
            .map_err(|error| {
                if fatal_core_error(&error) {
                    self.owner.retire();
                }
                Error::Core(error)
            })?;
        let Some(receipt) = retained else {
            self.ready()?;
            return Ok(None);
        };
        if let Err(error) = self.owner.repository().verify_draft_revision(
            receipt.revision,
            &journal.stage,
            self.owner.repository().draft_limits(),
        ) {
            self.owner.retire();
            return Err(error.into());
        }
        self.ready()?;
        token.intent_revision = receipt.revision;
        Ok(Some(token))
    }
    /// Admit a missing intent only through the explicit fresh writer path.
    /// Historical admission shares the read-only proof path above. No fallible
    /// check, read or allocation follows a genuinely fresh durable stage ACK.
    pub fn admit_journal(
        &self,
        prepared: &PreparedNativeBatch,
        journal: &PreparedJournal,
    ) -> Result<VerifiedJournalIntent> {
        if let Some(token) = self.retained_journal_intent(prepared, journal)? {
            return Ok(token);
        }
        // The missed lookup released its provisional lease. Reserve and build
        // the fresh return token before any possible writer acknowledgment.
        let mut token = pending_intent_token(self, journal)?;
        if self
            .owner
            .repository()
            .head(&journal.plan.branch)?
            .is_some()
        {
            return Err(gitb_core::Error::HeadChanged.into());
        }
        let receipt = self
            .owner
            .repository()
            .commit_in_local_draft_capabilities(&journal.stage, self.owner.capabilities())
            .map_err(|error| {
                if fatal_core_error(&error) {
                    self.owner.retire();
                }
                Error::Core(error)
            })?;
        // Another exact writer can win after the read-only miss. That path
        // applies no new state and requires actual transition verification.
        if receipt.replayed {
            if let Err(error) = self.owner.repository().verify_draft_revision(
                receipt.revision,
                &journal.stage,
                self.owner.repository().draft_limits(),
            ) {
                self.owner.retire();
                return Err(error.into());
            }
            self.ready()?;
        }
        token.intent_revision = receipt.revision;
        Ok(token)
    }
}

/// Private fixed return state; callers establish the exact native/journal
/// association first. No owned payload or canonical request is copied here.
fn pending_intent_token(
    session: &NativeEditSession<'_>,
    journal: &PreparedJournal,
) -> Result<VerifiedJournalIntent> {
    let lease = session
        .owner
        .reserve(size_of::<VerifiedJournalIntent>())
        .map_err(owner_error)?;
    Ok(VerifiedJournalIntent {
        association: session.owner.association(),
        binding: journal.binding,
        intent_revision: ContentId::from_bytes([0; 32]),
        consumer: journal.plan.consumer,
        generation: journal.plan.generation,
        _lease: lease,
    })
}
