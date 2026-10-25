// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Portable local-draft requests and their exact profile-1 preimages.
use crate::{ContentId, ElementId, Error, ProjectId, Result, TransactionId, codec};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

/// Resource limits are checked before opening a write transaction.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub max_changes: usize,
    pub max_value_bytes: usize,
    pub max_commit_bytes: usize,
    pub max_message_bytes: usize,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            max_changes: 10_000,
            max_value_bytes: 1 << 20,
            max_commit_bytes: 16 << 20,
            max_message_bytes: 4096,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Change {
    pub element: ElementId,
    /// Exact previous blob identity, or None to require absence.
    pub expected: Option<ContentId>,
    /// None deletes the element; Some(empty) stores a present empty value.
    pub value: Option<Vec<u8>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommitRequest {
    pub branch: String,
    pub transaction: TransactionId,
    pub expected_head: Option<ContentId>,
    pub changes: Vec<Change>,
    pub message: String,
}

pub(crate) fn branch_name(name: &str) -> Result<()> {
    if name.is_empty()
        || name.len() > 128
        || !name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_-/.".contains(&c))
        || name
            .split('/')
            .any(|s| s.is_empty() || s == "." || s == "..")
    {
        return Err(Error::Invalid(
            "branch requires a portable nonempty name".into(),
        ));
    }
    Ok(())
}
/// Shared shape admission; this grants no model, storage or writer evidence.
pub(crate) fn validate_request(request: &CommitRequest, limits: Limits) -> Result<()> {
    if limits.max_message_bytes > 4096 {
        return Err(Error::Invalid(
            "message limit exceeds profile maximum".into(),
        ));
    }
    branch_name(&request.branch)?;
    if request.changes.is_empty() {
        return Err(Error::Invalid("empty changeset".into()));
    }
    if request.changes.len() > limits.max_changes {
        return Err(Error::Limit("changes per commit"));
    }
    if request.message.len() > limits.max_message_bytes {
        return Err(Error::Limit("message bytes"));
    }
    let mut total = 0usize;
    let mut ids = BTreeSet::new();
    for c in &request.changes {
        if !ids.insert(c.element) {
            return Err(Error::Invalid("duplicate element in changeset".into()));
        }
        if let Some(value) = &c.value {
            if value.len() > limits.max_value_bytes {
                return Err(Error::Limit("element value bytes"));
            }
            total = total
                .checked_add(value.len())
                .ok_or(Error::Limit("changeset bytes"))?;
        }
    }
    if total > limits.max_commit_bytes {
        return Err(Error::Limit("changeset bytes"));
    }
    Ok(())
}

pub fn request_bytes(
    project: ProjectId,
    request: &CommitRequest,
    limits: Limits,
) -> Result<Vec<u8>> {
    validate_request(request, limits)?;
    let mut b = b"gitb/local-draft-request/v1\0".to_vec();
    b.extend_from_slice(project.as_bytes());
    b.extend_from_slice(request.transaction.as_bytes());
    codec::put_bytes(&mut b, request.branch.as_bytes());
    codec::put_option(&mut b, request.expected_head);
    codec::put_bytes(&mut b, request.message.as_bytes());
    let mut changes: Vec<_> = request.changes.iter().collect();
    changes.sort_unstable_by_key(|c| c.element);
    b.extend_from_slice(&(changes.len() as u64).to_be_bytes());
    for change in changes {
        b.extend_from_slice(change.element.as_bytes());
        codec::put_option(&mut b, change.expected);
        b.push(u8::from(change.value.is_some()));
        if let Some(value) = &change.value {
            codec::put_bytes(&mut b, value);
        }
    }
    Ok(b)
}

/// Identity of a profile-1 opaque element value, including its blob header.
pub fn blob_id(value: &[u8]) -> ContentId {
    let mut hash = Sha256::new();
    hash.update([b'G', b'B', 1, codec::BLOB]);
    hash.update(value);
    ContentId::from_bytes(hash.finalize().into())
}
