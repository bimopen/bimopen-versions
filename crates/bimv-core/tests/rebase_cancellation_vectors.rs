// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Independent cancellation frames. No repository or native provider is opened.
use bimv_core::{
    ContentId, Limits, ProjectId, RebaseOperationId, TransactionId,
    rebase_data::{self, RebaseMode, RebasePhase, RebasePlan, RebaseState},
    rebase_guarded::{
        GuardedRebaseContext, RebasePurpose, cancellation_guards, guarded_request_commitment,
    },
    rebase_request::{CANCELLATION_MESSAGE, cancellation_request},
    ref_event::{RefOnto, RefState},
};
use sha2::{Digest, Sha256};
fn cid(n: u8) -> ContentId {
    ContentId::from_bytes([n; 32])
}
fn fixed(s: &str) -> ContentId {
    s.parse().unwrap()
}
fn plan_id() -> ContentId {
    fixed("c1be32402f4edcd148c54e68cf93be9e8f47fffe739c96424dc2614b21b83be8")
}
fn range() -> ContentId {
    fixed("abb9f8c9e5e55993c39c8a3a2a31be24a0a21b716a16c80f0e6f7eebdfdf35da")
}
fn plan() -> RebasePlan {
    RebasePlan {
        project: ProjectId::from_bytes([1; 16]),
        operation: RebaseOperationId::from_bytes([2; 16]),
        adapter_profile: 1,
        native_codec: 2,
        projection: 1,
        replay_mode: RebaseMode::LinearSource,
        source: "main".into(),
        original_tip: cid(5),
        boundary: cid(3),
        onto: RefOnto::ObservedHead {
            branch: "upstream".into(),
            revision: cid(6),
        },
        candidate: "candidate".into(),
        archive: "archive".into(),
        workspace: "workspace".into(),
        sources: vec![cid(4), cid(5)],
        selected_range_commitment: range(),
    }
}
fn state(index: u32) -> RebaseState {
    let (mapped_tip, mapping_digest, phase) = match index {
        0 => (
            cid(6),
            fixed("f8aa0e0ab8f4ec2f3d5b89793aa4c5647525510aea7d1df4d54c19cfe876f7e5"),
            RebasePhase::Active,
        ),
        1 => (cid(11), cid(12), RebasePhase::Active),
        2 => (cid(13), cid(14), RebasePhase::Ready),
        _ => unreachable!(),
    };
    RebaseState {
        project: ProjectId::from_bytes([1; 16]),
        operation: RebaseOperationId::from_bytes([2; 16]),
        plan: plan_id(),
        selected_range_commitment: range(),
        next_index: index,
        mapped_tip,
        mapping_digest,
        phase,
    }
}
fn manual_state(state: &RebaseState, cancelled: bool) -> Vec<u8> {
    // Fixed record profile framing, without the production record encoder.
    let mut out = b"GBRS\0\x01".to_vec();
    out.extend([1; 16]);
    out.extend([2; 16]);
    out.extend(plan_id().as_bytes());
    out.extend(range().as_bytes());
    out.extend(state.next_index.to_be_bytes());
    out.extend(state.mapped_tip.as_bytes());
    out.extend(state.mapping_digest.as_bytes());
    if cancelled {
        out.extend([3, 0]);
    } else {
        out.push(if state.next_index == 2 { 1 } else { 0 });
    }
    out
}
fn digest(bytes: &[u8]) -> ContentId {
    ContentId::from_bytes(Sha256::digest(bytes).into())
}
fn blob(bytes: &[u8]) -> ContentId {
    let mut h = Sha256::new();
    h.update(b"GB\x01\0");
    h.update(bytes);
    ContentId::from_bytes(h.finalize().into())
}
fn sized(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend((bytes.len() as u64).to_be_bytes());
    out.extend(bytes);
}
fn independent_request(state: &RebaseState) -> Vec<u8> {
    let state_key = Sha256::digest(b"bimv/rebase-record-key/v1\0state");
    let old = manual_state(state, false);
    let replacement = manual_state(state, true);
    let mut out = b"bimv/local-draft-request/v1\0".to_vec();
    out.extend([1; 16]);
    out.extend([9; 16]);
    sized(&mut out, b"workspace");
    out.push(1);
    out.extend([8; 32]);
    sized(&mut out, b"Cancel controlled local rebase draft");
    out.extend(1u64.to_be_bytes());
    out.extend(&state_key[..16]);
    out.push(1);
    out.extend(blob(&old).as_bytes());
    out.push(1);
    sized(&mut out, &replacement);
    out
}
fn independent_guarded(inner: &[u8]) -> Vec<u8> {
    let mut out = b"bimv/rebase-guarded-request/v1\0".to_vec();
    out.extend([0, 1, 6, 1]);
    out.extend([1; 16]);
    out.extend([2; 16]);
    out.extend(plan_id().as_bytes());
    out.push(1);
    out.extend([7; 32]);
    out.push(1);
    out.extend([8; 32]);
    sized(&mut out, inner);
    out
}
fn context() -> GuardedRebaseContext {
    GuardedRebaseContext {
        purpose: RebasePurpose::CancelCompletion,
        project: ProjectId::from_bytes([1; 16]),
        operation: RebaseOperationId::from_bytes([2; 16]),
        plan: plan_id(),
        genesis: Some(cid(7)),
        workspace_predecessor: Some(cid(8)),
    }
}

#[test]
fn initial_partial_and_ready_cancellation_have_independent_fixed_frames() {
    let plan = plan();
    assert_eq!(plan.id().unwrap(), plan_id());
    for (index, ordinary, guarded, replacement) in [
        (
            0,
            "d48ac270e06b87a7b5892942f8ba8aafa9cbcf48e2cd1f4ddfed0c992ab36b45",
            "57ee865110281fd8ac29459b4282102847c121d72dfdb180e157d4357b1aa8ab",
            "a6c7750f9a6d3fcad2a5cd6a0da63aba00efc9ce2a4aa361ba974cdb7b6591fb",
        ),
        (
            1,
            "6177aab2980947dc2817222b057d90682afffc81351f74ba8760e43f48c4f7eb",
            "7d7e44549401a8dd283a5c8590b3b8380fc2322383bb095ba0bc8893e486a857",
            "58070d6b2808ab842c54c0b7d182808a821a380fa726bd856c8b6316659ae625",
        ),
        (
            2,
            "5af117f573a9b2168694bbc55a012c98a4ad7db62407d234aade815991d30077",
            "30b2ed3811ed52c110527300dd3336c6bbb402e8c2962d60acc3360098a48c68",
            "2086c5d2a4fa131e5c2ad48f497213440559dbb8b51a6c8564e9872a3385809e",
        ),
    ] {
        let state = state(index);
        let request =
            cancellation_request(&plan, &state, cid(8), TransactionId::from_bytes([9; 16]))
                .unwrap();
        let manual = independent_request(&state);
        assert_eq!(manual.len(), 392);
        assert_eq!(digest(&manual), fixed(ordinary));
        assert_eq!(
            bimv_core::draft::request_bytes(plan.project, &request, Limits::default()).unwrap(),
            manual
        );
        let outer = independent_guarded(&manual);
        assert_eq!(outer.len(), 565);
        assert_eq!(digest(&outer), fixed(guarded));
        assert_eq!(
            guarded_request_commitment(&context(), &request, Limits::default()).unwrap(),
            fixed(guarded)
        );
        assert_eq!(request.message, CANCELLATION_MESSAGE);
        assert_eq!(request.changes.len(), 1);
        let change = &request.changes[0];
        assert_eq!(change.element, rebase_data::state_key());
        assert_eq!(change.expected, Some(blob(&manual_state(&state, false))));
        let bytes = change.value.as_ref().unwrap();
        assert_eq!(bytes.len(), 172);
        assert_eq!(bytes, &manual_state(&state, true));
        assert_eq!(blob(bytes), fixed(replacement));
        let cancelled = RebaseState::decode(bytes).unwrap();
        assert_eq!(cancelled.phase, RebasePhase::Cancelled { reason: 0 });
        assert_eq!(cancelled.next_index, state.next_index);
        assert_eq!(cancelled.mapped_tip, state.mapped_tip);
        assert_eq!(cancelled.mapping_digest, state.mapping_digest);
        assert_eq!(
            cancellation_request(&plan, &state, cid(8), TransactionId::from_bytes([9; 16]))
                .unwrap()
                .changes[0]
                .value
                .as_ref(),
            Some(bytes)
        );
    }
}

#[test]
fn cancellation_has_only_workspace_guard_and_separate_purpose() {
    let plan = plan();
    let state = state(1);
    let guards = cancellation_guards(&plan, &state, cid(8)).unwrap();
    assert_eq!(guards.len(), 1);
    assert_eq!(guards[0].branch, "workspace");
    assert_eq!(guards[0].state, RefState::Present(cid(8)));
    let request =
        cancellation_request(&plan, &state, cid(8), TransactionId::from_bytes([9; 16])).unwrap();
    let baseline = guarded_request_commitment(&context(), &request, Limits::default()).unwrap();
    for purpose in [
        RebasePurpose::Decision,
        RebasePurpose::AppliedCompletion,
        RebasePurpose::SkippedCompletion,
        RebasePurpose::PublishCompletion,
    ] {
        let changed = GuardedRebaseContext {
            purpose,
            ..context()
        };
        assert_ne!(
            guarded_request_commitment(&changed, &request, Limits::default()).unwrap(),
            baseline
        );
    }
    let mut changed = context();
    changed.genesis = None;
    assert!(guarded_request_commitment(&changed, &request, Limits::default()).is_err());
    let mut changed = context();
    changed.workspace_predecessor = Some(cid(10));
    assert!(guarded_request_commitment(&changed, &request, Limits::default()).is_err());
}

#[test]
fn terminal_and_foreign_states_refuse_and_exact_value_caps_apply() {
    let plan = plan();
    let mut terminal = state(1);
    terminal.phase = RebasePhase::Cancelled { reason: 0 };
    assert!(
        cancellation_request(&plan, &terminal, cid(8), TransactionId::from_bytes([9; 16])).is_err()
    );
    assert!(cancellation_guards(&plan, &terminal, cid(8)).is_err());
    terminal.phase = RebasePhase::Published {
        event_transaction: TransactionId::from_bytes([20; 16]),
        event_id: cid(21),
        source_old_tip: cid(5),
        source_new_tip: terminal.mapped_tip,
    };
    assert!(
        cancellation_request(&plan, &terminal, cid(8), TransactionId::from_bytes([9; 16])).is_err()
    );
    let mut foreign = state(0);
    foreign.project = ProjectId::from_bytes([22; 16]);
    assert!(
        cancellation_request(&plan, &foreign, cid(8), TransactionId::from_bytes([9; 16])).is_err()
    );
    let request =
        cancellation_request(&plan, &state(0), cid(8), TransactionId::from_bytes([9; 16])).unwrap();
    let limits = Limits {
        max_changes: 1,
        max_value_bytes: 172,
        max_commit_bytes: 172,
        max_message_bytes: CANCELLATION_MESSAGE.len(),
    };
    assert!(bimv_core::draft::request_bytes(plan.project, &request, limits).is_ok());
    for limited in [
        Limits {
            max_value_bytes: 171,
            ..limits
        },
        Limits {
            max_commit_bytes: 171,
            ..limits
        },
        Limits {
            max_message_bytes: CANCELLATION_MESSAGE.len() - 1,
            ..limits
        },
        Limits {
            max_changes: 0,
            ..limits
        },
    ] {
        assert!(bimv_core::draft::request_bytes(plan.project, &request, limited).is_err());
    }
}

#[test]
fn completed_maximum_range_can_cancel_without_an_out_of_range_step_key() {
    let mut plan = plan();
    plan.sources = (0..4096u32)
        .map(|n| {
            let mut id = [0; 32];
            id[28..].copy_from_slice(&n.to_be_bytes());
            ContentId::from_bytes(id)
        })
        .collect();
    plan.original_tip = *plan.sources.last().unwrap();
    plan.selected_range_commitment =
        rebase_data::range_commitment(plan.project, plan.operation, plan.boundary, &plan.sources)
            .unwrap();
    let mut ready = state(2);
    ready.plan = plan.id().unwrap();
    ready.selected_range_commitment = plan.selected_range_commitment;
    ready.next_index = 4096;
    let request =
        cancellation_request(&plan, &ready, cid(8), TransactionId::from_bytes([9; 16])).unwrap();
    let cancelled = RebaseState::decode(request.changes[0].value.as_ref().unwrap()).unwrap();
    assert_eq!(cancelled.next_index, 4096);
    assert_eq!(cancelled.phase, RebasePhase::Cancelled { reason: 0 });
    assert!(rebase_data::decision_key(4096).is_err());
}
