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
    validate_header(
        &request.branch,
        &request.message,
        request.changes.len(),
        limits,
    )?;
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

pub(crate) fn validate_header(
    branch: &str,
    message: &str,
    changes: usize,
    limits: Limits,
) -> Result<()> {
    if limits.max_message_bytes > 4096 {
        return Err(Error::Invalid(
            "message limit exceeds profile maximum".into(),
        ));
    }
    branch_name(branch)?;
    if changes == 0 {
        return Err(Error::Invalid("empty changeset".into()));
    }
    if changes > limits.max_changes {
        return Err(Error::Limit("changes per commit"));
    }
    if message.len() > limits.max_message_bytes {
        return Err(Error::Limit("message bytes"));
    }
    Ok(())
}

/// Conservative profile-1 encoded length with every optional commitment charged
/// as present. This performs checked length arithmetic only: it neither copies
/// data nor validates a request, grants writer authority or reserves resources.
/// Callers admit this allowance before invoking the canonical encoder.
pub fn request_encoding_bound(request: &CommitRequest) -> Result<usize> {
    fn add(a: usize, b: usize) -> Result<usize> {
        a.checked_add(b)
            .ok_or(Error::Limit("canonical request bytes"))
    }
    let mut size = b"gitb/local-draft-request/v1\0".len() + 16 + 16 + 8 + 33 + 8 + 8;
    size = add(size, add(request.branch.len(), request.message.len())?)?;
    for change in &request.changes {
        size = add(size, 16 + 33 + 1)?;
        if let Some(value) = &change.value {
            size = add(size, add(8, value.len())?)?;
        }
    }
    Ok(size)
}

pub fn request_bytes(
    project: ProjectId,
    request: &CommitRequest,
    limits: Limits,
) -> Result<Vec<u8>> {
    validate_request(request, limits)?;
    let mut b = request_header(
        project,
        request.transaction,
        &request.branch,
        request.expected_head,
        &request.message,
        request.changes.len(),
    );
    let mut changes: Vec<_> = request.changes.iter().collect();
    changes.sort_unstable_by_key(|c| c.element);
    for change in changes {
        change_header(
            &mut b,
            change.element,
            change.expected,
            change.value.as_ref().map(Vec::len),
        );
        if let Some(value) = &change.value {
            b.extend_from_slice(value);
        }
    }
    Ok(b)
}

pub(crate) fn request_header(
    project: ProjectId,
    transaction: TransactionId,
    branch: &str,
    expected_head: Option<ContentId>,
    message: &str,
    count: usize,
) -> Vec<u8> {
    let mut b = b"gitb/local-draft-request/v1\0".to_vec();
    b.extend_from_slice(project.as_bytes());
    b.extend_from_slice(transaction.as_bytes());
    codec::put_bytes(&mut b, branch.as_bytes());
    codec::put_option(&mut b, expected_head);
    codec::put_bytes(&mut b, message.as_bytes());
    b.extend_from_slice(&(count as u64).to_be_bytes());
    b
}

pub(crate) fn change_header(
    b: &mut Vec<u8>,
    element: ElementId,
    expected: Option<ContentId>,
    value_len: Option<usize>,
) {
    b.extend_from_slice(element.as_bytes());
    codec::put_option(b, expected);
    b.push(u8::from(value_len.is_some()));
    if let Some(len) = value_len {
        b.extend_from_slice(&(len as u64).to_be_bytes());
    }
}

/// Identity of a profile-1 opaque element value, including its blob header.
pub fn blob_id(value: &[u8]) -> ContentId {
    let mut hash = Sha256::new();
    hash.update([b'G', b'B', 1, codec::BLOB]);
    hash.update(value);
    ContentId::from_bytes(hash.finalize().into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn encoding_allowance_covers_every_optional_frame_and_preserves_empty_values() {
        let project = ProjectId::from_bytes([1; 16]);
        for head in [None, Some(ContentId::from_bytes([2; 32]))] {
            for expected in [None, Some(ContentId::from_bytes([3; 32]))] {
                for value in [None, Some(vec![]), Some(vec![0, 255])] {
                    let request = CommitRequest {
                        branch: "main".into(),
                        transaction: TransactionId::from_bytes([4; 16]),
                        expected_head: head,
                        message: "Δ".into(),
                        changes: vec![Change {
                            element: ElementId::from_bytes([5; 16]),
                            expected,
                            value,
                        }],
                    };
                    let bound = request_encoding_bound(&request).unwrap();
                    let fixed = 173;
                    assert_eq!(
                        bound,
                        fixed + request.changes[0].value.as_ref().map_or(0, |v| 8 + v.len())
                    );
                    let bytes = request_bytes(project, &request, Limits::default()).unwrap();
                    assert_eq!(
                        bound - bytes.len(),
                        32 * (usize::from(head.is_none()) + usize::from(expected.is_none()))
                    );
                }
            }
        }
    }
    #[test]
    fn encoding_allowance_never_substitutes_for_shape_or_writer_limits() {
        let project = ProjectId::from_bytes([1; 16]);
        let mut request = CommitRequest {
            branch: "main".into(),
            transaction: TransactionId::from_bytes([2; 16]),
            expected_head: None,
            message: "message".into(),
            changes: vec![Change {
                element: ElementId::from_bytes([3; 16]),
                expected: None,
                value: Some(vec![9]),
            }],
        };
        for axis in 0..3 {
            let mut limits = Limits::default();
            match axis {
                0 => limits.max_changes = 0,
                1 => limits.max_value_bytes = 0,
                _ => limits.max_message_bytes = 0,
            }
            assert!(request_encoding_bound(&request).is_ok());
            assert!(request_bytes(project, &request, limits).is_err());
        }
        request.changes.push(request.changes[0].clone());
        assert!(request_encoding_bound(&request).is_ok());
        assert!(request_bytes(project, &request, Limits::default()).is_err());
        request.changes.clear();
        assert!(request_encoding_bound(&request).is_ok());
        assert!(request_bytes(project, &request, Limits::default()).is_err());
    }
}
