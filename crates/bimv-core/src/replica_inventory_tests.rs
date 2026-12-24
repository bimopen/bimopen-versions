// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Intrinsic hostile storage fixtures are deliberately legacy and read-only.
use super::*;
use crate::repository::META;
use crate::{Change, CommitRequest, ElementId, TransactionId};
use redb::{ReadableTable, TableDefinition};
use std::{fs, path::Path};

fn tx(mark: u8) -> TransactionId {
    TransactionId::from_bytes([mark; 16])
}
fn populated(path: &Path) -> Repository {
    let repo = Repository::create(path, ProjectId::from_bytes([218; 16])).unwrap();
    repo.commit(&CommitRequest {
        branch: "main".into(),
        transaction: tx(1),
        expected_head: None,
        changes: vec![Change {
            element: ElementId::from_bytes([1; 16]),
            expected: None,
            value: Some(b"retained source value".to_vec()),
        }],
        message: "Inventory intrinsic proof fixture".into(),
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
    assert_eq!(
        Repository::storage_status(path).unwrap().state,
        "legacy_read_only"
    );
    Repository::open(path).unwrap()
}
fn refused_without_writes(repo: &Repository, path: &Path) -> String {
    let before = fs::read(path.join("repository.redb")).unwrap();
    let error = match repo.replica_inventory(ReplicaInventoryLimits::default()) {
        Ok(_) => panic!("corrupt snapshot must not produce a verified inventory"),
        Err(error) => error,
    };
    assert_eq!(fs::read(path.join("repository.redb")).unwrap(), before);
    assert!(!path.join(".bimv-storage").exists());
    error.to_string()
}
#[test]
fn intrinsic_hash_missing_closure_and_receipt_corruption_fail_without_repair() {
    for mode in 0..3 {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("source");
        let repo = legacy(populated(&path), &path);
        let write = repo.db.raw_write_for_test().unwrap();
        if mode < 2 {
            let id = Repository::blob_id(b"retained source value");
            let mut objects = write.open_table(OBJECTS).unwrap();
            if mode == 0 {
                objects
                    .insert(id.as_bytes().as_slice(), b"corrupt hash".as_slice())
                    .unwrap();
            } else {
                objects.remove(id.as_bytes().as_slice()).unwrap();
            }
        } else {
            let mut transactions = write.open_table(TRANSACTIONS).unwrap();
            let mut receipt = transactions
                .get(tx(1).as_bytes().as_slice())
                .unwrap()
                .unwrap()
                .value()
                .to_vec();
            receipt[0] ^= 1;
            transactions
                .insert(tx(1).as_bytes().as_slice(), receipt.as_slice())
                .unwrap();
        }
        write.commit().unwrap();
        let error = refused_without_writes(&repo, &path);
        assert!(
            !error.contains("quarantin"),
            "intrinsic verification fixture: {error}"
        );
    }
}
#[test]
fn unknown_tables_markers_and_cached_project_mismatch_are_refused_intrinsically() {
    for mode in 0..3 {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("source");
        let repo = legacy(populated(&path), &path);
        let write = repo.db.raw_write_for_test().unwrap();
        match mode {
            0 => {
                write
                    .open_table(TableDefinition::<&str, &[u8]>::new(
                        "future-authoritative-data",
                    ))
                    .unwrap();
            }
            1 => {
                write
                    .open_table(META)
                    .unwrap()
                    .insert("format", b"bimv-unsupported-future-profile".as_slice())
                    .unwrap();
            }
            _ => {
                write
                    .open_table(META)
                    .unwrap()
                    .insert(
                        "project",
                        ProjectId::from_bytes([219; 16]).as_bytes().as_slice(),
                    )
                    .unwrap();
            }
        }
        write.commit().unwrap();
        refused_without_writes(&repo, &path);
    }
}
#[test]
fn retained_event_context_mismatch_cannot_be_inventoried_or_repaired() {
    let fixture = crate::ref_verification::test_support::StoredEventFixture::new(Profile::Draft);
    let path = fixture.path.clone();
    let mut event = fixture.event.clone();
    let repo = legacy(fixture.repository, &path);
    let _directory = fixture.directory;
    // The original generated complete event is valid before its stored context
    // is changed. This distinguishes a missing implementation from rejection.
    assert_eq!(
        repo.replica_inventory(ReplicaInventoryLimits::default())
            .unwrap()
            .summary()
            .ref_events,
        1
    );
    event.request.project = ProjectId::from_bytes([220; 16]);
    let changed = event.canonical_bytes().unwrap();
    let write = repo.db.raw_write_for_test().unwrap();
    write
        .open_table(REF_EVENTS)
        .unwrap()
        .insert(
            event.request.transaction.as_bytes().as_slice(),
            changed.as_slice(),
        )
        .unwrap();
    write.commit().unwrap();
    refused_without_writes(&repo, &path);
}
#[test]
fn actual_pinned_read_survives_later_raw_mutation_while_new_inventory_refuses_it() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source");
    let repo = legacy(populated(&path), &path);
    let inventory = repo
        .replica_inventory(ReplicaInventoryLimits::default())
        .unwrap();
    let id = Repository::blob_id(b"retained source value");
    let key = ReplicaInventoryKey::Object(id);
    let old = inventory.read(&key, 0, 4).unwrap();
    let write = repo.db.raw_write_for_test().unwrap();
    write
        .open_table(OBJECTS)
        .unwrap()
        .remove(id.as_bytes().as_slice())
        .unwrap();
    write.commit().unwrap();
    let still_pinned = inventory.read(&key, 0, 4).unwrap();
    assert_eq!(still_pinned, old);
    assert!(
        repo.replica_inventory(ReplicaInventoryLimits::default())
            .is_err()
    );
    assert_eq!(inventory.read(&key, 0, 4).unwrap(), old);
}
#[test]
fn descriptor_and_initial_cumulative_work_budgets_are_real_inventory_gates() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source");
    let repo = legacy(populated(&path), &path);
    let before = fs::read(path.join("repository.redb")).unwrap();
    let baseline = repo
        .replica_inventory(ReplicaInventoryLimits::default())
        .unwrap();
    let rows = baseline.summary().rows;
    let descriptor_bytes = baseline.summary().descriptor_bytes;
    drop(baseline);
    for limits in [
        ReplicaInventoryLimits {
            max_rows: rows - 1,
            ..ReplicaInventoryLimits::default()
        },
        ReplicaInventoryLimits {
            max_descriptor_bytes: descriptor_bytes - 1,
            ..ReplicaInventoryLimits::default()
        },
        ReplicaInventoryLimits {
            max_work_rows: rows - 1,
            ..ReplicaInventoryLimits::default()
        },
        ReplicaInventoryLimits {
            max_work_bytes: 0,
            ..ReplicaInventoryLimits::default()
        },
        ReplicaInventoryLimits {
            max_snapshot_age: Duration::ZERO,
            ..ReplicaInventoryLimits::default()
        },
    ] {
        assert!(repo.replica_inventory(limits).is_err());
    }
    assert_eq!(fs::read(path.join("repository.redb")).unwrap(), before);
    assert!(!path.join(".bimv-storage").exists());
}
#[test]
fn protected_floor_tampering_is_distinct_from_intrinsic_legacy_verification() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source");
    let repo = populated(&path);
    let witness = path.join(".bimv-storage/witness.json");
    let corrupt = b"invalid independent floor witness";
    fs::write(&witness, corrupt).unwrap();
    assert!(
        repo.replica_inventory(ReplicaInventoryLimits::default())
            .is_err()
    );
    assert_eq!(fs::read(witness).unwrap(), corrupt);
}
