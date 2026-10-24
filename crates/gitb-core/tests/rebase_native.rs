// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
#![cfg(all(feature = "native-store", not(target_family = "wasm")))]
use gitb_core::{
    Change, CommitRequest, ContentId, ElementId, Error, Limits, MaintenanceLimits, ProjectId,
    RebaseOperationId, Repository, TransactionId,
    rebase_data::{self, RebaseDecision, RebaseMode, RebasePhase, RebasePlan},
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
    chosen: ContentId,
    _dir: tempfile::TempDir,
}
impl Fixture {
    fn new(empty: bool) -> Self {
        let (dir, repo, plan) = base(empty);
        let path = dir.path().join("repo");
        let genesis = {
            let p = repo
                .prepare_rebase_start(&plan, MaintenanceLimits::default())
                .unwrap();
            repo.start_rebase(&p, tx(10)).unwrap().revision
        };
        let chosen = {
            let p = repo
                .prepare_rebase_workspace(genesis, genesis, MaintenanceLimits::default())
                .unwrap();
            let d = RebaseDecision {
                context: p
                    .step_context(ContentId::hash(b"explicit resolved opaque request"))
                    .unwrap(),
                decision_profile: 1,
                payload: b"resolved".to_vec(),
            };
            repo.record_rebase_decision(&p, &d, tx(11))
                .unwrap()
                .revision
        };
        Self {
            repo,
            path,
            plan,
            genesis,
            chosen,
            _dir: dir,
        }
    }
    fn model(&self) -> CommitRequest {
        request(
            "candidate",
            20,
            Some(self.plan.onto_revision()),
            key(1),
            Some(b"upstream"),
            Some(b"resolved"),
        )
    }
    fn snapshot(&self) -> (Vec<u8>, Vec<u8>) {
        let mut b = Vec::new();
        self.repo
            .write_backup(&mut b, MaintenanceLimits::default())
            .unwrap();
        (
            b,
            fs::read(self.path.join(".gitb-storage/witness.json")).unwrap(),
        )
    }
}
#[test]
fn applied_pair_is_exact_and_late_retry_keeps_both_later_heads() {
    let f = Fixture::new(false);
    let p = f
        .repo
        .prepare_rebase_workspace(f.genesis, f.chosen, MaintenanceLimits::default())
        .unwrap();
    let model = f.model();
    let (a, b) = f.repo.apply_rebase_step(&p, &model, tx(21)).unwrap();
    assert!(!a.replayed && !b.replayed);
    assert_eq!(
        f.repo.bounded_revision(a.revision).unwrap().parent,
        Some(f.plan.onto_revision())
    );
    assert_eq!(
        f.repo.bounded_revision(b.revision).unwrap().parent,
        Some(f.chosen)
    );
    assert_eq!(
        f.repo.value_bounded(a.revision, key(1), 64).unwrap(),
        Some(b"resolved".to_vec())
    );
    assert_eq!(f.repo.head("main").unwrap(), Some(f.plan.original_tip));
    let ready = f
        .repo
        .prepare_rebase_workspace(f.genesis, b.revision, MaintenanceLimits::default())
        .unwrap();
    assert_eq!(ready.state().phase, RebasePhase::Ready);
    assert_eq!(ready.state().mapped_tip, a.revision);
    let later_model = f
        .repo
        .commit(&request(
            "candidate",
            30,
            Some(a.revision),
            key(2),
            None,
            Some(b"later"),
        ))
        .unwrap()
        .revision;
    let later_workspace = f
        .repo
        .commit(&request(
            "workspace",
            31,
            Some(b.revision),
            key(3),
            None,
            Some(b"later"),
        ))
        .unwrap()
        .revision;
    let before = f.snapshot();
    let (x, y) = f.repo.apply_rebase_step(&p, &model, tx(21)).unwrap();
    assert!(x.replayed && y.replayed);
    assert_eq!((x.revision, y.revision), (a.revision, b.revision));
    assert_eq!(f.snapshot(), before);
    assert_eq!(f.repo.head("candidate").unwrap(), Some(later_model));
    assert_eq!(f.repo.head("workspace").unwrap(), Some(later_workspace));
    f.repo.verify(MaintenanceLimits::default()).unwrap();
}
#[test]
fn normalized_delta_context_and_transaction_rules_refuse_without_effects() {
    let f = Fixture::new(false);
    let p = f
        .repo
        .prepare_rebase_workspace(f.genesis, f.chosen, MaintenanceLimits::default())
        .unwrap();
    let before = f.snapshot();
    let mut cases = Vec::new();
    let mut r = f.model();
    r.changes[0].value = Some(b"upstream".to_vec());
    cases.push((r, tx(21)));
    let mut r = f.model();
    r.changes.push(Change {
        element: key(99),
        expected: None,
        value: None,
    });
    cases.push((r, tx(21)));
    let mut r = f.model();
    r.branch = "main".into();
    cases.push((r, tx(21)));
    let mut r = f.model();
    r.expected_head = Some(f.plan.boundary);
    cases.push((r, tx(21)));
    cases.push((f.model(), tx(20)));
    for (r, t) in cases {
        assert!(f.repo.apply_rebase_step(&p, &r, t).is_err());
        assert_eq!(f.snapshot(), before);
    }
    f.repo.apply_rebase_step(&p, &f.model(), tx(21)).unwrap();
}
#[test]
fn both_mixed_receipt_directions_are_rejected_atomically() {
    for model_only in [true, false] {
        let f = Fixture::new(false);
        let p = f
            .repo
            .prepare_rebase_workspace(f.genesis, f.chosen, MaintenanceLimits::default())
            .unwrap();
        if model_only {
            f.repo.commit(&f.model()).unwrap();
        } else {
            f.repo
                .commit(&request(
                    "workspace",
                    21,
                    Some(f.chosen),
                    key(99),
                    None,
                    Some(b"foreign completion"),
                ))
                .unwrap();
        }
        let before = f.snapshot();
        assert!(matches!(
            f.repo.apply_rebase_step(&p, &f.model(), tx(21)),
            Err(Error::TransactionReused)
        ));
        assert_eq!(f.snapshot(), before);
    }
}
#[test]
fn occupied_empty_start_and_exact_start_retries_preserve_names() {
    let (dir, repo, plan) = base(false);
    let p = repo
        .prepare_rebase_start(&plan, MaintenanceLimits::default())
        .unwrap();
    repo.create_branch("candidate", None).unwrap();
    let mut before = Vec::new();
    repo.write_backup(&mut before, MaintenanceLimits::default())
        .unwrap();
    assert!(matches!(
        repo.start_rebase(&p, tx(10)),
        Err(Error::HeadChanged)
    ));
    let mut after = Vec::new();
    repo.write_backup(&mut after, MaintenanceLimits::default())
        .unwrap();
    assert_eq!(after, before);
    drop(repo);
    drop(dir);
    let f = Fixture::new(false);
    let p = f
        .repo
        .prepare_rebase_start(&f.plan, MaintenanceLimits::default())
        .unwrap();
    let before = f.snapshot();
    let retry = f.repo.start_rebase(&p, tx(10)).unwrap();
    assert!(retry.replayed);
    assert_eq!(retry.revision, f.genesis);
    assert_eq!(f.snapshot(), before);
}
#[test]
fn replacement_preflight_enforces_captured_payload_and_scratch_caps() {
    let (_dir, mut repo, plan) = base(false);
    repo.set_limits(Limits {
        max_value_bytes: 2 << 20,
        max_commit_bytes: 4 << 20,
        ..Limits::default()
    })
    .unwrap();
    let genesis = {
        let p = repo
            .prepare_rebase_start(&plan, MaintenanceLimits::default())
            .unwrap();
        repo.start_rebase(&p, tx(10)).unwrap().revision
    };
    for scratch_case in [false, true] {
        let mut limits = MaintenanceLimits::default();
        limits.rebase_audit.max_decision_bytes = if scratch_case { 2 << 20 } else { 4 };
        if scratch_case {
            limits.rebase_audit.max_scratch_bytes = 1200 << 10;
        }
        let p = repo
            .prepare_rebase_workspace(genesis, genesis, limits)
            .unwrap();
        let d = RebaseDecision {
            context: p
                .step_context(ContentId::hash(b"new decision cap"))
                .unwrap(),
            decision_profile: 1,
            payload: vec![9; if scratch_case { 900 << 10 } else { 5 }],
        };
        let mut before = Vec::new();
        repo.write_backup(&mut before, MaintenanceLimits::default())
            .unwrap();
        assert!(matches!(
            repo.record_rebase_decision(&p, &d, tx(11)),
            Err(Error::Limit(_))
        ));
        let mut after = Vec::new();
        repo.write_backup(&mut after, MaintenanceLimits::default())
            .unwrap();
        assert_eq!(before, after);
    }
}
#[test]
fn bulk_empty_parent_reservation_refuses_then_same_transactions_succeed() {
    let f = Fixture::new(true);
    let mut model = request(
        "candidate",
        20,
        Some(f.plan.boundary),
        key(1),
        None,
        Some(b"bulk"),
    );
    model.changes = (1..=4000)
        .map(|n| Change {
            element: key(n),
            expected: None,
            value: Some(b"bulk".to_vec()),
        })
        .collect();
    let mut small = MaintenanceLimits::default();
    small.rebase_audit.max_scratch_bytes = 1200 << 10;
    let before = f.snapshot();
    {
        let p = f
            .repo
            .prepare_rebase_workspace(f.genesis, f.chosen, small)
            .unwrap();
        assert!(matches!(
            f.repo.apply_rebase_step(&p, &model, tx(21)),
            Err(Error::Limit(_))
        ));
    }
    assert_eq!(f.snapshot(), before);
    let p = f
        .repo
        .prepare_rebase_workspace(f.genesis, f.chosen, MaintenanceLimits::default())
        .unwrap();
    let (a, b) = f.repo.apply_rebase_step(&p, &model, tx(21)).unwrap();
    assert!(!a.replayed && !b.replayed);
    for n in 1..=4000 {
        assert_eq!(
            f.repo.value_bounded(a.revision, key(n), 4).unwrap(),
            Some(b"bulk".to_vec())
        );
    }
    let ready = f
        .repo
        .prepare_rebase_workspace(f.genesis, b.revision, MaintenanceLimits::default())
        .unwrap();
    assert_eq!(ready.state().phase, RebasePhase::Ready);
    let (x, y) = f.repo.apply_rebase_step(&p, &model, tx(21)).unwrap();
    assert!(x.replayed && y.replayed);
    assert_eq!((x.revision, y.revision), (a.revision, b.revision));
    f.repo.verify(MaintenanceLimits::default()).unwrap();
}
