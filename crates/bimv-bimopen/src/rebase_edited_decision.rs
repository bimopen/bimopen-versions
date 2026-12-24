// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Canonical edited native rebase choices. Bytes describe input, never evidence.
use crate::{
    Error, RecordKey, Result,
    resolution::{RecordResolution, RecordResolutionChoice},
};
use bimv_core::{ContentId, rebase_data::RebaseStepContext};
use sha2::{Digest, Sha256};

pub(crate) const DECISION_PROFILE: u16 = 2;
pub(crate) const MAX_CHOICES: usize = 65_536;
pub(crate) const MAX_PAYLOAD_BYTES: usize = 16 << 20;
const MAX_KEY_BYTES: usize = 4096;
const HEADER_BYTES: usize = 52;
const CONTEXT_DOMAIN: &[u8] = b"bimv/bimopen-rebase-decision-context/v2\0";
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct NativeDecision {
    pub plan: ContentId,
    pub resolutions: Vec<RecordResolution>,
}
fn add(a: usize, b: usize) -> Result<usize> {
    a.checked_add(b)
        .ok_or(Error::Limit("edited native decision bytes"))
}
fn key_length(key: &RecordKey) -> Result<usize> {
    let length = key.key_len();
    if length > MAX_KEY_BYTES {
        return Err(Error::Limit("edited native decision key bytes"));
    }
    Ok(length)
}
/// Exact borrowed size preflight. Ordering is checked separately by the encoder
/// so callers can reserve their sorted choice copy before constructing it.
pub(crate) fn encoded_len(resolutions: &[RecordResolution]) -> Result<usize> {
    if resolutions.len() > MAX_CHOICES {
        return Err(Error::Limit("edited native decision choices"));
    }
    let mut length = HEADER_BYTES;
    for resolution in resolutions {
        length = add(length, 33)?;
        if let RecordResolutionChoice::Edited { key, raw } = &resolution.choice {
            length = add(length, add(13, add(key_length(key)?, raw.len())?)?)?;
        }
        if length > MAX_PAYLOAD_BYTES {
            return Err(Error::Limit("edited native decision bytes"));
        }
    }
    Ok(length)
}
fn write_key(bytes: &mut Vec<u8>, key: &RecordKey) {
    let tag = match key {
        RecordKey::Meta(_) => 0,
        RecordKey::Element(_) => 1,
        RecordKey::Type(_) => 2,
        RecordKey::View(_) => 3,
        RecordKey::Blob(_) => 4,
        RecordKey::Family(_) => 5,
        RecordKey::Journal(_) => 6,
    };
    bytes.push(tag);
    bytes.extend_from_slice(&(key.key_len() as u32).to_be_bytes());
    match key {
        RecordKey::Meta(name) => bytes.extend_from_slice(name.as_bytes()),
        RecordKey::Blob(key) => bytes.extend_from_slice(key),
        RecordKey::Element(id)
        | RecordKey::Type(id)
        | RecordKey::View(id)
        | RecordKey::Family(id)
        | RecordKey::Journal(id) => bytes.extend_from_slice(&id.to_be_bytes()),
    }
}
pub(crate) fn encode(plan: ContentId, resolutions: &[RecordResolution]) -> Result<Vec<u8>> {
    let length = encoded_len(resolutions)?;
    if resolutions
        .windows(2)
        .any(|pair| pair[0].conflict >= pair[1].conflict)
    {
        return Err(Error::Invalid(
            "edited native choices must be strictly ordered",
        ));
    }
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(length)
        .map_err(|_| Error::Limit("edited native decision allocation"))?;
    bytes.extend_from_slice(b"GBNR");
    bytes.extend_from_slice(&DECISION_PROFILE.to_be_bytes());
    bytes.extend_from_slice(&2u32.to_be_bytes());
    bytes.extend_from_slice(&1u32.to_be_bytes());
    bytes.extend_from_slice(&2u16.to_be_bytes());
    bytes.extend_from_slice(plan.as_bytes());
    bytes.extend_from_slice(&(resolutions.len() as u32).to_be_bytes());
    for resolution in resolutions {
        bytes.extend_from_slice(resolution.conflict.as_bytes());
        match &resolution.choice {
            RecordResolutionChoice::Base => bytes.push(0),
            RecordResolutionChoice::Ours => bytes.push(1),
            RecordResolutionChoice::Theirs => bytes.push(2),
            RecordResolutionChoice::Delete => bytes.push(3),
            RecordResolutionChoice::Edited { key, raw } => {
                bytes.push(4);
                write_key(&mut bytes, key);
                bytes.extend_from_slice(&(raw.len() as u64).to_be_bytes());
                bytes.extend_from_slice(raw);
            }
        }
    }
    Ok(bytes)
}
struct Reader<'a> {
    bytes: &'a [u8],
    position: usize,
}
impl<'a> Reader<'a> {
    fn take(&mut self, length: usize) -> Result<&'a [u8]> {
        let end = add(self.position, length)?;
        let bytes = self
            .bytes
            .get(self.position..end)
            .ok_or(Error::Invalid("truncated edited native decision"))?;
        self.position = end;
        Ok(bytes)
    }
    fn byte(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn u32(&mut self) -> Result<usize> {
        usize::try_from(u32::from_be_bytes(
            self.take(4)?.try_into().expect("fixed length"),
        ))
        .map_err(|_| Error::Limit("edited native decision count"))
    }
    fn u64(&mut self) -> Result<usize> {
        usize::try_from(u64::from_be_bytes(
            self.take(8)?.try_into().expect("fixed length"),
        ))
        .map_err(|_| Error::Limit("edited native decision bytes"))
    }
    fn key(&mut self) -> Result<(u8, &'a [u8])> {
        let tag = self.byte()?;
        let length = self.u32()?;
        if length > MAX_KEY_BYTES {
            return Err(Error::Limit("edited native decision key bytes"));
        }
        let key = self.take(length)?;
        match tag {
            0 => {
                std::str::from_utf8(key)
                    .map_err(|_| Error::Invalid("edited metadata key UTF-8"))?;
            }
            4 => {}
            1 | 2 | 3 | 5 | 6 if length == 8 => {}
            _ => return Err(Error::Invalid("edited native decision key")),
        }
        Ok((tag, key))
    }
}
/// Validate the entire variable stream, including edited raw lengths and EOF,
/// before allocating any input-derived key, raw byte buffer or choice vector.
pub(crate) fn validate_payload(
    bytes: &[u8],
    max_choices: usize,
    max_bytes: usize,
) -> Result<(ContentId, usize)> {
    if bytes.len() > max_bytes.min(MAX_PAYLOAD_BYTES) {
        return Err(Error::Limit("edited native decision bytes"));
    }
    let mut reader = Reader { bytes, position: 0 };
    if reader.take(16)? != b"GBNR\0\x02\0\0\0\x02\0\0\0\x01\0\x02" {
        return Err(Error::Invalid("unsupported edited native decision profile"));
    }
    let plan = ContentId::from_bytes(reader.take(32)?.try_into().expect("fixed plan"));
    let count = reader.u32()?;
    if count > max_choices.min(MAX_CHOICES) {
        return Err(Error::Limit("edited native decision choices"));
    }
    let mut previous: Option<&[u8]> = None;
    for _ in 0..count {
        let conflict = reader.take(32)?;
        if previous.is_some_and(|old| old >= conflict) {
            return Err(Error::Invalid(
                "edited native choices must be strictly ordered",
            ));
        }
        previous = Some(conflict);
        match reader.byte()? {
            0..=3 => {}
            4 => {
                reader.key()?;
                let length = reader.u64()?;
                reader.take(length)?;
            }
            _ => return Err(Error::Invalid("unsupported edited native choice")),
        }
    }
    if reader.position != bytes.len() {
        return Err(Error::Invalid("trailing edited native decision bytes"));
    }
    Ok((plan, count))
}
fn owned_key(tag: u8, bytes: &[u8]) -> RecordKey {
    match tag {
        0 => RecordKey::Meta(
            std::str::from_utf8(bytes)
                .expect("preflight UTF-8")
                .to_owned(),
        ),
        4 => RecordKey::Blob(bytes.to_vec()),
        _ => {
            let id = u64::from_be_bytes(bytes.try_into().expect("preflight numeric key"));
            match tag {
                1 => RecordKey::Element(id),
                2 => RecordKey::Type(id),
                3 => RecordKey::View(id),
                5 => RecordKey::Family(id),
                6 => RecordKey::Journal(id),
                _ => unreachable!("preflight namespace"),
            }
        }
    }
}
pub(crate) fn decode(bytes: &[u8], max_choices: usize, max_bytes: usize) -> Result<NativeDecision> {
    let (plan, count) = validate_payload(bytes, max_choices, max_bytes)?;
    let mut resolutions = Vec::new();
    resolutions
        .try_reserve_exact(count)
        .map_err(|_| Error::Limit("edited native choices allocation"))?;
    let mut reader = Reader {
        bytes,
        position: HEADER_BYTES,
    };
    for _ in 0..count {
        let conflict =
            ContentId::from_bytes(reader.take(32)?.try_into().expect("preflight conflict"));
        let choice = match reader.byte()? {
            0 => RecordResolutionChoice::Base,
            1 => RecordResolutionChoice::Ours,
            2 => RecordResolutionChoice::Theirs,
            3 => RecordResolutionChoice::Delete,
            4 => {
                let (tag, bytes) = reader.key()?;
                let key = owned_key(tag, bytes);
                let length = reader.u64()?;
                let raw = reader.take(length)?.to_vec();
                RecordResolutionChoice::Edited { key, raw }
            }
            _ => unreachable!("preflight tag"),
        };
        resolutions.push(RecordResolution { conflict, choice });
    }
    Ok(NativeDecision { plan, resolutions })
}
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
    fn choices() -> Vec<RecordResolution> {
        [
            RecordResolutionChoice::Base,
            RecordResolutionChoice::Ours,
            RecordResolutionChoice::Theirs,
            RecordResolutionChoice::Delete,
            RecordResolutionChoice::Edited {
                key: RecordKey::Meta("café".into()),
                raw: vec![],
            },
            RecordResolutionChoice::Edited {
                key: RecordKey::Element(7),
                raw: vec![1, 0, 255],
            },
            RecordResolutionChoice::Edited {
                key: RecordKey::Blob(vec![]),
                raw: vec![0],
            },
        ]
        .into_iter()
        .enumerate()
        .map(|(i, choice)| RecordResolution {
            conflict: cid(30 + i as u8),
            choice,
        })
        .collect()
    }
    fn manual() -> Vec<u8> {
        // Literal independent frames: all four old tags and three variable keys.
        let mut out = b"GBNR\0\x02\0\0\0\x02\0\0\0\x01\0\x02".to_vec();
        out.extend([20; 32]);
        out.extend(7u32.to_be_bytes());
        for i in 0..4u8 {
            out.extend([30 + i; 32]);
            out.push(i);
        }
        for (id, tag, key, raw) in [
            (34, 0, "café".as_bytes().to_vec(), vec![]),
            (35, 1, 7u64.to_be_bytes().to_vec(), vec![1, 0, 255]),
            (36, 4, vec![], vec![0]),
        ] {
            out.extend([id; 32]);
            out.extend([4, tag]);
            out.extend((key.len() as u32).to_be_bytes());
            out.extend(key);
            out.extend((raw.len() as u64).to_be_bytes());
            out.extend(raw);
        }
        out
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
    #[test]
    fn independent_variable_key_payload_and_context_vectors() {
        let expected = manual();
        assert_eq!(expected.len(), 339);
        assert_eq!(
            ContentId::hash(&expected).to_string(),
            "6fed6649c957878ecf51b810ed70647621d40057f6f2e6bad758e776f92e8bcb"
        );
        let encoded = encode(cid(20), &choices()).unwrap();
        assert_eq!(encoded, expected);
        let parsed = decode(&encoded, 7, 339).unwrap();
        assert_eq!(parsed.plan, cid(20));
        assert_eq!(parsed.resolutions, choices());
        let mut context = b"bimv/bimopen-rebase-decision-context/v2\0".to_vec();
        context.extend([12; 32]);
        context.extend([1; 16]);
        context.extend([2; 16]);
        context.extend([3; 32]);
        context.extend([4; 32]);
        context.extend(5u32.to_be_bytes());
        for i in [6, 7, 8, 9, 10] {
            context.extend([i; 32]);
        }
        context.extend(339u64.to_be_bytes());
        context.extend(&encoded);
        assert_eq!(context.len(), 679);
        assert_eq!(
            ContentId::hash(&context).to_string(),
            "2158191533b0e45d9338f3f23e995cc88d4b96c681da068177c30170110d8275"
        );
        assert_eq!(
            context_commitment(cid(12), &step(), &encoded).unwrap(),
            ContentId::hash(&context)
        );
        let mut changed = step();
        changed.adapter_context_commitment = cid(88);
        assert_eq!(
            context_commitment(cid(12), &changed, &encoded).unwrap(),
            ContentId::hash(&context)
        );
        changed.workspace_predecessor = cid(11);
        assert_ne!(
            context_commitment(cid(12), &changed, &encoded).unwrap(),
            ContentId::hash(&context)
        );
        assert_ne!(
            context_commitment(cid(13), &step(), &encoded).unwrap(),
            ContentId::hash(&context)
        );
    }
    #[test]
    fn empty_partial_and_legacy_profile_separation() {
        let empty = encode(cid(20), &[]).unwrap();
        assert_eq!(empty.len(), 52);
        assert!(decode(&empty, 0, 52).unwrap().resolutions.is_empty());
        assert!(crate::rebase_decision::decode(&empty, MAX_CHOICES, MAX_PAYLOAD_BYTES).is_err());
        let old = crate::rebase_decision::encode(cid(20), &[]).unwrap();
        assert!(decode(&old, 0, 52).is_err());
        let partial = encode(cid(20), &choices()[4..5]).unwrap();
        assert!(
            matches!(&decode(&partial,1,partial.len()).unwrap().resolutions[0].choice,
            RecordResolutionChoice::Edited { raw, .. } if raw.is_empty())
        );
        let deleted = encode(
            cid(20),
            &[RecordResolution {
                conflict: cid(34),
                choice: RecordResolutionChoice::Delete,
            }],
        )
        .unwrap();
        assert_ne!(partial, deleted);
    }
    #[test]
    fn all_truncations_trailing_order_and_unknown_tags_refuse() {
        let encoded = manual();
        for end in 0..encoded.len() {
            assert!(
                decode(&encoded[..end], 7, encoded.len()).is_err(),
                "truncation {end}"
            );
        }
        let mut trailing = encoded.clone();
        trailing.push(0);
        assert!(decode(&trailing, 7, trailing.len()).is_err());
        let mut unknown = encoded.clone();
        unknown[84] = 5;
        assert!(decode(&unknown, 7, unknown.len()).is_err());
        let mut duplicate = encoded.clone();
        duplicate[85..117].fill(30);
        assert!(decode(&duplicate, 7, duplicate.len()).is_err());
        let mut unordered = choices();
        unordered.swap(0, 1);
        assert!(encode(cid(20), &unordered).is_err());
        let mut profile = encoded.clone();
        profile[15] = 4;
        assert!(decode(&profile, 7, profile.len()).is_err());
        assert!(decode(&encoded, 6, encoded.len()).is_err());
        assert!(decode(&encoded, 7, encoded.len() - 1).is_err());
    }
    #[test]
    fn malformed_variable_fields_and_input_lengths_refuse_before_decode() {
        let one = encode(cid(20), &choices()[4..5]).unwrap();
        let mut utf8 = one.clone();
        utf8[90] = 255;
        assert!(decode(&utf8, 1, utf8.len()).is_err());
        let mut namespace = one.clone();
        namespace[85] = 7;
        assert!(decode(&namespace, 1, namespace.len()).is_err());
        let mut numeric = one.clone();
        numeric[85] = 1;
        assert!(decode(&numeric, 1, numeric.len()).is_err());
        let mut key_size = one.clone();
        key_size[86..90].copy_from_slice(&4097u32.to_be_bytes());
        assert!(decode(&key_size, 1, key_size.len()).is_err());
        let mut raw_size = one.clone();
        raw_size[95..103].copy_from_slice(&u64::MAX.to_be_bytes());
        assert!(decode(&raw_size, 1, raw_size.len()).is_err());
        let mut count = one.clone();
        count[48..52].copy_from_slice(&u32::MAX.to_be_bytes());
        assert!(decode(&count, MAX_CHOICES, count.len()).is_err());
    }
    #[test]
    fn exact_hard_byte_and_key_bounds_and_one_over() {
        let raw_length = MAX_PAYLOAD_BYTES - 52 - 46 - 8;
        let mut resolutions = vec![RecordResolution {
            conflict: cid(30),
            choice: RecordResolutionChoice::Edited {
                key: RecordKey::Element(7),
                raw: vec![0; raw_length],
            },
        }];
        assert_eq!(encoded_len(&resolutions).unwrap(), MAX_PAYLOAD_BYTES);
        let bytes = encode(cid(20), &resolutions).unwrap();
        assert_eq!(bytes.len(), MAX_PAYLOAD_BYTES);
        assert!(decode(&bytes, 1, MAX_PAYLOAD_BYTES).is_ok());
        assert!(decode(&bytes, 1, MAX_PAYLOAD_BYTES - 1).is_err());
        if let RecordResolutionChoice::Edited { raw, .. } = &mut resolutions[0].choice {
            raw.push(0);
        }
        assert!(encoded_len(&resolutions).is_err());
        resolutions[0].choice = RecordResolutionChoice::Edited {
            key: RecordKey::Blob(vec![0; 4096]),
            raw: vec![],
        };
        assert!(encode(cid(20), &resolutions).is_ok());
        if let RecordResolutionChoice::Edited {
            key: RecordKey::Blob(key),
            ..
        } = &mut resolutions[0].choice
        {
            key.push(0);
        }
        assert!(encoded_len(&resolutions).is_err());
    }
    #[test]
    fn exact_choice_count_and_one_over() {
        let mut choices: Vec<_> = (0..MAX_CHOICES)
            .map(|n| {
                let mut id = [0; 32];
                id[24..].copy_from_slice(&(n as u64).to_be_bytes());
                RecordResolution {
                    conflict: ContentId::from_bytes(id),
                    choice: RecordResolutionChoice::Ours,
                }
            })
            .collect();
        let bytes = encode(cid(20), &choices).unwrap();
        assert_eq!(
            decode(&bytes, MAX_CHOICES, bytes.len())
                .unwrap()
                .resolutions
                .len(),
            MAX_CHOICES
        );
        choices.push(RecordResolution {
            conflict: cid(255),
            choice: RecordResolutionChoice::Ours,
        });
        assert!(encoded_len(&choices).is_err());
    }
}
