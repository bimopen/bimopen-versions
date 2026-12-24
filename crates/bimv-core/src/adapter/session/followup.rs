// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Format-independent fixed-width followups and shared atomic pair services.
use super::SessionOwner;
use crate::{Change, CommitRequest, ContentId, Error, Limits, Receipt, Result};
use std::mem::size_of;
mod dag;

#[derive(Clone, Copy)]
enum RevisionEncoding {
    Binary,
    Hex,
}

/// One 32-byte placeholder in one replacement value. The host owns the frame
/// meaning. This location is data, not a journal, model or admission proof.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RevisionSlot {
    pub change_index: usize,
    pub byte_offset: usize,
}
impl RevisionSlot {
    pub(crate) fn check(self, request: &CommitRequest) -> Result<()> {
        let end = self
            .byte_offset
            .checked_add(32)
            .ok_or(Error::Limit("followup revision slot"))?;
        let slot = request
            .changes
            .get(self.change_index)
            .and_then(|change| change.value.as_deref())
            .and_then(|value| value.get(self.byte_offset..end))
            .ok_or_else(|| {
                Error::Invalid("followup revision slot is not a replacement range".into())
            })?;
        if slot != [0; 32] {
            return Err(Error::Invalid(
                "followup revision slot must be zero before binding".into(),
            ));
        }
        Ok(())
    }
    /// Bind a privately owned frame after its binary slot has been checked.
    pub(crate) fn stamp_binary(self, request: &mut CommitRequest, revision: ContentId) {
        self.stamp(request, revision, RevisionEncoding::Binary);
    }
    // Only called after check on a privately owned, otherwise unchanged frame.
    fn stamp(self, request: &mut CommitRequest, revision: ContentId, encoding: RevisionEncoding) {
        let value = request.changes[self.change_index]
            .value
            .as_mut()
            .expect("checked replacement");
        match encoding {
            RevisionEncoding::Binary => {
                value[self.byte_offset..self.byte_offset + 32].copy_from_slice(revision.as_bytes())
            }
            RevisionEncoding::Hex => {
                const HEX: &[u8; 16] = b"0123456789abcdef";
                for (n, byte) in revision.as_bytes().iter().enumerate() {
                    value[self.byte_offset + 2 * n] = HEX[usize::from(byte >> 4)];
                    value[self.byte_offset + 2 * n + 1] = HEX[usize::from(byte & 15)];
                }
            }
        }
    }
}
fn add(a: usize, b: usize) -> Result<usize> {
    a.checked_add(b)
        .ok_or(Error::Limit("followup request bytes"))
}
/// Cheap complete length admission before any owned copy or byte equality.
/// The ordinary native writer still checks canonical requests/preconditions.
pub(crate) fn request_size(request: &CommitRequest, limits: Limits) -> Result<(usize, usize)> {
    crate::draft::branch_name(&request.branch)?;
    if request.message.len() > limits.max_message_bytes {
        return Err(Error::Limit("followup message bytes"));
    }
    if request.changes.len() > limits.max_changes {
        return Err(Error::Limit("followup changes"));
    }
    let mut payload = 0;
    for change in &request.changes {
        if let Some(value) = &change.value {
            if value.len() > limits.max_value_bytes {
                return Err(Error::Limit("followup value bytes"));
            }
            payload = add(payload, value.len())?;
            if payload > limits.max_commit_bytes {
                return Err(Error::Limit("followup payload bytes"));
            }
        }
    }
    let metadata = request
        .changes
        .len()
        .checked_mul(size_of::<Change>())
        .ok_or(Error::Limit("followup request metadata"))?;
    let input = add(payload, add(request.branch.len(), request.message.len())?)?;
    Ok((
        add(size_of::<CommitRequest>(), add(metadata, input)?)?,
        input,
    ))
}
pub(crate) fn check_pair(
    primary: &CommitRequest,
    followup: &CommitRequest,
    limits: Limits,
) -> Result<()> {
    check_pair_parts(
        &primary.branch,
        primary.transaction,
        &primary.changes,
        followup,
        limits,
    )
}
pub(crate) fn check_pair_parts(
    branch: &str,
    transaction: crate::TransactionId,
    changes: &[Change],
    followup: &CommitRequest,
    limits: Limits,
) -> Result<()> {
    if branch == followup.branch {
        return Err(Error::Invalid(
            "paired commits require distinct branches".into(),
        ));
    }
    if transaction == followup.transaction {
        return Err(Error::TransactionReused);
    }
    let count = add(changes.len(), followup.changes.len())?;
    if count > limits.max_changes {
        return Err(Error::Limit("paired changes"));
    }
    let mut bytes = 0;
    for change in changes.iter().chain(&followup.changes) {
        if let Some(value) = &change.value {
            bytes = add(bytes, value.len())?;
        }
    }
    if bytes > limits.max_commit_bytes {
        return Err(Error::Limit("paired changeset bytes"));
    }
    Ok(())
}
fn same_request(a: &CommitRequest, b: &CommitRequest) -> bool {
    a.branch == b.branch
        && a.transaction == b.transaction
        && a.expected_head == b.expected_head
        && a.message == b.message
        && a.changes.len() == b.changes.len()
        && a.changes
            .iter()
            .zip(&b.changes)
            .all(|(a, b)| a.element == b.element && a.expected == b.expected && a.value == b.value)
}
fn copy_bytes(input: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    out.try_reserve_exact(input.len())
        .map_err(|_| Error::Limit("followup copy allocation"))?;
    out.extend_from_slice(input);
    Ok(out)
}
pub(crate) fn copy_request(request: &CommitRequest, limits: Limits) -> Result<CommitRequest> {
    request_size(request, limits)?;
    let branch = String::from_utf8(copy_bytes(request.branch.as_bytes())?).expect("copied UTF-8");
    let message = String::from_utf8(copy_bytes(request.message.as_bytes())?).expect("copied UTF-8");
    let mut changes = Vec::new();
    changes
        .try_reserve_exact(request.changes.len())
        .map_err(|_| Error::Limit("followup changes allocation"))?;
    for change in &request.changes {
        changes.push(Change {
            element: change.element,
            expected: change.expected,
            value: change.value.as_deref().map(copy_bytes).transpose()?,
        });
    }
    Ok(CommitRequest {
        branch,
        transaction: request.transaction,
        expected_head: request.expected_head,
        changes,
        message,
    })
}
/// Two prepaid identical frames: one moved to the writer and one kept for a
/// possible raced-replay proof. This is bounded input, not model preparation.
/// A fixed internal stamp replaces public callbacks inside the native writer.
pub struct FixedRevisionFollowup {
    write: CommitRequest,
    verify: CommitRequest,
    slot: RevisionSlot,
    encoding: RevisionEncoding,
}
impl FixedRevisionFollowup {
    pub fn from_staged(
        write: CommitRequest,
        verify: CommitRequest,
        slot: RevisionSlot,
        limits: Limits,
    ) -> Result<Self> {
        request_size(&write, limits)?;
        request_size(&verify, limits)?;
        slot.check(&write)?;
        slot.check(&verify)?;
        crate::draft::validate_request(&write, limits)?;
        crate::draft::validate_request(&verify, limits)?;
        if !same_request(&write, &verify) {
            return Err(Error::Invalid("followup frames differ".into()));
        }
        Ok(Self {
            write,
            verify,
            slot,
            encoding: RevisionEncoding::Binary,
        })
    }
    /// Infer exactly one fixed 64-byte lowercase CID slot by comparing two
    /// host-built frames: all-zero and all-ff revision probes. Other fields and
    /// bytes must coincide. Existing zero text elsewhere is never searched or
    /// guessed. Host codecs/framing remain outside the core; input is bounded
    /// before equality scans. Both retained frames are normalized before entry.
    pub fn from_hex_templates(
        write: CommitRequest,
        mut probe: CommitRequest,
        limits: Limits,
    ) -> Result<Self> {
        request_size(&write, limits)?;
        request_size(&probe, limits)?;
        crate::draft::validate_request(&write, limits)?;
        crate::draft::validate_request(&probe, limits)?;
        if write.branch != probe.branch
            || write.transaction != probe.transaction
            || write.expected_head != probe.expected_head
            || write.message != probe.message
            || write.changes.len() != probe.changes.len()
        {
            return Err(Error::Invalid("followup probe metadata differs".into()));
        }
        let mut slot = None;
        for (index, (a, b)) in write.changes.iter().zip(&probe.changes).enumerate() {
            if a.element != b.element || a.expected != b.expected {
                return Err(Error::Invalid(
                    "followup probe key or preimage differs".into(),
                ));
            }
            match (a.value.as_deref(), b.value.as_deref()) {
                (None, None) => {}
                (Some(a), Some(b)) if a.len() == b.len() => {
                    if let Some(start) = a.iter().zip(b).position(|(a, b)| a != b) {
                        let end = add(start, 64)?;
                        if slot.is_some()
                            || a.get(start..end) != Some([b'0'; 64].as_slice())
                            || b.get(start..end) != Some([b'f'; 64].as_slice())
                            || a[end..] != b[end..]
                        {
                            return Err(Error::Invalid(
                                "followup probe is not one fixed CID slot".into(),
                            ));
                        }
                        slot = Some(RevisionSlot {
                            change_index: index,
                            byte_offset: start,
                        });
                    }
                }
                _ => return Err(Error::Invalid("followup probe value shape differs".into())),
            }
        }
        let slot = slot.ok_or_else(|| Error::Invalid("followup probe has no CID slot".into()))?;
        probe.changes[slot.change_index]
            .value
            .as_mut()
            .expect("checked probe replacement")[slot.byte_offset..slot.byte_offset + 64]
            .fill(b'0');
        Ok(Self {
            write,
            verify: probe,
            slot,
            encoding: RevisionEncoding::Hex,
        })
    }
    pub(crate) fn copy_from(
        template: &CommitRequest,
        slot: RevisionSlot,
        limits: Limits,
    ) -> Result<Self> {
        request_size(template, limits)?;
        slot.check(template)?;
        Self::from_staged(
            copy_request(template, limits)?,
            copy_request(template, limits)?,
            slot,
            limits,
        )
    }
}
pub(crate) fn bound_request(
    template: &CommitRequest,
    slot: RevisionSlot,
    revision: ContentId,
    limits: Limits,
) -> Result<CommitRequest> {
    request_size(template, limits)?;
    slot.check(template)?;
    let mut request = copy_request(template, limits)?;
    slot.stamp(&mut request, revision, RevisionEncoding::Binary);
    Ok(request)
}
/// Exact retained facts, not proof that the two were originally atomic.
/// Missing completion is explicit and must not become a fresh/complete success.
pub struct RetainedPair {
    pub primary: Receipt,
    pub followup: Option<Receipt>,
}
impl SessionOwner<'_> {
    /// A miss does not call the bounded followup builder or reserve anything.
    /// The builder runs outside the writer after primary transition proof; it
    /// must only construct data under its caller's retained-buffer allowance.
    pub fn retained_pair(
        &self,
        primary: &CommitRequest,
        build: impl FnOnce(ContentId) -> Result<CommitRequest>,
    ) -> Result<Option<RetainedPair>> {
        let limits = self.repository.draft_limits();
        self.retained_pair_bounded(primary, limits, limits, build)
    }
    /// Same exact facts with distinct host model/completion verification
    /// ceilings. Host builder errors are preserved outside the writer.
    pub fn retained_pair_bounded<E: From<Error>>(
        &self,
        primary: &CommitRequest,
        model_limits: Limits,
        completion_limits: Limits,
        build: impl FnOnce(ContentId) -> std::result::Result<CommitRequest, E>,
    ) -> std::result::Result<Option<RetainedPair>, E> {
        verification_limits(model_limits).map_err(E::from)?;
        verification_limits(completion_limits).map_err(E::from)?;
        request_size(primary, model_limits).map_err(E::from)?;
        let Some(receipt) = self
            .retained_request_bounded(primary, model_limits)
            .map_err(E::from)?
        else {
            return Ok(None);
        };
        let followup = build(receipt.revision)?;
        request_size(&followup, completion_limits).map_err(E::from)?;
        crate::draft::validate_request(&followup, completion_limits).map_err(E::from)?;
        check_pair(primary, &followup, self.repository.draft_limits()).map_err(E::from)?;
        let recorded = self
            .retained_request_bounded(&followup, completion_limits)
            .map_err(E::from)?;
        self.ready().map_err(E::from)?;
        Ok(Some(RetainedPair {
            primary: receipt,
            followup: recorded,
        }))
    }
    /// Publish both ordinary LocalDraft requests atomically with exact format
    /// guards. Frame bounds, canonical shape and the fixed slot are checked
    /// before writer entry. Only the core's infallible fixed-width stamp runs
    /// inside the writer. Both raced outcomes
    /// are independently checked; fresh ACK has no fallible followup work.
    pub fn publish_pair(
        &self,
        primary: &CommitRequest,
        followup: FixedRevisionFollowup,
    ) -> Result<(Receipt, Receipt)> {
        let limits = self.repository.draft_limits();
        self.publish_pair_bounded(primary, followup, limits, limits)
    }
    /// Native writer bounds still govern the combined pair. Separate model
    /// and completion ceilings also govern fresh admission and raced proofs.
    pub fn publish_pair_bounded(
        &self,
        primary: &CommitRequest,
        followup: FixedRevisionFollowup,
        model_limits: Limits,
        completion_limits: Limits,
    ) -> Result<(Receipt, Receipt)> {
        self.ready()?;
        let limits = self.repository.draft_limits();
        verification_limits(model_limits)?;
        verification_limits(completion_limits)?;
        request_size(primary, model_limits)?;
        request_size(&followup.write, completion_limits)?;
        request_size(&followup.verify, completion_limits)?;
        check_pair(primary, &followup.write, limits)?;
        let FixedRevisionFollowup {
            mut write,
            mut verify,
            slot,
            encoding,
        } = followup;
        let pair = self
            .repository
            .commit_pair_in_local_draft_capabilities(primary, self.capabilities, move |revision| {
                slot.stamp(&mut write, revision, encoding);
                Ok(write)
            })
            .map_err(|error| self.publication_error(error))?;
        if pair.0.replayed {
            slot.stamp(&mut verify, pair.0.revision, encoding);
            for (receipt, request, cap) in [
                (&pair.0, primary, model_limits),
                (&pair.1, &verify, completion_limits),
            ] {
                if let Err(error) =
                    self.repository
                        .verify_draft_revision(receipt.revision, request, cap)
                {
                    self.retire();
                    return Err(error);
                }
            }
            self.ready()?;
        }
        Ok(pair)
    }
}
fn verification_limits(limits: Limits) -> Result<()> {
    if limits.max_message_bytes > 4096 {
        return Err(Error::Invalid(
            "message limit exceeds profile maximum".into(),
        ));
    }
    Ok(())
}
