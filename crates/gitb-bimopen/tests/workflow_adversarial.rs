// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
#![cfg(all(feature = "native", not(target_family = "wasm")))]
//! Cross-layer integrity, conditional publication and retained-history checks.
use gitb_bimopen::{
    AdapterLimits, NativeSnapshot, RecordKey,
    merge::{MergeResolution, ResolutionChoice, plan_three_way},
    repository::{ImportRequest, import_snapshot, load_snapshot},
    workflow::{
        FinalizeIntegration, IntegrationLimits, IntegrationMetadata, IntegrationStatus,
        ResolveIntegration, StartIntegration, finalize_integration, inspect_integration,
        resolve_integration, start_integration,
    },
};
use gitb_core::{
    Change, CommitRequest, ContentId, ElementId, MaintenanceLimits, ProjectId, RecordReadLimits,
    Repository, TransactionId,
};

const STATE: &[u8] = b"gitb/bimopen-integration/v1\0";
const DECISION: &[u8] = b"gitb/bimopen-resolution/v1\0";
const WORKSPACE: &str = "integration/review";

// These two fixtures intentionally exercise typed validation below the native
// guard. Construct the exact old logical profile explicitly, rather than make
// a protected repository acknowledge coherently forged authoritative rows.
fn open_adversarial_legacy_fixture(path: &std::path::Path) -> Repository {
    let database = redb::Database::open(path.join("repository.redb")).unwrap();
    let transaction = database.begin_write().unwrap();
    transaction
        .open_table(redb::TableDefinition::<&str, &[u8]>::new("metadata"))
        .unwrap()
        .remove("storage")
        .unwrap();
    transaction.commit().unwrap();
    drop(database);
    std::fs::remove_dir_all(path.join(".gitb-storage")).unwrap();
    assert_eq!(
        Repository::storage_status(path).unwrap().state,
        "legacy_read_only"
    );
    Repository::open(path).unwrap()
}

fn element(id: u64, value: u8) -> Vec<u8> {
    let mut bytes = vec![1, 0x83, 0xa2, b'i', b'd', 0xcf];
    bytes.extend(id.to_be_bytes());
    bytes.extend([
        0xa7, b'e', b'l', b'e', b'm', b'e', b'n', b't', 0xa4, b'W', b'a', b'l', b'l', 0xa1, b'x',
        value,
    ]);
    bytes
}
fn snapshot(first: u8, header: u8) -> NativeSnapshot {
    NativeSnapshot {
        records: [
            (RecordKey::Meta("format".into()), b"bimopen".to_vec()),
            (
                RecordKey::Meta("version".into()),
                2u32.to_le_bytes().to_vec(),
            ),
            (
                RecordKey::Meta("header".into()),
                vec![0x81, 0xa1, b'x', header],
            ),
            (RecordKey::Element(1), element(1, first)),
            (RecordKey::Element(2), element(2, 1)),
            (RecordKey::Blob(vec![255, 0]), vec![0, 255, 1]),
            (RecordKey::Family(7), vec![0xc1, 255]),
        ]
        .into(),
    }
}
fn import(
    repo: &mut Repository,
    state: &NativeSnapshot,
    branch: &str,
    tx: u8,
    head: Option<ContentId>,
) -> ContentId {
    import_snapshot(
        repo,
        state,
        &ImportRequest {
            branch: branch.into(),
            transaction: TransactionId::from_bytes([tx; 16]),
            expected_head: head,
            message: format!("Native input {tx}"),
        },
        AdapterLimits::default(),
    )
    .unwrap()
    .revision
    .unwrap()
}
struct Fixture {
    dir: tempfile::TempDir,
    repo: Repository,
    start: StartIntegration,
}
impl Fixture {
    fn new(header_conflict: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut repo =
            Repository::create(dir.path().join("repo"), ProjectId::from_bytes([1; 16])).unwrap();
        let base = import(&mut repo, &snapshot(1, 1), "main", 1, None);
        repo.create_branch("alternate", Some(base)).unwrap();
        let ours = import(
            &mut repo,
            &snapshot(2, if header_conflict { 2 } else { 1 }),
            "main",
            2,
            Some(base),
        );
        let theirs = import(
            &mut repo,
            &snapshot(3, if header_conflict { 3 } else { 1 }),
            "alternate",
            3,
            Some(base),
        );
        let start = StartIntegration {
            workspace: WORKSPACE.into(),
            target: "main".into(),
            base,
            ours,
            theirs,
            expected_target_head: ours,
            transaction: TransactionId::from_bytes([10; 16]),
        };
        Self { dir, repo, start }
    }
    fn begin(&mut self) -> ContentId {
        start_integration(&mut self.repo, &self.start, IntegrationLimits::default())
            .unwrap()
            .revision
    }
    fn decide(
        &mut self,
        head: ContentId,
        conflict: ContentId,
        choice: ResolutionChoice,
        tx: u8,
    ) -> ContentId {
        resolve_integration(
            &mut self.repo,
            &ResolveIntegration {
                workspace: WORKSPACE.into(),
                expected_head: head,
                conflict,
                choice,
                transaction: TransactionId::from_bytes([tx; 16]),
            },
            IntegrationLimits::default(),
        )
        .unwrap()
        .revision
    }
    fn final_request(&self, head: ContentId) -> FinalizeIntegration {
        FinalizeIntegration {
            workspace: WORKSPACE.into(),
            expected_head: head,
            transaction: TransactionId::from_bytes([30; 16]),
            allow_unvalidated: true,
            message: "Explicit unvalidated local integration".into(),
        }
    }
}
fn row(repo: &Repository, head: ContentId, prefix: &[u8]) -> (ElementId, Vec<u8>) {
    repo.records(head, RecordReadLimits::default())
        .unwrap()
        .into_iter()
        .find(|(_, value)| value.starts_with(prefix))
        .unwrap()
}

#[test]
fn linear_pair_vectors_remain_exact() {
    for (index, choice) in [ResolutionChoice::Ours, ResolutionChoice::Theirs]
        .into_iter()
        .enumerate()
    {
        let mut f = Fixture::new(false);
        let begun = f.begin();
        let plan = inspect_integration(&f.repo, WORKSPACE, IntegrationLimits::default()).unwrap();
        let mut head = begun;
        for (i, c) in plan.plan.conflicts.iter().enumerate() {
            head = f.decide(head, c.id, choice, 20 + i as u8);
        }
        let input = f.final_request(head);
        let result =
            finalize_integration(&mut f.repo, &input, IntegrationLimits::default()).unwrap();
        let model = f
            .repo
            .bounded_revision_envelope(result.target.revision)
            .unwrap();
        assert_eq!(model.parents(), &[f.start.ours]);
        let mut archive = Vec::new();
        f.repo
            .write_backup(&mut archive, MaintenanceLimits::default())
            .unwrap();
        // Frozen from the original handlers before shared-writer consolidation.
        let expected = [
            (
                "d0f3b80c2947b250f4fec0e43ef5c6b9aa01f472afbed2a69b9dd59a7fbd003c",
                "59cfdf4ec7c9a42b54fbd9931085d8af450fff2d6bcd4f14a2b8613cab18c493",
                "00614ffaa798354050974a489bf24fbfac695891d73475bed85b086f96633896",
            ),
            (
                "34351c7fb4b6bbc3236016aabbd76650043bd994ca527c1ed9ce7bb90cce3cc6",
                "767ea996f8e8a999eae1f5ff20f44acfe8e20dd338b859fa0afcbfa1e41bb3f5",
                "c23193b208693256395a405a3f8c36cb2a29abce641410d086e795c98bf3f2c0",
            ),
        ];
        let actual = (
            result.target.revision.to_string(),
            result.workspace.revision.to_string(),
            ContentId::hash(&archive).to_string(),
        );
        assert_eq!(
            (actual.0.as_str(), actual.1.as_str(), actual.2.as_str()),
            expected[index]
        );
    }
}
fn replace(
    repo: &Repository,
    head: ContentId,
    id: ElementId,
    before: &[u8],
    after: Vec<u8>,
    tx: u8,
) -> ContentId {
    repo.commit(&CommitRequest {
        branch: WORKSPACE.into(),
        transaction: TransactionId::from_bytes([tx; 16]),
        expected_head: Some(head),
        changes: vec![Change {
            element: id,
            expected: Some(Repository::blob_id(before)),
            value: Some(after),
        }],
        message: "Alter workflow fixture".into(),
    })
    .unwrap()
    .revision
}
fn mutate_metadata(
    repo: &Repository,
    head: ContentId,
    mutate: impl FnOnce(&mut IntegrationMetadata),
) -> ContentId {
    let (id, before) = row(repo, head, STATE);
    let mut metadata: IntegrationMetadata = serde_json::from_slice(&before[STATE.len()..]).unwrap();
    mutate(&mut metadata);
    let mut after = STATE.to_vec();
    after.extend(serde_json::to_vec(&metadata).unwrap());
    replace(repo, head, id, &before, after, 90)
}

#[test]
fn exact_retries_survive_later_heads_and_finalization_stays_explicitly_unvalidated() {
    let mut f = Fixture::new(false);
    let start_head = f.begin();
    let inspection = inspect_integration(&f.repo, WORKSPACE, IntegrationLimits::default()).unwrap();
    assert!(!inspection.semantically_validated);
    assert_eq!(inspection.unresolved, 1);
    let conflict = inspection.plan.conflicts[0].id;
    let resolution = ResolveIntegration {
        workspace: WORKSPACE.into(),
        expected_head: start_head,
        conflict,
        choice: ResolutionChoice::Theirs,
        transaction: TransactionId::from_bytes([11; 16]),
    };
    let resolved =
        resolve_integration(&mut f.repo, &resolution, IntegrationLimits::default()).unwrap();
    let mut request = f.final_request(resolved.revision);
    request.allow_unvalidated = false;
    assert!(finalize_integration(&mut f.repo, &request, IntegrationLimits::default()).is_err());
    assert_eq!(f.repo.head("main").unwrap(), Some(f.start.ours));
    request.allow_unvalidated = true;
    let finalized =
        finalize_integration(&mut f.repo, &request, IntegrationLimits::default()).unwrap();
    assert!(!finalized.semantically_validated);
    assert_eq!(
        load_snapshot(&f.repo, finalized.target.revision, AdapterLimits::default()).unwrap(),
        snapshot(3, 1)
    );
    assert_eq!(
        start_integration(&mut f.repo, &f.start, IntegrationLimits::default())
            .unwrap()
            .revision,
        start_head
    );
    assert!(
        resolve_integration(&mut f.repo, &resolution, IntegrationLimits::default())
            .unwrap()
            .replayed
    );
    let replay = finalize_integration(&mut f.repo, &request, IntegrationLimits::default()).unwrap();
    assert!(replay.target.replayed && replay.workspace.replayed);
    assert_eq!(replay.target.revision, finalized.target.revision);
    request.message.push('!');
    assert!(finalize_integration(&mut f.repo, &request, IntegrationLimits::default()).is_err());
    let inspected = inspect_integration(&f.repo, WORKSPACE, IntegrationLimits::default()).unwrap();
    assert!(matches!(
        inspected.metadata.status,
        IntegrationStatus::Finalized(_)
    ));
    assert_eq!(
        f.repo.revision(finalized.target.revision).unwrap().parent,
        Some(f.start.ours)
    );
    assert_eq!(
        f.repo
            .revision(finalized.workspace.revision)
            .unwrap()
            .parent,
        Some(resolved.revision)
    );
}

#[test]
fn stale_workspace_aborts_target_publication_even_after_target_request_is_staged() {
    let mut f = Fixture::new(false);
    let start = f.begin();
    let conflict = inspect_integration(&f.repo, WORKSPACE, IntegrationLimits::default())
        .unwrap()
        .plan
        .conflicts[0]
        .id;
    let selected = f.decide(start, conflict, ResolutionChoice::Theirs, 11);
    let newer = f.decide(selected, conflict, ResolutionChoice::Ours, 12);
    let request = f.final_request(selected);
    assert!(finalize_integration(&mut f.repo, &request, IntegrationLimits::default()).is_err());
    assert_eq!(f.repo.head("main").unwrap(), Some(f.start.ours));
    assert_eq!(f.repo.head(WORKSPACE).unwrap(), Some(newer));
    f.repo.verify(MaintenanceLimits::default()).unwrap();
}

#[test]
fn advancing_target_refuses_finalization_without_changing_workspace() {
    let mut f = Fixture::new(false);
    let start = f.begin();
    let conflict = inspect_integration(&f.repo, WORKSPACE, IntegrationLimits::default())
        .unwrap()
        .plan
        .conflicts[0]
        .id;
    let resolved = f.decide(start, conflict, ResolutionChoice::Theirs, 11);
    let mut newer = snapshot(2, 1);
    newer.records.insert(RecordKey::Element(2), element(2, 9));
    let original = f.start.ours;
    let advanced = import(&mut f.repo, &newer, "main", 40, Some(original));
    let request = f.final_request(resolved);
    assert!(finalize_integration(&mut f.repo, &request, IntegrationLimits::default()).is_err());
    assert_eq!(f.repo.head("main").unwrap(), Some(advanced));
    assert_eq!(f.repo.head(WORKSPACE).unwrap(), Some(resolved));
}

#[test]
fn invalid_candidate_choice_remains_editable_and_can_be_repaired() {
    let mut f = Fixture::new(true);
    let mut head = f.begin();
    let conflicts = inspect_integration(&f.repo, WORKSPACE, IntegrationLimits::default())
        .unwrap()
        .plan
        .conflicts;
    let mut header = None;
    for (index, conflict) in conflicts.iter().enumerate() {
        let is_header = matches!(&conflict.key,gitb_bimopen::merge::MergeKey::Record(RecordKey::Meta(name)) if name=="header");
        if is_header {
            header = Some(conflict.id);
        }
        head = f.decide(
            head,
            conflict.id,
            if is_header {
                ResolutionChoice::Delete
            } else {
                ResolutionChoice::Theirs
            },
            11 + index as u8,
        );
    }
    let inspection = inspect_integration(&f.repo, WORKSPACE, IntegrationLimits::default()).unwrap();
    assert_eq!(inspection.unresolved, 0);
    assert!(!inspection.candidate_available);
    assert!(inspection.candidate_error.is_some());
    let request = f.final_request(head);
    assert!(finalize_integration(&mut f.repo, &request, IntegrationLimits::default()).is_err());
    assert_eq!(f.repo.head("main").unwrap(), Some(f.start.ours));
    let repaired = f.decide(head, header.unwrap(), ResolutionChoice::Ours, 20);
    assert!(
        inspect_integration(&f.repo, WORKSPACE, IntegrationLimits::default())
            .unwrap()
            .candidate_available
    );
    let request = f.final_request(repaired);
    finalize_integration(&mut f.repo, &request, IntegrationLimits::default()).unwrap();
}

#[test]
fn same_target_nonancestor_unknown_conflicts_and_limits_never_publish_partial_work() {
    for mode in 0..4 {
        let mut f = Fixture::new(false);
        let mut request = f.start.clone();
        let mut limits = IntegrationLimits::default();
        match mode {
            0 => request.workspace = "main".into(),
            1 => request.base = f.start.ours,
            2 => limits.max_ancestry = 1,
            _ => limits.max_workspace_bytes = 1,
        }
        assert!(start_integration(&mut f.repo, &request, limits).is_err());
        assert_eq!(f.repo.head("main").unwrap(), Some(f.start.ours));
        assert!(f.repo.head(WORKSPACE).is_err());
    }
    let mut f = Fixture::new(false);
    let head = f.begin();
    let request = ResolveIntegration {
        workspace: WORKSPACE.into(),
        expected_head: head,
        conflict: ContentId::from_bytes([99; 32]),
        choice: ResolutionChoice::Ours,
        transaction: TransactionId::from_bytes([11; 16]),
    };
    assert!(resolve_integration(&mut f.repo, &request, IntegrationLimits::default()).is_err());
    let conflict = inspect_integration(&f.repo, WORKSPACE, IntegrationLimits::default())
        .unwrap()
        .plan
        .conflicts[0]
        .id;
    let request = ResolveIntegration {
        conflict,
        ..request
    };
    assert!(
        resolve_integration(
            &mut f.repo,
            &request,
            IntegrationLimits {
                max_workspace_records: 1,
                ..IntegrationLimits::default()
            }
        )
        .is_err()
    );
    assert_eq!(f.repo.head(WORKSPACE).unwrap(), Some(head));
}

#[test]
fn altered_metadata_unknown_fields_and_foreign_rows_fail_typed_inspection() {
    for mode in 0..7 {
        let mut f = Fixture::new(false);
        let head = f.begin();
        match mode {
            0 => {
                mutate_metadata(&f.repo, head, |m| {
                    m.project = ProjectId::from_bytes([9; 16])
                });
            }
            1 => {
                mutate_metadata(&f.repo, head, |m| m.plan = ContentId::from_bytes([9; 32]));
            }
            2 => {
                mutate_metadata(&f.repo, head, |m| m.workspace = "different".into());
            }
            3 => {
                mutate_metadata(&f.repo, head, |m| m.target = WORKSPACE.into());
            }
            4 => {
                mutate_metadata(&f.repo, head, |m| m.profile = 2);
            }
            5 => {
                let (id, before) = row(&f.repo, head, STATE);
                let mut value: serde_json::Value =
                    serde_json::from_slice(&before[STATE.len()..]).unwrap();
                value["unknown"] = true.into();
                let mut after = STATE.to_vec();
                after.extend(serde_json::to_vec(&value).unwrap());
                replace(&f.repo, head, id, &before, after, 90);
            }
            _ => {
                f.repo
                    .commit(&CommitRequest {
                        branch: WORKSPACE.into(),
                        transaction: TransactionId::from_bytes([90; 16]),
                        expected_head: Some(head),
                        changes: vec![Change {
                            element: ElementId::from_bytes([222; 16]),
                            expected: None,
                            value: Some(b"foreign".to_vec()),
                        }],
                        message: "Unknown row".into(),
                    })
                    .unwrap();
            }
        }
        assert!(
            inspect_integration(&f.repo, WORKSPACE, IntegrationLimits::default()).is_err(),
            "tamper mode {mode}"
        );
        assert_eq!(f.repo.head("main").unwrap(), Some(f.start.ours));
    }
}

#[test]
fn altered_decision_plan_key_and_nested_unknown_fields_fail_typed_inspection() {
    for mode in 0..3 {
        let mut f = Fixture::new(false);
        let start = f.begin();
        let conflict = inspect_integration(&f.repo, WORKSPACE, IntegrationLimits::default())
            .unwrap()
            .plan
            .conflicts[0]
            .id;
        let head = f.decide(start, conflict, ResolutionChoice::Ours, 11);
        let (id, before) = row(&f.repo, head, DECISION);
        let mut value: serde_json::Value =
            serde_json::from_slice(&before[DECISION.len()..]).unwrap();
        match mode {
            0 => value["plan"] = ContentId::from_bytes([99; 32]).to_string().into(),
            1 => {
                value["resolution"]["conflict"] = ContentId::from_bytes([98; 32]).to_string().into()
            }
            _ => value["resolution"]["unknown"] = true.into(),
        }
        let mut after = DECISION.to_vec();
        after.extend(serde_json::to_vec(&value).unwrap());
        replace(&f.repo, head, id, &before, after, 90);
        assert!(
            inspect_integration(&f.repo, WORKSPACE, IntegrationLimits::default()).is_err(),
            "decision mode {mode}"
        );
    }
}

#[test]
fn rewritten_active_source_context_is_rejected_even_with_a_recomputed_valid_plan() {
    for recompute in [false, true] {
        let mut f = Fixture::new(false);
        let head = f.begin();
        let plan = plan_three_way(
            &snapshot(1, 1),
            &snapshot(2, 1),
            &snapshot(2, 1),
            AdapterLimits::default(),
        )
        .unwrap()
        .id;
        mutate_metadata(&f.repo, head, |metadata| {
            if recompute {
                metadata.theirs = metadata.ours;
                metadata.plan = plan;
            } else {
                metadata.target = "alternate".into();
            }
        });
        assert!(inspect_integration(&f.repo, WORKSPACE, IntegrationLimits::default()).is_err());
        assert_eq!(f.repo.head("main").unwrap(), Some(f.start.ours));
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct DecisionRecord {
    profile: u16,
    plan: ContentId,
    resolution: MergeResolution,
}

#[test]
fn decision_rewrite_requires_its_exact_transition_message_and_one_record_change() {
    for two_changes in [false, true] {
        let mut f = Fixture::new(true);
        let mut head = f.begin();
        let conflicts = inspect_integration(&f.repo, WORKSPACE, IntegrationLimits::default())
            .unwrap()
            .plan
            .conflicts;
        for (index, conflict) in conflicts.iter().enumerate() {
            head = f.decide(head, conflict.id, ResolutionChoice::Ours, 11 + index as u8);
        }
        let legitimate_message = f.repo.revision(head).unwrap().message;
        let mut changes = Vec::new();
        for (id, before) in f.repo.records(head, RecordReadLimits::default()).unwrap() {
            if before.starts_with(DECISION) {
                let mut decision: DecisionRecord =
                    serde_json::from_slice(&before[DECISION.len()..]).unwrap();
                decision.resolution.choice = ResolutionChoice::Theirs;
                let mut after = DECISION.to_vec();
                after.extend(serde_json::to_vec(&decision).unwrap());
                changes.push(Change {
                    element: id,
                    expected: Some(Repository::blob_id(&before)),
                    value: Some(after),
                });
            }
        }
        assert_eq!(changes.len(), 2);
        if !two_changes {
            changes.truncate(1);
        }
        f.repo
            .commit(&CommitRequest {
                branch: WORKSPACE.into(),
                transaction: TransactionId::from_bytes([90; 16]),
                expected_head: Some(head),
                changes,
                message: if two_changes {
                    legitimate_message
                } else {
                    "Unrecognized decision transition".into()
                },
            })
            .unwrap();
        assert!(inspect_integration(&f.repo, WORKSPACE, IntegrationLimits::default()).is_err());
        assert_eq!(f.repo.head("main").unwrap(), Some(f.start.ours));
    }
}

#[test]
fn complete_backup_restores_workspace_sources_decisions_and_atomic_completion() {
    let mut f = Fixture::new(false);
    let start = f.begin();
    let conflict = inspect_integration(&f.repo, WORKSPACE, IntegrationLimits::default())
        .unwrap()
        .plan
        .conflicts[0]
        .id;
    let resolved = f.decide(start, conflict, ResolutionChoice::Theirs, 11);
    let request = f.final_request(resolved);
    let result = finalize_integration(&mut f.repo, &request, IntegrationLimits::default()).unwrap();
    let expected = inspect_integration(&f.repo, WORKSPACE, IntegrationLimits::default()).unwrap();
    let archive = f.dir.path().join("all-history.backup");
    f.repo
        .export_backup(&archive, MaintenanceLimits::default())
        .unwrap();
    let original = f.dir.path().join("repo");
    let destination = f.dir.path().join("independent");
    drop(f.repo);
    std::fs::remove_dir_all(original).unwrap();
    Repository::restore_backup(&archive, &destination, None, MaintenanceLimits::default()).unwrap();
    let mut repo = Repository::open(destination).unwrap();
    let restored = inspect_integration(&repo, WORKSPACE, IntegrationLimits::default()).unwrap();
    assert_eq!(restored.metadata, expected.metadata);
    assert_eq!(restored.resolutions, expected.resolutions);
    for revision in [
        f.start.base,
        f.start.ours,
        f.start.theirs,
        result.target.revision,
    ] {
        load_snapshot(&repo, revision, AdapterLimits::default()).unwrap();
    }
    let replay = finalize_integration(&mut repo, &request, IntegrationLimits::default()).unwrap();
    assert!(replay.target.replayed && replay.workspace.replayed);
    assert_eq!(replay.target.revision, result.target.revision);
    let reexport = f.dir.path().join("again.backup");
    repo.export_backup(&reexport, MaintenanceLimits::default())
        .unwrap();
    assert_eq!(
        std::fs::read(archive).unwrap(),
        std::fs::read(reexport).unwrap()
    );
}

#[test]
fn missing_workflow_only_source_closure_is_not_proved_by_generic_backup_verification() {
    let mut f = Fixture::new(false);
    f.begin();
    let source = f.start.theirs;
    let path = f.dir.path().join("repo");
    drop(f.repo);
    let db = redb::Database::open(path.join("repository.redb")).unwrap();
    let tx = db.begin_write().unwrap();
    tx.open_table(redb::TableDefinition::<&str, &[u8]>::new("branches"))
        .unwrap()
        .remove("alternate")
        .unwrap();
    tx.open_table(redb::TableDefinition::<&[u8], &[u8]>::new("transactions"))
        .unwrap()
        .remove(TransactionId::from_bytes([3; 16]).as_bytes().as_slice())
        .unwrap();
    tx.open_table(redb::TableDefinition::<&[u8], &[u8]>::new("objects"))
        .unwrap()
        .remove(source.as_bytes().as_slice())
        .unwrap();
    tx.commit().unwrap();
    drop(db);
    let repo = open_adversarial_legacy_fixture(&path);
    repo.verify(MaintenanceLimits::default()).unwrap();
    assert!(matches!(
        inspect_integration(&repo, WORKSPACE, IntegrationLimits::default()),
        Err(gitb_bimopen::Error::Core(gitb_core::Error::Missing(id))) if id == source
    ));
}

#[test]
fn next_workspace_revision_cannot_exceed_its_auditable_history_budget() {
    let mut f = Fixture::new(false);
    let start = f.begin();
    let conflict = inspect_integration(&f.repo, WORKSPACE, IntegrationLimits::default())
        .unwrap()
        .plan
        .conflicts[0]
        .id;
    let resolved = f.decide(start, conflict, ResolutionChoice::Theirs, 11);
    let limits = IntegrationLimits {
        max_ancestry: 2,
        ..IntegrationLimits::default()
    };
    inspect_integration(&f.repo, WORKSPACE, limits).unwrap();
    let resolution = ResolveIntegration {
        workspace: WORKSPACE.into(),
        expected_head: resolved,
        conflict,
        choice: ResolutionChoice::Ours,
        transaction: TransactionId::from_bytes([12; 16]),
    };
    assert!(resolve_integration(&mut f.repo, &resolution, limits).is_err());
    let request = f.final_request(resolved);
    assert!(finalize_integration(&mut f.repo, &request, limits).is_err());
    assert_eq!(f.repo.head(WORKSPACE).unwrap(), Some(resolved));
    assert_eq!(f.repo.head("main").unwrap(), Some(f.start.ours));
}

#[test]
fn enlarged_completion_metadata_quota_aborts_both_staged_publications() {
    let mut f = Fixture::new(false);
    let start = f.begin();
    let conflict = inspect_integration(&f.repo, WORKSPACE, IntegrationLimits::default())
        .unwrap()
        .plan
        .conflicts[0]
        .id;
    let resolved = f.decide(start, conflict, ResolutionChoice::Theirs, 11);
    let bytes = f
        .repo
        .records(resolved, RecordReadLimits::default())
        .unwrap()
        .iter()
        .map(|(_, value)| value.len())
        .sum();
    let limits = IntegrationLimits {
        max_workspace_bytes: bytes,
        ..IntegrationLimits::default()
    };
    assert!(
        inspect_integration(&f.repo, WORKSPACE, limits)
            .unwrap()
            .candidate_available
    );
    let request = f.final_request(resolved);
    assert!(finalize_integration(&mut f.repo, &request, limits).is_err());
    assert_eq!(f.repo.head("main").unwrap(), Some(f.start.ours));
    assert_eq!(f.repo.head(WORKSPACE).unwrap(), Some(resolved));
    f.repo.verify(MaintenanceLimits::default()).unwrap();
}

#[test]
fn finalized_result_links_cannot_be_rewritten_as_another_valid_native_revision() {
    let mut f = Fixture::new(false);
    let start = f.begin();
    let conflict = inspect_integration(&f.repo, WORKSPACE, IntegrationLimits::default())
        .unwrap()
        .plan
        .conflicts[0]
        .id;
    let resolved = f.decide(start, conflict, ResolutionChoice::Theirs, 11);
    let request = f.final_request(resolved);
    let receipt =
        finalize_integration(&mut f.repo, &request, IntegrationLimits::default()).unwrap();
    let ours = f.start.ours;
    mutate_metadata(&f.repo, receipt.workspace.revision, |metadata| {
        let IntegrationStatus::Finalized(details) = &mut metadata.status else {
            panic!("finalized fixture")
        };
        details.result = ours;
    });
    assert!(inspect_integration(&f.repo, WORKSPACE, IntegrationLimits::default()).is_err());
    assert_eq!(f.repo.head("main").unwrap(), Some(receipt.target.revision));
}

#[test]
fn exact_start_retry_rejects_a_hash_valid_receipt_with_a_forged_result_root() {
    use redb::ReadableTable;
    let mut f = Fixture::new(false);
    let start = f.begin();
    let (state, value) = row(&f.repo, start, STATE);
    let revision = f.repo.revision(start).unwrap();
    assert_eq!(revision.parent, None);
    assert!(revision.root.is_some());
    let exact = CommitRequest {
        branch: WORKSPACE.into(),
        transaction: f.start.transaction,
        expected_head: None,
        changes: vec![Change {
            element: state,
            expected: None,
            value: Some(value),
        }],
        message: revision.message,
    };
    let path = f.dir.path().join("repo");
    drop(f.repo);
    let db = redb::Database::open(path.join("repository.redb")).unwrap();
    let tx = db.begin_write().unwrap();
    let objects = redb::TableDefinition::<&[u8], &[u8]>::new("objects");
    let transactions = redb::TableDefinition::<&[u8], &[u8]>::new("transactions");
    let mut bytes = tx
        .open_table(objects)
        .unwrap()
        .get(start.as_bytes().as_slice())
        .unwrap()
        .unwrap()
        .value()
        .to_vec();
    // Profile 1: four-byte header, project16, transaction16, absent parent,
    // then optional root. Replace Some(root32) by None without changing any
    // request/context field. This is a coherently rehashed adversarial record.
    assert_eq!(bytes[36], 0);
    assert_eq!(bytes[37], 1);
    bytes[37] = 0;
    bytes.drain(38..70);
    let forged = ContentId::hash(&bytes);
    tx.open_table(objects)
        .unwrap()
        .insert(forged.as_bytes().as_slice(), bytes.as_slice())
        .unwrap();
    let mut receipt = tx
        .open_table(transactions)
        .unwrap()
        .get(f.start.transaction.as_bytes().as_slice())
        .unwrap()
        .unwrap()
        .value()
        .to_vec();
    assert_eq!(receipt.len(), 64);
    receipt[32..].copy_from_slice(forged.as_bytes());
    tx.open_table(transactions)
        .unwrap()
        .insert(
            f.start.transaction.as_bytes().as_slice(),
            receipt.as_slice(),
        )
        .unwrap();
    tx.commit().unwrap();
    drop(db);
    let mut repo = open_adversarial_legacy_fixture(&path);
    // Exact receipt context alone is insufficient: the transition's actual
    // immutable result must contain the retained typed start state as well.
    let retained = repo.retained_draft_receipt(&exact).unwrap().unwrap();
    assert_eq!(retained.revision, forged);
    assert!(retained.replayed);
    assert!(matches!(
        start_integration(&mut repo, &f.start, IntegrationLimits::default()),
        Err(gitb_bimopen::Error::Core(gitb_core::Error::Integrity(_)))
    ));
    assert_eq!(repo.head("main").unwrap(), Some(f.start.ours));
    assert_eq!(repo.head(WORKSPACE).unwrap(), Some(start));
}
