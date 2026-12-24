// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Pure, deterministic workspace request templates for controlled local rebase.
//!
//! These functions bind explicit data to unchanged profile-1 request bytes.
//! They do not read a repository, prove historical preimages or evaluate current
//! reference guards. In particular, the skipped mapping template is not a
//! guarded skip writer. Native consumers must prove typed/native closure and
//! perform the required same-writer checks before publishing any request.
use crate::{
    Change, CommitRequest, ContentId, Error, Result, TransactionId,
    rebase_data::{
        self, MappingOutcome, RebaseDecision, RebaseMapping, RebasePhase, RebasePlan, RebaseState,
    },
};

pub const GENESIS_MESSAGE: &str = "Begin controlled local rebase draft";
pub const DECISION_MESSAGE: &str = "Record controlled local rebase decision";
pub const MAPPING_MESSAGE: &str = "Advance controlled local rebase mapping";
pub const CANCELLATION_MESSAGE: &str = "Cancel controlled local rebase draft";

/// Explicit historical input, not a validation certificate. The native consumer
/// must prove that this decision was introduced by the exact typed workspace
/// revision with this parent and remains the current value at the selected head.
/// The introduction predecessor normally differs from a later mapping head.
#[derive(Clone, Copy, Debug)]
pub struct DecisionPreimage<'a> {
    pub predecessor: ContentId,
    pub decision: &'a RebaseDecision,
}
impl DecisionPreimage<'_> {
    fn validate_for(self, plan: &RebasePlan, state: &RebaseState) -> Result<()> {
        self.decision.validate()?;
        self.decision
            .context
            .validate_for(plan, state, self.predecessor)
    }
}
fn invalid(message: &str) -> Error {
    Error::Invalid(message.into())
}
fn request(
    plan: &RebasePlan,
    transaction: TransactionId,
    expected_head: Option<ContentId>,
    message: &str,
    mut changes: Vec<Change>,
) -> Result<CommitRequest> {
    // Check the whole declared key universe, not only this transition's keys.
    // This remains bounded by the portable profile's source-count ceiling.
    rebase_data::workspace_keys(plan.sources.len())?;
    changes.sort_unstable_by_key(|change| change.element);
    if changes
        .windows(2)
        .any(|pair| pair[0].element == pair[1].element)
    {
        return Err(Error::Integrity(
            "rebase workspace request key collision".into(),
        ));
    }
    Ok(CommitRequest {
        branch: plan.workspace.clone(),
        transaction,
        expected_head,
        changes,
        message: message.into(),
    })
}

/// Exact empty-parent genesis: PLAN and a derived initial Active STATE, both
/// absent preimages. Owned reference creation/guards are external obligations.
pub fn genesis_request(plan: &RebasePlan, transaction: TransactionId) -> Result<CommitRequest> {
    plan.validate()?;
    let plan_id = plan.id()?;
    let initial = RebaseState {
        project: plan.project,
        operation: plan.operation,
        plan: plan_id,
        selected_range_commitment: plan.selected_range_commitment,
        next_index: 0,
        mapped_tip: plan.onto_revision(),
        mapping_digest: rebase_data::empty_mapping_digest(plan_id),
        phase: RebasePhase::Active,
    };
    initial.validate_for(plan)?;
    request(
        plan,
        transaction,
        None,
        GENESIS_MESSAGE,
        vec![
            Change {
                element: rebase_data::plan_key(),
                expected: None,
                value: Some(plan.canonical_bytes()?),
            },
            Change {
                element: rebase_data::state_key(),
                expected: None,
                value: Some(initial.canonical_bytes()?),
            },
        ],
    )
}

/// Replace only the current indexed DECISION. STATE is unchanged and omitted;
/// no hidden STATE predicate is added to the ordinary profile-1 fingerprint.
/// Exact workspace head/preimage verification and prior decision introduction
/// are separate native obligations. A byte-identical replacement is refused.
pub fn decision_update_request(
    plan: &RebasePlan,
    state: &RebaseState,
    workspace_head: ContentId,
    previous: Option<DecisionPreimage<'_>>,
    replacement: &RebaseDecision,
    transaction: TransactionId,
) -> Result<CommitRequest> {
    replacement.validate()?;
    replacement
        .context
        .validate_for(plan, state, workspace_head)?;
    let expected = match previous {
        Some(previous) => {
            previous.validate_for(plan, state)?;
            if previous.decision.context.old_delta_commitment
                != replacement.context.old_delta_commitment
            {
                return Err(invalid(
                    "decision update changes the original delta commitment",
                ));
            }
            Some(previous.decision.blob_id()?)
        }
        None => None,
    };
    let bytes = replacement.canonical_bytes()?;
    if expected == Some(crate::draft::blob_id(&bytes)) {
        return Err(invalid("unchanged rebase decision replacement"));
    }
    request(
        plan,
        transaction,
        Some(workspace_head),
        DECISION_MESSAGE,
        vec![Change {
            element: rebase_data::decision_key(state.next_index)?,
            expected,
            value: Some(bytes),
        }],
    )
}

/// Exact absent MAPPING plus old-STATE-to-next-STATE completion, for either
/// Applied or Skipped. DECISION is not modified. The introduced decision and
/// mapping must describe the same step and original delta.
///
/// Applied model requests must contain the complete changed-only actual delta:
/// no no-op sets or absent deletes. A native auditor can then reconstruct the
/// model request fingerprint from the immutable trees. This helper does not
/// take or validate that model transition, its result or its actual transaction.
/// It only refuses equality of the declared Applied model/completion Tx IDs.
/// Skipped still requires a separately qualified same-writer candidate guard;
/// this ordinary workspace request supplies no such proof or extra predicate.
pub fn mapping_completion_request(
    plan: &RebasePlan,
    state: &RebaseState,
    workspace_head: ContentId,
    decision: DecisionPreimage<'_>,
    mapping: &RebaseMapping,
    completion_transaction: TransactionId,
) -> Result<CommitRequest> {
    decision.validate_for(plan, state)?;
    mapping.validate_for(plan)?;
    let context = &decision.decision.context;
    if mapping.project != context.project
        || mapping.operation != context.operation
        || mapping.plan != context.plan
        || mapping.index != context.index
        || mapping.original != context.original
        || mapping.original_parent != context.original_parent
        || mapping.mapped_parent != context.mapped_parent
        || mapping.old_delta_commitment != context.old_delta_commitment
        || mapping.decision_blob_id != decision.decision.blob_id()?
    {
        return Err(invalid("rebase mapping decision context mismatch"));
    }
    if let MappingOutcome::Applied {
        model_transaction, ..
    } = mapping.outcome
        && model_transaction == completion_transaction
    {
        return Err(invalid(
            "rebase model and completion transactions must differ",
        ));
    }
    let next = mapping.next_state(plan, state)?;
    request(
        plan,
        completion_transaction,
        Some(workspace_head),
        MAPPING_MESSAGE,
        vec![
            Change {
                element: rebase_data::mapping_key(mapping.index)?,
                expected: None,
                value: Some(mapping.canonical_bytes()?),
            },
            Change {
                element: rebase_data::state_key(),
                expected: Some(state.blob_id()?),
                value: Some(next.canonical_bytes()?),
            },
        ],
    )
}

/// Seal an Active or Ready workspace without changing any model/reference tip.
/// The exact one-STATE transition preserves the completed mapping prefix and
/// all retained decisions. Fresh workspace CAS, guarded purpose and historical
/// correspondence remain native obligations; this is not a lease release.
pub fn cancellation_request(
    plan: &RebasePlan,
    state: &RebaseState,
    workspace_head: ContentId,
    transaction: TransactionId,
) -> Result<CommitRequest> {
    state.validate_for(plan)?;
    if !matches!(state.phase, RebasePhase::Active | RebasePhase::Ready) {
        return Err(invalid(
            "rebase cancellation requires Active or Ready state",
        ));
    }
    let mut cancelled = state.clone();
    cancelled.phase = RebasePhase::Cancelled { reason: 0 };
    cancelled.validate_for(plan)?;
    request(
        plan,
        transaction,
        Some(workspace_head),
        CANCELLATION_MESSAGE,
        vec![Change {
            element: rebase_data::state_key(),
            expected: Some(state.blob_id()?),
            value: Some(cancelled.canonical_bytes()?),
        }],
    )
}
