// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Independent portable request preimages; no native repository is opened.
use bimv_core::{
    CommitRequest, ContentId, ElementId, Limits, ProjectId, RebaseOperationId, TransactionId,
    rebase_data::{
        MappingOutcome, RebaseDecision, RebaseMapping, RebaseMode, RebasePhase, RebasePlan,
        RebaseState, RebaseStepContext, SkipReason,
    },
    rebase_request::{
        DecisionPreimage, decision_update_request, genesis_request, mapping_completion_request,
    },
    ref_event::RefOnto,
};
use sha2::{Digest, Sha256};

fn cid(n: u8) -> ContentId {
    ContentId::from_bytes([n; 32])
}
fn tx(n: u8) -> TransactionId {
    TransactionId::from_bytes([n; 16])
}
fn hash(s: &str) -> ContentId {
    s.parse().unwrap()
}
fn project() -> ProjectId {
    ProjectId::from_bytes([1; 16])
}
fn plan_id() -> ContentId {
    hash("c1be32402f4edcd148c54e68cf93be9e8f47fffe739c96424dc2614b21b83be8")
}
fn range() -> ContentId {
    hash("abb9f8c9e5e55993c39c8a3a2a31be24a0a21b716a16c80f0e6f7eebdfdf35da")
}
fn plan() -> RebasePlan {
    RebasePlan {
        project: project(),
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
fn initial() -> RebaseState {
    RebaseState {
        project: project(),
        operation: RebaseOperationId::from_bytes([2; 16]),
        plan: plan_id(),
        selected_range_commitment: range(),
        next_index: 0,
        mapped_tip: cid(6),
        mapping_digest: hash("f8aa0e0ab8f4ec2f3d5b89793aa4c5647525510aea7d1df4d54c19cfe876f7e5"),
        phase: RebasePhase::Active,
    }
}
fn decision() -> RebaseDecision {
    RebaseDecision {
        context: RebaseStepContext {
            project: project(),
            operation: RebaseOperationId::from_bytes([2; 16]),
            plan: plan_id(),
            selected_range_commitment: range(),
            index: 0,
            original: cid(4),
            original_parent: cid(3),
            mapped_parent: cid(6),
            workspace_predecessor: cid(7),
            old_delta_commitment: cid(8),
            adapter_context_commitment: cid(9),
        },
        decision_profile: 1,
        payload: vec![0, 255, 0xc1],
    }
}
fn applied() -> RebaseMapping {
    RebaseMapping {
        project: project(),
        operation: RebaseOperationId::from_bytes([2; 16]),
        plan: plan_id(),
        index: 0,
        original: cid(4),
        original_parent: cid(3),
        mapped_parent: cid(6),
        decision_blob_id: hash("9f2e09b1ed288576cb6b1bb3cb3a7183b149cb9750dba328a06366f22ecd5123"),
        old_delta_commitment: cid(8),
        outcome: MappingOutcome::Applied {
            result_revision: cid(10),
            model_transaction: tx(11),
            request_commitment: cid(12),
        },
    }
}
fn pre(decision: &RebaseDecision) -> DecisionPreimage<'_> {
    DecisionPreimage {
        predecessor: decision.context.workspace_predecessor,
        decision,
    }
}
// Independent encoders below do not call rebase_data/request serializers, key
// helpers, blob_id methods, mapping advancement or commitment implementations.
fn sha(bytes: &[u8]) -> ContentId {
    ContentId::from_bytes(Sha256::digest(bytes).into())
}
fn blob(bytes: &[u8]) -> ContentId {
    sha(&[b"GB\x01\x00".as_slice(), bytes].concat())
}
fn key(label: &[u8], index: Option<u32>) -> ElementId {
    let mut raw = b"bimv/rebase-record-key/v1\0".to_vec();
    raw.extend(label);
    if let Some(index) = index {
        raw.extend(index.to_be_bytes());
    }
    ElementId::from_bytes(sha(&raw).as_bytes()[..16].try_into().unwrap())
}
fn name(out: &mut Vec<u8>, s: &str) {
    out.push(s.len() as u8);
    out.extend(s.as_bytes());
}
fn context(out: &mut Vec<u8>) {
    out.extend([1; 16]);
    out.extend([2; 16]);
    out.extend(plan_id().as_bytes());
}
fn plan_bytes() -> Vec<u8> {
    let mut b = b"GBRP\0\x01".to_vec();
    b.extend([1; 16]);
    b.extend([2; 16]);
    b.extend(1u16.to_be_bytes());
    b.extend(2u32.to_be_bytes());
    b.extend(1u32.to_be_bytes());
    b.push(0);
    name(&mut b, "main");
    b.extend([5; 32]);
    b.extend([3; 32]);
    b.push(0);
    b.extend([6; 32]);
    name(&mut b, "upstream");
    name(&mut b, "candidate");
    name(&mut b, "archive");
    name(&mut b, "workspace");
    b.extend(2u32.to_be_bytes());
    b.extend([4; 32]);
    b.extend([5; 32]);
    b.extend(range().as_bytes());
    b
}
fn state_bytes(index: u32, mapped: u8, digest: ContentId, ready: bool) -> Vec<u8> {
    let mut b = b"GBRS\0\x01".to_vec();
    context(&mut b);
    b.extend(range().as_bytes());
    b.extend(index.to_be_bytes());
    b.extend([mapped; 32]);
    b.extend(digest.as_bytes());
    b.push(u8::from(ready));
    b
}
fn initial_bytes() -> Vec<u8> {
    state_bytes(0, 6, initial().mapping_digest, false)
}
fn decision_bytes(decision: &RebaseDecision) -> Vec<u8> {
    let c = &decision.context;
    let mut b = b"GBRD\0\x01".to_vec();
    b.extend(c.project.as_bytes());
    b.extend(c.operation.as_bytes());
    b.extend(c.plan.as_bytes());
    b.extend(c.selected_range_commitment.as_bytes());
    b.extend(c.index.to_be_bytes());
    for id in [
        c.original,
        c.original_parent,
        c.mapped_parent,
        c.workspace_predecessor,
        c.old_delta_commitment,
        c.adapter_context_commitment,
    ] {
        b.extend(id.as_bytes());
    }
    b.extend(decision.decision_profile.to_be_bytes());
    b.extend((decision.payload.len() as u32).to_be_bytes());
    b.extend(&decision.payload);
    b
}
fn mapping_bytes(mapping: &RebaseMapping) -> Vec<u8> {
    let mut b = b"GBRM\0\x01".to_vec();
    b.extend(mapping.project.as_bytes());
    b.extend(mapping.operation.as_bytes());
    b.extend(mapping.plan.as_bytes());
    b.extend(mapping.index.to_be_bytes());
    for id in [
        mapping.original,
        mapping.original_parent,
        mapping.mapped_parent,
        mapping.decision_blob_id,
        mapping.old_delta_commitment,
    ] {
        b.extend(id.as_bytes());
    }
    match mapping.outcome {
        MappingOutcome::Applied {
            result_revision,
            model_transaction,
            request_commitment,
        } => {
            b.push(0);
            b.extend(result_revision.as_bytes());
            b.extend(model_transaction.as_bytes());
            b.extend(request_commitment.as_bytes());
        }
        MappingOutcome::Skipped {
            equivalent_revision,
            reason: SkipReason::EmptyResolvedDelta,
        } => {
            b.push(1);
            b.extend(equivalent_revision.as_bytes());
            b.push(0);
        }
    }
    b
}
fn link(previous: ContentId, index: u32, mapping: &[u8]) -> ContentId {
    sha(&[
        b"bimv/rebase-mapping-link/v1\0".as_slice(),
        previous.as_bytes(),
        &index.to_be_bytes(),
        blob(mapping).as_bytes(),
    ]
    .concat())
}
type Row = (ElementId, Option<ContentId>, Vec<u8>);
fn field(b: &mut Vec<u8>, value: &[u8]) {
    b.extend((value.len() as u64).to_be_bytes());
    b.extend(value);
}
fn option(b: &mut Vec<u8>, value: Option<ContentId>) {
    b.push(u8::from(value.is_some()));
    if let Some(value) = value {
        b.extend(value.as_bytes());
    }
}
fn check(
    request: CommitRequest,
    transaction: u8,
    head: Option<ContentId>,
    message: &str,
    mut rows: Vec<Row>,
    length: usize,
    expected_hash: &str,
) {
    assert_eq!(request.branch, "workspace");
    assert_eq!(request.transaction, tx(transaction));
    assert_eq!(request.expected_head, head);
    assert_eq!(request.message, message);
    rows.sort_unstable_by_key(|row| row.0);
    assert_eq!(request.changes.len(), rows.len());
    let mut expected = b"bimv/local-draft-request/v1\0".to_vec();
    expected.extend([1; 16]);
    expected.extend([transaction; 16]);
    field(&mut expected, b"workspace");
    option(&mut expected, head);
    field(&mut expected, message.as_bytes());
    expected.extend((rows.len() as u64).to_be_bytes());
    for (actual, (id, preimage, value)) in request.changes.iter().zip(rows) {
        assert_eq!(actual.element, id);
        assert_eq!(actual.expected, preimage);
        assert_eq!(actual.value.as_deref(), Some(value.as_slice()));
        expected.extend(id.as_bytes());
        option(&mut expected, preimage);
        expected.push(1);
        field(&mut expected, &value);
    }
    assert!(
        request
            .changes
            .windows(2)
            .all(|pair| pair[0].element < pair[1].element)
    );
    assert_eq!(expected.len(), length);
    assert_eq!(sha(&expected).to_string(), expected_hash);
    assert_eq!(
        bimv_core::draft::request_bytes(project(), &request, Limits::default()).unwrap(),
        expected
    );
}
#[test]
fn genesis_is_exact_two_absent_rows_with_fixed_message() {
    let p = plan();
    let request = genesis_request(&p, tx(20)).unwrap();
    check(
        request,
        20,
        None,
        "Begin controlled local rebase draft",
        vec![
            (key(b"plan", None), None, plan_bytes()),
            (key(b"state", None), None, initial_bytes()),
        ],
        640,
        "d2ca9636c2cae36c8980106eb7cf2be6b6e1c7dfbbaebe24d53343112d16da45",
    );
}
#[test]
fn first_and_replacement_decisions_change_only_indexed_row() {
    let p = plan();
    let state = initial();
    let old = decision();
    let old_bytes = decision_bytes(&old);
    check(
        decision_update_request(&p, &state, cid(7), None, &old, tx(21)).unwrap(),
        21,
        Some(cid(7)),
        "Record controlled local rebase decision",
        vec![(key(b"decision", Some(0)), None, old_bytes.clone())],
        498,
        "4a62fecc53b5575512721fd187e987b095ea76af8b42818ba350815b0dbd1dc2",
    );
    let mut replacement = old.clone();
    replacement.context.workspace_predecessor = cid(14);
    replacement.payload = vec![1, 2, 3, 4];
    check(
        decision_update_request(&p, &state, cid(14), Some(pre(&old)), &replacement, tx(22))
            .unwrap(),
        22,
        Some(cid(14)),
        "Record controlled local rebase decision",
        vec![(
            key(b"decision", Some(0)),
            Some(blob(&old_bytes)),
            decision_bytes(&replacement),
        )],
        531,
        "172ccc3a975f71b9085fcadd842b2e5d38910d893fe485f0ccb866b0bedf7c0b",
    );
}
#[test]
fn applied_and_skipped_completions_have_exact_state_preimages_and_absent_mapping() {
    let p = plan();
    let state = initial();
    let decision = decision();
    let applied = applied();
    let bytes = mapping_bytes(&applied);
    check(
        mapping_completion_request(&p, &state, cid(14), pre(&decision), &applied, tx(23)).unwrap(),
        23,
        Some(cid(14)),
        "Advance controlled local rebase mapping",
        vec![
            (key(b"mapping", Some(0)), None, bytes.clone()),
            (
                key(b"state", None),
                Some(blob(&initial_bytes())),
                state_bytes(1, 10, link(state.mapping_digest, 0, &bytes), false),
            ),
        ],
        735,
        "e513f622cd1d6f31fb076553bcd8b649d8a3302c280bb7b42f12421b988d1697",
    );
    let skipped = RebaseMapping {
        outcome: MappingOutcome::Skipped {
            equivalent_revision: cid(6),
            reason: SkipReason::EmptyResolvedDelta,
        },
        ..applied
    };
    let bytes = mapping_bytes(&skipped);
    check(
        mapping_completion_request(&p, &state, cid(14), pre(&decision), &skipped, tx(24)).unwrap(),
        24,
        Some(cid(14)),
        "Advance controlled local rebase mapping",
        vec![
            (key(b"mapping", Some(0)), None, bytes.clone()),
            (
                key(b"state", None),
                Some(blob(&initial_bytes())),
                state_bytes(1, 6, link(state.mapping_digest, 0, &bytes), false),
            ),
        ],
        688,
        "b85f2482e30c2d5839f2b8dfb511afb04a8043aea8604543d1dd63f01811a138",
    );
}
#[test]
fn final_mapping_derives_ready_with_every_original_preserved_in_plan() {
    let p = plan();
    let mut state = initial();
    state.next_index = 1;
    state.mapped_tip = cid(10);
    state.mapping_digest = link(initial().mapping_digest, 0, &mapping_bytes(&applied()));
    let mut decision = decision();
    decision.context.index = 1;
    decision.context.original = cid(5);
    decision.context.original_parent = cid(4);
    decision.context.mapped_parent = cid(10);
    decision.context.workspace_predecessor = cid(16);
    decision.context.old_delta_commitment = cid(18);
    decision.context.adapter_context_commitment = cid(19);
    decision.payload = b"last".to_vec();
    let mapping = RebaseMapping {
        index: 1,
        original: cid(5),
        original_parent: cid(4),
        mapped_parent: cid(10),
        decision_blob_id: blob(&decision_bytes(&decision)),
        old_delta_commitment: cid(18),
        outcome: MappingOutcome::Skipped {
            equivalent_revision: cid(10),
            reason: SkipReason::EmptyResolvedDelta,
        },
        ..applied()
    };
    let bytes = mapping_bytes(&mapping);
    check(
        mapping_completion_request(&p, &state, cid(17), pre(&decision), &mapping, tx(25)).unwrap(),
        25,
        Some(cid(17)),
        "Advance controlled local rebase mapping",
        vec![
            (key(b"mapping", Some(1)), None, bytes.clone()),
            (
                key(b"state", None),
                Some(blob(&state_bytes(1, 10, state.mapping_digest, false))),
                state_bytes(2, 10, link(state.mapping_digest, 1, &bytes), true),
            ),
        ],
        688,
        "5144a114850c28c316a79ec73bb178cde2fbe866b23bf13b8c81ccf83c937383",
    );
}
#[test]
fn decision_context_preimages_noop_and_original_delta_substitution_refuse() {
    let p = plan();
    let state = initial();
    let old = decision();
    let mut replacement = old.clone();
    replacement.context.workspace_predecessor = cid(14);
    replacement.payload = vec![1];
    assert!(
        decision_update_request(&p, &state, cid(99), Some(pre(&old)), &replacement, tx(22))
            .is_err()
    );
    assert!(
        decision_update_request(
            &p,
            &state,
            cid(14),
            Some(DecisionPreimage {
                predecessor: cid(99),
                decision: &old
            }),
            &replacement,
            tx(22)
        )
        .is_err()
    );
    let mut different = old.clone();
    different.context.old_delta_commitment = cid(99);
    assert!(
        decision_update_request(
            &p,
            &state,
            cid(14),
            Some(pre(&different)),
            &replacement,
            tx(22)
        )
        .is_err()
    );
    assert!(decision_update_request(&p, &state, cid(7), Some(pre(&old)), &old, tx(22)).is_err());
    let mut wrong = state.clone();
    wrong.phase = RebasePhase::Cancelled { reason: 0 };
    assert!(
        decision_update_request(&p, &wrong, cid(14), Some(pre(&old)), &replacement, tx(22))
            .is_err()
    );
    wrong = state.clone();
    wrong.operation = RebaseOperationId::from_bytes([99; 16]);
    assert!(decision_update_request(&p, &wrong, cid(14), None, &replacement, tx(22)).is_err());
    replacement.decision_profile = 0;
    assert!(decision_update_request(&p, &state, cid(14), None, &replacement, tx(22)).is_err());
}
#[test]
fn mapping_context_and_model_completion_transaction_substitution_refuse() {
    let p = plan();
    let state = initial();
    let decision = decision();
    let valid = applied();
    for field in 0..9 {
        let mut mapping = valid.clone();
        match field {
            0 => mapping.project = ProjectId::from_bytes([99; 16]),
            1 => mapping.operation = RebaseOperationId::from_bytes([99; 16]),
            2 => mapping.plan = cid(99),
            3 => mapping.index = 1,
            4 => mapping.original = cid(99),
            5 => mapping.original_parent = cid(99),
            6 => mapping.mapped_parent = cid(99),
            7 => mapping.decision_blob_id = cid(99),
            _ => mapping.old_delta_commitment = cid(99),
        }
        assert!(
            mapping_completion_request(&p, &state, cid(14), pre(&decision), &mapping, tx(23))
                .is_err(),
            "field {field}"
        );
    }
    assert!(
        mapping_completion_request(&p, &state, cid(14), pre(&decision), &valid, tx(11)).is_err()
    );
    assert!(
        mapping_completion_request(
            &p,
            &state,
            cid(14),
            DecisionPreimage {
                predecessor: cid(99),
                decision: &decision
            },
            &valid,
            tx(23)
        )
        .is_err()
    );
    let mut state = state;
    state.phase = RebasePhase::Cancelled { reason: 0 };
    assert!(
        mapping_completion_request(&p, &state, cid(14), pre(&decision), &valid, tx(23)).is_err()
    );
}
#[test]
fn bad_plan_and_terminal_state_never_produce_a_workspace_request() {
    let mut p = plan();
    p.selected_range_commitment = cid(99);
    assert!(genesis_request(&p, tx(20)).is_err());
    p = plan();
    p.sources.reverse();
    assert!(genesis_request(&p, tx(20)).is_err());
    let p = plan();
    let mut terminal = initial();
    terminal.next_index = 2;
    terminal.phase = RebasePhase::Ready;
    let decision = decision();
    assert!(decision_update_request(&p, &terminal, cid(7), None, &decision, tx(21)).is_err());
    assert!(
        mapping_completion_request(&p, &terminal, cid(14), pre(&decision), &applied(), tx(23))
            .is_err()
    );
}
