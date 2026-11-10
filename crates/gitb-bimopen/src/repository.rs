// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Native-record adapter profile for local draft repositories.
//! All imported copies must belong to the repository's caller-established
//! document lineage. Native files currently provide no global lineage UUID.
pub mod session;

use crate::{AdapterLimits, Error, NativeSnapshot, RecordKey, Result};
use gitb_core::{
    Change, CommitRequest, ContentId, ElementId, Limits, ProjectId, Receipt, RecordReadLimits,
    Repository, RepositoryProfile, TransactionId,
};
use serde::Serialize;
use std::collections::BTreeMap;
const MANIFEST: &[u8] = b"gitb/bimopen-native-records/v1\0native=2\0identity=local-u64-v1\0";
const RECORD: &[u8] = b"gbbr\x01";
pub(crate) fn manifest_id() -> ElementId {
    id(b"gitb/bimopen-manifest-id/v1\0")
}
fn id(bytes: &[u8]) -> ElementId {
    let hash = ContentId::hash(bytes);
    ElementId::from_bytes(hash.as_bytes()[..16].try_into().expect("fixed hash length"))
}
pub(crate) fn record_id(key: &[u8]) -> ElementId {
    let mut bytes = b"gitb/bimopen-record-id/v1\0".to_vec();
    bytes.extend(key);
    id(&bytes)
}
fn manifest(project: ProjectId) -> Vec<u8> {
    let mut bytes = MANIFEST.to_vec();
    bytes.extend(project.as_bytes());
    bytes
}
fn encoded(key: &RecordKey, value: &[u8]) -> Result<(ElementId, Vec<u8>)> {
    let key = key.encode();
    let identifier = record_id(&key);
    if identifier == manifest_id() {
        return Err(Error::Invalid("adapter record identity collision"));
    }
    let length = u32::try_from(key.len()).map_err(|_| Error::Limit("adapter record key bytes"))?;
    let mut bytes = RECORD.to_vec();
    bytes.extend(length.to_be_bytes());
    bytes.extend(key);
    bytes.extend(value);
    Ok((identifier, bytes))
}
pub(crate) fn read_limits(limits: AdapterLimits) -> Result<RecordReadLimits> {
    let overhead = limits
        .max_key_bytes
        .checked_add(10)
        .ok_or(Error::Limit("adapter key limit overflow"))?;
    Ok(RecordReadLimits {
        max_records: limits
            .max_records
            .checked_add(1)
            .ok_or(Error::Limit("adapter record limit overflow"))?,
        max_value_bytes: limits
            .max_record_bytes
            .checked_add(overhead)
            .ok_or(Error::Limit("adapter record size overflow"))?
            .max(MANIFEST.len() + 16),
        max_total_bytes: limits
            .max_records
            .checked_mul(10)
            .and_then(|n| n.checked_add(limits.max_total_bytes))
            .and_then(|n| n.checked_add(MANIFEST.len() + 16))
            .ok_or(Error::Limit("adapter total limit overflow"))?,
    })
}
/// Decode one exact projected row while borrowing its native payload. The
/// manifest is a separate project-bound row, not a native record.
pub(crate) fn decoded_record<'a>(
    identifier: ElementId,
    bytes: &'a [u8],
    project: ProjectId,
    limits: AdapterLimits,
    validation: &crate::validation::RecordValidation,
) -> Result<Option<(RecordKey, &'a [u8])>> {
    if identifier == manifest_id() {
        if bytes != manifest(project) {
            return Err(Error::Invalid(
                "unsupported adapter manifest or project binding",
            ));
        }
        return Ok(None);
    }
    if !bytes.starts_with(RECORD) || bytes.len() < RECORD.len() + 4 {
        return Err(Error::Invalid("foreign adapter record"));
    }
    let start = RECORD.len() + 4;
    let length = u32::from_be_bytes(
        bytes[RECORD.len()..start]
            .try_into()
            .expect("length checked"),
    ) as usize;
    if length > limits.max_key_bytes.saturating_add(1) {
        return Err(Error::Limit("adapter key bytes"));
    }
    let end = start
        .checked_add(length)
        .ok_or(Error::Limit("adapter key bytes"))?;
    let raw_key = bytes
        .get(start..end)
        .ok_or(Error::Invalid("truncated adapter key"))?;
    // Reject aggregate/count/key/value quotas before hashing an allocated key
    // projection buffer or decoding/copying an owned metadata/blob key.
    validation.preflight(raw_key.len().saturating_sub(1), bytes.len() - end)?;
    if identifier != record_id(raw_key) {
        return Err(Error::Invalid("adapter key identity collision"));
    }
    if bytes.len() - end > limits.max_record_bytes {
        return Err(Error::Limit("native record bytes"));
    }
    if raw_key.len().saturating_sub(1) > limits.max_key_bytes {
        return Err(Error::Limit("native record key bytes"));
    }
    let key = RecordKey::decode(raw_key)?;
    if key.encode() != raw_key {
        return Err(Error::Invalid("noncanonical adapter key"));
    }
    Ok(Some((key, &bytes[end..])))
}

/// Completed repository-only evidence. Portable raw validation does not know
/// projected tree shape. No public constructor or imported proof is provided.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ValidatedRevision {
    project: ProjectId,
    revision: ContentId,
    root: ContentId,
    counts: crate::validation::ValidatedCounts,
    max_depth: usize,
}

// Count actual pinned native core traversals in unit tests, independently of
// derived-owner callback counts. Per-thread state isolates parallel test cases.
#[cfg(test)]
std::thread_local! {
    static SNAPSHOT_WALKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
#[cfg(test)]
fn snapshot_walk_count() -> usize {
    SNAPSHOT_WALKS.with(std::cell::Cell::get)
}

/// All tree/blob reads use one pinned core traversal. Neither payloads nor all
/// native keys are retained here. Canonical key projection plus strict core-key
/// uniqueness excludes duplicate native keys; saved cross-namespace numeric IDs
/// are checked separately by the shared bounded validation accumulator.
pub(crate) fn visit_snapshot(
    repository: &Repository,
    revision: ContentId,
    limits: AdapterLimits,
    mut visitor: impl FnMut(RecordKey, &[u8]) -> Result<()>,
) -> Result<ValidatedRevision> {
    // This bounded decode binds the exact immutable revision's root. The full
    // traversal below independently hashes/decodes the same revision CID.
    let decoded = repository.bounded_revision_envelope(revision)?;
    let mut found_manifest = false;
    let mut validation = crate::validation::RecordValidation::new(limits);
    let mut failure = None;
    #[cfg(test)]
    SNAPSHOT_WALKS.with(|count| count.set(count.get().saturating_add(1)));
    let tree_report = repository
        .visit_records(revision, read_limits(limits)?, |identifier, bytes| {
            let result = (|| -> Result<()> {
                if let Some((key, value)) =
                    decoded_record(identifier, bytes, repository.project(), limits, &validation)?
                {
                    validation.observe(&key, value)?;
                    visitor(key, value)?;
                } else {
                    if found_manifest {
                        return Err(Error::Invalid("duplicate adapter manifest"));
                    }
                    found_manifest = true;
                }
                Ok(())
            })();
            if let Err(error) = result {
                failure = Some(error);
                return Err(gitb_core::Error::Invalid("adapter record rejected".into()));
            }
            Ok(())
        })
        .map_err(|error| failure.unwrap_or(Error::Core(error)))?;
    if !found_manifest {
        return Err(Error::Invalid("missing adapter manifest"));
    }
    let counts = validation.finish()?;
    if counts.records.checked_add(1) != Some(tree_report.records) {
        return Err(Error::Invalid("native/core record count mismatch"));
    }
    let root = decoded
        .root()
        .ok_or(Error::Invalid("empty native projected tree"))?;
    let max_depth = tree_report
        .max_depth
        .ok_or(Error::Invalid("missing native tree depth"))?;
    if max_depth > gitb_core::tree::MAX_DEPTH {
        return Err(Error::Invalid("invalid completed native tree depth"));
    }
    Ok(ValidatedRevision {
        project: decoded.project(),
        revision,
        root,
        counts,
        max_depth,
    })
}

/// Inspect recognized native reference paths from one complete pinned traversal.
/// The result is diagnostic; it cannot certify full dependency or model validity.
pub fn audit_references(
    repository: &Repository,
    revision: ContentId,
    limits: crate::references::ReferenceLimits,
) -> Result<crate::references::ReferenceAudit> {
    let mut builder = crate::references::Builder::new(limits)?;
    let validated = visit_snapshot(repository, revision, limits.adapter, |key, value| {
        builder.observe(&key, value)
    })?;
    if !validated.counts.clean.is_clean() {
        return Err(Error::Invalid(
            "reference audit requires clean saved snapshots",
        ));
    }
    builder.finish(crate::references::ReferenceSource::Revision {
        project: repository.project(),
        revision,
    })
}

/// Complete retained snapshot validation without materializing native payloads.
/// The temporary saved-ID set is bounded by the native record-count quota.
#[cfg(test)]
pub(crate) fn validate_snapshot(
    repository: &Repository,
    revision: ContentId,
    limits: AdapterLimits,
) -> Result<ValidatedRevision> {
    visit_snapshot(repository, revision, limits, |_, _| Ok(()))
}

/// Load a complete adapter snapshot. Foreign records, unsupported manifests,
/// key/hash collisions and invalid native envelopes fail without partial output.
pub fn load_snapshot(
    repository: &Repository,
    revision: ContentId,
    limits: AdapterLimits,
) -> Result<NativeSnapshot> {
    let mut snapshot = NativeSnapshot::default();
    visit_snapshot(repository, revision, limits, |key, value| {
        if snapshot.records.insert(key, value.to_vec()).is_some() {
            return Err(Error::Invalid("duplicate adapter record"));
        }
        Ok(())
    })?;
    Ok(snapshot)
}
#[derive(Clone, Debug)]
pub struct ImportRequest {
    pub branch: String,
    pub transaction: TransactionId,
    pub expected_head: Option<ContentId>,
    pub message: String,
}
#[derive(Debug, Serialize)]
pub struct ImportReport {
    pub revision: Option<ContentId>,
    pub changed_records: usize,
    pub unchanged: bool,
    pub receipt: Option<Receipt>,
}
/// Atomically version raw rows in an explicitly local, unattributed draft.
/// Repeating the exact transaction with the original expected head replays its
/// receipt. A no-change observation is not a durable transaction receipt.
/// This bounded first adapter materializes snapshots and is not a streaming
/// million-element importer; limits bound input bytes, not total process RSS.
pub fn import_snapshot(
    repository: &mut Repository,
    snapshot: &NativeSnapshot,
    request: &ImportRequest,
    limits: AdapterLimits,
) -> Result<ImportReport> {
    let prepared = prepare_import(repository, snapshot, request, limits, false)?;
    let Some(prepared) = prepared else {
        return Ok(ImportReport {
            revision: request.expected_head,
            changed_records: 0,
            unchanged: true,
            receipt: None,
        });
    };
    repository.set_limits(import_limits(limits)?)?;
    let changed_records = prepared
        .changes
        .iter()
        .filter(|change| change.element != manifest_id())
        .count();
    let receipt = repository.commit(&prepared)?;
    Ok(ImportReport {
        revision: Some(receipt.revision),
        changed_records,
        unchanged: false,
        receipt: Some(receipt),
    })
}
pub(crate) fn import_limits(limits: AdapterLimits) -> Result<Limits> {
    let caps = read_limits(limits)?;
    Ok(Limits {
        max_changes: caps
            .max_records
            .checked_mul(2)
            .ok_or(Error::Limit("adapter changes overflow"))?,
        max_value_bytes: caps.max_value_bytes,
        max_commit_bytes: caps.max_total_bytes,
        max_message_bytes: 4096,
    })
}
pub(crate) fn prepare_import(
    repository: &Repository,
    snapshot: &NativeSnapshot,
    request: &ImportRequest,
    limits: AdapterLimits,
    force_revision: bool,
) -> Result<Option<CommitRequest>> {
    snapshot.validate(limits)?;
    if repository.profile()? != RepositoryProfile::LocalDraft {
        return Err(Error::Invalid(
            "native adapter currently requires local draft profile",
        ));
    }
    let previous = if let Some(revision) = request.expected_head {
        load_snapshot(repository, revision, limits)?
    } else {
        NativeSnapshot::default()
    };
    let mut old = BTreeMap::new();
    for (key, value) in &previous.records {
        let (id, bytes) = encoded(key, value)?;
        if old.insert(id, bytes).is_some() {
            return Err(Error::Invalid("adapter record identity collision"));
        }
    }
    if request.expected_head.is_some() {
        old.insert(manifest_id(), manifest(repository.project()));
    }
    let mut new = BTreeMap::new();
    for (key, value) in &snapshot.records {
        let (id, bytes) = encoded(key, value)?;
        if new.insert(id, bytes).is_some() {
            return Err(Error::Invalid("adapter record identity collision"));
        }
    }
    new.insert(manifest_id(), manifest(repository.project()));
    let mut changes = Vec::new();
    for (&element, value) in &old {
        if !new.contains_key(&element) {
            changes.push(Change {
                element,
                expected: Some(Repository::blob_id(value)),
                value: None,
            });
        }
    }
    for (&element, value) in &new {
        if old.get(&element) != Some(value) {
            changes.push(Change {
                element,
                expected: old.get(&element).map(|v| Repository::blob_id(v)),
                value: Some(value.clone()),
            });
        }
    }
    if changes.is_empty() {
        if force_revision {
            // Retain an explicit integration revision even when its model tree
            // equals the selected input. Prior revision identities stay intact.
            let value = manifest(repository.project());
            changes.push(Change {
                element: manifest_id(),
                expected: Some(Repository::blob_id(&value)),
                value: Some(value),
            });
        } else {
            if repository.head(&request.branch)? != request.expected_head {
                return Err(Error::Invalid("branch moved during unchanged import"));
            }
            return Ok(None);
        }
    }
    Ok(Some(CommitRequest {
        branch: request.branch.clone(),
        transaction: request.transaction,
        expected_head: request.expected_head,
        changes,
        message: request.message.clone(),
    }))
}
