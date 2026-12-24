// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
#![cfg(all(feature = "native-store", not(target_family = "wasm")))]
//! CPU scheduling must preserve canonical native writes and protected outcomes.
//! These are equivalence and failure tests, with no elapsed-time assertions.
use bimv_core::{
    Change, CommitRequest, ContentId, CpuExecution, ElementId, Error, MaintenanceLimits,
    MergeCommitRequest, MergeParentLimits, ProjectId, Receipt, RecordReadLimits, Repository,
    TransactionId,
};
use serde_json::Value;
use std::{collections::BTreeMap, fs, path::PathBuf};

const RECORDS: u128 = 128;
fn key(n: u128) -> ElementId {
    ElementId::from_bytes(n.to_be_bytes())
}
fn tx(n: u128) -> TransactionId {
    TransactionId::from_bytes(n.to_be_bytes())
}
fn value(n: u128) -> Vec<u8> {
    let mut bytes = vec![n as u8; 1024];
    bytes[..16].copy_from_slice(&n.to_be_bytes());
    bytes
}
fn change(n: u128, previous: Option<&[u8]>, replacement: Option<Vec<u8>>) -> Change {
    Change {
        element: key(n),
        expected: previous.map(Repository::blob_id),
        value: replacement,
    }
}
fn request(
    branch: &str,
    transaction: u128,
    head: Option<ContentId>,
    changes: Vec<Change>,
) -> CommitRequest {
    CommitRequest {
        branch: branch.into(),
        transaction: tx(transaction),
        expected_head: head,
        changes,
        message: format!("Canonical parallel-write fixture {transaction}"),
    }
}
struct Fixture {
    repository: Repository,
    path: PathBuf,
    // Close the native handle before removing its directory on Windows.
    _directory: tempfile::TempDir,
}
impl Fixture {
    fn new(execution: CpuExecution) -> Self {
        let parent = std::env::var_os("TMPDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.local/tmp"));
        fs::create_dir_all(&parent).unwrap();
        let mut builder = tempfile::Builder::new();
        builder.prefix("bimv-parallel-writes-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(fs::Permissions::from_mode(0o700));
        }
        let directory = builder.tempdir_in(parent).unwrap();
        let path = directory.path().join("repository");
        let mut repository = Repository::create(&path, ProjectId::from_bytes([121; 16])).unwrap();
        repository.set_cpu_execution(execution);
        Self {
            repository,
            path,
            _directory: directory,
        }
    }
    fn backup(&self) -> Vec<u8> {
        let mut bytes = Vec::new();
        self.repository
            .write_backup(&mut bytes, MaintenanceLimits::default())
            .unwrap();
        bytes
    }
    fn witness(&self) -> Vec<u8> {
        fs::read(self.path.join(".bimv-storage/witness.json")).unwrap()
    }
    fn state(&self) -> (Vec<u8>, Vec<u8>) {
        (self.backup(), self.witness())
    }
    fn assert_records(&self, revision: ContentId, expected: &BTreeMap<ElementId, Vec<u8>>) {
        let mut oracle = expected.iter();
        let report = self
            .repository
            .visit_records(revision, RecordReadLimits::default(), |id, bytes| {
                let (expected_id, expected_bytes) =
                    oracle.next().expect("unexpected additional row");
                assert_eq!(id, *expected_id);
                assert_eq!(bytes, expected_bytes);
                Ok(())
            })
            .unwrap();
        assert_eq!(report.records, expected.len());
        assert_eq!(report.bytes, expected.values().map(Vec::len).sum::<usize>());
        assert!(oracle.next().is_none());
    }
}
fn forced(workers: usize) -> CpuExecution {
    CpuExecution::bounded(workers)
        .unwrap()
        .with_min_parallel_bytes(0)
}
// Counts qualify scheduled hashing participants, not simultaneous CPU overlap or speed.
fn assert_parallel(receipt: &Receipt, maximum: usize) {
    let stats = receipt.stats.cpu_hashing;
    assert!(stats.batches > 0, "no actual parallel batch: {stats:?}");
    assert!(stats.parallel_values > 1);
    assert!(stats.parallel_bytes > 0);
    assert!((2..=maximum).contains(&stats.max_workers));
    assert_eq!(stats.spawn_fallbacks, 0);
}
fn assert_no_parallel(receipt: &Receipt) {
    let stats = receipt.stats.cpu_hashing;
    assert_eq!(stats.batches, 0);
    assert_eq!(stats.parallel_values, 0);
    assert_eq!(stats.parallel_bytes, 0);
    assert_eq!(stats.max_workers, 0);
    assert_eq!(stats.spawn_fallbacks, 0);
}
fn semantic_receipt(receipt: &Receipt) -> Value {
    let mut value = serde_json::to_value(receipt).unwrap();
    value["stats"]
        .as_object_mut()
        .unwrap()
        .remove("cpu_hashing");
    value
}
fn apply_oracle(oracle: &mut BTreeMap<ElementId, Vec<u8>>, request: &CommitRequest) {
    for change in &request.changes {
        assert_eq!(
            oracle.get(&change.element).map(|v| Repository::blob_id(v)),
            change.expected
        );
        match &change.value {
            Some(value) => {
                oracle.insert(change.element, value.clone());
            }
            None => {
                oracle.remove(&change.element);
            }
        }
    }
}
fn initial() -> CommitRequest {
    // Deliberately reverse caller order: private scheduling cannot change canonical ordering.
    request(
        "main",
        1,
        None,
        (0..RECORDS)
            .rev()
            .map(|n| change(n, None, Some(value(n))))
            .collect(),
    )
}
struct Outcome {
    receipts: Vec<Value>,
    backup: Vec<u8>,
    verification: Value,
}
fn mixed_workload(execution: CpuExecution, workers: Option<usize>) -> Outcome {
    let fixture = Fixture::new(execution);
    let repository = &fixture.repository;
    let initial_request = initial();
    let first = repository.commit(&initial_request).unwrap();
    assert_eq!(first.stats.objects_inserted, 2 * RECORDS as u64 + 1);
    if let Some(workers) = workers {
        assert_parallel(&first, workers);
    } else {
        assert_no_parallel(&first);
    }
    let mut expected = BTreeMap::new();
    apply_oracle(&mut expected, &initial_request);
    let historical = expected.clone();
    let edits = request(
        "main",
        2,
        Some(first.revision),
        vec![
            change(0, Some(&value(0)), None),
            change(1, Some(&value(1)), Some(Vec::new())),
            change(2, Some(&value(2)), Some(value(2))),
            change(3, Some(&value(3)), Some(vec![3; 4096])),
            change(200, None, Some(Vec::new())),
            change(201, None, Some(value(201))),
            change(202, None, Some(value(2))),
            change(999, None, None),
        ],
    );
    let second = repository.commit(&edits).unwrap();
    if let Some(workers) = workers {
        assert_parallel(&second, workers);
    } else {
        assert_no_parallel(&second);
    }
    apply_oracle(&mut expected, &edits);
    let second_state = expected.clone();
    repository.create_branch("audit", None).unwrap();
    let first_pair = request(
        "main",
        3,
        Some(second.revision),
        vec![change(4, Some(&value(4)), Some(value(300)))],
    );
    let (model, audit) = repository
        .commit_pair(&first_pair, |revision| {
            Ok(request(
                "audit",
                4,
                None,
                (0..32)
                    .map(|n| {
                        change(
                            n,
                            None,
                            Some([revision.as_bytes().as_slice(), &value(n)].concat()),
                        )
                    })
                    .collect(),
            ))
        })
        .unwrap();
    if let Some(workers) = workers {
        assert_parallel(&audit, workers);
    } else {
        assert_no_parallel(&audit);
    }
    assert_no_parallel(&model);
    apply_oracle(&mut expected, &first_pair);
    fixture.assert_records(first.revision, &historical);
    fixture.assert_records(second.revision, &second_state);
    fixture.assert_records(model.revision, &expected);
    let audit_expected = (0..32)
        .map(|n| {
            (
                key(n),
                [model.revision.as_bytes().as_slice(), &value(n)].concat(),
            )
        })
        .collect();
    fixture.assert_records(audit.revision, &audit_expected);
    let before_retry = fixture.state();
    for original in [&initial_request, &edits] {
        let replay = repository.commit(original).unwrap();
        assert!(replay.replayed);
        assert_no_parallel(&replay);
    }
    let (a, b) = repository
        .commit_pair(&first_pair, |revision| {
            Ok(request(
                "audit",
                4,
                None,
                (0..32)
                    .map(|n| {
                        change(
                            n,
                            None,
                            Some([revision.as_bytes().as_slice(), &value(n)].concat()),
                        )
                    })
                    .collect(),
            ))
        })
        .unwrap();
    assert!(a.replayed && b.replayed);
    assert_no_parallel(&a);
    assert_no_parallel(&b);
    assert_eq!(fixture.state(), before_retry);
    assert_eq!(repository.head("main").unwrap(), Some(model.revision));
    assert_eq!(repository.head("audit").unwrap(), Some(audit.revision));
    Outcome {
        receipts: [&first, &second, &model, &audit]
            .into_iter()
            .map(semantic_receipt)
            .collect(),
        backup: fixture.backup(),
        verification: serde_json::to_value(
            repository.verify(MaintenanceLimits::default()).unwrap(),
        )
        .unwrap(),
    }
}
#[test]
fn serial_two_and_four_workers_preserve_roots_receipts_all_payloads_and_raw_archive() {
    let serial = mixed_workload(CpuExecution::serial(), None);
    for workers in [2, 4] {
        let parallel = mixed_workload(forced(workers), Some(workers));
        assert_eq!(parallel.receipts, serial.receipts);
        assert_eq!(parallel.backup, serial.backup);
        assert_eq!(parallel.verification, serial.verification);
    }
}
#[test]
fn serial_threshold_and_retained_retry_do_not_schedule_parallel_values() {
    let mut fixture = Fixture::new(
        CpuExecution::bounded(4)
            .unwrap()
            .with_min_parallel_bytes(usize::MAX),
    );
    let first_request = initial();
    let first = fixture.repository.commit(&first_request).unwrap();
    assert_no_parallel(&first);
    fixture.repository.set_cpu_execution(forced(2));
    let next = request(
        "main",
        2,
        Some(first.revision),
        (0..32)
            .map(|n| change(n, Some(&value(n)), Some(value(n + 1000))))
            .collect(),
    );
    let second = fixture.repository.commit(&next).unwrap();
    assert_parallel(&second, 2);
    let before = fixture.state();
    let retry = fixture.repository.commit(&first_request).unwrap();
    assert!(retry.replayed);
    assert_eq!(retry.revision, first.revision);
    assert_no_parallel(&retry);
    assert_eq!(fixture.state(), before);
    assert_eq!(
        fixture.repository.head("main").unwrap(),
        Some(second.revision)
    );
}
#[test]
fn refused_preconditions_head_transaction_and_second_pair_leave_no_native_effects() {
    let fixture = Fixture::new(forced(4));
    let original = initial();
    let initial = fixture.repository.commit(&original).unwrap();
    fixture.repository.create_branch("audit", None).unwrap();
    let before = fixture.state();
    let stale = request(
        "main",
        2,
        None,
        (0..32)
            .map(|n| change(n, None, Some(value(n + 1000))))
            .collect(),
    );
    assert!(matches!(
        fixture.repository.commit(&stale),
        Err(Error::HeadChanged)
    ));
    assert_eq!(fixture.state(), before);
    let bad_preimage = request(
        "main",
        2,
        Some(initial.revision),
        (0..32)
            .map(|n| change(n, Some(b"wrong preimage"), Some(value(n + 1000))))
            .collect(),
    );
    assert!(matches!(
        fixture.repository.commit(&bad_preimage),
        Err(Error::Precondition(_))
    ));
    assert_eq!(fixture.state(), before);
    let mut reused = original.clone();
    reused.message.push_str(" altered");
    assert!(matches!(
        fixture.repository.commit(&reused),
        Err(Error::TransactionReused)
    ));
    assert_eq!(fixture.state(), before);
    let first = request(
        "main",
        3,
        Some(initial.revision),
        (0..32)
            .map(|n| change(n, Some(&value(n)), Some(value(n + 1000))))
            .collect(),
    );
    let result = fixture.repository.commit_pair(&first, |_| {
        Ok(request(
            "audit",
            4,
            None,
            vec![change(0, Some(b"not present"), Some(value(2000)))],
        ))
    });
    assert!(matches!(result, Err(Error::Precondition(_))));
    assert_eq!(fixture.state(), before);
    assert_eq!(
        fixture.repository.head("main").unwrap(),
        Some(initial.revision)
    );
    assert_eq!(fixture.repository.head("audit").unwrap(), None);
    assert!(
        fixture
            .repository
            .retained_draft_receipt(&first)
            .unwrap()
            .is_none()
    );
    fixture
        .repository
        .verify(MaintenanceLimits::default())
        .unwrap();
}
fn merge_workload(execution: CpuExecution, workers: Option<usize>) -> Outcome {
    let fixture = Fixture::new(execution);
    let repository = &fixture.repository;
    repository
        .upgrade_merge_dag(MaintenanceLimits::default())
        .unwrap();
    let first = repository.commit(&initial()).unwrap();
    repository
        .create_branch("other", Some(first.revision))
        .unwrap();
    let main_request = request(
        "main",
        2,
        Some(first.revision),
        (0..32)
            .map(|n| change(n, Some(&value(n)), Some(value(n + 1000))))
            .collect(),
    );
    let main = repository.commit(&main_request).unwrap();
    let other_request = request(
        "other",
        3,
        Some(first.revision),
        (32..64)
            .map(|n| change(n, Some(&value(n)), Some(value(n + 2000))))
            .collect(),
    );
    let other = repository.commit(&other_request).unwrap();
    let proof = repository
        .prepare_merge_parents(
            main.revision,
            &[other.revision],
            MergeParentLimits::default(),
        )
        .unwrap();
    let merge_request = MergeCommitRequest {
        branch: "main".into(),
        transaction: tx(4),
        expected_head: main.revision,
        additional_parents: vec![other.revision],
        changes: (32..64)
            .map(|n| change(n, Some(&value(n)), Some(value(n + 2000))))
            .collect(),
        message: "Retain both histories with identical resolved payloads".into(),
    };
    let merged = repository.commit_merge(&merge_request, &proof).unwrap();
    if let Some(workers) = workers {
        assert_parallel(&merged, workers);
    } else {
        assert_no_parallel(&merged);
    }
    assert_eq!(
        repository
            .bounded_revision_envelope(merged.revision)
            .unwrap()
            .parents(),
        &[main.revision, other.revision]
    );
    let mut expected = BTreeMap::new();
    apply_oracle(&mut expected, &initial());
    apply_oracle(&mut expected, &main_request);
    for change in &other_request.changes {
        expected.insert(change.element, change.value.clone().unwrap());
    }
    fixture.assert_records(merged.revision, &expected);
    let before = fixture.state();
    let replay = repository.commit_merge(&merge_request, &proof).unwrap();
    assert!(replay.replayed);
    assert_no_parallel(&replay);
    assert_eq!(fixture.state(), before);
    Outcome {
        receipts: [&first, &main, &other, &merged]
            .into_iter()
            .map(semantic_receipt)
            .collect(),
        backup: fixture.backup(),
        verification: serde_json::to_value(
            repository.verify(MaintenanceLimits::default()).unwrap(),
        )
        .unwrap(),
    }
}
#[test]
fn actual_multi_parent_merge_uses_the_same_canonical_parallel_write_path() {
    let serial = merge_workload(CpuExecution::serial(), None);
    for workers in [2, 4] {
        let parallel = merge_workload(forced(workers), Some(workers));
        assert_eq!(parallel.receipts, serial.receipts);
        assert_eq!(parallel.backup, serial.backup);
        assert_eq!(parallel.verification, serial.verification);
    }
}
