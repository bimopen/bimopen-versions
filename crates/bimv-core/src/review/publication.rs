// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Exact, read-only evaluation of an explicit review approval set and publisher.

use super::*;
use crate::{
    ActionId, MaintenanceLimits,
    authority_store::AuthorityWrite,
    identity::{
        action::{Operation, SignedAction, VerifiedAction, check_approval_context},
        dossier::PresentedPolicyDecision,
        policy::{Subject, TrustAnchor},
    },
};
use std::collections::BTreeSet;

pub const MAX_PUBLICATION_APPROVALS: usize = 64;

#[derive(Debug)]
pub struct PublicationRequest {
    pub selection: ApprovalSelection,
    pub expected_policy: ContentId,
    /// Explicitly selected retained approval actions.
    pub approvals: Vec<ActionId>,
}

#[derive(Debug, Serialize)]
pub struct VerifiedReviewApproval {
    pub signed_content: ContentId,
    pub reviewer: VerifiedAction,
    pub retained_policy: ContentId,
}

#[derive(Debug, Serialize)]
pub struct PublicationEvidence {
    pub preparation: ApprovalPreparation,
    pub presented_policy: ContentId,
    pub manifest_root: ContentId,
    pub operation: Operation,
    pub approvals: Vec<VerifiedReviewApproval>,
    pub publisher: Option<VerifiedAction>,
}

fn eligible(
    authority: &mut AuthorityWrite<'_>,
    tx: &NativeWrite,
    action: &SignedAction,
) -> Result<VerifiedAction> {
    let historical = match authority.decision(tx, action)? {
        PresentedPolicyDecision::Eligible { evidence } => evidence.historical,
        PresentedPolicyDecision::Denied { reason } => {
            return Err(invalid(&format!(
                "publication evidence is ineligible under the observed policy: {reason}"
            )));
        }
    };
    authority.require_action_device(tx, action)?;
    Ok(historical)
}

fn manifest(
    project: ProjectId,
    preparation: &ApprovalPreparation,
    policy: ContentId,
    approvals: &[VerifiedReviewApproval],
) -> ContentId {
    let selection = preparation.selection;
    let mut bytes = b"bimv/review-publication/v1\0".to_vec();
    bytes.extend_from_slice(project.as_bytes());
    bytes.extend_from_slice(selection.domain.as_bytes());
    bytes.extend_from_slice(selection.review.as_bytes());
    bytes.extend_from_slice(preparation.opening.as_bytes());
    bytes.extend_from_slice(selection.expected_head.as_bytes());
    bytes.extend_from_slice(policy.as_bytes());
    bytes.extend_from_slice(selection.validation_profile.as_bytes());
    bytes.extend_from_slice(preparation.context.validation_root.as_bytes());
    bytes.extend_from_slice(&(approvals.len() as u16).to_be_bytes());
    for approval in approvals {
        bytes.extend_from_slice(approval.signed_content.as_bytes());
    }
    ContentId::hash(&bytes)
}

impl Repository {
    /// Prepare a publication operation from retained approvals, and optionally
    /// verify the publisher's explicit signature. The supplied approval set is
    /// verified as evidence. This does not evaluate a branch protection policy
    /// or update a reference, action journal or model.
    pub fn evaluate_review_publication(
        &self,
        anchor: &TrustAnchor,
        remembered: Option<ContentId>,
        request: &PublicationRequest,
        publisher: Option<&SignedAction>,
        limits: MaintenanceLimits,
    ) -> Result<PublicationEvidence> {
        let start = Instant::now();
        if anchor.project() != self.project() || anchor.domain() != request.selection.domain {
            return Err(invalid(
                "publication does not match the review project or authority domain",
            ));
        }
        if request.approvals.is_empty() || request.approvals.len() > MAX_PUBLICATION_APPROVALS {
            return Err(invalid(
                "publication requires between 1 and 64 retained approvals",
            ));
        }
        let ids: BTreeSet<_> = request.approvals.iter().copied().collect();
        if ids.len() != request.approvals.len() {
            return Err(invalid("publication approval identifiers must be unique"));
        }
        let (preparation, proposal) =
            self.prepare_review_approval_inner(request.selection, limits, start)?;
        // A writer pin gives the same exact binding/policy snapshot that the
        // future publication writer will need. This path never commits it.
        let tx = self.db.begin_write()?;
        preparation.check_writer(self.project(), &tx, &proposal)?;
        let mut authority = self.authority_in_transaction(&tx, anchor, remembered)?;
        let presented_policy = authority.head();
        if presented_policy != request.expected_policy {
            return Err(invalid("publication policy head changed"));
        }
        let mut approvals = Vec::new();
        let mut reviewers = BTreeSet::new();
        for id in ids {
            limits.deadline(start)?;
            let retained = authority
                .retained_by_id(&tx, anchor.domain(), id)?
                .ok_or_else(|| invalid("publication approval is not retained"))?;
            let action = &retained.action;
            check_approval_context(action, &preparation.context)
                .map_err(|error| invalid(&error.to_string()))?;
            let reviewer = eligible(&mut authority, &tx, action)?;
            if authority.sequence(retained.retained_policy)?
                < authority.sequence(action.body.policy)?
            {
                return Err(Error::Integrity(
                    "approval retention precedes the signing policy".into(),
                ));
            }
            let Subject::User(user) = reviewer.actor else {
                return Err(Error::Integrity("approval actor is not a user".into()));
            };
            if !reviewers.insert(user) {
                return Err(invalid("publication approvals must name distinct users"));
            }
            approvals.push(VerifiedReviewApproval {
                signed_content: action
                    .content_id()
                    .map_err(|error| invalid(&error.to_string()))?,
                reviewer,
                retained_policy: retained.retained_policy,
            });
        }
        approvals.sort_unstable_by_key(|approval| approval.signed_content);
        let manifest_root = manifest(self.project(), &preparation, presented_policy, &approvals);
        let operation = Operation::Publish {
            branch: preparation.context.destination_branch,
            observed_base: preparation.context.destination_revision,
            revision: preparation.context.candidate_revision,
            manifest_root,
            validation_root: preparation.context.validation_root,
        };
        let publisher = publisher.map(|action| {
            if action.body.project != anchor.project() || action.body.domain != anchor.domain()
                || action.body.policy != presented_policy || action.body.operation != operation
            {
                return Err(invalid("signed publication does not match the exact candidate, approval set and policy"));
            }
            eligible(&mut authority, &tx, action)
        }).transpose()?;
        limits.deadline(start)?;
        authority.finish();
        Ok(PublicationEvidence {
            preparation,
            presented_policy,
            manifest_root,
            operation,
            approvals,
            publisher,
        })
    }
}
