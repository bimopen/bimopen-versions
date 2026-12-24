// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Private tests retain genuine native pins; descriptors are never forged into proof.
use super::*;
use crate::repository::{META, OBJECTS};
use crate::{Change, CommitRequest, ElementId, ProjectId, Repository, TransactionId};
use std::{fs, path::Path};

fn populated(path: &Path) -> Repository {
    let repo = Repository::create(path, ProjectId::from_bytes([223; 16])).unwrap();
    repo.commit(&CommitRequest {
        branch: "main".into(),
        transaction: TransactionId::from_bytes([1; 16]),
        expected_head: None,
        changes: vec![Change {
            element: ElementId::from_bytes([1; 16]),
            expected: None,
            value: Some(b"unchanged paired inventory value".to_vec()),
        }],
        message: "Genuine paired inventory fixture".into(),
    })
    .unwrap();
    repo
}
fn legacy(repo: Repository, path: &Path) -> Repository {
    let write = repo.db.raw_write_for_test().unwrap();
    write.open_table(META).unwrap().remove("storage").unwrap();
    write.commit().unwrap();
    drop(repo);
    fs::remove_dir_all(path.join(".bimv-storage")).unwrap();
    Repository::open(path).unwrap()
}
#[test]
fn protected_health_failure_on_either_actual_pin_prevents_difference_pages() {
    for corrupt_source in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let source_path = directory.path().join("source");
        let target_path = directory.path().join("target");
        let source = populated(&source_path);
        let target = populated(&target_path);
        let source_pin = source
            .replica_inventory(crate::ReplicaInventoryLimits::default())
            .unwrap();
        let target_pin = target
            .replica_inventory(crate::ReplicaInventoryLimits::default())
            .unwrap();
        let pair = PinnedReplicaInventoryDifference::new(
            source_pin,
            target_pin,
            ReplicaInventoryDifferenceLimits::default(),
        )
        .unwrap();
        let path = if corrupt_source {
            &source_path
        } else {
            &target_path
        };
        let witness = path.join(".bimv-storage/witness.json");
        let damaged = b"damaged actual independent witness";
        fs::write(&witness, damaged).unwrap();
        let before_source = fs::read(source_path.join("repository.redb")).unwrap();
        let before_target = fs::read(target_path.join("repository.redb")).unwrap();
        assert!(pair.page(None, 1).is_err());
        assert_eq!(fs::read(witness).unwrap(), damaged);
        assert_eq!(
            fs::read(source_path.join("repository.redb")).unwrap(),
            before_source
        );
        assert_eq!(
            fs::read(target_path.join("repository.redb")).unwrap(),
            before_target
        );
    }
}
#[test]
fn genuine_pair_keeps_both_old_snapshots_after_later_raw_dependency_removal() {
    let directory = tempfile::tempdir().unwrap();
    let source_path = directory.path().join("source");
    let target_path = directory.path().join("target");
    let source = legacy(populated(&source_path), &source_path);
    let target = legacy(populated(&target_path), &target_path);
    let source_pin = source
        .replica_inventory(crate::ReplicaInventoryLimits::default())
        .unwrap();
    let target_pin = target
        .replica_inventory(crate::ReplicaInventoryLimits::default())
        .unwrap();
    let pair = PinnedReplicaInventoryDifference::new(
        source_pin,
        target_pin,
        ReplicaInventoryDifferenceLimits::default(),
    )
    .unwrap();
    let id = Repository::blob_id(b"unchanged paired inventory value");
    for repo in [&source, &target] {
        let write = repo.db.raw_write_for_test().unwrap();
        write
            .open_table(OBJECTS)
            .unwrap()
            .remove(id.as_bytes().as_slice())
            .unwrap();
        write.commit().unwrap();
        assert!(
            repo.replica_inventory(crate::ReplicaInventoryLimits::default())
                .is_err()
        );
    }
    let before_source = fs::read(source_path.join("repository.redb")).unwrap();
    let before_target = fs::read(target_path.join("repository.redb")).unwrap();
    let mut cursor = None;
    loop {
        let page = pair.page(cursor.as_ref(), 1).unwrap();
        assert!(
            page.rows.is_empty(),
            "identical genuine old snapshots have no difference"
        );
        cursor = page.next;
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(
        fs::read(source_path.join("repository.redb")).unwrap(),
        before_source
    );
    assert_eq!(
        fs::read(target_path.join("repository.redb")).unwrap(),
        before_target
    );
    assert!(!source_path.join(".bimv-storage").exists());
    assert!(!target_path.join(".bimv-storage").exists());
}
#[test]
fn difference_cannot_bypass_either_native_pins_exhausted_read_budget() {
    for exhausted_source in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let source_path = directory.path().join("source");
        let target_path = directory.path().join("target");
        let source = populated(&source_path);
        let target = populated(&target_path);
        let source_rows = source
            .replica_inventory(crate::ReplicaInventoryLimits::default())
            .unwrap()
            .work()
            .rows;
        let target_rows = target
            .replica_inventory(crate::ReplicaInventoryLimits::default())
            .unwrap()
            .work()
            .rows;
        let source_limits = if exhausted_source {
            crate::ReplicaInventoryLimits {
                max_work_rows: source_rows,
                ..crate::ReplicaInventoryLimits::default()
            }
        } else {
            crate::ReplicaInventoryLimits::default()
        };
        let target_limits = if exhausted_source {
            crate::ReplicaInventoryLimits::default()
        } else {
            crate::ReplicaInventoryLimits {
                max_work_rows: target_rows,
                ..crate::ReplicaInventoryLimits::default()
            }
        };
        let pair = PinnedReplicaInventoryDifference::new(
            source.replica_inventory(source_limits).unwrap(),
            target.replica_inventory(target_limits).unwrap(),
            ReplicaInventoryDifferenceLimits::default(),
        )
        .unwrap();
        let source_floor = fs::read(source_path.join(".bimv-storage/witness.json")).unwrap();
        let target_floor = fs::read(target_path.join(".bimv-storage/witness.json")).unwrap();
        assert!(pair.page(None, 1).is_err());
        assert_eq!(
            fs::read(source_path.join(".bimv-storage/witness.json")).unwrap(),
            source_floor
        );
        assert_eq!(
            fs::read(target_path.join(".bimv-storage/witness.json")).unwrap(),
            target_floor
        );
    }
}
