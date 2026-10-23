// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Hostile adapter envelopes inside otherwise valid local draft revisions.
//! Tests use public APIs and never open an external model or a private vault.
#![cfg(all(feature = "native", not(target_family = "wasm")))]
use gitb_bimopen::{
    AdapterLimits, Error, NativeSnapshot, RecordKey,
    repository::{ImportRequest, import_snapshot, load_snapshot},
};
use gitb_core::{
    Change, CommitRequest, ContentId, ElementId, ProjectId, RecordReadLimits, Repository,
    TransactionId,
};
use std::collections::BTreeMap;

const RECORD: &[u8] = b"gbbr\x01";
fn fixture() -> (tempfile::TempDir, Repository, ContentId) {
    let directory = tempfile::tempdir().unwrap();
    let mut repository = Repository::create(
        directory.path().join("repository"),
        ProjectId::from_bytes([1; 16]),
    )
    .unwrap();
    let snapshot = NativeSnapshot {
        records: BTreeMap::from([
            (RecordKey::Meta("format".into()), b"bimopen".to_vec()),
            (
                RecordKey::Meta("version".into()),
                2u32.to_le_bytes().to_vec(),
            ),
            (RecordKey::Meta("header".into()), vec![0x80]),
            (RecordKey::Meta("extension".into()), vec![42; 8]),
        ]),
    };
    let report = import_snapshot(
        &mut repository,
        &snapshot,
        &ImportRequest {
            branch: "main".into(),
            transaction: TransactionId::from_bytes([1; 16]),
            expected_head: None,
            message: "Adapter baseline".into(),
        },
        AdapterLimits::default(),
    )
    .unwrap();
    (directory, repository, report.revision.unwrap())
}
fn rows(repository: &Repository, revision: ContentId) -> Vec<(ElementId, Vec<u8>)> {
    repository
        .records(revision, RecordReadLimits::default())
        .unwrap()
}
fn replace(
    repository: &Repository,
    revision: ContentId,
    identifier: ElementId,
    old: &[u8],
    new: Vec<u8>,
) -> ContentId {
    repository
        .commit(&CommitRequest {
            branch: "main".into(),
            transaction: TransactionId::from_bytes([2; 16]),
            expected_head: Some(revision),
            changes: vec![Change {
                element: identifier,
                expected: Some(Repository::blob_id(old)),
                value: Some(new),
            }],
            message: "Hostile stored envelope".into(),
        })
        .unwrap()
        .revision
}
fn encoded_extension(repository: &Repository, revision: ContentId) -> (ElementId, Vec<u8>) {
    rows(repository, revision)
        .into_iter()
        .find(|(_, bytes)| bytes.starts_with(RECORD) && bytes.get(10..19) == Some(b"extension"))
        .expect("captured metadata envelope")
}

#[test]
fn unsupported_manifest_and_foreign_records_fail_without_partial_snapshot() {
    for manifest in [true, false] {
        let (_directory, repository, revision) = fixture();
        let (id, old) = rows(&repository, revision)
            .into_iter()
            .find(|(_, bytes)| bytes.starts_with(RECORD) != manifest)
            .unwrap();
        let new = if manifest {
            let mut new = old.clone();
            *new.last_mut().unwrap() ^= 1;
            new
        } else {
            b"foreign record".to_vec()
        };
        let changed = replace(&repository, revision, id, &old, new);
        assert!(matches!(
            load_snapshot(&repository, changed, AdapterLimits::default()),
            Err(Error::Invalid(_))
        ));
        assert!(load_snapshot(&repository, revision, AdapterLimits::default()).is_ok());
    }
}
#[test]
fn stored_key_substitution_and_truncated_key_fail_closed() {
    for truncated in [false, true] {
        let (_directory, repository, revision) = fixture();
        let (id, old) = encoded_extension(&repository, revision);
        let mut new = old.clone();
        if truncated {
            new[5..9].copy_from_slice(&64u32.to_be_bytes());
        } else {
            new[10] ^= 1;
        }
        let changed = replace(&repository, revision, id, &old, new);
        assert!(matches!(
            load_snapshot(&repository, changed, AdapterLimits::default()),
            Err(Error::Invalid(_))
        ));
    }
}
#[test]
fn malformed_namespace_is_rejected_even_with_a_matching_record_identity() {
    let (_directory, repository, revision) = fixture();
    let (old_id, old) = encoded_extension(&repository, revision);
    let mut new = old.clone();
    new[9] = 255;
    new.remove(18);
    new[5..9].copy_from_slice(&9u32.to_be_bytes());
    let length = u32::from_be_bytes(new[5..9].try_into().unwrap()) as usize;
    // Independent construction of this profile's public identity preimage, so
    // the malformed key reaches decoding rather than the earlier hash check.
    let mut preimage = b"gitb/bimopen-record-id/v1\0".to_vec();
    preimage.extend_from_slice(&new[9..9 + length]);
    let hash = ContentId::hash(&preimage);
    let new_id = ElementId::from_bytes(hash.as_bytes()[..16].try_into().unwrap());
    assert_ne!(new_id, old_id);
    let changed = repository
        .commit(&CommitRequest {
            branch: "main".into(),
            transaction: TransactionId::from_bytes([2; 16]),
            expected_head: Some(revision),
            changes: vec![
                Change {
                    element: old_id,
                    expected: Some(Repository::blob_id(&old)),
                    value: None,
                },
                Change {
                    element: new_id,
                    expected: None,
                    value: Some(new),
                },
            ],
            message: "Malformed namespaced key".into(),
        })
        .unwrap()
        .revision;
    assert!(matches!(
        load_snapshot(&repository, changed, AdapterLimits::default()),
        Err(Error::Invalid("record key namespace"))
    ));
}
#[test]
fn raw_value_cap_is_not_widened_by_record_envelope_allowance() {
    let (_directory, repository, revision) = fixture();
    let (id, old) = encoded_extension(&repository, revision);
    let length = u32::from_be_bytes(old[5..9].try_into().unwrap()) as usize;
    let mut new = old[..9 + length].to_vec();
    new.extend(vec![42; 1024]);
    let changed = replace(&repository, revision, id, &old, new);
    let limits = AdapterLimits {
        max_record_bytes: 64,
        ..AdapterLimits::default()
    };
    assert!(matches!(
        load_snapshot(&repository, changed, limits),
        Err(Error::Limit("native record bytes"))
    ));
    assert!(load_snapshot(&repository, changed, AdapterLimits::default()).is_ok());
}
#[test]
fn raw_total_and_key_caps_are_checked_inside_larger_encoded_tree_budget() {
    let (_directory, repository, revision) = fixture();
    // Required format/version/header rows alone use 31 raw key/value bytes;
    // the preserved extension raises this above the configured raw allowance.
    let limits = AdapterLimits {
        max_total_bytes: 32,
        ..AdapterLimits::default()
    };
    assert!(matches!(
        load_snapshot(&repository, revision, limits),
        Err(Error::Limit("native total bytes"))
    ));
    let limits = AdapterLimits {
        max_key_bytes: 8,
        ..AdapterLimits::default()
    };
    assert!(matches!(
        load_snapshot(&repository, revision, limits),
        Err(Error::Limit(_))
    ));
    assert!(load_snapshot(&repository, revision, AdapterLimits::default()).is_ok());
}

#[test]
fn encoded_budget_charges_only_fixed_overhead_after_raw_keys() {
    let (_directory, repository, revision) = fixture();
    // Raw key bytes are already included in max_total_bytes. Multiplying the
    // key allowance by this count would overflow usize on both 32- and 64-bit
    // targets, although the fixed ten-byte envelope allowance fits exactly.
    let limits = AdapterLimits {
        max_records: usize::MAX / 16,
        max_record_bytes: 64,
        max_total_bytes: 128,
        max_key_bytes: 4096,
        ..AdapterLimits::default()
    };
    let snapshot = load_snapshot(&repository, revision, limits).unwrap();
    assert_eq!(snapshot.records.len(), 4);
    assert_eq!(
        snapshot.records.get(&RecordKey::Meta("extension".into())),
        Some(&vec![42; 8])
    );
}
