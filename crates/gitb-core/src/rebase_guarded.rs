// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Purpose-separated commitments for the guarded rebase protocol.
//!
//! Input context and ordinary inner request bytes are data, not ownership,
//! authorization, native validity, freshness or proof of atomic execution.
//! Canonical inner v1 requests and revision encodings remain unchanged.
use crate::{CommitRequest, ContentId, Error, Limits, ProjectId, RebaseOperationId, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const GUARDED_REBASE_PROFILE: u16 = 1;
pub const REBASE_GUARD_PROFILE: u8 = 1;
const DOMAIN: &[u8] = b"gitb/rebase-guarded-request/v1\0";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum RebasePurpose {
    Start = 1,
    Decision = 2,
    AppliedCompletion = 3,
    SkippedCompletion = 4,
    PublishCompletion = 5,
    CancelCompletion = 6,
}

/// Explicit context, never a private prepared-operation certificate. Consumers
/// must derive it from the actual exact plan/workspace and qualified template.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuardedRebaseContext {
    pub purpose: RebasePurpose,
    pub project: ProjectId,
    pub operation: RebaseOperationId,
    pub plan: ContentId,
    pub genesis: Option<ContentId>,
    pub workspace_predecessor: Option<ContentId>,
}
impl GuardedRebaseContext {
    pub fn validate_for(&self, request: &CommitRequest) -> Result<()> {
        let valid = match self.purpose {
            RebasePurpose::Start => {
                self.genesis.is_none()
                    && self.workspace_predecessor.is_none()
                    && request.expected_head.is_none()
            }
            _ => {
                self.genesis.is_some()
                    && self.workspace_predecessor.is_some()
                    && request.expected_head == self.workspace_predecessor
            }
        };
        if !valid {
            return Err(Error::Invalid(
                "guarded rebase purpose/checkpoint context mismatch".into(),
            ));
        }
        Ok(())
    }
}
fn option(hash: &mut Sha256, id: Option<ContentId>) {
    match id {
        None => hash.update([0]),
        Some(id) => {
            hash.update([1]);
            hash.update(id.as_bytes());
        }
    }
}
/// Hash exact purpose/context plus length-delimited canonical v1 request bytes.
///
/// The caller's ordinary request limits are enforced before hashing. The outer
/// hash streams the fixed context and does not clone the inner buffer. Native
/// callers must precharge inner encoder scratch and verify the exact fixed
/// guards/template; successful hashing alone does not evaluate a guard.
pub fn guarded_request_commitment(
    context: &GuardedRebaseContext,
    request: &CommitRequest,
    limits: Limits,
) -> Result<ContentId> {
    context.validate_for(request)?;
    let inner = crate::draft::request_bytes(context.project, request, limits)?;
    let length =
        u64::try_from(inner.len()).map_err(|_| Error::Limit("guarded rebase request bytes"))?;
    let mut hash = Sha256::new();
    hash.update(DOMAIN);
    hash.update(GUARDED_REBASE_PROFILE.to_be_bytes());
    hash.update([context.purpose as u8, REBASE_GUARD_PROFILE]);
    hash.update(context.project.as_bytes());
    hash.update(context.operation.as_bytes());
    hash.update(context.plan.as_bytes());
    option(&mut hash, context.genesis);
    option(&mut hash, context.workspace_predecessor);
    hash.update(length.to_be_bytes());
    hash.update(&inner);
    Ok(ContentId::from_bytes(hash.finalize().into()))
}

/// Fixed profile-1 Start predicates. No external mutable guard list is accepted.
/// These canonical declarations are evaluated only by a native writer.
pub fn start_guards(
    plan: &crate::rebase_data::RebasePlan,
) -> Result<Vec<crate::ref_event::RefGuard>> {
    plan.validate()?;
    use crate::ref_event::{RefGuard, RefOnto, RefState};
    let mut guards = vec![
        RefGuard {
            branch: plan.source.clone(),
            state: RefState::Present(plan.original_tip),
        },
        RefGuard {
            branch: plan.archive.clone(),
            state: RefState::Absent,
        },
        RefGuard {
            branch: plan.candidate.clone(),
            state: RefState::Absent,
        },
        RefGuard {
            branch: plan.workspace.clone(),
            state: RefState::Absent,
        },
    ];
    if let RefOnto::ObservedHead { branch, revision } = &plan.onto {
        guards.push(RefGuard {
            branch: branch.clone(),
            state: RefState::Present(*revision),
        });
    }
    guards.sort_unstable_by(|a, b| a.branch.as_bytes().cmp(b.branch.as_bytes()));
    Ok(guards)
}
/// Fixed Decision/Applied/Skipped predicates, derived only from the exact plan,
/// Active state and selected workspace parent. Hashing/derivation is not proof
/// that any current reference satisfies these conditions.
pub fn workspace_guards(
    plan: &crate::rebase_data::RebasePlan,
    state: &crate::rebase_data::RebaseState,
    predecessor: ContentId,
) -> Result<Vec<crate::ref_event::RefGuard>> {
    state.validate_for(plan)?;
    if !matches!(state.phase, crate::rebase_data::RebasePhase::Active) {
        return Err(Error::Invalid(
            "guarded rebase step requires Active state".into(),
        ));
    }
    use crate::ref_event::{RefGuard, RefOnto, RefState};
    let mut guards = vec![
        RefGuard {
            branch: plan.source.clone(),
            state: RefState::Present(plan.original_tip),
        },
        RefGuard {
            branch: plan.archive.clone(),
            state: RefState::Present(plan.original_tip),
        },
        RefGuard {
            branch: plan.candidate.clone(),
            state: RefState::Present(state.mapped_tip),
        },
        RefGuard {
            branch: plan.workspace.clone(),
            state: RefState::Present(predecessor),
        },
    ];
    if let RefOnto::ObservedHead { branch, revision } = &plan.onto {
        guards.push(RefGuard {
            branch: branch.clone(),
            state: RefState::Present(*revision),
        });
    }
    guards.sort_unstable_by(|a, b| a.branch.as_bytes().cmp(b.branch.as_bytes()));
    Ok(guards)
}

/// Cancellation abandons an Active/Ready workspace; it does not move or restore
/// source, candidate, archive or onto heads. Those names may have changed or
/// disappeared independently. The sole fresh predicate is the exact workspace
/// predecessor. Derivation does not evaluate that predicate or release a lease.
pub fn cancellation_guards(
    plan: &crate::rebase_data::RebasePlan,
    state: &crate::rebase_data::RebaseState,
    predecessor: ContentId,
) -> Result<Vec<crate::ref_event::RefGuard>> {
    state.validate_for(plan)?;
    if !matches!(
        state.phase,
        crate::rebase_data::RebasePhase::Active | crate::rebase_data::RebasePhase::Ready
    ) {
        return Err(Error::Invalid(
            "rebase cancellation requires Active or Ready state".into(),
        ));
    }
    Ok(vec![crate::ref_event::RefGuard {
        branch: plan.workspace.clone(),
        state: crate::ref_event::RefState::Present(predecessor),
    }])
}
