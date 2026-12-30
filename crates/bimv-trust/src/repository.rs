// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Coordinated native writes with independently retained host policy floors.
//!
//! The host guard spans only local I/O. A prepared native policy transaction is
//! validated before the durable host intent, then committed before finalizing
//! that intent. Neither guard may cross a provider prompt or network operation.
use crate::{CompletionReceipt, PendingPolicyOperation, StoreGuard, TrustStore};
use bimv_core::{
    ContentId, MaintenanceLimits, PreparedPolicyWrite, RealizationContext, RealizationReceipt,
    Repository, RetainedActionReceipt, SignedEditRequest, TransactionId,
    identity::{
        action::SignedAction,
        policy::{PolicyState, SignedControlRecord, TrustAnchor},
        trust::{PolicyCheckpoint, TrustPin, TrustPinRecord, VerifiedCheckpointAdvance},
    },
    review::{
        ApprovalReceipt, ApprovalRequest, CommentAttachmentPreparation, CommentAttachmentReceipt,
        CommentEvidence, CommentImportPreparation, CommentImportReceipt, CommentPacketObservation,
        PublicationEvidence, PublicationRequest, SignedCommentAttachmentExport,
        SignedCommentExport, SignedCommentPacket, SignedCommentReceipt, SignedCommentRequest,
    },
};
use serde::Serialize;
use std::fmt;

/// A failed call can leave a durable native write even when its host receipt
/// could not be finalized. Exact retry/recovery is required to resolve that fact.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RepositoryWriteStatus {
    NotAttempted,
    ReturnedSuccess,
    Uncertain,
}

#[derive(Debug, Serialize)]
pub struct CoordinatedError {
    pub operation: Option<ContentId>,
    pub repository_write: RepositoryWriteStatus,
    pub pending_recovery: bool,
    pub retained_result: Option<serde_json::Value>,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repository_error_code: Option<&'static str>,
}
impl fmt::Display for CoordinatedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} (repository write: {:?}, pending recovery: {})",
            self.message, self.repository_write, self.pending_recovery
        )
    }
}
impl std::error::Error for CoordinatedError {}
macro_rules! convert_error {
    ($ty:ty, $error:ident => $code:expr) => {
        impl From<$ty> for CoordinatedError {
            fn from($error: $ty) -> Self {
                Self {
                    operation: None,
                    repository_write: RepositoryWriteStatus::NotAttempted,
                    pending_recovery: false,
                    retained_result: None,
                    message: $error.to_string(),
                    repository_error_code: $code,
                }
            }
        }
    };
}
convert_error!(crate::Error, error => None);
convert_error!(bimv_core::Error, error => Some(error.code()));
convert_error!(bimv_core::identity::policy::PolicyError, error => None);
convert_error!(bimv_core::identity::trust::TrustError, error => None);
type Result<T> = std::result::Result<T, CoordinatedError>;

fn invalid(message: &'static str) -> CoordinatedError {
    crate::Error::Invalid(message).into()
}
fn context_error(
    mut error: CoordinatedError,
    id: ContentId,
    status: RepositoryWriteStatus,
    pending: bool,
) -> CoordinatedError {
    error.operation = Some(id);
    error.repository_write = status;
    error.pending_recovery = pending;
    error
}
fn pinned(guard: &StoreGuard, anchor: &TrustAnchor, recovery: bool) -> Result<TrustPin> {
    let pin = if recovery {
        guard.recovery_pin(anchor.project(), anchor.domain())?
    } else {
        guard.pin(anchor.project(), anchor.domain())?
    };
    if pin.anchor() != *anchor {
        return Err(invalid(
            "caller root differs from independently enrolled root",
        ));
    }
    Ok(pin)
}
fn snapshot(repo: &Repository, pin: &TrustPin, extra: Option<ContentId>) -> Result<PolicyState> {
    let mut floors = vec![pin.checkpoint().head];
    if let Some(head) = extra {
        floors.push(head);
    }
    Ok(repo.authority_policy_snapshot_with_checkpoints(&pin.anchor(), &floors)?)
}
fn observe(
    guard: &StoreGuard,
    repo: &Repository,
    anchor: &TrustAnchor,
    extra: Option<ContentId>,
) -> Result<TrustPin> {
    let pin = pinned(guard, anchor, false)?;
    let floors: Vec<_> = extra.into_iter().collect();
    let advance = repo.authority_checkpoint_advance(&pin, &floors)?;
    Ok(guard.advance(&advance)?)
}

pub fn append_control(
    store: &TrustStore,
    repo: &Repository,
    anchor: &TrustAnchor,
    remembered: Option<ContentId>,
    expected_policy: ContentId,
    record: SignedControlRecord,
) -> Result<CompletionReceipt> {
    execute(
        store,
        repo,
        PendingPolicyOperation::AppendControl {
            anchor: anchor.clone(),
            remembered,
            expected_policy,
            record,
        },
    )
}
pub fn register_authority(
    store: &TrustStore,
    repo: &Repository,
    anchor: &TrustAnchor,
) -> Result<CompletionReceipt> {
    execute(
        store,
        repo,
        PendingPolicyOperation::RegisterAuthority {
            anchor: anchor.clone(),
            activation: None,
        },
    )
}
pub fn register_lifecycle_authority(
    store: &TrustStore,
    repo: &Repository,
    anchor: &TrustAnchor,
    activation: SignedControlRecord,
) -> Result<CompletionReceipt> {
    execute(
        store,
        repo,
        PendingPolicyOperation::RegisterAuthority {
            anchor: anchor.clone(),
            activation: Some(activation),
        },
    )
}
pub fn enable_credential_lifecycle(
    store: &TrustStore,
    repo: &Repository,
    activations: &[SignedControlRecord],
) -> Result<CompletionReceipt> {
    execute(
        store,
        repo,
        PendingPolicyOperation::ActivateCredentialLifecycle {
            project: repo.project(),
            activations: activations.to_vec(),
        },
    )
}

/// Recovery never substitutes caller input, resets a floor, or clears a barrier
/// against an older/missing/competing repository. Only the retained exact input
/// can complete its project-wide pending operation.
pub fn recover_policy_operation(
    store: &TrustStore,
    repo: &Repository,
    id: ContentId,
) -> Result<CompletionReceipt> {
    let guard = store.guard()?;
    let pending = guard.pending(repo.project())?;
    let Some(pending) = pending else {
        let receipt = guard
            .receipt(id)?
            .ok_or_else(|| invalid("no pending operation or completed receipt for this project"))?;
        if receipt.project != repo.project() {
            return Err(invalid("foreign completion receipt"));
        }
        let mut observed = Vec::with_capacity(receipt.operation_targets.len());
        for target in &receipt.operation_targets {
            let target = TrustPin::restore_trusted_local_record(target.clone())?;
            let pin = pinned(&guard, &target.anchor(), false)?;
            // Require both the operation target and the independently stored
            // latest floor; neither can substitute for the other.
            observed.push(repo.authority_checkpoint_advance(&pin, &[target.checkpoint().head])?);
        }
        for advance in observed {
            guard.advance(&advance)?;
        }
        return Ok(receipt);
    };
    if pending.id != id {
        return Err(crate::Error::Pending.into());
    }
    execute_guard(&guard, repo, pending.operation)
}
fn execute(
    store: &TrustStore,
    repo: &Repository,
    operation: PendingPolicyOperation,
) -> Result<CompletionReceipt> {
    let guard = store.guard()?;
    execute_guard(&guard, repo, operation)
}

struct Checkpoints {
    observed: Vec<VerifiedCheckpointAdvance>,
    projected: Vec<VerifiedCheckpointAdvance>,
    targets: Vec<TrustPinRecord>,
    already_retained: bool,
}

/// Replay bounded policy states one domain at a time. Only small verified pin
/// advances survive the loop, avoiding one full policy clone per migration domain.
fn checkpoints(
    guard: &StoreGuard,
    repo: &Repository,
    operation: &PendingPolicyOperation,
    recovery: bool,
) -> Result<Checkpoints> {
    if operation.project() != repo.project() {
        return Err(invalid("foreign operation project"));
    }
    let operation_id = operation.id()?;
    let declarations = repo.authority_declarations()?;
    let mut domains: Vec<(
        TrustAnchor,
        Option<SignedControlRecord>,
        Option<ContentId>,
        bool,
    )> = match operation {
        PendingPolicyOperation::AppendControl {
            anchor,
            record,
            remembered,
            ..
        } => vec![(anchor.clone(), Some(record.clone()), *remembered, false)],
        PendingPolicyOperation::RegisterAuthority { anchor, activation } => {
            vec![(anchor.clone(), activation.clone(), None, true)]
        }
        PendingPolicyOperation::ActivateCredentialLifecycle { activations, .. } => {
            if repo.profile()? != bimv_core::RepositoryProfile::CredentialLifecycle
                && declarations.len() != activations.len()
            {
                return Err(invalid(
                    "activation set must cover every declared authority",
                ));
            }
            activations
                .iter()
                .map(|record| {
                    let anchor = declarations
                        .iter()
                        .find(|anchor| anchor.domain() == record.record.domain)
                        .ok_or_else(|| invalid("missing domain declaration"))?;
                    Ok((anchor.clone(), Some(record.clone()), None, false))
                })
                .collect::<Result<Vec<_>>>()?
        }
    };
    domains.sort_by_key(|(anchor, _, _, _)| anchor.domain());
    let mut output = Checkpoints {
        observed: Vec::new(),
        projected: Vec::new(),
        targets: Vec::new(),
        already_retained: true,
    };
    for (anchor, record, extra, registration) in domains {
        let pin = pinned(guard, &anchor, recovery)?;
        let declared = declarations
            .iter()
            .find(|item| item.domain() == anchor.domain());
        let mut current = match declared {
            Some(actual) => {
                if actual != &anchor {
                    return Err(invalid("declared root differs from independent pin"));
                }
                snapshot(repo, &pin, extra)?
            }
            None if registration && pin.checkpoint().sequence == 0 => {
                PolicyState::new(anchor.clone())
            }
            None => return Err(invalid("authority declaration is missing")),
        };
        let verified = pin.advance_verified_policy(&current)?;
        // Valid received policy evidence remains known even when the requested
        // new control fails validation. Learning it creates no pending intent.
        let observed = if recovery {
            let learned = guard.learn_pending_checkpoint(operation_id, &verified)?;
            learned.advance_verified_policy(&current)?
        } else {
            let learned = guard.advance(&verified)?;
            learned.advance_verified_policy(&current)?
        };
        let (head, sequence, retained) = if let Some(record) = record {
            let head = record.id()?;
            let sequence = record.record.sequence;
            let retained = sequence
                .checked_sub(1)
                .and_then(|index| usize::try_from(index).ok())
                .and_then(|index| current.records().get(index))
                .is_some_and(|old| old == &record);
            if !retained {
                current.apply(record)?;
            }
            (head, sequence, retained && declared.is_some())
        } else {
            (anchor.head(), 0, declared.is_some())
        };
        let mut target = pin.record().clone();
        target.checkpoint = PolicyCheckpoint { sequence, head };
        let target_pin = TrustPin::restore_trusted_local_record(target.clone())?;
        // Both existence and lineage are independently checked. A retained
        // target is never staged behind an already learned newer policy floor.
        target_pin.advance_verified_policy(&current)?;
        if !retained {
            output
                .projected
                .push(observed.next().advance_verified_policy(&current)?);
        }
        output.observed.push(observed);
        output.targets.push(target);
        output.already_retained &= retained;
    }
    Ok(output)
}
fn prepare<'a>(
    repo: &'a Repository,
    operation: &PendingPolicyOperation,
    guard: &StoreGuard,
) -> Result<PreparedPolicyWrite<'a>> {
    Ok(match operation {
        PendingPolicyOperation::AppendControl {
            anchor,
            expected_policy,
            record,
            ..
        } => {
            let floor = guard
                .recovery_pin(anchor.project(), anchor.domain())?
                .checkpoint()
                .head;
            repo.prepare_control_with_checkpoint(
                anchor,
                Some(floor),
                *expected_policy,
                record.clone(),
            )?
        }
        PendingPolicyOperation::RegisterAuthority {
            anchor,
            activation: None,
        } => repo.prepare_register_authority(anchor.clone())?,
        PendingPolicyOperation::RegisterAuthority {
            anchor,
            activation: Some(activation),
        } => repo.prepare_register_lifecycle_authority(anchor.clone(), activation.clone())?,
        PendingPolicyOperation::ActivateCredentialLifecycle { activations, .. } => {
            repo.prepare_credential_lifecycle(activations)?
        }
    })
}
fn finish(
    guard: &StoreGuard,
    repo: &Repository,
    id: ContentId,
    targets: &[TrustPinRecord],
) -> Result<CompletionReceipt> {
    let mut actual = Vec::with_capacity(targets.len());
    for target in targets {
        let target = TrustPin::restore_trusted_local_record(target.clone())?;
        let floor = guard.recovery_pin(target.project(), target.domain())?;
        // Both proofs must come from the same verified view: two reads could
        // observe a newer revocation only in the second proof and then lose it
        // if finalization fails. This administrative path clones one snapshot.
        let current = snapshot(repo, &floor, Some(target.checkpoint().head))?;
        let learned = floor.advance_verified_policy(&current)?;
        actual.push(target.advance_verified_policy(&current)?);
        guard.learn_pending_checkpoint(id, &learned)?;
    }
    Ok(guard.finalize(id, &actual)?)
}
fn execute_guard(
    guard: &StoreGuard,
    repo: &Repository,
    operation: PendingPolicyOperation,
) -> Result<CompletionReceipt> {
    let id = operation.id()?;
    let pending = guard.pending(operation.project())?;
    if pending.as_ref().is_some_and(|pending| pending.id != id) {
        return Err(crate::Error::Pending.into());
    }
    let recovering = pending.is_some();
    let result = (|| {
        let context = checkpoints(guard, repo, &operation, recovering)?;
        let prepared = prepare(repo, &operation, guard)?;
        if prepared.replayed() != context.already_retained {
            return Err(invalid("native replay changed during policy preparation"));
        }
        if !recovering && prepared.replayed() {
            prepared.commit()?;
            return Ok(guard.record_existing(operation, &context.observed, &context.targets)?);
        }
        let targets = if let Some(pending) = pending {
            if pending.targets != context.targets {
                return Err(invalid("pending target differs from verified operation"));
            }
            pending.targets
        } else {
            guard
                .stage(operation, &context.observed, &context.projected)
                .map_err(|error| {
                    context_error(error.into(), id, RepositoryWriteStatus::NotAttempted, true)
                })?
                .targets
        };
        prepared.commit().map_err(|error| {
            context_error(error.into(), id, RepositoryWriteStatus::Uncertain, true)
        })?;
        finish(guard, repo, id, &targets)
            .map_err(|error| context_error(error, id, RepositoryWriteStatus::ReturnedSuccess, true))
    })();
    result.map_err(|error| {
        if error.operation.is_some() {
            error
        } else {
            context_error(error, id, RepositoryWriteStatus::NotAttempted, recovering)
        }
    })
}

pub fn retain_action(
    store: &TrustStore,
    repo: &Repository,
    anchor: &TrustAnchor,
    remembered: Option<ContentId>,
    action: SignedAction,
) -> Result<RetainedActionReceipt> {
    let guard = store.guard()?;
    let pin = observe(&guard, repo, anchor, remembered)?;
    let receipt = repo
        .retain_action_with_checkpoint(anchor, Some(pin.checkpoint().head), action)
        .map_err(|error| {
            let mut error = CoordinatedError::from(error);
            error.repository_write = RepositoryWriteStatus::Uncertain;
            error
        })?;
    observe(&guard, repo, anchor, None).map_err(|mut error| {
        error.repository_write = RepositoryWriteStatus::ReturnedSuccess;
        error.retained_result = serde_json::to_value(&receipt).ok();
        error
    })?;
    Ok(receipt)
}
pub fn retain_review_approval(
    store: &TrustStore,
    repo: &Repository,
    anchor: &TrustAnchor,
    remembered: Option<ContentId>,
    request: &ApprovalRequest,
    limits: MaintenanceLimits,
) -> Result<ApprovalReceipt> {
    let guard = store.guard()?;
    let pin = observe(&guard, repo, anchor, remembered)?;
    let receipt = repo
        .retain_review_approval(anchor, Some(pin.checkpoint().head), request, limits)
        .map_err(|error| {
            let mut error = CoordinatedError::from(error);
            error.repository_write = RepositoryWriteStatus::Uncertain;
            error
        })?;
    observe(&guard, repo, anchor, None).map_err(|mut error| {
        error.repository_write = RepositoryWriteStatus::ReturnedSuccess;
        error.retained_result = serde_json::to_value(&receipt).ok();
        error
    })?;
    Ok(receipt)
}

pub fn add_signed_review_comment(
    store: &TrustStore,
    repo: &Repository,
    anchor: &TrustAnchor,
    remembered: Option<ContentId>,
    request: &SignedCommentRequest,
) -> Result<SignedCommentReceipt> {
    write_signed_comment(store, repo, anchor, remembered, |floor| {
        repo.add_signed_review_comment(anchor, floor, request)
    })
}

pub fn import_signed_review_comment(
    store: &TrustStore,
    repo: &Repository,
    anchor: &TrustAnchor,
    remembered: Option<ContentId>,
    packet: &SignedCommentPacket,
) -> Result<SignedCommentReceipt> {
    write_signed_comment(store, repo, anchor, remembered, |floor| {
        repo.import_signed_review_comment(anchor, floor, packet)
    })
}

/// Prepare a new recipient action without advancing the account trust floor.
pub fn prepare_signed_comment_import(
    store: &TrustStore,
    repo: &Repository,
    anchor: &TrustAnchor,
    packet: &SignedCommentPacket,
    transaction: bimv_core::TransactionId,
) -> Result<CommentImportPreparation> {
    let guard = store.guard()?;
    let pin = pinned(&guard, anchor, false)?;
    Ok(repo.prepare_signed_comment_import_with_checkpoint(
        anchor,
        Some(pin.checkpoint().head),
        packet,
        transaction,
    )?)
}

pub fn import_signed_review_comment_attributed(
    store: &TrustStore,
    repo: &Repository,
    anchor: &TrustAnchor,
    remembered: Option<ContentId>,
    packet: &SignedCommentPacket,
    importer: &SignedAction,
) -> Result<CommentImportReceipt> {
    write_signed_comment(store, repo, anchor, remembered, |floor| {
        repo.import_signed_review_comment_attributed(anchor, floor, packet, importer)
    })
}

pub fn prepare_signed_comment_attachment(
    store: &TrustStore,
    repo: &Repository,
    anchor: &TrustAnchor,
    packet: &SignedCommentPacket,
    expected_head: ContentId,
    transaction: TransactionId,
) -> Result<CommentAttachmentPreparation> {
    let guard = store.guard()?;
    let pin = pinned(&guard, anchor, false)?;
    Ok(repo.prepare_signed_comment_attachment(
        anchor,
        Some(pin.checkpoint().head),
        packet,
        expected_head,
        transaction,
    )?)
}

pub fn attach_signed_review_comment(
    store: &TrustStore,
    repo: &Repository,
    anchor: &TrustAnchor,
    remembered: Option<ContentId>,
    packet: &SignedCommentPacket,
    importer: &SignedAction,
) -> Result<CommentAttachmentReceipt> {
    write_signed_comment(store, repo, anchor, remembered, |floor| {
        repo.attach_signed_review_comment(anchor, floor, packet, importer)
    })
}

pub fn export_signed_comment_attachment(
    store: &TrustStore,
    repo: &Repository,
    anchor: &TrustAnchor,
    remembered: Option<ContentId>,
    review: TransactionId,
    revision: ContentId,
) -> Result<SignedCommentAttachmentExport> {
    let guard = store.guard()?;
    let pin = observe(&guard, repo, anchor, remembered)?;
    Ok(repo.export_signed_comment_attachment(
        anchor,
        Some(pin.checkpoint().head),
        review,
        revision,
    )?)
}

fn write_signed_comment<T: Serialize>(
    store: &TrustStore,
    repo: &Repository,
    anchor: &TrustAnchor,
    remembered: Option<ContentId>,
    apply: impl FnOnce(Option<ContentId>) -> bimv_core::Result<T>,
) -> Result<T> {
    let guard = store.guard()?;
    let pin = observe(&guard, repo, anchor, remembered)?;
    let receipt = apply(Some(pin.checkpoint().head)).map_err(|error| {
        let mut error = CoordinatedError::from(error);
        error.repository_write = RepositoryWriteStatus::Uncertain;
        error
    })?;
    observe(&guard, repo, anchor, None).map_err(|mut error| {
        error.repository_write = RepositoryWriteStatus::ReturnedSuccess;
        error.retained_result = serde_json::to_value(&receipt).ok();
        error
    })?;
    Ok(receipt)
}

pub fn inspect_signed_comment_packet(
    store: &TrustStore,
    repo: &Repository,
    anchor: &TrustAnchor,
    remembered: Option<ContentId>,
    packet: &SignedCommentPacket,
) -> Result<CommentPacketObservation> {
    let guard = store.guard()?;
    let pin = observe(&guard, repo, anchor, remembered)?;
    Ok(repo.inspect_signed_comment_packet(anchor, Some(pin.checkpoint().head), packet)?)
}

pub fn inspect_signed_review_comment(
    store: &TrustStore,
    repo: &Repository,
    anchor: &TrustAnchor,
    remembered: Option<ContentId>,
    review: TransactionId,
    revision: ContentId,
) -> Result<CommentEvidence> {
    Ok(export_signed_review_comment(store, repo, anchor, remembered, review, revision)?.evidence)
}

pub fn export_signed_review_comment(
    store: &TrustStore,
    repo: &Repository,
    anchor: &TrustAnchor,
    remembered: Option<ContentId>,
    review: TransactionId,
    revision: ContentId,
) -> Result<SignedCommentExport> {
    let guard = store.guard()?;
    let pin = observe(&guard, repo, anchor, remembered)?;
    Ok(repo.export_signed_review_comment(anchor, Some(pin.checkpoint().head), review, revision)?)
}

pub fn evaluate_review_publication(
    store: &TrustStore,
    repo: &Repository,
    anchor: &TrustAnchor,
    remembered: Option<ContentId>,
    request: &PublicationRequest,
    publisher: Option<&SignedAction>,
    limits: MaintenanceLimits,
) -> Result<PublicationEvidence> {
    let guard = store.guard()?;
    let pin = observe(&guard, repo, anchor, remembered)?;
    Ok(repo.evaluate_review_publication(
        anchor,
        Some(pin.checkpoint().head),
        request,
        publisher,
        limits,
    )?)
}

pub fn retain_actions(
    store: &TrustStore,
    repo: &Repository,
    anchor: &TrustAnchor,
    remembered: Option<ContentId>,
    actions: &[SignedAction],
) -> Result<Vec<RetainedActionReceipt>> {
    let guard = store.guard()?;
    let pin = observe(&guard, repo, anchor, remembered)?;
    let receipts = repo
        .retain_actions_with_checkpoint(anchor, Some(pin.checkpoint().head), actions.to_vec())
        .map_err(|error| {
            let mut error = CoordinatedError::from(error);
            error.repository_write = RepositoryWriteStatus::Uncertain;
            error
        })?;
    observe(&guard, repo, anchor, None).map_err(|mut error| {
        error.repository_write = RepositoryWriteStatus::ReturnedSuccess;
        error.retained_result = serde_json::to_value(&receipts).ok();
        error
    })?;
    Ok(receipts)
}
pub fn realize_edit(
    store: &TrustStore,
    repo: &Repository,
    context: RealizationContext<'_>,
    request: &SignedEditRequest,
) -> Result<RealizationReceipt> {
    let guard = store.guard()?;
    let pin = observe(&guard, repo, context.anchor, context.remembered_policy)?;
    let receipt = repo
        .realize_edit(
            RealizationContext {
                anchor: context.anchor,
                remembered_policy: Some(pin.checkpoint().head),
                expected_policy: context.expected_policy,
            },
            request,
        )
        .map_err(|error| {
            let mut error = CoordinatedError::from(error);
            error.repository_write = RepositoryWriteStatus::Uncertain;
            error
        })?;
    observe(&guard, repo, context.anchor, None).map_err(|mut error| {
        error.repository_write = RepositoryWriteStatus::ReturnedSuccess;
        error.retained_result = serde_json::to_value(&receipt).ok();
        error
    })?;
    Ok(receipt)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::witness::fault::{self, Phase};
    use bimv_core::{
        DomainId, ProjectId, UserId,
        identity::{
            crypto::{MemorySigner, Signer},
            policy::{ControlChange, Permission, Subject},
            trust::{TRUST_PROFILE, TrustEnrollment},
        },
    };

    fn fixture() -> (
        tempfile::TempDir,
        TrustStore,
        Repository,
        TrustAnchor,
        SignedControlRecord,
    ) {
        let dir = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let repo =
            Repository::create(dir.path().join("model"), ProjectId::from_bytes([1; 16])).unwrap();
        repo.enable_authority_journal().unwrap();
        let mut root = MemorySigner::from_seed([2; 32]);
        let anchor = TrustAnchor::new(
            repo.project(),
            DomainId::from_bytes([3; 16]),
            root.public_key(),
        );
        let store = TrustStore::create_new(dir.path().join("account")).unwrap();
        let enrollment = TrustEnrollment {
            profile: TRUST_PROFILE,
            project: anchor.project(),
            domain: anchor.domain(),
            root: *anchor.root(),
        };
        store
            .bootstrap(
                &enrollment,
                enrollment.fingerprint(),
                enrollment.digest().unwrap(),
            )
            .unwrap();
        register_authority(&store, &repo, &anchor).unwrap();
        let policy = PolicyState::new(anchor.clone());
        let change = ControlChange::Enroll {
            subject: Subject::User(UserId::from_bytes([4; 16])),
            public_key: MemorySigner::from_seed([5; 32]).public_key(),
            permissions: vec![Permission::Edit],
        };
        let body = policy.prepare_control(change, root.public_key().credential_id());
        let digest = body.digest().unwrap();
        let record = SignedControlRecord::sign_record(body, &mut root, digest).unwrap();
        (dir, store, repo, anchor, record)
    }

    #[test]
    fn uncertain_host_stage_reports_recovery_and_never_commits_native_policy() {
        for phase in [Phase::AfterWitness, Phase::AfterDatabase] {
            let (_dir, store, repo, anchor, record) = fixture();
            fault::set(phase, false);
            let error = append_control(
                &store,
                &repo,
                &anchor,
                None,
                record.record.previous,
                record.clone(),
            )
            .unwrap_err();
            assert_eq!(error.repository_write, RepositoryWriteStatus::NotAttempted);
            assert!(error.pending_recovery);
            let id = error.operation.unwrap();
            assert!(
                repo.authority_policy_snapshot(&anchor, None)
                    .unwrap()
                    .records()
                    .is_empty()
            );
            assert_eq!(store.pending(repo.project()).unwrap().unwrap().id, id);
            let receipt = recover_policy_operation(&store, &repo, id).unwrap();
            assert_eq!(receipt.id, id);
            assert!(store.pending(repo.project()).unwrap().is_none());
            assert_eq!(
                repo.authority_policy_snapshot(&anchor, None)
                    .unwrap()
                    .records(),
                &[record]
            );
        }
    }

    #[test]
    fn uncertain_host_finalization_preserves_native_success_and_original_receipt() {
        for phase in [Phase::AfterWitness, Phase::AfterDatabase] {
            for skip in [1, 2] {
                let (_dir, store, repo, anchor, record) = fixture();
                fault::set_after(phase, skip, false);
                let error = append_control(
                    &store,
                    &repo,
                    &anchor,
                    None,
                    record.record.previous,
                    record.clone(),
                )
                .unwrap_err();
                assert_eq!(
                    error.repository_write,
                    RepositoryWriteStatus::ReturnedSuccess
                );
                assert!(error.pending_recovery);
                let id = error.operation.unwrap();
                assert_eq!(
                    repo.authority_policy_snapshot(&anchor, None)
                        .unwrap()
                        .records(),
                    std::slice::from_ref(&record)
                );
                // Reopening may already roll the exact host finalization forward.
                // Explicit recovery still returns its original immutable receipt.
                let receipt = recover_policy_operation(&store, &repo, id).unwrap();
                assert_eq!(receipt.id, id);
                assert_eq!(
                    append_control(&store, &repo, &anchor, None, record.record.previous, record)
                        .unwrap(),
                    receipt
                );
                assert!(store.pending(repo.project()).unwrap().is_none());
            }
        }
    }
}
