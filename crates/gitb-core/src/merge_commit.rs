// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Explicit profile-2 local merge requests. Parent edges do not authenticate authors.
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
use crate::CommitRequest;
use crate::{Change, ContentId, Error, Limits, ProjectId, Result, TransactionId, codec};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Apply explicit resolved changes to the first parent and retain all listed histories.
/// Additional parents must be unique, sorted, and distinct from the destination head.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MergeCommitRequest {
    pub branch: String,
    pub transaction: TransactionId,
    pub expected_head: ContentId,
    pub additional_parents: Vec<ContentId>,
    pub changes: Vec<Change>,
    pub message: String,
}

pub(crate) fn validate_parents(first: ContentId, additional: &[ContentId]) -> Result<()> {
    if additional.is_empty() || additional.len() >= crate::revision::MAX_MERGE_PARENTS {
        return Err(Error::Invalid(
            "merge requires two through eight parents".into(),
        ));
    }
    if additional.contains(&first) || additional.windows(2).any(|pair| pair[0] >= pair[1]) {
        return Err(Error::Invalid(
            "additional merge parents must be distinct and strictly ordered".into(),
        ));
    }
    Ok(())
}

/// Exact merge fingerprint preimage, independent of unchanged legacy draft encodings.
/// Zero changes are legal: joining equal content still retains distinct histories.
pub fn request_bytes(
    project: ProjectId,
    request: &MergeCommitRequest,
    limits: Limits,
) -> Result<Vec<u8>> {
    request_bytes_parts(project, request.into(), &request.additional_parents, limits)
}

pub(crate) fn request_bytes_parts(
    project: ProjectId,
    request: ModelRequest<'_>,
    additional: &[ContentId],
    limits: Limits,
) -> Result<Vec<u8>> {
    let first = request
        .expected_head
        .ok_or_else(|| Error::Invalid("merge requires a first parent".into()))?;
    if limits.max_message_bytes > 4096 {
        return Err(Error::Invalid(
            "message limit exceeds profile maximum".into(),
        ));
    }
    crate::draft::branch_name(request.branch)?;
    validate_parents(first, additional)?;
    if request.changes.len() > limits.max_changes {
        return Err(Error::Limit("changes per merge"));
    }
    if request.message.len() > limits.max_message_bytes {
        return Err(Error::Limit("message bytes"));
    }
    let mut total = 0usize;
    let mut ids = BTreeSet::new();
    for change in request.changes {
        if !ids.insert(change.element) {
            return Err(Error::Invalid(
                "duplicate element in merge changeset".into(),
            ));
        }
        if let Some(value) = &change.value {
            if value.len() > limits.max_value_bytes {
                return Err(Error::Limit("element value bytes"));
            }
            total = total
                .checked_add(value.len())
                .ok_or(Error::Limit("merge changeset bytes"))?;
        }
    }
    if total > limits.max_commit_bytes {
        return Err(Error::Limit("merge changeset bytes"));
    }
    let mut bytes = b"gitb/local-merge-request/v2\0".to_vec();
    bytes.extend_from_slice(project.as_bytes());
    bytes.extend_from_slice(request.transaction.as_bytes());
    codec::put_bytes(&mut bytes, request.branch.as_bytes());
    bytes.extend_from_slice(first.as_bytes());
    bytes.push(additional.len() as u8);
    for parent in additional {
        bytes.extend_from_slice(parent.as_bytes());
    }
    codec::put_bytes(&mut bytes, request.message.as_bytes());
    let mut changes: Vec<_> = request.changes.iter().collect();
    changes.sort_unstable_by_key(|change| change.element);
    bytes.extend_from_slice(&(changes.len() as u64).to_be_bytes());
    for change in changes {
        bytes.extend_from_slice(change.element.as_bytes());
        codec::put_option(&mut bytes, change.expected);
        bytes.push(u8::from(change.value.is_some()));
        if let Some(value) = &change.value {
            codec::put_bytes(&mut bytes, value);
        }
    }
    Ok(bytes)
}

#[derive(Clone, Copy)]
pub(crate) struct ModelRequest<'a> {
    pub branch: &'a str,
    pub transaction: TransactionId,
    pub expected_head: Option<ContentId>,
    pub changes: &'a [Change],
    pub message: &'a str,
}
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
impl<'a> From<&'a CommitRequest> for ModelRequest<'a> {
    fn from(value: &'a CommitRequest) -> Self {
        Self {
            branch: &value.branch,
            transaction: value.transaction,
            expected_head: value.expected_head,
            changes: &value.changes,
            message: &value.message,
        }
    }
}
impl<'a> From<&'a MergeCommitRequest> for ModelRequest<'a> {
    fn from(value: &'a MergeCommitRequest) -> Self {
        Self {
            branch: &value.branch,
            transaction: value.transaction,
            expected_head: Some(value.expected_head),
            changes: &value.changes,
            message: &value.message,
        }
    }
}
