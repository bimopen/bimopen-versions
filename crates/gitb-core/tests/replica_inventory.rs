// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
#![cfg(all(feature = "native-store", not(target_family = "wasm")))]
//! Public pinned inventory checked against independently parsed canonical backups.
use gitb_core::{
    Change, CommitRequest, ContentId, ElementId, Error, MaintenanceLimits, MergeParentLimits,
    PinnedReplicaInventory, ProjectId, ReplicaInventoryCheckpoint, ReplicaInventoryKey,
    ReplicaInventoryLimits, ReplicaInventoryRow, Repository, TransactionId,
    merge_commit::MergeCommitRequest,
};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

fn transaction(n: u8) -> TransactionId {
    TransactionId::from_bytes([n; 16])
}
fn element(n: u8) -> ElementId {
    ElementId::from_bytes([n; 16])
}
fn archive(repository: &Repository) -> Vec<u8> {
    let mut bytes = Vec::new();
    repository
        .write_backup(&mut bytes, MaintenanceLimits::default())
        .unwrap();
    bytes
}
fn witness(path: &Path) -> Vec<u8> {
    fs::read(path.join(".gitb-storage/witness.json")).unwrap()
}
fn linear(path: &Path) -> Repository {
    let repository = Repository::create(path, ProjectId::from_bytes([214; 16])).unwrap();
    let first = repository
        .commit(&CommitRequest {
            branch: "main".into(),
            transaction: transaction(1),
            expected_head: None,
            changes: vec![Change {
                element: element(1),
                expected: None,
                value: Some(b"historical opaque bytes".to_vec()),
            }],
            message: "Retain original model".into(),
        })
        .unwrap()
        .revision;
    repository
        .create_branch("unadvertised", Some(first))
        .unwrap();
    repository.create_branch("empty", None).unwrap();
    repository
        .commit(&CommitRequest {
            branch: "main".into(),
            transaction: transaction(2),
            expected_head: Some(first),
            changes: vec![Change {
                element: element(1),
                expected: Some(Repository::blob_id(b"historical opaque bytes")),
                value: Some(b"current opaque bytes".to_vec()),
            }],
            message: "Retain replacement model".into(),
        })
        .unwrap();
    repository
}
fn add(repository: &Repository, n: u8) -> ContentId {
    repository
        .commit(&CommitRequest {
            branch: "main".into(),
            transaction: transaction(n),
            expected_head: repository.head("main").unwrap(),
            changes: vec![Change {
                element: element(n),
                expected: None,
                value: Some(vec![n; 23]),
            }],
            message: "Write after inventory pin".into(),
        })
        .unwrap()
        .revision
}

struct Parser<'a> {
    bytes: &'a [u8],
    at: usize,
}
impl<'a> Parser<'a> {
    fn take(&mut self, count: usize) -> &'a [u8] {
        let end = self.at.checked_add(count).unwrap();
        let part = &self.bytes[self.at..end];
        self.at = end;
        part
    }
    fn number(&mut self) -> u64 {
        u64::from_be_bytes(self.take(8).try_into().unwrap())
    }
    fn field(&mut self) -> Vec<u8> {
        let count = usize::try_from(self.number()).unwrap();
        self.take(count).to_vec()
    }
}
// This oracle knows only published backup framing. It does not access native
// tables, the inventory implementation, or its descriptor serialization.
fn expected_rows(bytes: &[u8]) -> BTreeMap<ReplicaInventoryKey, Vec<u8>> {
    let mut input = Parser { bytes, at: 0 };
    let magic = input.take(8);
    let profile = match magic {
        b"GBBACK\x01\0" => 1,
        b"GBBACK\x05\0" => 5,
        b"GBBACK\x06\0" => 6,
        _ => panic!("unexpected fixture backup profile"),
    };
    if profile != 1 {
        assert_eq!(input.take(1), [1]);
    }
    let _project = input.take(16);
    let objects = input.number();
    let references = input.number();
    let transactions = input.number();
    let events = if profile == 6 { input.number() } else { 0 };
    let mut rows = BTreeMap::new();
    for _ in 0..objects {
        let key =
            ReplicaInventoryKey::Object(ContentId::from_bytes(input.take(32).try_into().unwrap()));
        let value = input.field();
        assert!(rows.insert(key, value).is_none());
    }
    for _ in 0..references {
        let name = String::from_utf8(input.field()).unwrap();
        let value = match input.take(1)[0] {
            0 => Vec::new(),
            1 => input.take(32).to_vec(),
            _ => panic!("invalid fixture reference"),
        };
        assert!(
            rows.insert(ReplicaInventoryKey::Reference(name), value)
                .is_none()
        );
    }
    for _ in 0..transactions {
        let id = TransactionId::from_bytes(input.take(16).try_into().unwrap());
        assert!(
            rows.insert(
                ReplicaInventoryKey::Transaction(id),
                input.take(64).to_vec()
            )
            .is_none()
        );
    }
    for _ in 0..events {
        let id = TransactionId::from_bytes(input.take(16).try_into().unwrap());
        let value = input.field();
        assert!(
            rows.insert(ReplicaInventoryKey::RefEvent(id), value)
                .is_none()
        );
    }
    let payload_end = input.at;
    assert_eq!(
        input.take(32),
        ContentId::hash(&bytes[..payload_end]).as_bytes()
    );
    assert_eq!(input.at, bytes.len());
    rows
}
fn collect(inventory: &PinnedReplicaInventory<'_>, page_rows: usize) -> Vec<ReplicaInventoryRow> {
    let mut rows = Vec::new();
    let mut cursor = None;
    loop {
        let page = inventory.page(cursor.as_ref(), page_rows).unwrap();
        assert!(page.rows.len() <= page_rows);
        assert!(!page.rows.is_empty() || page.next.is_none());
        rows.extend(page.rows);
        cursor = page.next;
        if cursor.is_none() {
            break;
        }
    }
    assert!(rows.windows(2).all(|pair| pair[0].key < pair[1].key));
    rows
}
fn verify_all(
    inventory: &PinnedReplicaInventory<'_>,
    expected: &BTreeMap<ReplicaInventoryKey, Vec<u8>>,
) {
    let rows = collect(inventory, 2);
    assert_eq!(rows.len(), expected.len());
    assert_eq!(inventory.summary().rows, expected.len() as u64);
    for (row, (key, value)) in rows.iter().zip(expected) {
        assert_eq!(&row.key, key);
        assert_eq!(row.value_bytes, value.len() as u64);
        assert_eq!(row.value_commitment, ContentId::hash(value));
        // Every value is reassembled from several bounded reads; the advertised
        // commitment always covers the full value, not just the returned range.
        let mut actual = Vec::new();
        for offset in (0..value.len()).step_by(7) {
            let size = 7.min(value.len() - offset);
            let part = inventory.read(key, offset as u64, size).unwrap();
            assert_eq!(&part.key, key);
            assert_eq!(part.offset, offset as u64);
            assert_eq!(part.value_bytes, value.len() as u64);
            assert_eq!(part.value_commitment, row.value_commitment);
            actual.extend(part.bytes);
        }
        assert_eq!(&actual, value);
        let end = inventory.read(key, value.len() as u64, 0).unwrap();
        assert!(end.bytes.is_empty());
    }
}
#[test]
fn linear_inventory_contains_every_historical_object_receipt_and_unadvertised_reference_without_writes()
 {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source");
    let repository = linear(&path);
    let before = archive(&repository);
    let floor = witness(&path);
    let database = fs::read(path.join("repository.redb")).unwrap();
    let expected = expected_rows(&before);
    assert!(
        expected.contains_key(&ReplicaInventoryKey::Object(Repository::blob_id(
            b"historical opaque bytes"
        )))
    );
    assert!(expected.contains_key(&ReplicaInventoryKey::Reference("unadvertised".into())));
    assert_eq!(
        expected[&ReplicaInventoryKey::Reference("empty".into())],
        Vec::<u8>::new()
    );
    let inventory = repository
        .replica_inventory(ReplicaInventoryLimits::default())
        .unwrap();
    assert_eq!(inventory.summary().project, repository.project());
    assert!(inventory.summary().replica.is_some());
    assert!(!inventory.summary().supports_merge_dag);
    assert!(!inventory.summary().supports_ref_events);
    assert_eq!(
        inventory.summary().verification.objects,
        inventory.summary().objects
    );
    verify_all(&inventory, &expected);
    drop(inventory);
    assert_eq!(archive(&repository), before);
    assert_eq!(witness(&path), floor);
    assert_eq!(fs::read(path.join("repository.redb")).unwrap(), database);
}
#[test]
fn actual_two_parent_merge_and_retained_events_have_complete_independent_inventory_oracles() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("dag");
    let repository = linear(&path);
    let base = repository.head("main").unwrap().unwrap();
    repository.create_branch("alternate", Some(base)).unwrap();
    repository
        .upgrade_merge_dag(MaintenanceLimits::default())
        .unwrap();
    let theirs = repository
        .commit(&CommitRequest {
            branch: "alternate".into(),
            transaction: transaction(3),
            expected_head: Some(base),
            changes: vec![Change {
                element: element(3),
                expected: None,
                value: Some(b"side model".to_vec()),
            }],
            message: "Retain side parent".into(),
        })
        .unwrap()
        .revision;
    let ours = add(&repository, 4);
    let request = MergeCommitRequest {
        branch: "main".into(),
        transaction: transaction(5),
        expected_head: ours,
        additional_parents: vec![theirs],
        changes: vec![Change {
            element: element(3),
            expected: None,
            value: Some(b"side model".to_vec()),
        }],
        message: "Retain actual merge parents".into(),
    };
    let proof = repository
        .prepare_merge_parents(ours, &[theirs], MergeParentLimits::default())
        .unwrap();
    let merged = repository.commit_merge(&request, &proof).unwrap().revision;
    drop(proof);
    let before = archive(&repository);
    let expected = expected_rows(&before);
    let inventory = repository
        .replica_inventory(ReplicaInventoryLimits::default())
        .unwrap();
    assert!(inventory.summary().supports_merge_dag);
    assert_eq!(inventory.summary().verification.merge_revisions, 1);
    assert!(expected.contains_key(&ReplicaInventoryKey::Object(merged)));
    verify_all(&inventory, &expected);
    drop(inventory);
    assert_eq!(archive(&repository), before);
    let (_event_directory, event_path, event_repository) = published();
    let before = archive(&event_repository);
    let floor = witness(&event_path);
    let expected = expected_rows(&before);
    assert!(
        expected
            .keys()
            .any(|key| matches!(key, ReplicaInventoryKey::RefEvent(_)))
    );
    let inventory = event_repository
        .replica_inventory(ReplicaInventoryLimits::default())
        .unwrap();
    assert!(inventory.summary().supports_ref_events);
    assert_eq!(inventory.summary().ref_events, 1);
    verify_all(&inventory, &expected);
    drop(inventory);
    assert_eq!(archive(&event_repository), before);
    assert_eq!(witness(&event_path), floor);
}
#[test]
fn pinned_rows_and_ranges_survive_actual_later_write_and_live_capability_upgrades() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source");
    let repository = linear(&path);
    let expected = expected_rows(&archive(&repository));
    let inventory = repository
        .replica_inventory(ReplicaInventoryLimits::default())
        .unwrap();
    let original = inventory.summary().commitment;
    let checkpoint = inventory.checkpoint(None).unwrap();
    add(&repository, 6);
    repository
        .upgrade_merge_dag(MaintenanceLimits::default())
        .unwrap();
    repository
        .upgrade_ref_events(MaintenanceLimits::default())
        .unwrap();
    assert_eq!(inventory.summary().commitment, original);
    assert!(!inventory.summary().supports_merge_dag);
    assert!(!inventory.summary().supports_ref_events);
    verify_all(&inventory, &expected);
    let newer = repository
        .replica_inventory(ReplicaInventoryLimits::default())
        .unwrap();
    assert_ne!(newer.summary().commitment, original);
    assert!(newer.summary().supports_ref_events);
    assert!(newer.resume(&checkpoint).is_err());
}
#[test]
fn durable_checkpoint_survives_actual_close_reopen_but_runtime_cursor_is_pin_scoped() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source");
    let repository = linear(&path);
    let inventory = repository
        .replica_inventory(ReplicaInventoryLimits::default())
        .unwrap();
    let first = inventory.page(None, 2).unwrap();
    let cursor = first.next.unwrap();
    let expected_remaining = collect_from(&inventory, Some(&cursor));
    let checkpoint = inventory.checkpoint(Some(&cursor)).unwrap();
    let bytes = checkpoint.encode().unwrap();
    let commitment = inventory.summary().commitment;
    drop(inventory);
    drop(repository);
    let repository = Repository::open(&path).unwrap();
    let reopened = repository
        .replica_inventory(ReplicaInventoryLimits::default())
        .unwrap();
    assert_eq!(reopened.summary().commitment, commitment);
    assert!(reopened.page(Some(&cursor), 2).is_err());
    let checkpoint = ReplicaInventoryCheckpoint::decode(&bytes).unwrap();
    let resumed = reopened.resume(&checkpoint).unwrap();
    assert_eq!(collect_from(&reopened, Some(&resumed)), expected_remaining);
    let initial =
        ReplicaInventoryCheckpoint::decode(&reopened.checkpoint(None).unwrap().encode().unwrap())
            .unwrap();
    let initial_cursor = reopened.resume(&initial).unwrap();
    assert_eq!(
        collect_from(&reopened, Some(&initial_cursor)),
        collect(&reopened, 2)
    );
}
fn collect_from(
    inventory: &PinnedReplicaInventory<'_>,
    initial: Option<&gitb_core::ReplicaInventoryCursor>,
) -> Vec<ReplicaInventoryRow> {
    let first = inventory.page(initial, 2).unwrap();
    let mut rows = first.rows;
    let mut cursor = first.next;
    while let Some(current) = cursor {
        let page = inventory.page(Some(&current), 2).unwrap();
        rows.extend(page.rows);
        cursor = page.next;
    }
    rows
}
#[test]
fn equal_logical_bytes_on_another_physical_replica_do_not_authorize_checkpoint_resume() {
    let directory = tempfile::tempdir().unwrap();
    let source = linear(&directory.path().join("source"));
    let other = linear(&directory.path().join("other"));
    assert_eq!(archive(&source), archive(&other));
    let a = source
        .replica_inventory(ReplicaInventoryLimits::default())
        .unwrap();
    let b = other
        .replica_inventory(ReplicaInventoryLimits::default())
        .unwrap();
    assert_eq!(a.summary().commitment, b.summary().commitment);
    assert_ne!(a.summary().replica, b.summary().replica);
    let checkpoint = a.checkpoint(None).unwrap();
    assert!(b.resume(&checkpoint).is_err());
    let cursor = a.page(None, 1).unwrap().next.unwrap();
    assert!(b.page(Some(&cursor), 1).is_err());
}
#[test]
fn inventory_descriptor_page_range_and_cumulative_work_limits_fail_without_native_writes() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source");
    let repository = linear(&path);
    let before = archive(&repository);
    let floor = witness(&path);
    for limits in [
        ReplicaInventoryLimits {
            max_rows: 0,
            ..ReplicaInventoryLimits::default()
        },
        ReplicaInventoryLimits {
            max_descriptor_bytes: 0,
            ..ReplicaInventoryLimits::default()
        },
        ReplicaInventoryLimits {
            max_work_rows: 0,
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
        assert!(matches!(
            repository.replica_inventory(limits),
            Err(Error::Limit(_))
        ));
    }
    let baseline = repository
        .replica_inventory(ReplicaInventoryLimits::default())
        .unwrap();
    let initial = baseline.work();
    let expected = expected_rows(&before);
    assert_eq!(initial.rows, expected.len() as u64);
    assert_eq!(
        initial.value_bytes,
        expected.values().map(|v| v.len() as u64).sum::<u64>()
    );
    let bounded = repository
        .replica_inventory(ReplicaInventoryLimits {
            max_work_rows: initial.rows,
            ..ReplicaInventoryLimits::default()
        })
        .unwrap();
    let spent = bounded.work();
    assert!(matches!(bounded.page(None, 1), Err(Error::Limit(_))));
    assert_eq!(bounded.work(), spent);
    let row = baseline.page(None, 1).unwrap().rows.remove(0);
    let value = &expected[&row.key];
    let spent = baseline.work();
    assert!(baseline.page(None, 0).is_err());
    assert!(baseline.page(None, usize::MAX).is_err());
    assert!(baseline.read(&row.key, 0, usize::MAX).is_err());
    assert_eq!(baseline.work(), spent);
    let spent = baseline.work();
    assert!(baseline.read(&row.key, row.value_bytes + 1, 0).is_err());
    assert_eq!(baseline.work().rows, spent.rows + 1);
    assert_eq!(
        baseline.work().value_bytes,
        spent.value_bytes + value.len() as u64
    );
    let spent = baseline.work();
    assert!(
        baseline
            .read(
                &ReplicaInventoryKey::Object(ContentId::from_bytes([255; 32])),
                0,
                0
            )
            .is_err()
    );
    assert_eq!(baseline.work().rows, spent.rows + 1);
    assert_eq!(baseline.work().value_bytes, spent.value_bytes);
    assert!(baseline.read(&row.key, u64::MAX, 1).is_err());
    let tiny = repository
        .replica_inventory(ReplicaInventoryLimits {
            max_page_bytes: 1,
            max_read_bytes: 1,
            ..ReplicaInventoryLimits::default()
        })
        .unwrap();
    assert!(tiny.page(None, 1).is_err());
    assert!(tiny.read(&row.key, 0, 2).is_err());
    drop(tiny);
    drop(bounded);
    drop(baseline);
    assert_eq!(archive(&repository), before);
    assert_eq!(witness(&path), floor);
}

#[test]
fn page_work_charges_exact_rows_and_peeks_and_failed_range_validation_keeps_observed_work() {
    let directory = tempfile::tempdir().unwrap();
    let repository = linear(&directory.path().join("source"));
    let expected = expected_rows(&archive(&repository));
    let inventory = repository
        .replica_inventory(ReplicaInventoryLimits::default())
        .unwrap();
    let initial = inventory.work();
    let rows = collect(&inventory, 2);
    let peek_values = expected
        .values()
        .enumerate()
        .filter(|(index, _)| *index > 0 && *index % 2 == 0)
        .map(|(_, value)| value.len() as u64)
        .sum::<u64>();
    let pages = expected.len().div_ceil(2);
    let work = inventory.work();
    assert_eq!(
        work.rows,
        initial.rows + expected.len() as u64 + (pages - 1) as u64
    );
    assert_eq!(
        work.value_bytes,
        initial.value_bytes
            + expected
                .values()
                .map(|value| value.len() as u64)
                .sum::<u64>()
            + peek_values
    );
    let first = &rows[0];
    let before = inventory.work();
    let bytes = inventory
        .read(&first.key, 0, 1.min(first.value_bytes as usize))
        .unwrap();
    assert_eq!(inventory.work().rows, before.rows + 1);
    assert_eq!(
        inventory.work().value_bytes,
        before.value_bytes + first.value_bytes
    );
    assert_eq!(bytes.bytes, expected[&first.key][..bytes.bytes.len()]);
}
#[test]
fn empty_branch_value_is_present_and_non_draft_roles_are_refused_without_mutation() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("empty");
    let repository = Repository::create(&path, ProjectId::from_bytes([215; 16])).unwrap();
    let inventory = repository
        .replica_inventory(ReplicaInventoryLimits::default())
        .unwrap();
    let rows = collect(&inventory, 1);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].key, ReplicaInventoryKey::Reference("main".into()));
    assert_eq!(rows[0].value_bytes, 0);
    assert_eq!(rows[0].value_commitment, ContentId::hash(&[]));
    assert!(inventory.read(&rows[0].key, 0, 0).unwrap().bytes.is_empty());
    assert!(inventory.read(&rows[0].key, 0, 1).is_err());
    drop(inventory);
    repository.enable_authority_journal().unwrap();
    let before = archive(&repository);
    let floor = witness(&path);
    assert!(matches!(
        repository.replica_inventory(ReplicaInventoryLimits::default()),
        Err(Error::Invalid(_))
    ));
    assert_eq!(archive(&repository), before);
    assert_eq!(witness(&path), floor);
}

#[test]
fn genuine_unprotected_legacy_inventory_is_readable_but_cannot_mint_persistent_resume_context() {
    use redb::{Database, TableDefinition};
    const META: TableDefinition<&str, &[u8]> = TableDefinition::new("metadata");
    const OBJECTS: TableDefinition<&[u8], &[u8]> = TableDefinition::new("objects");
    const REFS: TableDefinition<&str, &[u8]> = TableDefinition::new("branches");
    const TRANSACTIONS: TableDefinition<&[u8], &[u8]> = TableDefinition::new("transactions");
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("legacy");
    fs::create_dir(&path).unwrap();
    let project = ProjectId::from_bytes([216; 16]);
    // Construct an original, marker-free LocalDraft archive. No protected
    // repository is downgraded and no floor/witness evidence is deleted.
    {
        let database = Database::create(path.join("repository.redb")).unwrap();
        let transaction = database.begin_write().unwrap();
        {
            let mut metadata = transaction.open_table(META).unwrap();
            metadata
                .insert("format", b"gitb-local-draft-v1".as_slice())
                .unwrap();
            metadata
                .insert("project", project.as_bytes().as_slice())
                .unwrap();
            transaction.open_table(OBJECTS).unwrap();
            transaction.open_table(TRANSACTIONS).unwrap();
            transaction
                .open_table(REFS)
                .unwrap()
                .insert("main", b"".as_slice())
                .unwrap();
        }
        transaction.commit().unwrap();
    }
    let repository = Repository::open(&path).unwrap();
    let before = archive(&repository);
    let inventory = repository
        .replica_inventory(ReplicaInventoryLimits::default())
        .unwrap();
    assert_eq!(inventory.summary().replica, None);
    let rows = collect(&inventory, 1);
    assert_eq!(rows.len(), 1);
    assert!(inventory.read(&rows[0].key, 0, 0).unwrap().bytes.is_empty());
    assert!(inventory.checkpoint(None).is_err());
    drop(inventory);
    assert_eq!(archive(&repository), before);
    assert!(!path.join(".gitb-storage").exists());
    assert!(matches!(
        repository.create_branch("refused", None),
        Err(Error::LegacyStorageReadOnly)
    ));
}

fn published() -> (tempfile::TempDir, PathBuf, Repository) {
    use gitb_core::rebase_data::{
        self, OriginalDeltaEntry, RebaseDecision, RebaseMode, RebasePlan, RebaseStepContext,
    };
    use gitb_core::ref_event::{RefGuard, RefOnto, RefState, RefUpdateEvent, RefUpdateRequest};
    use gitb_core::{ContentId, RebaseOperationId};
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source");
    let repository = Repository::create(&path, ProjectId::from_bytes([180; 16])).unwrap();
    let element = ElementId::from_bytes([7; 16]);
    let boundary = repository
        .commit(&CommitRequest {
            branch: "main".into(),
            transaction: transaction(1),
            expected_head: None,
            changes: vec![Change {
                element,
                expected: None,
                value: Some(b"boundary".to_vec()),
            }],
            message: "Retained boundary".into(),
        })
        .unwrap()
        .revision;
    let original = repository
        .commit(&CommitRequest {
            branch: "main".into(),
            transaction: transaction(2),
            expected_head: Some(boundary),
            changes: vec![Change {
                element,
                expected: Some(Repository::blob_id(b"boundary")),
                value: Some(b"original".to_vec()),
            }],
            message: "Selected original change".into(),
        })
        .unwrap()
        .revision;
    repository.create_branch("onto", Some(boundary)).unwrap();
    repository
        .upgrade_merge_dag(MaintenanceLimits::default())
        .unwrap();
    repository
        .upgrade_ref_events(MaintenanceLimits::default())
        .unwrap();
    let project = repository.project();
    let operation = RebaseOperationId::from_bytes([190; 16]);
    let sources = vec![original];
    let selected_range_commitment =
        rebase_data::range_commitment(project, operation, boundary, &sources).unwrap();
    let plan = RebasePlan {
        project,
        operation,
        adapter_profile: 1,
        native_codec: 2,
        projection: 1,
        replay_mode: RebaseMode::LinearSource,
        source: "main".into(),
        original_tip: original,
        boundary,
        onto: RefOnto::ObservedHead {
            branch: "onto".into(),
            revision: boundary,
        },
        candidate: "candidate".into(),
        archive: "archive".into(),
        workspace: "workspace".into(),
        sources,
        selected_range_commitment,
    };
    let genesis = {
        let prepared = repository
            .prepare_rebase_start(&plan, MaintenanceLimits::default())
            .unwrap();
        repository
            .start_rebase(&prepared, transaction(10))
            .unwrap()
            .revision
    };
    let old_delta_commitment = rebase_data::original_delta_commitment(
        project,
        boundary,
        original,
        &[OriginalDeltaEntry {
            element,
            old: Some(Repository::blob_id(b"boundary")),
            new: Some(Repository::blob_id(b"original")),
        }],
        1,
    )
    .unwrap();
    let decision = RebaseDecision {
        context: RebaseStepContext {
            project,
            operation,
            plan: plan.id().unwrap(),
            selected_range_commitment,
            index: 0,
            original,
            original_parent: boundary,
            mapped_parent: boundary,
            workspace_predecessor: genesis,
            old_delta_commitment,
            adapter_context_commitment: ContentId::hash(b"explicit opaque declared skip"),
        },
        decision_profile: 1,
        payload: b"Declared generic choice; no native semantic proof".to_vec(),
    };
    let chosen = {
        let prepared = repository
            .prepare_rebase_workspace(genesis, genesis, MaintenanceLimits::default())
            .unwrap();
        repository
            .record_rebase_decision(&prepared, &decision, transaction(11))
            .unwrap()
            .revision
    };
    let ready = {
        let prepared = repository
            .prepare_rebase_workspace(genesis, chosen, MaintenanceLimits::default())
            .unwrap();
        repository
            .skip_rebase_step(&prepared, transaction(12))
            .unwrap()
            .revision
    };
    let mut guards = vec![
        RefGuard {
            branch: "archive".into(),
            state: RefState::Present(original),
        },
        RefGuard {
            branch: "candidate".into(),
            state: RefState::Present(boundary),
        },
        RefGuard {
            branch: "onto".into(),
            state: RefState::Present(boundary),
        },
        RefGuard {
            branch: "workspace".into(),
            state: RefState::Present(ready),
        },
    ];
    guards.sort_by(|a, b| a.branch.cmp(&b.branch));
    let event = RefUpdateEvent::new(RefUpdateRequest {
        project,
        transaction: transaction(90),
        operation,
        source: "main".into(),
        expected_source: RefState::Present(original),
        replacement_source: RefState::Present(boundary),
        plan_checkpoint: genesis,
        mapping_checkpoint: ready,
        ownership_checkpoint: genesis,
        selected_range_commitment,
        archive: "archive".into(),
        archive_head: original,
        onto: plan.onto.clone(),
        candidate: "candidate".into(),
        workspace: "workspace".into(),
        completion_transaction: transaction(91),
        completion_message: "Complete explicit declared publication".into(),
        read_guards: guards,
    })
    .unwrap();
    let receipt = {
        let prepared = repository
            .prepare_rebase_workspace(genesis, ready, MaintenanceLimits::default())
            .unwrap();
        repository
            .publish_rebase(&prepared, &event.request)
            .unwrap()
    };
    assert!(!receipt.replayed);
    assert!(!receipt.completion.replayed);
    assert_eq!(receipt.event_id, event.id().unwrap());
    assert_eq!(repository.head("main").unwrap(), Some(boundary));
    assert_eq!(repository.head("archive").unwrap(), Some(original));
    assert_eq!(
        repository.head("workspace").unwrap(),
        Some(receipt.completion.revision)
    );
    (directory, path, repository)
}
