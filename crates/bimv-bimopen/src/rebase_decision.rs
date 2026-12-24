// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Canonical native whole-record rebase choices, never validation evidence.
//!
//! A consumer must rederive the exact private native preview and validate every
//! choice. No serialized plan, counter, digest or core context is a certificate.
use crate::{
    Error, Result,
    merge::{MergeResolution, ResolutionChoice},
};
use bimv_core::{ContentId, rebase_data::RebaseStepContext};
use sha2::{Digest, Sha256};

pub(crate) const DECISION_PROFILE: u16 = 1;
pub(crate) const MAX_CHOICES: usize = 65_536;
const HEADER_BYTES: usize = 52;
const CHOICE_BYTES: usize = 33;
pub(crate) const MAX_PAYLOAD_BYTES: usize = HEADER_BYTES + CHOICE_BYTES * MAX_CHOICES;
const CONTEXT_DOMAIN: &[u8] = b"bimv/bimopen-rebase-decision-context/v1\0";
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct NativeDecision {
    pub plan: ContentId,
    pub resolutions: Vec<MergeResolution>,
}

pub(crate) fn encoded_len(choice_count: usize) -> Result<usize> {
    if choice_count > MAX_CHOICES {
        return Err(Error::Limit("native rebase decision choices"));
    }
    choice_count
        .checked_mul(CHOICE_BYTES)
        .and_then(|n| n.checked_add(HEADER_BYTES))
        .ok_or(Error::Limit("native rebase decision bytes"))
}
fn tag(choice: ResolutionChoice) -> u8 {
    match choice {
        ResolutionChoice::Base => 0,
        ResolutionChoice::Ours => 1,
        ResolutionChoice::Theirs => 2,
        ResolutionChoice::Delete => 3,
    }
}
fn choice(tag: u8) -> Result<ResolutionChoice> {
    match tag {
        0 => Ok(ResolutionChoice::Base),
        1 => Ok(ResolutionChoice::Ours),
        2 => Ok(ResolutionChoice::Theirs),
        3 => Ok(ResolutionChoice::Delete),
        _ => Err(Error::Invalid("unsupported native rebase choice")),
    }
}
/// Inputs must already be strictly ordered by conflict ID. No hidden sorting or
/// extra resolution copy occurs; callers reserve the exact returned byte length
/// before this allocation. Partial choices, including an empty list, are legal.
pub(crate) fn encode(plan: ContentId, resolutions: &[MergeResolution]) -> Result<Vec<u8>> {
    let length = encoded_len(resolutions.len())?;
    if resolutions
        .windows(2)
        .any(|pair| pair[0].conflict >= pair[1].conflict)
    {
        return Err(Error::Invalid(
            "native rebase choices must be strictly ordered",
        ));
    }
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(length)
        .map_err(|_| Error::Limit("native rebase decision allocation"))?;
    bytes.extend_from_slice(b"GBNR");
    bytes.extend_from_slice(&DECISION_PROFILE.to_be_bytes());
    bytes.extend_from_slice(&2u32.to_be_bytes());
    bytes.extend_from_slice(&1u32.to_be_bytes());
    bytes.extend_from_slice(&2u16.to_be_bytes());
    bytes.extend_from_slice(plan.as_bytes());
    bytes.extend_from_slice(&(resolutions.len() as u32).to_be_bytes());
    for resolution in resolutions {
        bytes.extend_from_slice(resolution.conflict.as_bytes());
        bytes.push(tag(resolution.choice));
    }
    Ok(bytes)
}
/// Borrowed preflight: all counts, strict order, tags, profile fields and exact
/// EOF are validated before any input-derived vector or resolution allocation.
pub(crate) fn validate_payload(
    bytes: &[u8],
    max_choices: usize,
    max_bytes: usize,
) -> Result<(ContentId, usize)> {
    if bytes.len() > max_bytes.min(MAX_PAYLOAD_BYTES) {
        return Err(Error::Limit("native rebase decision bytes"));
    }
    if bytes.len() < HEADER_BYTES {
        return Err(Error::Invalid("truncated native rebase decision"));
    }
    if bytes[..4] != *b"GBNR"
        || bytes[4..6] != DECISION_PROFILE.to_be_bytes()
        || bytes[6..10] != 2u32.to_be_bytes()
        || bytes[10..14] != 1u32.to_be_bytes()
        || bytes[14..16] != 2u16.to_be_bytes()
    {
        return Err(Error::Invalid("unsupported native rebase decision profile"));
    }
    let count = u32::from_be_bytes(bytes[48..52].try_into().expect("fixed header")) as usize;
    if count > max_choices.min(MAX_CHOICES) {
        return Err(Error::Limit("native rebase decision choices"));
    }
    if bytes.len() != encoded_len(count)? {
        return Err(Error::Invalid("noncanonical native rebase decision length"));
    }
    let mut previous: Option<&[u8]> = None;
    for row in bytes[HEADER_BYTES..].as_chunks::<CHOICE_BYTES>().0 {
        let key = &row[..32];
        if previous.is_some_and(|old| old >= key) {
            return Err(Error::Invalid(
                "native rebase choices must be strictly ordered",
            ));
        }
        choice(row[32])?;
        previous = Some(key);
    }
    Ok((
        ContentId::from_bytes(bytes[16..48].try_into().expect("fixed plan")),
        count,
    ))
}
pub(crate) fn decode(bytes: &[u8], max_choices: usize, max_bytes: usize) -> Result<NativeDecision> {
    let (plan, count) = validate_payload(bytes, max_choices, max_bytes)?;
    let mut resolutions = Vec::new();
    resolutions
        .try_reserve_exact(count)
        .map_err(|_| Error::Limit("native rebase choices allocation"))?;
    for row in bytes[HEADER_BYTES..].as_chunks::<CHOICE_BYTES>().0 {
        resolutions.push(MergeResolution {
            conflict: ContentId::from_bytes(row[..32].try_into().expect("checked choice frame")),
            choice: choice(row[32])?,
        });
    }
    Ok(NativeDecision { plan, resolutions })
}
/// Bind canonical public choices to the exact core context and guarded genesis.
/// Deliberately excludes adapter_context_commitment to avoid a hash cycle.
/// In particular, retain the decision's actual introduction predecessor after
/// its workspace revision is committed; do not substitute a newer checkpoint.
pub(crate) fn context_commitment(
    genesis: ContentId,
    step: &RebaseStepContext,
    payload: &[u8],
) -> Result<ContentId> {
    step.validate()?;
    validate_payload(payload, MAX_CHOICES, MAX_PAYLOAD_BYTES)?;
    let mut hash = Sha256::new();
    hash.update(CONTEXT_DOMAIN);
    hash.update(genesis.as_bytes());
    hash.update(step.project.as_bytes());
    hash.update(step.operation.as_bytes());
    hash.update(step.plan.as_bytes());
    hash.update(step.selected_range_commitment.as_bytes());
    hash.update(step.index.to_be_bytes());
    for id in [
        step.original,
        step.original_parent,
        step.mapped_parent,
        step.workspace_predecessor,
        step.old_delta_commitment,
    ] {
        hash.update(id.as_bytes());
    }
    hash.update((payload.len() as u64).to_be_bytes());
    hash.update(payload);
    Ok(ContentId::from_bytes(hash.finalize().into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use bimv_core::{ProjectId, RebaseOperationId};
    fn cid(n: u8) -> ContentId {
        ContentId::from_bytes([n; 32])
    }
    fn fixed(text: &str) -> ContentId {
        text.parse().unwrap()
    }
    fn step() -> RebaseStepContext {
        RebaseStepContext {
            project: ProjectId::from_bytes([1; 16]),
            operation: RebaseOperationId::from_bytes([2; 16]),
            plan: cid(3),
            selected_range_commitment: cid(4),
            index: 5,
            original: cid(6),
            original_parent: cid(7),
            mapped_parent: cid(8),
            workspace_predecessor: cid(9),
            old_delta_commitment: cid(10),
            adapter_context_commitment: cid(99),
        }
    }
    fn choices() -> Vec<MergeResolution> {
        [
            ResolutionChoice::Base,
            ResolutionChoice::Ours,
            ResolutionChoice::Theirs,
            ResolutionChoice::Delete,
        ]
        .into_iter()
        .enumerate()
        .map(|(i, choice)| MergeResolution {
            conflict: cid(30 + i as u8),
            choice,
        })
        .collect()
    }
    fn manual_payload(count: usize) -> Vec<u8> {
        // Independent literal profile fields and fixed conflict/tag bytes.
        let mut bytes = b"GBNR\0\x01\0\0\0\x02\0\0\0\x01\0\x02".to_vec();
        bytes.extend([20; 32]);
        bytes.extend((count as u32).to_be_bytes());
        for i in 0..count {
            bytes.extend([30 + i as u8; 32]);
            bytes.push(i as u8);
        }
        bytes
    }
    fn manual_context(payload: &[u8]) -> Vec<u8> {
        let mut bytes = b"bimv/bimopen-rebase-decision-context/v1\0".to_vec();
        bytes.extend([12; 32]);
        bytes.extend([1; 16]);
        bytes.extend([2; 16]);
        bytes.extend([3; 32]);
        bytes.extend([4; 32]);
        bytes.extend(5u32.to_be_bytes());
        for id in [6, 7, 8, 9, 10] {
            bytes.extend([id; 32]);
        }
        bytes.extend((payload.len() as u64).to_be_bytes());
        bytes.extend(payload);
        bytes
    }
    #[test]
    fn empty_partial_and_all_four_choice_tags_match_independent_fixed_vectors() {
        let choices = choices();
        for (count, payload_hash, context_bytes, context_hash) in [
            (
                0,
                "0db4b48927c1d9fe6fcacd818527018f1f83f42f60015270166185f93a33f0fc",
                392,
                "fab1cc680f2b9f274af2802020f4facd5c69aefe6d898ab351a5b89d1cf60ce6",
            ),
            (
                4,
                "3165c2bc61ee3dc3f8077deca65ff2e106f9b58ccd24232c1b3b7b6122fa32c2",
                524,
                "ed2e8a1ce9ab2d5726e7901372b108f73cf5441f674918aac90fe256b1a1abd3",
            ),
        ] {
            let manual = manual_payload(count);
            assert_eq!(ContentId::hash(&manual), fixed(payload_hash));
            let bytes = encode(cid(20), &choices[..count]).unwrap();
            assert_eq!(bytes, manual);
            assert_eq!(bytes.len(), 52 + 33 * count);
            let parsed = decode(&bytes, count, bytes.len()).unwrap();
            assert_eq!(parsed.plan, cid(20));
            assert_eq!(parsed.resolutions, choices[..count]);
            assert_eq!(encode(parsed.plan, &parsed.resolutions).unwrap(), bytes);
            let preimage = manual_context(&bytes);
            assert_eq!(preimage.len(), context_bytes);
            assert_eq!(ContentId::hash(&preimage), fixed(context_hash));
            assert_eq!(
                context_commitment(cid(12), &step(), &bytes).unwrap(),
                fixed(context_hash)
            );
        }
        let partial = encode(cid(20), &choices[..2]).unwrap();
        assert_eq!(
            decode(&partial, 2, partial.len()).unwrap().resolutions,
            choices[..2]
        );
    }
    #[test]
    fn borrowed_preflight_rejects_every_truncation_trailing_profile_count_and_tag_error() {
        let good = manual_payload(4);
        for cut in 0..good.len() {
            assert!(
                decode(&good[..cut], MAX_CHOICES, MAX_PAYLOAD_BYTES).is_err(),
                "accepted truncation{cut}"
            );
        }
        let mut trailing = good.clone();
        trailing.push(0);
        assert!(decode(&trailing, MAX_CHOICES, MAX_PAYLOAD_BYTES).is_err());
        for offset in [0, 4, 6, 10, 14] {
            let mut bad = good.clone();
            bad[offset] ^= 0x80;
            assert!(decode(&bad, MAX_CHOICES, MAX_PAYLOAD_BYTES).is_err());
            assert!(context_commitment(cid(12), &step(), &bad).is_err());
        }
        let mut bad = good.clone();
        bad[48..52].copy_from_slice(&u32::MAX.to_be_bytes());
        assert!(decode(&bad, MAX_CHOICES, MAX_PAYLOAD_BYTES).is_err());
        let mut bad = good;
        *bad.last_mut().unwrap() = 4;
        assert!(decode(&bad, MAX_CHOICES, MAX_PAYLOAD_BYTES).is_err());
    }
    #[test]
    fn duplicate_and_unsorted_choices_have_no_alternative_canonical_encoding() {
        let mut list = choices();
        list.swap(0, 1);
        assert!(encode(cid(20), &list).is_err());
        let mut bad = manual_payload(4);
        let first = bad[52..85].to_vec();
        let second = bad[85..118].to_vec();
        bad[52..85].copy_from_slice(&second);
        bad[85..118].copy_from_slice(&first);
        assert!(decode(&bad, 4, bad.len()).is_err());
        let mut list = choices();
        list[1].conflict = list[0].conflict;
        assert!(encode(cid(20), &list).is_err());
        let mut bad = manual_payload(4);
        bad[85..117].copy_from_slice(&[30; 32]);
        assert!(decode(&bad, 4, bad.len()).is_err());
    }
    #[test]
    fn exact_hard_and_caller_caps_are_checked_before_owned_decoding() {
        let resolutions: Vec<_> = (0..MAX_CHOICES)
            .map(|i| {
                let mut key = [0; 32];
                key[24..].copy_from_slice(&(i as u64).to_be_bytes());
                MergeResolution {
                    conflict: ContentId::from_bytes(key),
                    choice: ResolutionChoice::Ours,
                }
            })
            .collect();
        assert_eq!(encoded_len(MAX_CHOICES).unwrap(), 2_162_740);
        assert!(encoded_len(MAX_CHOICES + 1).is_err());
        let bytes = encode(cid(20), &resolutions).unwrap();
        assert_eq!(bytes.len(), MAX_PAYLOAD_BYTES);
        assert_eq!(
            decode(&bytes, MAX_CHOICES, MAX_PAYLOAD_BYTES)
                .unwrap()
                .resolutions,
            resolutions
        );
        assert!(decode(&bytes, MAX_CHOICES - 1, MAX_PAYLOAD_BYTES).is_err());
        assert!(decode(&bytes, MAX_CHOICES, MAX_PAYLOAD_BYTES - 1).is_err());
        assert!(decode(&bytes, usize::MAX, usize::MAX).is_ok());
        let tiny = encode(cid(20), &[]).unwrap();
        assert!(decode(&tiny, 0, 52).is_ok());
        assert!(decode(&tiny, 0, 51).is_err());
    }
    #[test]
    fn every_step_binding_changes_hash_but_adapter_field_is_deliberately_excluded() {
        let payload = manual_payload(4);
        let original = step();
        let baseline = context_commitment(cid(12), &original, &payload).unwrap();
        let mut cases = Vec::new();
        let mut changed = original;
        changed.project = ProjectId::from_bytes([21; 16]);
        cases.push(changed);
        let mut changed = original;
        changed.operation = RebaseOperationId::from_bytes([22; 16]);
        cases.push(changed);
        let mut changed = original;
        changed.plan = cid(23);
        cases.push(changed);
        let mut changed = original;
        changed.selected_range_commitment = cid(24);
        cases.push(changed);
        let mut changed = original;
        changed.index = 6;
        cases.push(changed);
        let mut changed = original;
        changed.original = cid(25);
        cases.push(changed);
        let mut changed = original;
        changed.original_parent = cid(26);
        cases.push(changed);
        let mut changed = original;
        changed.mapped_parent = cid(27);
        cases.push(changed);
        let mut changed = original;
        changed.workspace_predecessor = cid(28);
        cases.push(changed);
        let mut changed = original;
        changed.old_delta_commitment = cid(29);
        cases.push(changed);
        for changed in cases {
            assert_ne!(
                context_commitment(cid(12), &changed, &payload).unwrap(),
                baseline
            );
        }
        assert_ne!(
            context_commitment(cid(13), &original, &payload).unwrap(),
            baseline
        );
        let mut changed = original;
        changed.adapter_context_commitment = cid(42);
        assert_eq!(
            context_commitment(cid(12), &changed, &payload).unwrap(),
            baseline
        );
        let mut payload_changed = payload.clone();
        payload_changed[16] ^= 1;
        assert_ne!(
            context_commitment(cid(12), &original, &payload_changed).unwrap(),
            baseline
        );
        let mut payload_changed = payload;
        *payload_changed.last_mut().unwrap() = 2;
        assert_ne!(
            context_commitment(cid(12), &original, &payload_changed).unwrap(),
            baseline
        );
        let mut changed = original;
        changed.index = 4096;
        assert!(context_commitment(cid(12), &changed, &manual_payload(0)).is_err());
    }
    #[test]
    fn retained_introduction_predecessor_is_not_replaced_by_later_workspace_checkpoint() {
        let payload = manual_payload(2);
        let recorded = step();
        let binding = context_commitment(cid(12), &recorded, &payload).unwrap();
        let mut later = recorded;
        later.workspace_predecessor = cid(80);
        assert_ne!(
            context_commitment(cid(12), &later, &payload).unwrap(),
            binding
        );
        // Reopening must use the core-audited retained decision context, not
        // invent a replacement predecessor from the now-current workspace head.
        assert_eq!(
            context_commitment(cid(12), &recorded, &payload).unwrap(),
            binding
        );
    }
}
