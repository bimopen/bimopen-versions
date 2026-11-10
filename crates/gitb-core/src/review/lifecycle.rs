// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Terminal local review states and linked replacement proposals.

use super::*;

#[derive(Clone, Debug)]
pub struct ReplacementRequest {
    pub review: TransactionId,
    pub expected_head: ContentId,
    pub transaction: TransactionId,
    /// Opening transaction ID and identifier of the replacement review.
    pub replacement: TransactionId,
    pub proposal: Proposal,
    pub reason: String,
}

#[derive(Debug, Serialize)]
pub struct ReplacementReceipt {
    pub superseded: Receipt,
    pub replacement: Receipt,
    pub replacement_review: TransactionId,
}

impl Repository {
    /// Append a terminal event to the exact open review head.
    pub fn close_local_review(
        &self,
        review: TransactionId,
        expected_head: ContentId,
        transaction: TransactionId,
        reason: String,
    ) -> Result<Receipt> {
        let (opening, before, _) = self.review_append_base(review, expected_head)?;
        self.commit_in_local_draft_profile(&request(
            self.project(),
            review,
            transaction,
            Some(expected_head),
            Some(before),
            Event::Close { opening, reason },
        )?)
    }

    /// Open a replacement and mark its predecessor superseded atomically.
    /// Both ordinary receipts must be fresh or both must be exact retries.
    pub fn replace_local_review(
        &self,
        change: &ReplacementRequest,
        limits: GraphLimits,
    ) -> Result<ReplacementReceipt> {
        if change.review == change.replacement || change.transaction == change.replacement {
            return Err(invalid(
                "replacement requires a distinct review and transaction identifier",
            ));
        }
        text(&change.reason, 1024)?;
        let (opening, before, old) =
            self.review_append_base(change.review, change.expected_head)?;
        if old.source_branch != change.proposal.source_branch
            || old.destination_branch != change.proposal.destination_branch
        {
            return Err(invalid(
                "replacement must use the same source and destination branches",
            ));
        }
        if old.revisions().eq(change.proposal.revisions()) {
            return Err(invalid(
                "replacement requires changed model revision context",
            ));
        }
        let previous = PreviousReview {
            review: change.review,
            opening,
            head: change.expected_head,
        };
        let new_request = request(
            self.project(),
            change.replacement,
            change.replacement,
            None,
            None,
            Event::OpenReplacement {
                proposal: change.proposal.clone(),
                previous,
            },
        )?;
        if self.retained_draft_receipt(&new_request)?.is_none() {
            self.check_review_graph(&change.proposal, limits)?;
        } else {
            for revision in change.proposal.revisions() {
                self.bounded_revision_envelope(revision)?;
            }
        }
        let fingerprint = |request| {
            draft::request_bytes(self.project(), request, self.draft_limits())
                .map(|bytes| ContentId::hash(&bytes))
        };
        let new_fingerprint = fingerprint(&new_request)?;
        let mut tx = self.db.begin_write()?;
        tx.set_durability(Durability::Immediate)?;
        if schema::write_profile(&tx)?.base() != Profile::Draft {
            return Err(invalid("review requires the LocalDraft profile"));
        }
        let mut shape = tree::EditBudget::default();
        stage_open_ref(&tx, &new_request, &change.proposal)?;
        let replacement =
            self.draft_in_transaction(&tx, &new_request, new_fingerprint, &mut shape)?;
        let old_request = request(
            self.project(),
            change.review,
            change.transaction,
            Some(change.expected_head),
            Some(before),
            Event::Supersede {
                opening,
                replacement: ReviewRef {
                    review: change.replacement,
                    opening: replacement.revision,
                },
                reason: change.reason.clone(),
            },
        )?;
        let bytes = new_request
            .changes
            .iter()
            .chain(&old_request.changes)
            .filter_map(|change| change.value.as_ref())
            .map(Vec::len)
            .sum::<usize>();
        if self.draft_limits().max_changes < 2 || bytes > self.draft_limits().max_commit_bytes {
            return Err(Error::Limit("review replacement changeset"));
        }
        let superseded =
            self.draft_in_transaction(&tx, &old_request, fingerprint(&old_request)?, &mut shape)?;
        if replacement.replayed != superseded.replayed {
            return Err(Error::TransactionReused);
        }
        if !replacement.replayed {
            tx.commit()?;
        }
        Ok(ReplacementReceipt {
            superseded,
            replacement,
            replacement_review: change.replacement,
        })
    }

    pub(super) fn check_review_links(
        &self,
        review: TransactionId,
        opening: ContentId,
        tip: &HistoryItem,
        replaces: Option<PreviousReview>,
    ) -> Result<Option<ReviewRef>> {
        if let Some(parent) = tip.parent {
            let (parent, _) = self.review_event(review, parent)?;
            if parent.opening() != opening || parent.event.status() != Status::Open {
                return Err(invalid("invalid review event parent"));
            }
        }
        let current = ReviewRef { review, opening };
        if let Some(previous) = replaces {
            if previous.review == review {
                return Err(invalid("review replacement points to itself"));
            }
            let predecessor = self
                .head(&branch(previous.review))?
                .ok_or_else(|| invalid("missing superseded review head"))?;
            let (event, _) = self.review_event(previous.review, predecessor)?;
            if event.opening() != previous.opening
                || event.parent != Some(previous.head)
                || !matches!(event.event, Event::Supersede { replacement, .. } if replacement == current)
            {
                return Err(invalid("review replacement link is not reciprocal"));
            }
        }
        let Event::Supersede { replacement, .. } = tip.event else {
            return Ok(None);
        };
        if replacement.review == review {
            return Err(invalid("review replacement points to itself"));
        }
        let (event, _) = self.review_event(replacement.review, replacement.opening)?;
        let expected = PreviousReview {
            review,
            opening,
            head: tip.parent.expect("checked supersession parent"),
        };
        if !matches!(event.event, Event::OpenReplacement { previous, .. } if previous == expected) {
            return Err(invalid("review replacement link is not reciprocal"));
        }
        Ok(Some(replacement))
    }
}
