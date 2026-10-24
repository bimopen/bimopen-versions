// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
#![cfg(all(feature = "native-store", not(target_family = "wasm")))]
use gitb_core::{
    Change, CommitRequest, ContentId, ElementId, Error, Limits, MaintenanceLimits, ProjectId,
    RebaseOperationId, Repository, TransactionId,
    rebase_data::{self, RebaseDecision, RebaseMode, RebasePhase, RebasePlan},
    rebase_request,
    ref_event::RefOnto,
};
use std::{fs, path::PathBuf};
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
struct Fixture {
    repo: Repository,
    path: PathBuf,
    plan: RebasePlan,
    genesis: ContentId,
    dir: tempfile::TempDir,
}
impl Fixture {
    fn new() -> Self {
        let (dir, repo, plan) = base(false);
        let path = dir.path().join("repo");
        let prepared = repo
            .prepare_rebase_start(&plan, MaintenanceLimits::default())
            .unwrap();
        let genesis = repo.start_rebase(&prepared, tx(10)).unwrap().revision;
        Self {
            repo,
            path,
            plan,
            genesis,
            dir,
        }
    }
    fn snapshot(&self) -> (Vec<u8>, Vec<u8>) {
        let mut bytes = Vec::new();
        self.repo
            .write_backup(&mut bytes, MaintenanceLimits::default())
            .unwrap();
        (
            bytes,
            fs::read(self.path.join(".gitb-storage/witness.json")).unwrap(),
        )
    }
    fn decision(&self) -> ContentId {
        let prepared = self
            .repo
            .prepare_rebase_workspace(self.genesis, self.genesis, MaintenanceLimits::default())
            .unwrap();
        let decision = RebaseDecision {
            context: prepared
                .step_context(ContentId::hash(b"Explicit generic cancellation fixture"))
                .unwrap(),
            decision_profile: 1,
            payload: b"retain the resolution while cancelling".to_vec(),
        };
        self.repo
            .record_rebase_decision(&prepared, &decision, tx(11))
            .unwrap()
            .revision
    }
    fn advance(&self, name: &str, transaction: u8, parent: ContentId) -> ContentId {
        self.repo
            .commit(&request(
                name,
                transaction,
                Some(parent),
                key(999),
                None,
                Some(b"independent work"),
            ))
            .unwrap()
            .revision
    }
}

#[test]
fn active_cancellation_preserves_all_independently_advanced_model_references() {
    let f = Fixture::new();
    let prepared = f
        .repo
        .prepare_rebase_workspace(f.genesis, f.genesis, MaintenanceLimits::default())
        .unwrap();
    let source = f.advance("main", 20, f.plan.original_tip);
    let candidate = f.advance("candidate", 21, f.plan.onto_revision());
    let archive = f.advance("archive", 22, f.plan.original_tip);
    let onto = f.advance("upstream", 23, f.plan.onto_revision());
    let receipt = f.repo.cancel_rebase(&prepared, tx(30)).unwrap();
    assert!(!receipt.replayed);
    for (name, head) in [
        ("main", source),
        ("candidate", candidate),
        ("archive", archive),
        ("upstream", onto),
    ] {
        assert_eq!(f.repo.head(name).unwrap(), Some(head));
        assert_eq!(
            f.repo.value_bounded(head, key(999), 64).unwrap(),
            Some(b"independent work".to_vec())
        );
    }
    let cancelled = f
        .repo
        .prepare_rebase_workspace(f.genesis, receipt.revision, MaintenanceLimits::default())
        .unwrap();
    assert_eq!(
        cancelled.state().phase,
        RebasePhase::Cancelled { reason: 0 }
    );
    assert_eq!(cancelled.state().next_index, 0);
    assert_eq!(cancelled.state().mapped_tip, f.plan.onto_revision());
    assert!(
        cancelled
            .step_context(ContentId::hash(b"terminal"))
            .is_err()
    );
    assert!(f.repo.cancel_rebase(&cancelled, tx(31)).is_err());
    f.repo.verify(MaintenanceLimits::default()).unwrap();
}

#[test]
fn ready_cancellation_retains_applied_mapping_and_original_decision() {
    let f = Fixture::new();
    let chosen = f.decision();
    let prepared = f
        .repo
        .prepare_rebase_workspace(f.genesis, chosen, MaintenanceLimits::default())
        .unwrap();
    let model = request(
        "candidate",
        20,
        Some(f.plan.onto_revision()),
        key(1),
        Some(b"upstream"),
        Some(b"resolved"),
    );
    let (applied, completed) = f.repo.apply_rebase_step(&prepared, &model, tx(21)).unwrap();
    let ready = f
        .repo
        .prepare_rebase_workspace(f.genesis, completed.revision, MaintenanceLimits::default())
        .unwrap();
    assert_eq!(ready.state().phase, RebasePhase::Ready);
    let receipt = f.repo.cancel_rebase(&ready, tx(30)).unwrap();
    let cancelled = f
        .repo
        .prepare_rebase_workspace(f.genesis, receipt.revision, MaintenanceLimits::default())
        .unwrap();
    assert_eq!(
        cancelled.state().phase,
        RebasePhase::Cancelled { reason: 0 }
    );
    assert_eq!(cancelled.state().mapped_tip, applied.revision);
    assert_eq!(
        cancelled.state().mapping_digest,
        ready.state().mapping_digest
    );
    assert_eq!(cancelled.state().next_index, 1);
    assert_eq!(f.repo.head("main").unwrap(), Some(f.plan.original_tip));
    assert_eq!(f.repo.head("candidate").unwrap(), Some(applied.revision));
    for element in [
        rebase_data::plan_key(),
        rebase_data::decision_key(0).unwrap(),
        rebase_data::mapping_key(0).unwrap(),
    ] {
        assert_eq!(
            f.repo
                .value_bounded(receipt.revision, element, 4096)
                .unwrap(),
            f.repo
                .value_bounded(completed.revision, element, 4096)
                .unwrap()
        );
    }
    assert_eq!(
        f.repo.value_bounded(applied.revision, key(1), 64).unwrap(),
        Some(b"resolved".to_vec())
    );
    f.repo.verify(MaintenanceLimits::default()).unwrap();
}

#[test]
fn exact_cancellation_retry_preserves_later_workspace_and_model_heads() {
    let f = Fixture::new();
    let chosen = f.decision();
    let prepared = f
        .repo
        .prepare_rebase_workspace(f.genesis, chosen, MaintenanceLimits::default())
        .unwrap();
    let receipt = f.repo.cancel_rebase(&prepared, tx(30)).unwrap();
    let later_workspace = f.advance("workspace", 31, receipt.revision);
    let later_source = f.advance("main", 32, f.plan.original_tip);
    let before = f.snapshot();
    let retry = f.repo.cancel_rebase(&prepared, tx(30)).unwrap();
    assert!(retry.replayed);
    assert_eq!(retry.revision, receipt.revision);
    assert_eq!(f.repo.head("workspace").unwrap(), Some(later_workspace));
    assert_eq!(f.repo.head("main").unwrap(), Some(later_source));
    assert_eq!(f.snapshot(), before);
    assert!(
        f.repo
            .prepare_rebase_workspace(f.genesis, later_workspace, MaintenanceLimits::default())
            .is_err()
    );
    assert!(matches!(
        f.repo.cancel_rebase(&prepared, tx(33)),
        Err(Error::HeadChanged)
    ));
    assert_eq!(f.snapshot(), before);
}

#[test]
fn stale_workspace_and_writer_value_refusals_leave_no_cancel_effect() {
    let mut f = Fixture::new();
    // Preparation proves existing immutable data independently from the local
    // writer's new value cap. Cancelled STATE is172 bytes; Active STATE is171.
    f.repo
        .set_limits(Limits {
            max_value_bytes: 171,
            max_commit_bytes: 171,
            ..Limits::default()
        })
        .unwrap();
    let low = f
        .repo
        .prepare_rebase_workspace(f.genesis, f.genesis, MaintenanceLimits::default())
        .unwrap();
    let before = f.snapshot();
    assert!(matches!(
        f.repo.cancel_rebase(&low, tx(30)),
        Err(Error::Limit(_))
    ));
    assert_eq!(f.snapshot(), before);
    drop(low);
    f.repo.set_limits(Limits::default()).unwrap();
    let prepared = f
        .repo
        .prepare_rebase_workspace(f.genesis, f.genesis, MaintenanceLimits::default())
        .unwrap();
    let chosen = f.decision();
    let before = f.snapshot();
    assert!(matches!(
        f.repo.cancel_rebase(&prepared, tx(30)),
        Err(Error::HeadChanged)
    ));
    assert_eq!(f.snapshot(), before);
    let current = f
        .repo
        .prepare_rebase_workspace(f.genesis, chosen, MaintenanceLimits::default())
        .unwrap();
    let receipt = f.repo.cancel_rebase(&current, tx(30)).unwrap();
    assert!(!receipt.replayed);
}

#[test]
fn ordinary_request_cannot_impersonate_guarded_cancellation() {
    let f = Fixture::new();
    let prepared = f
        .repo
        .prepare_rebase_workspace(f.genesis, f.genesis, MaintenanceLimits::default())
        .unwrap();
    let ordinary =
        rebase_request::cancellation_request(&f.plan, prepared.state(), f.genesis, tx(30)).unwrap();
    let receipt = f.repo.commit(&ordinary).unwrap();
    let before = f.snapshot();
    assert!(matches!(
        f.repo.cancel_rebase(&prepared, tx(30)),
        Err(Error::TransactionReused)
    ));
    assert!(
        f.repo
            .prepare_rebase_workspace(f.genesis, receipt.revision, MaintenanceLimits::default())
            .is_err()
    );
    assert_eq!(f.snapshot(), before);
}

#[test]
fn cancelled_history_survives_source_deleted_restore_and_read_only_inspection() {
    let f = Fixture::new();
    let chosen = f.decision();
    let prepared = f
        .repo
        .prepare_rebase_workspace(f.genesis, chosen, MaintenanceLimits::default())
        .unwrap();
    let receipt = f.repo.cancel_rebase(&prepared, tx(30)).unwrap();
    drop(prepared);
    let before = f.snapshot();
    let archive = f.dir.path().join("cancelled.backup");
    fs::write(&archive, &before.0).unwrap();
    let genesis = f.genesis;
    let original = f.plan.original_tip;
    let onto = f.plan.onto_revision();
    drop(f.repo);
    fs::remove_dir_all(&f.path).unwrap();
    let target = f.dir.path().join("restored");
    let (repo, _) =
        Repository::restore_backup(&archive, &target, None, MaintenanceLimits::default()).unwrap();
    let old_floor = fs::read(target.join(".gitb-storage/witness.json")).unwrap();
    let inspected = repo
        .prepare_rebase_workspace(genesis, receipt.revision, MaintenanceLimits::default())
        .unwrap();
    assert_eq!(
        inspected.state().phase,
        RebasePhase::Cancelled { reason: 0 }
    );
    assert_eq!(repo.head("main").unwrap(), Some(original));
    assert_eq!(repo.head("candidate").unwrap(), Some(onto));
    let mut after = Vec::new();
    repo.write_backup(&mut after, MaintenanceLimits::default())
        .unwrap();
    assert_eq!(after, before.0);
    assert_eq!(
        fs::read(target.join(".gitb-storage/witness.json")).unwrap(),
        old_floor
    );
    assert_eq!(
        repo.verify(MaintenanceLimits::default())
            .unwrap()
            .ref_events,
        0
    );
}
