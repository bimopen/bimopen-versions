// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
#![cfg(all(feature = "native", not(target_family = "wasm")))]
use gitb_bimopen::{
    AdapterLimits, NativeSnapshot, NativeState, RecordKey, diff,
    repository::{ImportRequest, import_snapshot, load_snapshot},
};
use gitb_core::{Change, CommitRequest, ElementId, ProjectId, Repository, TransactionId};
fn element(id: u64, field: u8) -> Vec<u8> {
    let mut bytes = vec![1, 0x83, 0xa2, b'i', b'd', 0xcf];
    bytes.extend(id.to_be_bytes());
    bytes.extend([
        0xa7, b'e', b'l', b'e', b'm', b'e', b'n', b't', 0xa4, b'W', b'a', b'l', b'l', 0xa1, b'x',
        field,
    ]);
    bytes
}
fn snapshot() -> NativeSnapshot {
    NativeSnapshot {
        records: [
            (RecordKey::Meta("format".into()), b"bimopen".to_vec()),
            (
                RecordKey::Meta("version".into()),
                2u32.to_le_bytes().to_vec(),
            ),
            (RecordKey::Meta("header".into()), vec![0x80]),
            (RecordKey::Element(u64::MAX), element(u64::MAX, 1)),
            (RecordKey::Blob(vec![0, 255]), vec![255, 0, 1]),
        ]
        .into(),
    }
}
fn request(tx: u8, head: Option<gitb_core::ContentId>) -> ImportRequest {
    ImportRequest {
        branch: "main".into(),
        transaction: TransactionId::from_bytes([tx; 16]),
        expected_head: head,
        message: format!("Native copy {tx}"),
    }
}
#[test]
fn historical_rows_branch_isolation_exact_retry_and_unchanged_observation() {
    let dir = tempfile::tempdir().unwrap();
    let mut repo =
        Repository::create(dir.path().join("repo"), ProjectId::from_bytes([1; 16])).unwrap();
    let limits = AdapterLimits::default();
    let a = snapshot();
    let first = import_snapshot(&mut repo, &a, &request(1, None), limits).unwrap();
    let root = first.revision.unwrap();
    assert_eq!(first.changed_records, a.records.len());
    assert_eq!(load_snapshot(&repo, root, limits).unwrap(), a);
    repo.create_branch("other", Some(root)).unwrap();
    let mut b = a.clone();
    b.records
        .insert(RecordKey::Element(u64::MAX), element(u64::MAX, 2));
    b.records.insert(RecordKey::Family(5), vec![0xff]);
    let req = request(2, Some(root));
    let second = import_snapshot(&mut repo, &b, &req, limits).unwrap();
    let next = second.revision.unwrap();
    assert_eq!(second.changed_records, 2);
    assert!(
        import_snapshot(&mut repo, &b, &req, limits)
            .unwrap()
            .receipt
            .unwrap()
            .replayed
    );
    assert_eq!(repo.head("other").unwrap(), Some(root));
    assert_eq!(load_snapshot(&repo, root, limits).unwrap(), a);
    assert_eq!(load_snapshot(&repo, next, limits).unwrap(), b);
    let unchanged = import_snapshot(&mut repo, &b, &request(3, Some(next)), limits).unwrap();
    assert!(unchanged.unchanged);
    assert!(unchanged.receipt.is_none());
    let report = diff(&a, &b, NativeState::Saved, limits, 10).unwrap();
    assert_eq!(report.changed_elements, 1);
    assert_eq!(report.elements[0].id, u64::MAX.to_string());
    assert_eq!(report.elements[0].before_kind.as_deref(), Some("Wall"));
    let bounded = diff(&a, &b, NativeState::Saved, limits, 0).unwrap();
    assert!(bounded.records.is_empty());
    assert!(bounded.elements_truncated);
    assert_eq!(bounded.changed_records, 2);
}
#[test]
fn journal_overlay_tombstones_and_header_do_not_rewrite_saved_elements() {
    let a = snapshot();
    let mut b = a.clone();
    b.records.insert(RecordKey::Journal(u64::MAX), vec![]);
    b.records.insert(RecordKey::Journal(2), element(2, 7));
    b.records
        .insert(RecordKey::Meta("journal_header".into()), vec![0x80]);
    let limits = AdapterLimits::default();
    assert_eq!(
        diff(&a, &b, NativeState::Saved, limits, 10)
            .unwrap()
            .changed_elements,
        0
    );
    let recovered = diff(&a, &b, NativeState::Recovered, limits, 10).unwrap();
    assert_eq!(recovered.changed_elements, 2);
    assert_eq!(
        b.records.get(&RecordKey::Element(u64::MAX)),
        a.records.get(&RecordKey::Element(u64::MAX))
    );
}
#[test]
fn unsupported_versions_foreign_records_and_limits_never_advance_import() {
    let dir = tempfile::tempdir().unwrap();
    let mut repo =
        Repository::create(dir.path().join("repo"), ProjectId::from_bytes([2; 16])).unwrap();
    let limits = AdapterLimits::default();
    let a = snapshot();
    let root = import_snapshot(&mut repo, &a, &request(1, None), limits)
        .unwrap()
        .revision
        .unwrap();
    let mut future = a.clone();
    future.records.insert(
        RecordKey::Meta("version".into()),
        3u32.to_le_bytes().to_vec(),
    );
    assert!(import_snapshot(&mut repo, &future, &request(2, Some(root)), limits).is_err());
    let tight = AdapterLimits {
        max_total_bytes: 1,
        ..limits
    };
    assert!(load_snapshot(&repo, root, tight).is_err());
    assert!(import_snapshot(&mut repo, &a, &request(2, Some(root)), tight).is_err());
    assert_eq!(repo.head("main").unwrap(), Some(root));
    let bad = repo
        .commit(&CommitRequest {
            branch: "main".into(),
            transaction: TransactionId::from_bytes([4; 16]),
            expected_head: Some(root),
            changes: vec![Change {
                element: ElementId::from_bytes([9; 16]),
                expected: None,
                value: Some(vec![]),
            }],
            message: "Foreign record".into(),
        })
        .unwrap();
    assert!(load_snapshot(&repo, bad.revision, limits).is_err());
    assert!(import_snapshot(&mut repo, &a, &request(5, Some(bad.revision)), limits).is_err());
}
#[test]
fn malformed_envelopes_duplicate_namespaces_and_exact_raw_caps() {
    let a = snapshot();
    let limits = AdapterLimits::default();
    a.validate(limits).unwrap();
    let mut bad = a.clone();
    bad.records
        .insert(RecordKey::View(u64::MAX), element(u64::MAX, 1));
    assert!(bad.validate(limits).is_err());
    let mut bad = a.clone();
    bad.records.insert(RecordKey::Element(2), element(3, 1));
    assert!(bad.validate(limits).is_err());
    let mut bad = a.clone();
    bad.records.insert(RecordKey::Element(2), vec![2, 0x80]);
    assert!(bad.validate(limits).is_err());
    let mut bad = a.clone();
    bad.records
        .insert(RecordKey::Meta("header".into()), vec![0x80, 0]);
    assert!(bad.validate(limits).is_err());
    assert!(
        a.validate(AdapterLimits {
            max_records: a.records.len() - 1,
            ..limits
        })
        .is_err()
    );
}
