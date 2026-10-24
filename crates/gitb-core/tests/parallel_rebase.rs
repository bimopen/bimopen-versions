// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
#![cfg(all(feature = "native-store", not(target_family = "wasm")))]
use gitb_core::{
    Change, CommitRequest, ContentId, CpuExecution, ElementId, Error, MaintenanceLimits, ProjectId,
    RebaseOperationId, Repository, TransactionId,
    rebase_data::{self, RebaseDecision, RebaseMode, RebasePhase, RebasePlan},
    ref_event::RefOnto,
};
use std::fs;
fn tx(n: u8) -> TransactionId {
    TransactionId::from_bytes([n; 16])
}
fn key(n: u128) -> ElementId {
    ElementId::from_bytes(n.to_be_bytes())
}
fn request(
    branch: &str,
    n: u8,
    parent: Option<ContentId>,
    element: ElementId,
    old: Option<&[u8]>,
    value: Option<&[u8]>,
) -> CommitRequest {
    CommitRequest {
        branch: branch.into(),
        transaction: tx(n),
        expected_head: parent,
        changes: vec![Change {
            element,
            expected: old.map(Repository::blob_id),
            value: value.map(<[u8]>::to_vec),
        }],
        message: "Controlled rebase native fixture".into(),
    }
}
fn base(empty: bool) -> (tempfile::TempDir, Repository, RebasePlan) {
    let dir = tempfile::tempdir().unwrap();
    let repo =
        Repository::create(dir.path().join("repo"), ProjectId::from_bytes([87; 16])).unwrap();
    let boundary = repo
        .commit(&request(
            "main",
            1,
            None,
            key(1),
            None,
            if empty { None } else { Some(b"base") },
        ))
        .unwrap()
        .revision;
    let original = repo
        .commit(&request(
            "main",
            2,
            Some(boundary),
            key(1),
            if empty { None } else { Some(b"base") },
            Some(b"original"),
        ))
        .unwrap()
        .revision;
    repo.create_branch("upstream", Some(boundary)).unwrap();
    let onto = if empty {
        boundary
    } else {
        repo.commit(&request(
            "upstream",
            3,
            Some(boundary),
            key(1),
            Some(b"base"),
            Some(b"upstream"),
        ))
        .unwrap()
        .revision
    };
    repo.upgrade_merge_dag(MaintenanceLimits::default())
        .unwrap();
    repo.upgrade_ref_events(MaintenanceLimits::default())
        .unwrap();
    let project = repo.project();
    let operation = RebaseOperationId::from_bytes([88; 16]);
    let sources = vec![original];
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
            branch: "upstream".into(),
            revision: onto,
        },
        candidate: "candidate".into(),
        archive: "archive".into(),
        workspace: "workspace".into(),
        selected_range_commitment: rebase_data::range_commitment(
            project, operation, boundary, &sources,
        )
        .unwrap(),
        sources,
    };
    (dir, repo, plan)
}
#[test]
fn parallel_applied_metadata_is_budgeted_and_retry_preserves_identical_history() {
    let mut canonical = None;
    for parallel in [false, true] {
        let (_dir, mut repo, plan) = base(true);
        if parallel {
            repo.set_cpu_execution(CpuExecution::bounded(4).unwrap().with_min_parallel_bytes(0));
        }
        let genesis = {
            let prepared = repo
                .prepare_rebase_start(&plan, MaintenanceLimits::default())
                .unwrap();
            repo.start_rebase(&prepared, tx(10)).unwrap().revision
        };
        let chosen = {
            let prepared = repo
                .prepare_rebase_workspace(genesis, genesis, MaintenanceLimits::default())
                .unwrap();
            let decision = RebaseDecision {
                context: prepared
                    .step_context(ContentId::hash(b"Parallel guarded replay equivalence"))
                    .unwrap(),
                decision_profile: 1,
                payload: b"resolved".to_vec(),
            };
            repo.record_rebase_decision(&prepared, &decision, tx(11))
                .unwrap()
                .revision
        };
        let mut model = request(
            "candidate",
            20,
            Some(plan.boundary),
            key(1),
            None,
            Some(b"bulk"),
        );
        model.changes = (1..=1500)
            .map(|n| Change {
                element: key(n),
                expected: None,
                value: Some(b"bulk".to_vec()),
            })
            .collect();
        if parallel {
            let mut limits = MaintenanceLimits::default();
            limits.rebase_audit.max_scratch_bytes = 1200 << 10;
            let prepared = repo
                .prepare_rebase_workspace(genesis, chosen, limits)
                .unwrap();
            let mut before = Vec::new();
            repo.write_backup(&mut before, MaintenanceLimits::default())
                .unwrap();
            let floor = fs::read(_dir.path().join("repo/.gitb-storage/witness.json")).unwrap();
            assert!(matches!(
                repo.apply_rebase_step(&prepared, &model, tx(21)),
                Err(Error::Limit(_))
            ));
            let mut after = Vec::new();
            repo.write_backup(&mut after, MaintenanceLimits::default())
                .unwrap();
            assert_eq!(after, before);
            assert_eq!(
                fs::read(_dir.path().join("repo/.gitb-storage/witness.json")).unwrap(),
                floor
            );
        }
        let mut success_limits = MaintenanceLimits::default();
        if !parallel {
            // The same cap succeeds serially: refusal above is the added CPU
            // metadata reservation, not the unchanged model staging buffers.
            success_limits.rebase_audit.max_scratch_bytes = 1200 << 10;
        }
        let prepared = repo
            .prepare_rebase_workspace(genesis, chosen, success_limits)
            .unwrap();
        let (applied, completed) = repo.apply_rebase_step(&prepared, &model, tx(21)).unwrap();
        assert!(!applied.replayed && !completed.replayed);
        if parallel {
            assert_eq!(applied.stats.cpu_hashing.parallel_values, 1500);
            assert_eq!(applied.stats.cpu_hashing.max_workers, 4);
        } else {
            assert_eq!(applied.stats.cpu_hashing.batches, 0);
        }
        for n in 1..=1500 {
            assert_eq!(
                repo.value_bounded(applied.revision, key(n), 4).unwrap(),
                Some(b"bulk".to_vec())
            );
        }
        let ready = repo
            .prepare_rebase_workspace(genesis, completed.revision, MaintenanceLimits::default())
            .unwrap();
        assert_eq!(ready.state().phase, RebasePhase::Ready);
        let mut backup = Vec::new();
        repo.write_backup(&mut backup, MaintenanceLimits::default())
            .unwrap();
        let identity = (applied.revision, completed.revision, backup);
        assert_eq!(*canonical.get_or_insert(identity.clone()), identity);
        // Historical acknowledgment performs an additional complete retained
        // audit; its allowance is distinct from the smaller fresh-write cap.
        let retry_prepared = repo
            .prepare_rebase_workspace(genesis, chosen, MaintenanceLimits::default())
            .unwrap();
        let (a, b) = repo
            .apply_rebase_step(&retry_prepared, &model, tx(21))
            .unwrap();
        assert!(a.replayed && b.replayed);
        assert_eq!(
            (a.revision, b.revision),
            (applied.revision, completed.revision)
        );
        assert_eq!(a.stats.cpu_hashing.batches, 0);
        assert_eq!(b.stats.cpu_hashing.batches, 0);
    }
}
