// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Canonical linear and ordered-parent revision encodings.
//!
//! Decoding establishes object framing only. Project, graph closure, receipt
//! correspondence and authorization remain separate checks.
use crate::{
    ContentId, Error, ProjectId, Result, TransactionId,
    codec::{self, Reader},
};
use serde::Serialize;
mod project_inventory;
pub use project_inventory::ProjectInventoryRevision;
mod stored;
pub use stored::StoredRevisionEnvelope;
mod project_history;
pub use project_history::walk_experimental_project_history;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
pub(crate) use project_history::walk_stored_project_history;

pub const MAX_LINEAR_REVISION_BYTES: usize = 4238;
pub const MAX_MERGE_REVISION_BYTES: usize = 4464;
pub const MAX_REVISION_BYTES: usize = MAX_MERGE_REVISION_BYTES;
pub const MAX_MERGE_PARENTS: usize = 8;
pub const MERGE_REVISION_PROFILE: u16 = 2;
pub const MAX_REVISION_MESSAGE_BYTES: usize = 4096;

/// Original kind-2 revision. Its fields and canonical bytes are unchanged.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Revision {
    pub project: ProjectId,
    pub transaction: TransactionId,
    pub parent: Option<ContentId>,
    pub root: Option<ContentId>,
    pub request: ContentId,
    pub message: String,
}
impl Revision {
    pub(crate) fn encode(&self) -> Vec<u8> {
        let mut b = codec::header(codec::REVISION);
        b.extend_from_slice(self.project.as_bytes());
        b.extend_from_slice(self.transaction.as_bytes());
        codec::put_option(&mut b, self.parent);
        codec::put_option(&mut b, self.root);
        b.extend_from_slice(self.request.as_bytes());
        codec::put_bytes(&mut b, self.message.as_bytes());
        b
    }
    pub(crate) fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() > MAX_LINEAR_REVISION_BYTES {
            return Err(Error::Integrity("oversized linear revision".into()));
        }
        let mut r = Reader::new(bytes, codec::REVISION)?;
        let project = ProjectId::from_bytes(r.array()?);
        let transaction = TransactionId::from_bytes(r.array()?);
        let parent = r.option()?;
        let root = r.option()?;
        let request = ContentId::from_bytes(r.array()?);
        let message = message(&mut r)?;
        r.finish()?;
        Ok(Self {
            project,
            transaction,
            parent,
            root,
            request,
            message: message.to_owned(),
        })
    }
}
/// Kind-3 profile-2 revision. The first parent retains destination semantics;
/// remaining parents must be strictly ordered and cannot repeat the first.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct MergeRevision {
    pub project: ProjectId,
    pub transaction: TransactionId,
    pub parents: Vec<ContentId>,
    pub root: Option<ContentId>,
    pub request: ContentId,
    pub message: String,
}
fn validate_parents(parents: &[ContentId]) -> Result<()> {
    if !(2..=MAX_MERGE_PARENTS).contains(&parents.len()) {
        return Err(Error::Integrity("invalid merge parent count".into()));
    }
    if parents[1..].contains(&parents[0]) || parents[1..].windows(2).any(|pair| pair[0] >= pair[1])
    {
        return Err(Error::Integrity("noncanonical merge parent order".into()));
    }
    Ok(())
}
fn message<'a>(reader: &mut Reader<'a>) -> Result<&'a str> {
    let bytes = reader
        .bytes(MAX_REVISION_MESSAGE_BYTES)
        .map_err(|error| match error {
            Error::Limit(_) => Error::Integrity("oversized revision message".into()),
            other => other,
        })?;
    std::str::from_utf8(bytes).map_err(|_| Error::Integrity("revision message is not UTF-8".into()))
}
impl MergeRevision {
    pub fn encode(&self) -> Result<Vec<u8>> {
        validate_parents(&self.parents)?;
        if self.message.len() > MAX_REVISION_MESSAGE_BYTES {
            return Err(Error::Integrity("oversized merge revision message".into()));
        }
        let mut b = codec::header(codec::MERGE_REVISION);
        b.extend_from_slice(&MERGE_REVISION_PROFILE.to_be_bytes());
        b.extend_from_slice(self.project.as_bytes());
        b.extend_from_slice(self.transaction.as_bytes());
        b.push(self.parents.len() as u8);
        for parent in &self.parents {
            b.extend_from_slice(parent.as_bytes());
        }
        codec::put_option(&mut b, self.root);
        b.extend_from_slice(self.request.as_bytes());
        codec::put_bytes(&mut b, self.message.as_bytes());
        debug_assert!(b.len() <= MAX_MERGE_REVISION_BYTES);
        Ok(b)
    }
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() > MAX_MERGE_REVISION_BYTES {
            return Err(Error::Integrity("oversized merge revision".into()));
        }
        let mut r = Reader::new(bytes, codec::MERGE_REVISION)?;
        if u16::from_be_bytes(r.array()?) != MERGE_REVISION_PROFILE {
            return Err(Error::Integrity(
                "unsupported merge revision profile".into(),
            ));
        }
        let project = ProjectId::from_bytes(r.array()?);
        let transaction = TransactionId::from_bytes(r.array()?);
        let count = r.take(1)?[0] as usize;
        if !(2..=MAX_MERGE_PARENTS).contains(&count) {
            return Err(Error::Integrity("invalid merge parent count".into()));
        }
        let mut parents = Vec::with_capacity(count);
        for _ in 0..count {
            parents.push(ContentId::from_bytes(r.array()?));
        }
        validate_parents(&parents)?;
        let root = r.option()?;
        let request = ContentId::from_bytes(r.array()?);
        let message = message(&mut r)?;
        r.finish()?;
        Ok(Self {
            project,
            transaction,
            parents,
            root,
            request,
            message: message.to_owned(),
        })
    }
}
/// The content edge of a revision, independent of its history parents.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RevisionContent {
    Records(Option<ContentId>),
    Inventory(ContentId),
}

/// A revision family whose extra parent edges are never projected away.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", content = "revision", rename_all = "snake_case")]
pub enum RevisionEnvelope {
    Linear(Revision),
    Merge(MergeRevision),
}
impl RevisionEnvelope {
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() > MAX_REVISION_BYTES {
            return Err(Error::Integrity("oversized revision envelope".into()));
        }
        match bytes.get(3).copied() {
            Some(codec::REVISION) => Revision::decode(bytes).map(Self::Linear),
            Some(codec::MERGE_REVISION) => MergeRevision::decode(bytes).map(Self::Merge),
            _ => Err(Error::Integrity("unsupported revision object kind".into())),
        }
    }
    pub fn encode(&self) -> Result<Vec<u8>> {
        match self {
            Self::Linear(revision) => {
                if revision.message.len() > MAX_REVISION_MESSAGE_BYTES {
                    return Err(Error::Integrity("oversized linear revision message".into()));
                }
                Ok(revision.encode())
            }
            Self::Merge(revision) => revision.encode(),
        }
    }
    pub fn kind(&self) -> u8 {
        match self {
            Self::Linear(_) => codec::REVISION,
            Self::Merge(_) => codec::MERGE_REVISION,
        }
    }
    pub fn is_merge(&self) -> bool {
        matches!(self, Self::Merge(_))
    }
    pub fn project(&self) -> ProjectId {
        match self {
            Self::Linear(r) => r.project,
            Self::Merge(r) => r.project,
        }
    }
    pub fn transaction(&self) -> TransactionId {
        match self {
            Self::Linear(r) => r.transaction,
            Self::Merge(r) => r.transaction,
        }
    }
    pub fn root(&self) -> Option<ContentId> {
        match self {
            Self::Linear(r) => r.root,
            Self::Merge(r) => r.root,
        }
    }
    pub fn content(&self) -> RevisionContent {
        RevisionContent::Records(self.root())
    }
    pub fn request(&self) -> ContentId {
        match self {
            Self::Linear(r) => r.request,
            Self::Merge(r) => r.request,
        }
    }
    pub fn message(&self) -> &str {
        match self {
            Self::Linear(r) => &r.message,
            Self::Merge(r) => &r.message,
        }
    }
    pub fn parents(&self) -> &[ContentId] {
        match self {
            Self::Linear(r) => r.parent.as_slice(),
            Self::Merge(r) => &r.parents,
        }
    }
    pub fn first_parent(&self) -> Option<ContentId> {
        self.parents().first().copied()
    }
    pub fn additional_parents(&self) -> &[ContentId] {
        match self {
            Self::Linear(_) => &[],
            Self::Merge(r) => r.parents.get(1..).unwrap_or(&[]),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn merge() -> MergeRevision {
        MergeRevision {
            project: ProjectId::from_bytes([1; 16]),
            transaction: TransactionId::from_bytes([2; 16]),
            parents: vec![
                ContentId::from_bytes([4; 32]),
                ContentId::from_bytes([3; 32]),
            ],
            root: None,
            request: ContentId::from_bytes([5; 32]),
            message: "Aé".into(),
        }
    }
    #[test]
    fn independent_linear_and_merge_vectors_preserve_framing() {
        let linear = Revision {
            project: ProjectId::from_bytes([1; 16]),
            transaction: TransactionId::from_bytes([2; 16]),
            parent: None,
            root: None,
            request: ContentId::from_bytes([5; 32]),
            message: "Aé".into(),
        };
        let bytes = linear.encode();
        let expected = [
            b"GB\x01\x02".as_slice(),
            &[1; 16],
            &[2; 16],
            &[0, 0],
            &[5; 32],
            &3u64.to_be_bytes(),
            b"A\xc3\xa9",
        ]
        .concat();
        assert_eq!(bytes, expected);
        assert_eq!(
            ContentId::hash(&bytes).to_string(),
            "aa9755639945c65b46383ab06d9e0d534add415f5267939c1d7f64624a483e38"
        );
        let bytes = merge().encode().unwrap();
        let expected = [
            b"GB\x01\x03\x00\x02".as_slice(),
            &[1; 16],
            &[2; 16],
            &[2],
            &[4; 32],
            &[3; 32],
            &[0],
            &[5; 32],
            &3u64.to_be_bytes(),
            b"A\xc3\xa9",
        ]
        .concat();
        assert_eq!(bytes, expected);
        assert_eq!(
            ContentId::hash(&bytes).to_string(),
            "3f8c3e4e4d4f3449fb0386269441c01cc7254a822063f954ce5958180d510c5d"
        );
        assert_eq!(MergeRevision::decode(&bytes).unwrap(), merge());
        assert!(Revision::decode(&bytes).is_err());
    }
    #[test]
    fn exact_maximum_bound_and_one_more_refuse_before_decoding() {
        let mut value = merge();
        value.parents = (1..=8).map(|v| ContentId::from_bytes([v; 32])).collect();
        value.root = Some(ContentId::from_bytes([9; 32]));
        value.message = "z".repeat(4096);
        let bytes = value.encode().unwrap();
        assert_eq!(bytes.len(), 4464);
        assert_eq!(MergeRevision::decode(&bytes).unwrap(), value);
        assert_eq!(
            ContentId::hash(&bytes).to_string(),
            "eb549c4fdcfd57478917a1d9447205efbb3dfec5d4d614042875b02e285da532"
        );
        let mut extra = bytes;
        extra.push(0);
        assert!(matches!(
            MergeRevision::decode(&extra),
            Err(Error::Integrity(_))
        ));
        value.message.push('x');
        assert!(value.encode().is_err());
        let mut linear = Revision {
            project: value.project,
            transaction: value.transaction,
            parent: Some(value.parents[0]),
            root: value.root,
            request: value.request,
            message: "z".repeat(4096),
        };
        assert_eq!(linear.encode().len(), 4238);
        linear.message.push('x');
        assert!(RevisionEnvelope::Linear(linear).encode().is_err());
    }
    #[test]
    fn malformed_merge_parent_profiles_tags_utf8_and_trailing_are_rejected() {
        let valid = merge().encode().unwrap();
        for count in [0, 1, 9, 255] {
            let mut bytes = valid.clone();
            bytes[38] = count;
            assert!(MergeRevision::decode(&bytes).is_err());
        }
        for offset in [4, 5] {
            let mut bytes = valid.clone();
            bytes[offset] = 9;
            assert!(MergeRevision::decode(&bytes).is_err());
        }
        let mut value = merge();
        value.parents = vec![value.parents[0]; 2];
        assert!(value.encode().is_err());
        value.parents = vec![
            ContentId::from_bytes([9; 32]),
            ContentId::from_bytes([3; 32]),
            ContentId::from_bytes([2; 32]),
        ];
        assert!(value.encode().is_err());
        value.parents = vec![
            ContentId::from_bytes([9; 32]),
            ContentId::from_bytes([2; 32]),
            ContentId::from_bytes([2; 32]),
        ];
        assert!(value.encode().is_err());
        let mut bytes = valid.clone();
        bytes[103] = 2;
        assert!(MergeRevision::decode(&bytes).is_err());
        let mut bytes = valid.clone();
        *bytes.last_mut().unwrap() = 255;
        assert!(MergeRevision::decode(&bytes).is_err());
        let mut bytes = valid.clone();
        bytes.push(0);
        assert!(MergeRevision::decode(&bytes).is_err());
        let mut bytes = valid.clone();
        bytes[136..144].copy_from_slice(&u64::MAX.to_be_bytes());
        assert!(matches!(
            MergeRevision::decode(&bytes),
            Err(Error::Integrity(_))
        ));
        for end in 0..valid.len() {
            assert!(MergeRevision::decode(&valid[..end]).is_err());
        }
        let mut bytes = valid;
        bytes[3] = 0;
        assert!(RevisionEnvelope::decode(&bytes).is_err());
    }
    #[test]
    fn ordered_accessors_never_hide_additional_edges() {
        let value = RevisionEnvelope::Merge(merge());
        assert_eq!(value.parents(), merge().parents);
        assert_eq!(value.first_parent(), Some(merge().parents[0]));
        assert_eq!(value.additional_parents(), &merge().parents[1..]);
        assert!(value.is_merge());
        assert_eq!(
            RevisionEnvelope::decode(&value.encode().unwrap()).unwrap(),
            value
        );
    }
}
