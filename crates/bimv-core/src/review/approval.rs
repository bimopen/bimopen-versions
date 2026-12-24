// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Signed evidence for an exact review candidate and a declared validation result.

use super::*;
use crate::{
    BranchId, DomainId, MaintenanceLimits, VerificationReport,
    identity::{
        action::{ApprovalContext, SignedAction, VerifiedAction, check_approval_context},
        dossier::PresentedPolicyDecision,
        policy::TrustAnchor,
    },
    realization_store::BRANCH_IDENTITIES,
    verification::verify_selected_revisions,
};

#[derive(Clone, Copy, Debug, Serialize)]
pub struct ApprovalSelection {
    pub review: TransactionId,
    pub expected_head: ContentId,
    pub domain: DomainId,
    pub validation_profile: ContentId,
    /// Digest of a caller-supplied validation report. The report is external.
    pub validation_report: ContentId,
}

#[derive(Debug, Serialize)]
pub struct ApprovalPreparation {
    pub selection: ApprovalSelection,
    pub opening: ContentId,
    pub context: ApprovalContext,
    pub verified_closure: VerificationReport,
}

#[derive(Debug)]
pub struct ApprovalRequest {
    pub selection: ApprovalSelection,
    pub expected_policy: ContentId,
    pub action: SignedAction,
}

#[derive(Debug, Serialize)]
pub struct ApprovalReceipt {
    pub preparation: ApprovalPreparation,
    pub signed_content: ContentId,
    pub reviewer: VerifiedAction,
    pub retained_policy: ContentId,
    pub presented_policy: ContentId,
    pub replayed: bool,
}

fn require_head(
    refs: &impl ReadableTable<&'static str, &'static [u8]>,
    name: &str,
    expected: ContentId,
) -> Result<()> {
    let row = refs
        .get(name)?
        .ok_or_else(|| Error::BranchMissing(name.into()))?;
    if read_head(row.value())? != Some(expected) {
        return Err(Error::HeadChanged);
    }
    Ok(())
}

pub(super) fn branch_identity(
    bindings: &impl ReadableTable<&'static str, &'static [u8]>,
    name: &str,
    domain: DomainId,
) -> Result<BranchId> {
    let row = bindings
        .get(name)?
        .ok_or_else(|| invalid("review model branch has no bound identity"))?;
    let bytes: &[u8; 32] = row
        .value()
        .try_into()
        .map_err(|_| Error::Integrity("invalid branch identity bytes".into()))?;
    if &bytes[16..] != domain.as_bytes() {
        return Err(invalid(
            "review branches must both belong to the supplied authority domain",
        ));
    }
    Ok(BranchId::from_bytes(
        bytes[..16].try_into().expect("fixed branch identity bytes"),
    ))
}

fn context(
    project: ProjectId,
    selection: ApprovalSelection,
    opening: ContentId,
    proposal: &Proposal,
    refs: &impl ReadableTable<&'static str, &'static [u8]>,
    bindings: &impl ReadableTable<&'static str, &'static [u8]>,
) -> Result<ApprovalContext> {
    let candidate_revision = proposal
        .candidate
        .ok_or_else(|| invalid("approval requires an exact review candidate"))?;
    require_head(refs, &branch(selection.review), selection.expected_head)?;
    require_head(refs, &proposal.source_branch, proposal.source)?;
    require_head(refs, &proposal.destination_branch, proposal.destination)?;
    let source_branch = branch_identity(bindings, &proposal.source_branch, selection.domain)?;
    let destination_branch =
        branch_identity(bindings, &proposal.destination_branch, selection.domain)?;
    if source_branch == destination_branch {
        return Err(Error::Integrity("review branch identities collide".into()));
    }
    let mut preimage = b"bimv/review-validation/v1\0".to_vec();
    preimage.extend_from_slice(project.as_bytes());
    preimage.extend_from_slice(selection.review.as_bytes());
    preimage.extend_from_slice(opening.as_bytes());
    preimage.extend_from_slice(selection.validation_report.as_bytes());
    Ok(ApprovalContext {
        source_branch,
        destination_branch,
        source_revision: proposal.source,
        destination_revision: proposal.destination,
        merge_base: proposal.base,
        candidate_revision,
        validation_profile: selection.validation_profile,
        validation_root: ContentId::hash(&preimage),
    })
}

impl ApprovalPreparation {
    pub(super) fn check_writer(
        &self,
        project: ProjectId,
        tx: &NativeWrite,
        proposal: &Proposal,
    ) -> Result<()> {
        if !schema::write_profile(tx)?.has_realizations() {
            return Err(invalid(
                "review approval requires registered model branch identities",
            ));
        }
        if context(
            project,
            self.selection,
            self.opening,
            proposal,
            &tx.open_table(REFS)?,
            &tx.open_table(BRANCH_IDENTITIES)?,
        )? != self.context
        {
            return Err(invalid("review approval context changed"));
        }
        Ok(())
    }
}

impl Repository {
    pub(super) fn prepare_review_approval_inner(
        &self,
        selection: ApprovalSelection,
        limits: MaintenanceLimits,
        start: Instant,
    ) -> Result<(ApprovalPreparation, Proposal)> {
        limits.deadline(start)?;
        let (opening, _, proposal) =
            self.review_append_base(selection.review, selection.expected_head)?;
        let read = self.db.begin_read()?;
        if !schema::read_profile(&read)?.has_realizations() {
            return Err(invalid(
                "review approval requires registered model branch identities",
            ));
        }
        let context = context(
            self.project(),
            selection,
            opening,
            &proposal,
            &read.open_table(REFS)?,
            &read.open_table(BRANCH_IDENTITIES)?,
        )?;
        let revisions = [
            context.source_revision,
            context.destination_revision,
            context.merge_base,
            context.candidate_revision,
            opening,
            selection.expected_head,
        ];
        let verified_closure =
            verify_selected_revisions(&read, self.project(), &revisions, limits, start)?;
        Ok((
            ApprovalPreparation {
                selection,
                opening,
                context,
                verified_closure,
            },
            proposal,
        ))
    }

    /// Prepare exact immutable context and verify its native object closure.
    /// Caller-supplied validation digests describe evidence external to BIMopen Versions.
    pub fn prepare_review_approval(
        &self,
        selection: ApprovalSelection,
        limits: MaintenanceLimits,
    ) -> Result<ApprovalPreparation> {
        self.prepare_review_approval_inner(selection, limits, Instant::now())
            .map(|(preparation, _)| preparation)
    }

    /// Retain eligible signed evidence under the known policy with exact
    /// review, branch and policy guards. Publication is a separate operation.
    pub fn retain_review_approval(
        &self,
        anchor: &TrustAnchor,
        remembered: Option<ContentId>,
        request: &ApprovalRequest,
        limits: MaintenanceLimits,
    ) -> Result<ApprovalReceipt> {
        let start = Instant::now();
        let action = &request.action;
        if anchor.project() != self.project()
            || anchor.domain() != request.selection.domain
            || action.body.project != anchor.project()
            || action.body.domain != anchor.domain()
        {
            return Err(invalid(
                "approval does not match the review project or authority domain",
            ));
        }
        let (preparation, proposal) =
            self.prepare_review_approval_inner(request.selection, limits, start)?;
        check_approval_context(action, &preparation.context)
            .map_err(|error| invalid(&error.to_string()))?;
        let signed_content = action
            .content_id()
            .map_err(|error| invalid(&error.to_string()))?;
        let mut tx = self.db.begin_write()?;
        tx.set_durability(Durability::Immediate)?;
        preparation.check_writer(self.project(), &tx, &proposal)?;
        let mut authority = self.authority_in_transaction(&tx, anchor, remembered)?;
        let presented_policy = authority.head();
        if presented_policy != request.expected_policy {
            return Err(invalid("approval policy head changed"));
        }
        let reviewer = match authority.decision(&tx, action)? {
            PresentedPolicyDecision::Eligible { evidence } => evidence.historical,
            PresentedPolicyDecision::Denied { reason } => {
                return Err(invalid(&format!(
                    "approval is ineligible under the observed policy: {reason}"
                )));
            }
        };
        authority.require_action_device(&tx, action)?;
        let previous = authority.retained(&tx, action)?;
        let replayed = previous.is_some();
        let retained = match previous {
            Some(retained) => retained,
            None => authority.retain(&tx, action)?,
        };
        limits.deadline(start)?;
        if !replayed {
            tx.commit()?;
        }
        authority.finish();
        Ok(ApprovalReceipt {
            preparation,
            signed_content,
            reviewer,
            retained_policy: retained.retained_policy,
            presented_policy,
            replayed,
        })
    }
}
