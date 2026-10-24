// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
#![cfg(all(feature = "native-store", not(target_family = "wasm")))]
//! Paired native inventories compared against independently parsed complete backups.
use gitb_core::{
    Change, CommitRequest, ContentId, ElementId, Error, MaintenanceLimits,
    PinnedReplicaInventoryDifference, ProjectId, ReplicaInventoryDifferenceLimits,
    ReplicaInventoryDifferenceRow, ReplicaInventoryKey, ReplicaInventoryLimits,
    ReplicaInventoryRow, Repository, TransactionId,
};
use std::{
    collections::{BTreeMap, BTreeSet},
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
fn seed(path: &Path, project: ProjectId) -> Repository {
    let repository = Repository::create(path, project).unwrap();
    repository
        .commit(&CommitRequest {
            branch: "main".into(),
            transaction: transaction(1),
            expected_head: None,
            changes: vec![Change {
                element: element(1),
                expected: None,
                value: Some(b"common retained model".to_vec()),
            }],
            message: "Common original history".into(),
        })
        .unwrap();
    repository
}
fn divergent(repository: &Repository, mark: u8) {
    repository
        .commit(&CommitRequest {
            branch: "main".into(),
            transaction: transaction(2),
            expected_head: repository.head("main").unwrap(),
            changes: vec![Change {
                element: element(1),
                expected: Some(Repository::blob_id(b"common retained model")),
                value: Some(vec![mark; 19]),
            }],
            message: "Independent use of a model transaction".into(),
        })
        .unwrap();
    repository
        .create_branch(
            if mark == 3 {
                "only-source"
            } else {
                "only-target"
            },
            repository.head("main").unwrap(),
        )
        .unwrap();
}
fn descriptor(key: &ReplicaInventoryKey, value: &[u8]) -> ReplicaInventoryRow {
    ReplicaInventoryRow {
        key: key.clone(),
        value_bytes: value.len() as u64,
        value_commitment: ContentId::hash(value),
    }
}
fn differences(
    source: &BTreeMap<ReplicaInventoryKey, Vec<u8>>,
    target: &BTreeMap<ReplicaInventoryKey, Vec<u8>>,
) -> Vec<ReplicaInventoryDifferenceRow> {
    let keys: BTreeSet<_> = source.keys().chain(target.keys()).cloned().collect();
    keys.into_iter()
        .filter_map(|key| match (source.get(&key), target.get(&key)) {
            (Some(a), Some(b)) if a != b => Some(ReplicaInventoryDifferenceRow::Different {
                source: descriptor(&key, a),
                target: descriptor(&key, b),
            }),
            (Some(a), None) => Some(ReplicaInventoryDifferenceRow::SourceOnly(descriptor(
                &key, a,
            ))),
            (None, Some(b)) => Some(ReplicaInventoryDifferenceRow::TargetOnly(descriptor(
                &key, b,
            ))),
            _ => None,
        })
        .collect()
}
macro_rules! collect_difference {
    ($owner:expr,$count:expr) => {{
        let mut output = Vec::new();
        let mut cursor = None;
        let mut calls = 0usize;
        let mut empty_continuations = 0usize;
        loop {
            let page = $owner.page(cursor.as_ref(), $count).unwrap();
            calls += 1;
            assert!(calls < 100_000, "bounded page continuation must progress");
            assert!(page.rows.len() <= $count);
            if page.rows.is_empty() && page.next.is_some() {
                empty_continuations += 1;
            }
            output.extend(page.rows);
            cursor = page.next;
            if cursor.is_none() {
                break;
            }
        }
        assert!(output.windows(2).all(|pair| pair[0].key() < pair[1].key()));
        (output, calls, empty_continuations)
    }};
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
#[test]
fn all_ordered_differences_match_independent_complete_backup_maps_without_writing_either_peer() {
    let directory = tempfile::tempdir().unwrap();
    let a_path = directory.path().join("source");
    let b_path = directory.path().join("target");
    let project = ProjectId::from_bytes([224; 16]);
    let source = seed(&a_path, project);
    let target = seed(&b_path, project);
    divergent(&source, 3);
    divergent(&target, 4);
    let a = archive(&source);
    let b = archive(&target);
    let a_floor = witness(&a_path);
    let b_floor = witness(&b_path);
    let a_database = fs::read(a_path.join("repository.redb")).unwrap();
    let b_database = fs::read(b_path.join("repository.redb")).unwrap();
    let a_rows = expected_rows(&a);
    let b_rows = expected_rows(&b);
    let expected = differences(&a_rows, &b_rows);
    assert!(
        a_rows.contains_key(&ReplicaInventoryKey::Object(Repository::blob_id(
            b"common retained model"
        )))
    );
    assert!(
        expected
            .iter()
            .any(|row| matches!(row, ReplicaInventoryDifferenceRow::SourceOnly(_)))
    );
    assert!(
        expected
            .iter()
            .any(|row| matches!(row, ReplicaInventoryDifferenceRow::TargetOnly(_)))
    );
    assert!(expected.iter().any(|row|matches!(row,ReplicaInventoryDifferenceRow::Different{source,..} if source.key==ReplicaInventoryKey::Transaction(transaction(2)))));
    assert!(expected.iter().any(|row|matches!(row,ReplicaInventoryDifferenceRow::Different{source,..} if source.key==ReplicaInventoryKey::Reference("main".into()))));
    let paired = PinnedReplicaInventoryDifference::new(
        source
            .replica_inventory(ReplicaInventoryLimits::default())
            .unwrap(),
        target
            .replica_inventory(ReplicaInventoryLimits::default())
            .unwrap(),
        ReplicaInventoryDifferenceLimits::default(),
    )
    .unwrap();
    assert_eq!(paired.source_summary().project, project);
    assert_eq!(paired.target_summary().project, project);
    assert_ne!(
        paired.source_summary().replica,
        paired.target_summary().replica
    );
    let (actual, _, _) = collect_difference!(paired, 2);
    assert_eq!(actual, expected);
    drop(paired);
    assert_eq!(archive(&source), a);
    assert_eq!(archive(&target), b);
    assert_eq!(witness(&a_path), a_floor);
    assert_eq!(witness(&b_path), b_floor);
    assert_eq!(
        fs::read(a_path.join("repository.redb")).unwrap(),
        a_database
    );
    assert_eq!(
        fs::read(b_path.join("repository.redb")).unwrap(),
        b_database
    );
}
#[test]
fn equal_prefix_scan_limits_return_empty_continuations_until_both_pins_are_exhausted() {
    let directory = tempfile::tempdir().unwrap();
    let project = ProjectId::from_bytes([225; 16]);
    let source = seed(&directory.path().join("a"), project);
    let target = seed(&directory.path().join("b"), project);
    let limits = ReplicaInventoryDifferenceLimits {
        max_page_scan_rows: 2,
        ..ReplicaInventoryDifferenceLimits::default()
    };
    let paired = PinnedReplicaInventoryDifference::new(
        source
            .replica_inventory(ReplicaInventoryLimits::default())
            .unwrap(),
        target
            .replica_inventory(ReplicaInventoryLimits::default())
            .unwrap(),
        limits,
    )
    .unwrap();
    let (rows, calls, empty) = collect_difference!(paired, 1);
    assert!(rows.is_empty());
    assert!(calls > 1);
    assert!(empty > 0);
}
#[test]
fn private_pair_cursor_rejects_other_owner_and_changed_context_refuses_construction() {
    let directory = tempfile::tempdir().unwrap();
    let project = ProjectId::from_bytes([226; 16]);
    let source = seed(&directory.path().join("a"), project);
    let target = seed(&directory.path().join("b"), project);
    divergent(&source, 3);
    divergent(&target, 4);
    let first = PinnedReplicaInventoryDifference::new(
        source
            .replica_inventory(ReplicaInventoryLimits::default())
            .unwrap(),
        target
            .replica_inventory(ReplicaInventoryLimits::default())
            .unwrap(),
        ReplicaInventoryDifferenceLimits::default(),
    )
    .unwrap();
    let second = PinnedReplicaInventoryDifference::new(
        source
            .replica_inventory(ReplicaInventoryLimits::default())
            .unwrap(),
        target
            .replica_inventory(ReplicaInventoryLimits::default())
            .unwrap(),
        ReplicaInventoryDifferenceLimits::default(),
    )
    .unwrap();
    let page = first.page(None, 1).unwrap();
    let cursor = page.next.unwrap();
    let before = second.work();
    assert!(second.page(Some(&cursor), 1).is_err());
    assert_eq!(second.work(), before);
    drop(first);
    drop(second);
    let foreign = seed(
        &directory.path().join("foreign"),
        ProjectId::from_bytes([227; 16]),
    );
    assert!(
        PinnedReplicaInventoryDifference::new(
            source
                .replica_inventory(ReplicaInventoryLimits::default())
                .unwrap(),
            foreign
                .replica_inventory(ReplicaInventoryLimits::default())
                .unwrap(),
            ReplicaInventoryDifferenceLimits::default()
        )
        .is_err()
    );
    target
        .upgrade_merge_dag(MaintenanceLimits::default())
        .unwrap();
    assert!(
        PinnedReplicaInventoryDifference::new(
            source
                .replica_inventory(ReplicaInventoryLimits::default())
                .unwrap(),
            target
                .replica_inventory(ReplicaInventoryLimits::default())
                .unwrap(),
            ReplicaInventoryDifferenceLimits::default()
        )
        .is_err()
    );
    source
        .upgrade_merge_dag(MaintenanceLimits::default())
        .unwrap();
    target
        .upgrade_ref_events(MaintenanceLimits::default())
        .unwrap();
    assert!(
        PinnedReplicaInventoryDifference::new(
            source
                .replica_inventory(ReplicaInventoryLimits::default())
                .unwrap(),
            target
                .replica_inventory(ReplicaInventoryLimits::default())
                .unwrap(),
            ReplicaInventoryDifferenceLimits::default()
        )
        .is_err()
    );
}
#[test]
fn live_peer_edits_and_capability_migrations_leave_owned_difference_snapshots_unchanged() {
    let directory = tempfile::tempdir().unwrap();
    let project = ProjectId::from_bytes([228; 16]);
    let source = seed(&directory.path().join("a"), project);
    let target = seed(&directory.path().join("b"), project);
    divergent(&source, 3);
    divergent(&target, 4);
    let expected = differences(
        &expected_rows(&archive(&source)),
        &expected_rows(&archive(&target)),
    );
    let paired = PinnedReplicaInventoryDifference::new(
        source
            .replica_inventory(ReplicaInventoryLimits::default())
            .unwrap(),
        target
            .replica_inventory(ReplicaInventoryLimits::default())
            .unwrap(),
        ReplicaInventoryDifferenceLimits::default(),
    )
    .unwrap();
    for repository in [&source, &target] {
        repository
            .commit(&CommitRequest {
                branch: "main".into(),
                transaction: transaction(3),
                expected_head: repository.head("main").unwrap(),
                changes: vec![Change {
                    element: element(3),
                    expected: None,
                    value: Some(b"later live generation".to_vec()),
                }],
                message: "Modify live peer after pair capture".into(),
            })
            .unwrap();
        repository
            .upgrade_merge_dag(MaintenanceLimits::default())
            .unwrap();
        repository
            .upgrade_ref_events(MaintenanceLimits::default())
            .unwrap();
    }
    assert!(!paired.source_summary().supports_merge_dag);
    assert!(!paired.target_summary().supports_ref_events);
    let (actual, _, _) = collect_difference!(paired, 1);
    assert_eq!(actual, expected);
}
#[test]
fn different_actual_retained_events_and_receipts_are_reported_without_merging_transaction_namespaces()
 {
    let (_a_directory, a_path, source) = published(b"first explicit opaque choice");
    let (_b_directory, b_path, target) = published(b"second explicit opaque choice");
    let a = archive(&source);
    let b = archive(&target);
    let a_floor = witness(&a_path);
    let b_floor = witness(&b_path);
    let expected = differences(&expected_rows(&a), &expected_rows(&b));
    assert!(expected.iter().any(|row|matches!(row,ReplicaInventoryDifferenceRow::Different{source,..} if source.key==ReplicaInventoryKey::RefEvent(transaction(90)))));
    let paired = PinnedReplicaInventoryDifference::new(
        source
            .replica_inventory(ReplicaInventoryLimits::default())
            .unwrap(),
        target
            .replica_inventory(ReplicaInventoryLimits::default())
            .unwrap(),
        ReplicaInventoryDifferenceLimits::default(),
    )
    .unwrap();
    let (actual, _, _) = collect_difference!(paired, 1);
    assert_eq!(actual, expected);
    drop(paired);
    assert_eq!(archive(&source), a);
    assert_eq!(archive(&target), b);
    assert_eq!(witness(&a_path), a_floor);
    assert_eq!(witness(&b_path), b_floor);
}
#[test]
fn requested_rows_scan_output_work_and_duration_limits_remain_explicit_and_read_only() {
    let directory = tempfile::tempdir().unwrap();
    let project = ProjectId::from_bytes([229; 16]);
    let source = seed(&directory.path().join("a"), project);
    let target = seed(&directory.path().join("b"), project);
    divergent(&source, 3);
    divergent(&target, 4);
    let a = archive(&source);
    let b = archive(&target);
    let paired = PinnedReplicaInventoryDifference::new(
        source
            .replica_inventory(ReplicaInventoryLimits::default())
            .unwrap(),
        target
            .replica_inventory(ReplicaInventoryLimits::default())
            .unwrap(),
        ReplicaInventoryDifferenceLimits::default(),
    )
    .unwrap();
    let before = paired.work();
    assert!(paired.page(None, 0).is_err());
    assert!(paired.page(None, usize::MAX).is_err());
    assert_eq!(paired.work(), before);
    drop(paired);
    for limits in [
        ReplicaInventoryDifferenceLimits {
            max_page_bytes: 0,
            ..ReplicaInventoryDifferenceLimits::default()
        },
        ReplicaInventoryDifferenceLimits {
            max_page_scan_bytes: 0,
            ..ReplicaInventoryDifferenceLimits::default()
        },
        ReplicaInventoryDifferenceLimits {
            max_work_rows: 0,
            ..ReplicaInventoryDifferenceLimits::default()
        },
        ReplicaInventoryDifferenceLimits {
            max_work_bytes: 0,
            ..ReplicaInventoryDifferenceLimits::default()
        },
        ReplicaInventoryDifferenceLimits {
            max_duration: Duration::ZERO,
            ..ReplicaInventoryDifferenceLimits::default()
        },
    ] {
        match PinnedReplicaInventoryDifference::new(
            source
                .replica_inventory(ReplicaInventoryLimits::default())
                .unwrap(),
            target
                .replica_inventory(ReplicaInventoryLimits::default())
                .unwrap(),
            limits,
        ) {
            Ok(owner) => assert!(owner.page(None, 1).is_err()),
            Err(error) => assert!(matches!(error, Error::Limit(_) | Error::Invalid(_))),
        }
    }
    assert_eq!(archive(&source), a);
    assert_eq!(archive(&target), b);
}
#[test]
fn exact_first_page_output_and_cumulative_work_allowances_accept_and_one_less_refuses() {
    let directory = tempfile::tempdir().unwrap();
    let project = ProjectId::from_bytes([230; 16]);
    let source = seed(&directory.path().join("a"), project);
    let target = seed(&directory.path().join("b"), project);
    divergent(&source, 3);
    divergent(&target, 4);
    let make = |limits| {
        PinnedReplicaInventoryDifference::new(
            source
                .replica_inventory(ReplicaInventoryLimits::default())
                .unwrap(),
            target
                .replica_inventory(ReplicaInventoryLimits::default())
                .unwrap(),
            limits,
        )
        .unwrap()
    };
    let expected = differences(
        &expected_rows(&archive(&source)),
        &expected_rows(&archive(&target)),
    );
    let baseline = make(ReplicaInventoryDifferenceLimits::default());
    let first = baseline.page(None, 1).unwrap();
    assert_eq!(first.rows, vec![expected[0].clone()]);
    assert!(first.work.rows > 0);
    assert!(first.work.value_bytes > 0);
    let bytes = |row: &ReplicaInventoryRow| {
        49 + match &row.key {
            ReplicaInventoryKey::Object(_) => 32,
            ReplicaInventoryKey::Reference(name) => name.len(),
            ReplicaInventoryKey::Transaction(_) | ReplicaInventoryKey::RefEvent(_) => 16,
        }
    };
    let output = 1 + match &first.rows[0] {
        ReplicaInventoryDifferenceRow::SourceOnly(row)
        | ReplicaInventoryDifferenceRow::TargetOnly(row) => bytes(row),
        ReplicaInventoryDifferenceRow::Different { source, target } => {
            bytes(source) + bytes(target)
        }
    };
    let exact = make(ReplicaInventoryDifferenceLimits {
        max_page_bytes: output,
        max_work_rows: first.work.rows,
        max_work_bytes: first.work.value_bytes,
        ..ReplicaInventoryDifferenceLimits::default()
    });
    let admitted = exact.page(None, 1).unwrap();
    assert_eq!(admitted.rows, first.rows);
    assert_eq!(admitted.work, first.work);
    for limits in [
        ReplicaInventoryDifferenceLimits {
            max_page_bytes: output - 1,
            ..ReplicaInventoryDifferenceLimits::default()
        },
        ReplicaInventoryDifferenceLimits {
            max_work_rows: first.work.rows - 1,
            ..ReplicaInventoryDifferenceLimits::default()
        },
        ReplicaInventoryDifferenceLimits {
            max_work_bytes: first.work.value_bytes - 1,
            ..ReplicaInventoryDifferenceLimits::default()
        },
    ] {
        assert!(make(limits).page(None, 1).is_err());
    }
}

fn published(choice: &[u8]) -> (tempfile::TempDir, PathBuf, Repository) {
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
            adapter_context_commitment: ContentId::hash(choice),
        },
        decision_profile: 1,
        payload: choice.to_vec(),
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
