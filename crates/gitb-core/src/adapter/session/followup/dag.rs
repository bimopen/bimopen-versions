// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Shared exact-outcome and atomic DAG/linear-followup storage services.
use super::*;
use crate::{MergeCommitRequest, VerifiedMergeParents};

impl SessionOwner<'_> {
    /// Complete exact merge transition proof, without cursor adoption or shared
    /// admission. A miss reserves nothing and never scans an unrelated branch.
    pub fn retained_merge_request(&self, request: &MergeCommitRequest) -> Result<Option<Receipt>> {
        self.ready()?;
        let retained = self
            .repository
            .retained_merge_receipt_capabilities(request, self.capabilities)
            .map_err(|e| self.publication_error(e))?;
        if let Some(receipt) = &retained
            && let Err(error) = self.repository.verify_merge_revision(
                receipt.revision,
                request,
                self.repository.draft_limits(),
            )
        {
            self.retire();
            return Err(error);
        }
        self.ready()?;
        Ok(retained)
    }
    /// Build the exact host completion only after an actual retained model hit,
    /// outside the writer. Preserve host errors and its verification limits.
    /// Missing completion is explicit, never an instruction to partially repair.
    pub fn retained_merge_pair<E: From<Error>>(
        &self,
        primary: &MergeCommitRequest,
        completion_limits: Limits,
        build: impl FnOnce(ContentId) -> std::result::Result<CommitRequest, E>,
    ) -> std::result::Result<Option<RetainedPair>, E> {
        let Some(receipt) = self.retained_merge_request(primary).map_err(E::from)? else {
            return Ok(None);
        };
        let followup = build(receipt.revision)?;
        request_size(&followup, completion_limits).map_err(E::from)?;
        check_pair_parts(
            &primary.branch,
            primary.transaction,
            &primary.changes,
            &followup,
            self.repository.draft_limits(),
        )
        .map_err(E::from)?;
        let recorded = self
            .retained_request_bounded(&followup, completion_limits)
            .map_err(E::from)?;
        self.ready().map_err(E::from)?;
        Ok(Some(RetainedPair {
            primary: receipt,
            followup: recorded,
        }))
    }
    /// Both model parents and the completion CAS remain guarded by the existing
    /// native atomic writer. Only an infallible fixed-width CID stamp runs
    /// inside it; host framing/codecs and their buffer allocation run beforehand.
    /// The native writer still performs its own bounded encoding/storage work.
    /// A genuinely fresh ACK is returned without further fallible work. Both
    /// raced historical outcomes are independently transition-verified.
    pub fn publish_merge_pair(
        &self,
        primary: &MergeCommitRequest,
        proof: &VerifiedMergeParents<'_>,
        followup: FixedRevisionFollowup,
        completion_limits: Limits,
    ) -> Result<(Receipt, Receipt)> {
        self.ready()?;
        let limits = self.repository.draft_limits();
        request_size(&followup.write, completion_limits)?;
        request_size(&followup.verify, completion_limits)?;
        check_pair_parts(
            &primary.branch,
            primary.transaction,
            &primary.changes,
            &followup.write,
            limits,
        )?;
        let FixedRevisionFollowup {
            mut write,
            mut verify,
            slot,
            encoding,
        } = followup;
        let pair = self
            .repository
            .commit_merge_pair(primary, proof, move |revision| {
                slot.stamp(&mut write, revision, encoding);
                Ok(write)
            })
            .map_err(|error| self.publication_error(error))?;
        if pair.0.replayed {
            slot.stamp(&mut verify, pair.0.revision, encoding);
            if let Err(error) = self
                .repository
                .verify_merge_revision(pair.0.revision, primary, limits)
                .and_then(|()| {
                    self.repository.verify_draft_revision(
                        pair.1.revision,
                        &verify,
                        completion_limits,
                    )
                })
            {
                self.retire();
                return Err(error);
            }
            self.ready()?;
        }
        Ok(pair)
    }
}

#[cfg(test)]
mod tests;
