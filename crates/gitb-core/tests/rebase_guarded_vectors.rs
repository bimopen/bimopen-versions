// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Independent guarded-purpose preimages; no native storage is opened.
use gitb_core::{
    Change, CommitRequest, ContentId, ElementId, Limits, ProjectId, RebaseOperationId,
    TransactionId,
    rebase_guarded::{GuardedRebaseContext, RebasePurpose, guarded_request_commitment},
};
use sha2::{Digest, Sha256};
fn cid(n: u8) -> ContentId {
    ContentId::from_bytes([n; 32])
}
fn context(purpose: RebasePurpose) -> (GuardedRebaseContext, CommitRequest) {
    let start = purpose == RebasePurpose::Start;
    (
        GuardedRebaseContext {
            purpose,
            project: ProjectId::from_bytes([1; 16]),
            operation: RebaseOperationId::from_bytes([2; 16]),
            plan: cid(4),
            genesis: if start { None } else { Some(cid(6)) },
            workspace_predecessor: if start { None } else { Some(cid(7)) },
        },
        CommitRequest {
            branch: "workspace".into(),
            transaction: TransactionId::from_bytes([3; 16]),
            expected_head: if start { None } else { Some(cid(7)) },
            message: "Guarded request".into(),
            changes: vec![Change {
                element: ElementId::from_bytes([9; 16]),
                expected: None,
                value: Some(vec![b'x']),
            }],
        },
    )
}
fn option(out: &mut Vec<u8>, value: Option<ContentId>) {
    match value {
        None => out.push(0),
        Some(id) => {
            out.push(1);
            out.extend(id.as_bytes());
        }
    }
}
fn bytes(out: &mut Vec<u8>, value: &[u8]) {
    out.extend((value.len() as u64).to_be_bytes());
    out.extend(value);
}
fn manual(ctx: &GuardedRebaseContext, req: &CommitRequest) -> (Vec<u8>, usize) {
    // Independent fixed one-change inner request, without either library encoder.
    let mut inner = b"gitb/local-draft-request/v1\0".to_vec();
    inner.extend(ctx.project.as_bytes());
    inner.extend(req.transaction.as_bytes());
    bytes(&mut inner, req.branch.as_bytes());
    option(&mut inner, req.expected_head);
    bytes(&mut inner, req.message.as_bytes());
    inner.extend(1u64.to_be_bytes());
    inner.extend([9; 16]);
    inner.extend([0, 1]);
    bytes(&mut inner, b"x");
    let mut outer = b"gitb/rebase-guarded-request/v1\0".to_vec();
    outer.extend([0, 1, ctx.purpose as u8, 1]);
    outer.extend(ctx.project.as_bytes());
    outer.extend(ctx.operation.as_bytes());
    outer.extend(ctx.plan.as_bytes());
    option(&mut outer, ctx.genesis);
    option(&mut outer, ctx.workspace_predecessor);
    outer.extend((inner.len() as u64).to_be_bytes());
    let prefix = outer.len();
    outer.extend(inner);
    (outer, prefix)
}
#[test]
fn all_five_guarded_purposes_match_independent_fixed_vectors() {
    let cases = [
        (
            RebasePurpose::Start,
            "1b10c82b1d4e45ab2260fbcfe0f303e7c0ddbf70b0c67c126b3ebe50b9d94031",
        ),
        (
            RebasePurpose::Decision,
            "9e8c7947efc2275e6d58403182bd8b3611801a87128a0add9d7394e645e5804f",
        ),
        (
            RebasePurpose::AppliedCompletion,
            "282d77e9b964bb66737e977c269095cb2aa94abb5d2ec0ea9e9126171bbc363c",
        ),
        (
            RebasePurpose::SkippedCompletion,
            "869a5d85c0bd24d28ffbe938fe59b507740db578920337280a17c7820caa40c9",
        ),
        (
            RebasePurpose::PublishCompletion,
            "157a5704a0d62571b5fd3e49d433aed46f0c429aab54c380e3ad7e58db13bc11",
        ),
    ];
    for (purpose, expected) in cases {
        let (ctx, req) = context(purpose);
        let (raw, prefix) = manual(&ctx, &req);
        let fixed: ContentId = expected.parse().unwrap();
        assert_eq!(ContentId::from_bytes(Sha256::digest(&raw).into()), fixed);
        assert_eq!(
            prefix - b"gitb/rebase-guarded-request/v1\0".len(),
            if purpose == RebasePurpose::Start {
                78
            } else {
                142
            }
        );
        assert_eq!(
            raw.len(),
            if purpose == RebasePurpose::Start {
                245
            } else {
                341
            }
        );
        assert_eq!(
            guarded_request_commitment(&ctx, &req, Limits::default()).unwrap(),
            fixed
        );
        let old = ContentId::hash(
            &gitb_core::draft::request_bytes(ctx.project, &req, Limits::default()).unwrap(),
        );
        assert_ne!(
            old, fixed,
            "ordinary v1 success is not a guarded-purpose receipt"
        );
    }
}
#[test]
fn every_bound_context_and_inner_input_changes_commitment() {
    let (ctx, req) = context(RebasePurpose::Decision);
    let baseline = guarded_request_commitment(&ctx, &req, Limits::default()).unwrap();
    let mut cases = Vec::new();
    let mut changed = ctx;
    changed.project = ProjectId::from_bytes([11; 16]);
    cases.push(changed);
    let mut changed = ctx;
    changed.operation = RebaseOperationId::from_bytes([12; 16]);
    cases.push(changed);
    let mut changed = ctx;
    changed.plan = cid(13);
    cases.push(changed);
    let mut changed = ctx;
    changed.genesis = Some(cid(14));
    cases.push(changed);
    let mut changed = ctx;
    changed.purpose = RebasePurpose::SkippedCompletion;
    cases.push(changed);
    for changed in cases {
        assert_ne!(
            guarded_request_commitment(&changed, &req, Limits::default()).unwrap(),
            baseline
        );
    }
    let mut changed = ctx;
    changed.workspace_predecessor = Some(cid(15));
    let mut moved = req.clone();
    moved.expected_head = changed.workspace_predecessor;
    assert_ne!(
        guarded_request_commitment(&changed, &moved, Limits::default()).unwrap(),
        baseline
    );
    let mut changed = req.clone();
    changed.transaction = TransactionId::from_bytes([16; 16]);
    assert_ne!(
        guarded_request_commitment(&ctx, &changed, Limits::default()).unwrap(),
        baseline
    );
    let mut changed = req.clone();
    changed.branch = "other-workspace".into();
    assert_ne!(
        guarded_request_commitment(&ctx, &changed, Limits::default()).unwrap(),
        baseline
    );
    let mut changed = req.clone();
    changed.message.push('!');
    assert_ne!(
        guarded_request_commitment(&ctx, &changed, Limits::default()).unwrap(),
        baseline
    );
    let mut changed = req.clone();
    changed.changes[0].value = Some(vec![b'y']);
    assert_ne!(
        guarded_request_commitment(&ctx, &changed, Limits::default()).unwrap(),
        baseline
    );
    assert_eq!(
        guarded_request_commitment(&ctx, &req, Limits::default()).unwrap(),
        baseline
    );
}
#[test]
fn inconsistent_checkpoints_and_inner_resource_limits_refuse() {
    let (ctx, req) = context(RebasePurpose::Start);
    let mut changed = ctx;
    changed.genesis = Some(cid(6));
    assert!(guarded_request_commitment(&changed, &req, Limits::default()).is_err());
    let mut changed = ctx;
    changed.workspace_predecessor = Some(cid(7));
    assert!(guarded_request_commitment(&changed, &req, Limits::default()).is_err());
    let (ctx, req) = context(RebasePurpose::Decision);
    let mut changed = ctx;
    changed.genesis = None;
    assert!(guarded_request_commitment(&changed, &req, Limits::default()).is_err());
    let mut changed = ctx;
    changed.workspace_predecessor = None;
    assert!(guarded_request_commitment(&changed, &req, Limits::default()).is_err());
    let mut changed = req.clone();
    changed.expected_head = Some(cid(19));
    assert!(guarded_request_commitment(&ctx, &changed, Limits::default()).is_err());
    assert!(
        guarded_request_commitment(
            &ctx,
            &req,
            Limits {
                max_commit_bytes: 0,
                ..Limits::default()
            }
        )
        .is_err()
    );
    assert!(
        guarded_request_commitment(
            &ctx,
            &req,
            Limits {
                max_changes: 0,
                ..Limits::default()
            }
        )
        .is_err()
    );
    assert!(serde_json::from_str::<RebasePurpose>("\"unknown\"").is_err());
}

fn guard_plan(observed: bool) -> gitb_core::rebase_data::RebasePlan {
    use gitb_core::{
        rebase_data::{RebaseMode, RebasePlan, range_commitment},
        ref_event::RefOnto,
    };
    let project = ProjectId::from_bytes([1; 16]);
    let operation = RebaseOperationId::from_bytes([2; 16]);
    let sources = vec![cid(4), cid(5)];
    RebasePlan {
        project,
        operation,
        adapter_profile: 1,
        native_codec: 1,
        projection: 1,
        replay_mode: RebaseMode::LinearSource,
        source: "z-source".into(),
        original_tip: cid(5),
        boundary: cid(3),
        onto: if observed {
            RefOnto::ObservedHead {
                branch: "b-onto".into(),
                revision: cid(6),
            }
        } else {
            RefOnto::PinnedRevision { revision: cid(6) }
        },
        candidate: "d-candidate".into(),
        archive: "a-archive".into(),
        workspace: "c-workspace".into(),
        selected_range_commitment: range_commitment(project, operation, cid(3), &sources).unwrap(),
        sources,
    }
}
#[test]
fn fixed_start_guards_distinguish_absence_from_occupied_empty_and_pinned_onto() {
    use gitb_core::{
        rebase_guarded::start_guards,
        ref_event::{RefGuard, RefState},
    };
    let plan = guard_plan(true);
    assert_eq!(
        start_guards(&plan).unwrap(),
        vec![
            RefGuard {
                branch: "a-archive".into(),
                state: RefState::Absent
            },
            RefGuard {
                branch: "b-onto".into(),
                state: RefState::Present(cid(6))
            },
            RefGuard {
                branch: "c-workspace".into(),
                state: RefState::Absent
            },
            RefGuard {
                branch: "d-candidate".into(),
                state: RefState::Absent
            },
            RefGuard {
                branch: "z-source".into(),
                state: RefState::Present(cid(5))
            },
        ]
    );
    let mut occupied = start_guards(&plan).unwrap();
    occupied[0].state = RefState::PresentEmpty;
    assert_ne!(start_guards(&plan).unwrap(), occupied);
    let pinned = start_guards(&guard_plan(false)).unwrap();
    assert_eq!(pinned.len(), 4);
    assert!(pinned.iter().all(|guard| guard.branch != "b-onto"));
    let mut aliased = plan;
    aliased.workspace = aliased.source.clone();
    assert!(start_guards(&aliased).is_err());
}
#[test]
fn workspace_guards_bind_exact_active_mapping_parent_and_immutable_old_tip() {
    use gitb_core::{
        rebase_data::{RebasePhase, RebaseState, empty_mapping_digest},
        rebase_guarded::workspace_guards,
        ref_event::{RefGuard, RefState},
    };
    let plan = guard_plan(true);
    let plan_id = plan.id().unwrap();
    let mut state = RebaseState {
        project: plan.project,
        operation: plan.operation,
        plan: plan_id,
        selected_range_commitment: plan.selected_range_commitment,
        next_index: 0,
        mapped_tip: cid(6),
        mapping_digest: empty_mapping_digest(plan_id),
        phase: RebasePhase::Active,
    };
    let expected = vec![
        RefGuard {
            branch: "a-archive".into(),
            state: RefState::Present(cid(5)),
        },
        RefGuard {
            branch: "b-onto".into(),
            state: RefState::Present(cid(6)),
        },
        RefGuard {
            branch: "c-workspace".into(),
            state: RefState::Present(cid(7)),
        },
        RefGuard {
            branch: "d-candidate".into(),
            state: RefState::Present(cid(6)),
        },
        RefGuard {
            branch: "z-source".into(),
            state: RefState::Present(cid(5)),
        },
    ];
    assert_eq!(workspace_guards(&plan, &state, cid(7)).unwrap(), expected);
    state.next_index = 1;
    state.mapped_tip = cid(8);
    state.mapping_digest = cid(9);
    let advanced = workspace_guards(&plan, &state, cid(10)).unwrap();
    assert_eq!(advanced[2].state, RefState::Present(cid(10)));
    assert_eq!(advanced[3].state, RefState::Present(cid(8)));
    assert_eq!(advanced[0], expected[0]);
    assert_eq!(advanced[4], expected[4]);
    state.next_index = 2;
    state.phase = RebasePhase::Ready;
    assert!(workspace_guards(&plan, &state, cid(10)).is_err());
    state.phase = RebasePhase::Active;
    state.next_index = 1;
    state.plan = cid(20);
    assert!(workspace_guards(&plan, &state, cid(10)).is_err());
}
