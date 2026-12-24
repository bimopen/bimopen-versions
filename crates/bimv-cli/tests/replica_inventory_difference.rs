// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Real cold CLI processes; independently parsed native backups remain authoritative.
use bimv_core::{
    Change, CommitRequest, ContentId, ElementId, MaintenanceLimits, ProjectId, ReplicaInventoryKey,
    Repository, TransactionId,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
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
fn backup(path: &Path) -> Vec<u8> {
    let repository = Repository::open(path).unwrap();
    archive(&repository)
}
fn witness(path: &Path) -> Vec<u8> {
    fs::read(path.join(".bimv-storage/witness.json")).unwrap()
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
                value: Some(b"private common model payload".to_vec()),
            }],
            message: "Shared original model".into(),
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
                expected: Some(Repository::blob_id(b"private common model payload")),
                value: Some(vec![mark; 19]),
            }],
            message: "Independent model generation".into(),
        })
        .unwrap();
    repository
        .create_branch(
            if mark == 3 {
                "private-source-branch"
            } else {
                "private-target-branch"
            },
            repository.head("main").unwrap(),
        )
        .unwrap();
}
fn run(source: &Path, target: &Path, extra: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_bimv"))
        .args([
            "exchange",
            "diff",
            source.to_str().unwrap(),
            target.to_str().unwrap(),
        ])
        .args(extra)
        .output()
        .unwrap()
}
fn success(source: &Path, target: &Path, extra: &[&str]) -> (Value, Vec<u8>) {
    let output = run(source, target, extra);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());
    let body: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(body["ok"], true);
    (body["result"].clone(), output.stdout)
}
fn failure(source: &Path, target: &Path, extra: &[&str]) -> Value {
    let output = run(source, target, extra);
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let body: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(body["ok"], false);
    for path in [source, target] {
        assert!(!String::from_utf8_lossy(&output.stderr).contains(path.to_str().unwrap()));
    }
    body
}
fn redacted(bytes: &[u8], source: &Path, target: &Path, project: ProjectId) {
    let text = String::from_utf8_lossy(bytes);
    for raw in [
        source.to_str().unwrap(),
        target.to_str().unwrap(),
        "private-source-branch",
        "private-target-branch",
        "private common model payload",
    ] {
        assert!(!text.contains(raw), "unexpected raw local information");
    }
    assert!(!text.contains(&project.to_string()));
    assert!(!text.contains(&transaction(2).to_string()));
}
fn key_commitment(project: ProjectId, key: &ReplicaInventoryKey) -> String {
    let (tag, bytes): (u8, &[u8]) = match key {
        ReplicaInventoryKey::Object(id) => (0, id.as_bytes()),
        ReplicaInventoryKey::Reference(name) => (1, name.as_bytes()),
        ReplicaInventoryKey::Transaction(id) => (2, id.as_bytes()),
        ReplicaInventoryKey::RefEvent(id) => (3, id.as_bytes()),
    };
    let mut hash = Sha256::new();
    hash.update(b"bimv/cli/exchange-diff/key/v1\0");
    hash.update(project.as_bytes());
    hash.update([tag]);
    hash.update((bytes.len() as u64).to_be_bytes());
    hash.update(bytes);
    ContentId::from_bytes(hash.finalize().into()).to_string()
}
fn oracle(
    project: ProjectId,
    source: &BTreeMap<ReplicaInventoryKey, Vec<u8>>,
    target: &BTreeMap<ReplicaInventoryKey, Vec<u8>>,
) -> Vec<Value> {
    let keys: BTreeSet<_> = source.keys().chain(target.keys()).cloned().collect();
    keys.into_iter().filter_map(|key|{let (kind,a,b)=match(source.get(&key),target.get(&key)){(Some(a),Some(b)) if a!=b=>("different",Some(a),Some(b)),(Some(a),None)=>("source_only",Some(a),None),(None,Some(b))=>("target_only",None,Some(b)),_=>return None};let descriptor=|bytes:&Vec<u8>|json!({"value_bytes":bytes.len(),"value_commitment":ContentId::hash(bytes).to_string()});let key_kind=match key{ReplicaInventoryKey::Object(_)=>"object",ReplicaInventoryKey::Reference(_)=>"reference",ReplicaInventoryKey::Transaction(_)=>"transaction",ReplicaInventoryKey::RefEvent(_)=>"ref_event"};Some(json!({"kind":kind,"key_kind":key_kind,"key_commitment":key_commitment(project,&key),"source":a.map(descriptor),"target":b.map(descriptor)}))}).collect()
}
fn assert_rows(actual: &Value, expected: &[Value]) {
    let allowed = [
        "profile",
        "rows",
        "counts",
        "complete",
        "truncated",
        "stop_reason",
        "pages",
        "work",
        "verified_user_identity",
        "metadata_observations_only",
        "merge_authority",
        "target_only_deletion",
        "durable_resume",
    ];
    assert!(
        actual
            .as_object()
            .unwrap()
            .keys()
            .all(|key| allowed.contains(&key.as_str()))
    );
    assert_eq!(actual["truncated"], !actual["complete"].as_bool().unwrap());
    assert_eq!(actual["verified_user_identity"], false);
    assert_eq!(actual["metadata_observations_only"], true);
    assert_eq!(actual["merge_authority"], false);
    assert_eq!(actual["target_only_deletion"], false);
    assert_eq!(actual["durable_resume"], false);
    assert!(actual.get("next").is_none());
    assert!(actual.get("cursor").is_none());
    let rows = actual["rows"].as_array().unwrap();
    assert_eq!(rows.len(), expected.len());
    for (row, wanted) in rows.iter().zip(expected) {
        assert!(row.as_object().unwrap().keys().all(|key| {
            ["kind", "key_kind", "key_commitment", "source", "target"].contains(&key.as_str())
        }));
        for field in ["kind", "key_kind", "key_commitment", "source", "target"] {
            assert_eq!(row[field], wanted[field], "field {field}");
        }
    }
    let count = |kind: &str| rows.iter().filter(|row| row["kind"] == kind).count();
    assert_eq!(actual["counts"]["source_only"], count("source_only"));
    assert_eq!(actual["counts"]["target_only"], count("target_only"));
    assert_eq!(actual["counts"]["different"], count("different"));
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
        b"BVBACK\x01\0" => 1,
        b"BVBACK\x05\0" => 5,
        b"BVBACK\x06\0" => 6,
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
fn actual_cold_cli_matches_all_backup_map_differences_and_preserves_logical_peers() {
    let directory = tempfile::tempdir().unwrap();
    let source_path = directory.path().join("source");
    let target_path = directory.path().join("target");
    let project = ProjectId::from_bytes([234; 16]);
    let source = seed(&source_path, project);
    let target = seed(&target_path, project);
    divergent(&source, 3);
    divergent(&target, 4);
    let source_bytes = archive(&source);
    let target_bytes = archive(&target);
    let a_floor = witness(&source_path);
    let b_floor = witness(&target_path);
    let expected = oracle(
        project,
        &expected_rows(&source_bytes),
        &expected_rows(&target_bytes),
    );
    drop(source);
    drop(target);
    let (report, bytes) = success(&source_path, &target_path, &[]);
    assert_eq!(report["complete"], true);
    assert_rows(&report, &expected);
    redacted(&bytes, &source_path, &target_path, project);
    assert_eq!(backup(&source_path), source_bytes);
    assert_eq!(backup(&target_path), target_bytes);
    assert_eq!(witness(&source_path), a_floor);
    assert_eq!(witness(&target_path), b_floor);
    // Redb cold opening may update physical bookkeeping. Logical backup and
    // independent witness equality, rather than database-file bytes, are asserted.
    let (reverse, _) = success(&target_path, &source_path, &[]);
    let reverse_expected = oracle(
        project,
        &expected_rows(&target_bytes),
        &expected_rows(&source_bytes),
    );
    assert_rows(&reverse, &reverse_expected);
}
#[test]
fn actual_event_collisions_are_observations_and_never_native_merge_or_admission() {
    let (_a_directory, source_path, source) = published(b"first private choice");
    let (_b_directory, target_path, target) = published(b"second private choice");
    let a = archive(&source);
    let b = archive(&target);
    let expected = oracle(
        ProjectId::from_bytes([180; 16]),
        &expected_rows(&a),
        &expected_rows(&b),
    );
    assert!(
        expected
            .iter()
            .any(|row| row["key_kind"] == "ref_event" && row["kind"] == "different")
    );
    let a_floor = witness(&source_path);
    let b_floor = witness(&target_path);
    drop(source);
    drop(target);
    let (report, bytes) = success(&source_path, &target_path, &[]);
    assert_eq!(report["complete"], true);
    assert_rows(&report, &expected);
    redacted(
        &bytes,
        &source_path,
        &target_path,
        ProjectId::from_bytes([180; 16]),
    );
    assert_eq!(backup(&source_path), a);
    assert_eq!(backup(&target_path), b);
    assert_eq!(witness(&source_path), a_floor);
    assert_eq!(witness(&target_path), b_floor);
}
#[test]
fn bounded_prefix_pages_rows_and_complete_serialized_output_are_explicit() {
    let directory = tempfile::tempdir().unwrap();
    let a_path = directory.path().join("a");
    let b_path = directory.path().join("b");
    let project = ProjectId::from_bytes([235; 16]);
    let a = seed(&a_path, project);
    let b = seed(&b_path, project);
    divergent(&a, 3);
    divergent(&b, 4);
    let expected = oracle(
        project,
        &expected_rows(&archive(&a)),
        &expected_rows(&archive(&b)),
    );
    drop(a);
    drop(b);
    let (prefix, _) = success(&a_path, &b_path, &["--max-output-rows", "1"]);
    assert_eq!(prefix["complete"], false);
    assert_rows(&prefix, &expected[..1]);
    let (prefix, _) = success(&a_path, &b_path, &["--page-rows", "1", "--max-pages", "1"]);
    assert_eq!(prefix["complete"], false);
    assert_rows(&prefix, &expected[..1]);
    for cap in [1024usize, 2048, 4096] {
        let cap_text = cap.to_string();
        let (report, bytes) = success(&a_path, &b_path, &["--max-output-bytes", &cap_text]);
        assert!(bytes.len() <= cap);
        let rows = report["rows"].as_array().unwrap().len();
        assert_rows(&report, &expected[..rows]);
        if report["complete"] == true {
            assert_eq!(rows, expected.len());
        }
    }
    failure(&a_path, &b_path, &["--max-output-bytes", "1"]);
    let (stopped, _) = success(&a_path, &b_path, &["--page-bytes", "0"]);
    assert_eq!(stopped["complete"], false);
    assert_eq!(stopped["stop_reason"], "comparison_limit");
    assert_rows(&stopped, &[]);
}
#[test]
fn equal_history_scan_pages_and_limit_stops_do_not_publish_native_changes() {
    let directory = tempfile::tempdir().unwrap();
    let a_path = directory.path().join("a");
    let b_path = directory.path().join("b");
    let project = ProjectId::from_bytes([236; 16]);
    drop(seed(&a_path, project));
    drop(seed(&b_path, project));
    let (report, _) = success(
        &a_path,
        &b_path,
        &["--page-scan-rows", "2", "--max-pages", "1"],
    );
    assert_eq!(report["complete"], false);
    assert_rows(&report, &[]);
    let (full, _) = success(&a_path, &b_path, &["--page-scan-rows", "2"]);
    assert_eq!(full["complete"], true);
    assert_rows(&full, &[]);
    for args in [
        ["--source-max-rows", "0"],
        ["--target-max-rows", "0"],
        ["--source-max-work-rows", "0"],
        ["--target-max-work-bytes", "0"],
        ["--source-max-seconds", "0"],
        ["--pair-max-seconds", "0"],
    ] {
        failure(&a_path, &b_path, &args);
    }
    for args in [
        ["--pair-max-work-rows", "0"],
        ["--pair-max-work-bytes", "0"],
        ["--page-scan-bytes", "0"],
    ] {
        let (report, _) = success(&a_path, &b_path, &args);
        assert_eq!(report["complete"], false);
        assert_eq!(report["stop_reason"], "comparison_limit");
        assert_rows(&report, &[]);
    }
}
#[test]
fn incompatible_projects_capabilities_missing_peers_and_existing_native_locks_refuse_safely() {
    let directory = tempfile::tempdir().unwrap();
    let a_path = directory.path().join("a");
    let b_path = directory.path().join("b");
    let project = ProjectId::from_bytes([237; 16]);
    let a = seed(&a_path, project);
    let b = seed(&b_path, project);
    let a_bytes = archive(&a);
    let b_bytes = archive(&b);
    let a_floor = witness(&a_path);
    let b_floor = witness(&b_path);
    failure(&a_path, &b_path, &[]);
    drop(a);
    drop(b);
    assert_eq!(witness(&a_path), a_floor);
    assert_eq!(witness(&b_path), b_floor);
    failure(&a_path, &a_path, &[]);
    failure(&a_path, &a_path.join("."), &[]);
    failure(&a_path, &directory.path().join("missing"), &[]);
    let foreign_path = directory.path().join("foreign");
    drop(seed(&foreign_path, ProjectId::from_bytes([238; 16])));
    failure(&a_path, &foreign_path, &[]);
    let b = Repository::open(&b_path).unwrap();
    b.upgrade_merge_dag(MaintenanceLimits::default()).unwrap();
    drop(b);
    failure(&a_path, &b_path, &[]);
    assert_eq!(backup(&a_path), a_bytes);
    let b = Repository::open(&b_path).unwrap();
    assert_eq!(
        b.head("main").unwrap(),
        expected_rows(&b_bytes)
            .get(&ReplicaInventoryKey::Reference("main".into()))
            .map(|bytes| ContentId::from_bytes(bytes.as_slice().try_into().unwrap()))
    );
    drop(b);
}
#[test]
fn protected_native_corruption_is_refused_without_leaking_paths_or_repairing_witness() {
    use redb::{Database, TableDefinition};
    const OBJECTS: TableDefinition<&[u8], &[u8]> = TableDefinition::new("objects");
    let directory = tempfile::tempdir().unwrap();
    let a_path = directory.path().join("a");
    let b_path = directory.path().join("b");
    let project = ProjectId::from_bytes([239; 16]);
    drop(seed(&a_path, project));
    drop(seed(&b_path, project));
    let floor = witness(&a_path);
    {
        let db = Database::open(a_path.join("repository.redb")).unwrap();
        let transaction = db.begin_write().unwrap();
        {
            transaction
                .open_table(OBJECTS)
                .unwrap()
                .insert(
                    Repository::blob_id(b"private common model payload")
                        .as_bytes()
                        .as_slice(),
                    b"wrong native bytes".as_slice(),
                )
                .unwrap();
        }
        transaction.commit().unwrap();
    }
    failure(&a_path, &b_path, &[]);
    assert_eq!(witness(&a_path), floor);
}
#[test]
fn independently_counted_pin_limits_and_observed_complete_work_have_exact_boundaries() {
    let directory = tempfile::tempdir().unwrap();
    let a_path = directory.path().join("a");
    let b_path = directory.path().join("b");
    let project = ProjectId::from_bytes([240; 16]);
    let a = seed(&a_path, project);
    let b = seed(&b_path, project);
    divergent(&a, 3);
    divergent(&b, 4);
    let a_rows = expected_rows(&archive(&a));
    let b_rows = expected_rows(&archive(&b));
    let expected = oracle(project, &a_rows, &b_rows);
    drop(a);
    drop(b);
    let count = a_rows.len().to_string();
    let target_count = b_rows.len().to_string();
    let descriptor_bytes = a_rows
        .keys()
        .map(|key| {
            49 + match key {
                ReplicaInventoryKey::Object(_) => 32,
                ReplicaInventoryKey::Reference(name) => name.len(),
                ReplicaInventoryKey::Transaction(_) | ReplicaInventoryKey::RefEvent(_) => 16,
            }
        })
        .sum::<usize>();
    let descriptors = descriptor_bytes.to_string();
    let (full, _) = success(
        &a_path,
        &b_path,
        &[
            "--source-max-rows",
            &count,
            "--target-max-rows",
            &target_count,
            "--source-max-descriptor-bytes",
            &descriptors,
        ],
    );
    assert_eq!(full["complete"], true);
    assert_rows(&full, &expected);
    failure(
        &a_path,
        &b_path,
        &["--source-max-rows", &(a_rows.len() - 1).to_string()],
    );
    failure(
        &a_path,
        &b_path,
        &[
            "--source-max-descriptor-bytes",
            &(descriptor_bytes - 1).to_string(),
        ],
    );
    let rows = full["work"]["rows"].as_u64().unwrap();
    let bytes = full["work"]["value_bytes"].as_u64().unwrap();
    assert!(rows > 0 && bytes > 0);
    let (exact, _) = success(
        &a_path,
        &b_path,
        &[
            "--pair-max-work-rows",
            &rows.to_string(),
            "--pair-max-work-bytes",
            &bytes.to_string(),
        ],
    );
    assert_eq!(exact["complete"], true);
    assert_rows(&exact, &expected);
    for (flag, cap) in [
        ("--pair-max-work-rows", rows - 1),
        ("--pair-max-work-bytes", bytes - 1),
    ] {
        let (prefix, _) = success(&a_path, &b_path, &[flag, &cap.to_string()]);
        assert_eq!(prefix["complete"], false);
        assert_eq!(prefix["stop_reason"], "comparison_limit");
        let retained = prefix["rows"].as_array().unwrap().len();
        assert_rows(&prefix, &expected[..retained]);
    }
}

fn published(choice: &[u8]) -> (tempfile::TempDir, PathBuf, Repository) {
    use bimv_core::rebase_data::{
        self, OriginalDeltaEntry, RebaseDecision, RebaseMode, RebasePlan, RebaseStepContext,
    };
    use bimv_core::ref_event::{RefGuard, RefOnto, RefState, RefUpdateEvent, RefUpdateRequest};
    use bimv_core::{ContentId, RebaseOperationId};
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
