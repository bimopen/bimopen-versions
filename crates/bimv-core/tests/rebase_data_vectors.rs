// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Independently hand-framed portable workspace vectors and typed transitions.
use bimv_core::{
    ContentId, ElementId, Error, ProjectId, RebaseOperationId, TransactionId,
    rebase_data::{
        self, MappingOutcome, OriginalDeltaEntry, RebaseDecision, RebaseMapping, RebaseMode,
        RebasePhase, RebasePlan, RebasePublication, RebaseState, RebaseStepContext, SkipReason,
    },
    ref_event::{RefGuard, RefOnto, RefState, RefUpdateEvent, RefUpdateRequest},
};
fn cid(byte: u8) -> ContentId {
    ContentId::from_bytes([byte; 32])
}
fn hash(text: &str) -> ContentId {
    text.parse().unwrap()
}
fn project() -> ProjectId {
    ProjectId::from_bytes([1; 16])
}
fn operation() -> RebaseOperationId {
    RebaseOperationId::from_bytes([2; 16])
}
fn range() -> ContentId {
    hash("abb9f8c9e5e55993c39c8a3a2a31be24a0a21b716a16c80f0e6f7eebdfdf35da")
}
fn plan_id() -> ContentId {
    hash("c1be32402f4edcd148c54e68cf93be9e8f47fffe739c96424dc2614b21b83be8")
}
fn plan() -> RebasePlan {
    RebasePlan {
        project: project(),
        operation: operation(),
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
        operation: operation(),
        plan: plan_id(),
        selected_range_commitment: range(),
        next_index: 0,
        mapped_tip: cid(6),
        mapping_digest: hash("f8aa0e0ab8f4ec2f3d5b89793aa4c5647525510aea7d1df4d54c19cfe876f7e5"),
        phase: RebasePhase::Active,
    }
}
fn ready() -> RebaseState {
    RebaseState {
        next_index: 2,
        mapped_tip: cid(10),
        mapping_digest: hash("80a9ad9759b5541b60c2c8d47b9d7ca1c47694180848e5825864c7880341cdca"),
        phase: RebasePhase::Ready,
        ..initial()
    }
}
fn step() -> RebaseStepContext {
    RebaseStepContext {
        project: project(),
        operation: operation(),
        plan: plan_id(),
        selected_range_commitment: range(),
        index: 0,
        original: cid(4),
        original_parent: cid(3),
        mapped_parent: cid(6),
        workspace_predecessor: cid(7),
        old_delta_commitment: cid(8),
        adapter_context_commitment: cid(9),
    }
}
fn decision() -> RebaseDecision {
    RebaseDecision {
        context: step(),
        decision_profile: 1,
        payload: vec![0, 255, 0xc1],
    }
}
fn applied() -> RebaseMapping {
    RebaseMapping {
        project: project(),
        operation: operation(),
        plan: plan_id(),
        index: 0,
        original: cid(4),
        original_parent: cid(3),
        mapped_parent: cid(6),
        decision_blob_id: hash("9f2e09b1ed288576cb6b1bb3cb3a7183b149cb9750dba328a06366f22ecd5123"),
        old_delta_commitment: cid(8),
        outcome: MappingOutcome::Applied {
            result_revision: cid(10),
            model_transaction: TransactionId::from_bytes([11; 16]),
            request_commitment: cid(12),
        },
    }
}
fn skipped() -> RebaseMapping {
    RebaseMapping {
        index: 1,
        original: cid(5),
        original_parent: cid(4),
        mapped_parent: cid(10),
        decision_blob_id: cid(13),
        old_delta_commitment: cid(14),
        outcome: MappingOutcome::Skipped {
            equivalent_revision: cid(10),
            reason: SkipReason::EmptyResolvedDelta,
        },
        ..applied()
    }
}
fn event() -> RefUpdateEvent {
    RefUpdateEvent::new(RefUpdateRequest {
        project: project(),
        transaction: TransactionId::from_bytes([15; 16]),
        operation: operation(),
        source: "main".into(),
        expected_source: RefState::Present(cid(5)),
        replacement_source: RefState::Present(cid(10)),
        plan_checkpoint: cid(7),
        mapping_checkpoint: cid(16),
        ownership_checkpoint: cid(7),
        selected_range_commitment: range(),
        archive: "archive".into(),
        archive_head: cid(5),
        onto: plan().onto,
        candidate: "candidate".into(),
        workspace: "workspace".into(),
        completion_transaction: TransactionId::from_bytes([17; 16]),
        completion_message: "Complete é".into(),
        read_guards: vec![
            RefGuard {
                branch: "archive".into(),
                state: RefState::Present(cid(5)),
            },
            RefGuard {
                branch: "candidate".into(),
                state: RefState::Present(cid(10)),
            },
            RefGuard {
                branch: "upstream".into(),
                state: RefState::Present(cid(6)),
            },
            RefGuard {
                branch: "workspace".into(),
                state: RefState::Present(cid(16)),
            },
        ],
    })
    .unwrap()
}
fn name(out: &mut Vec<u8>, text: &str) {
    out.push(text.len() as u8);
    out.extend(text.as_bytes());
}
fn context(out: &mut Vec<u8>) {
    out.extend([1; 16]);
    out.extend([2; 16]);
    out.extend(plan_id().as_bytes());
}
fn manual_plan(plan: &RebasePlan) -> Vec<u8> {
    let mut out = b"GBRP\0\x01".to_vec();
    out.extend(plan.project.as_bytes());
    out.extend(plan.operation.as_bytes());
    out.extend(plan.adapter_profile.to_be_bytes());
    out.extend(plan.native_codec.to_be_bytes());
    out.extend(plan.projection.to_be_bytes());
    out.push(0);
    name(&mut out, &plan.source);
    out.extend(plan.original_tip.as_bytes());
    out.extend(plan.boundary.as_bytes());
    match &plan.onto {
        RefOnto::ObservedHead { branch, revision } => {
            out.push(0);
            out.extend(revision.as_bytes());
            name(&mut out, branch);
        }
        RefOnto::PinnedRevision { revision } => {
            out.push(1);
            out.extend(revision.as_bytes());
        }
    }
    name(&mut out, &plan.candidate);
    name(&mut out, &plan.archive);
    name(&mut out, &plan.workspace);
    out.extend((plan.sources.len() as u32).to_be_bytes());
    for id in &plan.sources {
        out.extend(id.as_bytes());
    }
    out.extend(plan.selected_range_commitment.as_bytes());
    out
}
fn manual_state(state: &RebaseState) -> Vec<u8> {
    let mut out = b"GBRS\0\x01".to_vec();
    context(&mut out);
    out.extend(range().as_bytes());
    out.extend(state.next_index.to_be_bytes());
    out.extend(state.mapped_tip.as_bytes());
    out.extend(state.mapping_digest.as_bytes());
    match state.phase {
        RebasePhase::Active => out.push(0),
        RebasePhase::Ready => out.push(1),
        RebasePhase::Published {
            event_transaction,
            event_id,
            source_old_tip,
            source_new_tip,
        } => {
            out.push(2);
            out.extend(event_transaction.as_bytes());
            out.extend(event_id.as_bytes());
            out.extend(source_old_tip.as_bytes());
            out.extend(source_new_tip.as_bytes());
        }
        RebasePhase::Cancelled { reason } => {
            out.push(3);
            out.push(reason);
        }
    }
    out
}
fn manual_decision() -> Vec<u8> {
    let mut out = b"GBRD\0\x01".to_vec();
    context(&mut out);
    out.extend(range().as_bytes());
    out.extend(0u32.to_be_bytes());
    for value in [4, 3, 6, 7, 8, 9] {
        out.extend([value; 32]);
    }
    out.extend(1u16.to_be_bytes());
    out.extend(3u32.to_be_bytes());
    out.extend([0, 255, 0xc1]);
    out
}
fn manual_mapping(mapping: &RebaseMapping) -> Vec<u8> {
    let mut out = b"GBRM\0\x01".to_vec();
    context(&mut out);
    out.extend(mapping.index.to_be_bytes());
    for value in [
        mapping.original,
        mapping.original_parent,
        mapping.mapped_parent,
        mapping.decision_blob_id,
        mapping.old_delta_commitment,
    ] {
        out.extend(value.as_bytes());
    }
    match mapping.outcome {
        MappingOutcome::Applied {
            result_revision,
            model_transaction,
            request_commitment,
        } => {
            out.push(0);
            out.extend(result_revision.as_bytes());
            out.extend(model_transaction.as_bytes());
            out.extend(request_commitment.as_bytes());
        }
        MappingOutcome::Skipped {
            equivalent_revision,
            ..
        } => {
            out.push(1);
            out.extend(equivalent_revision.as_bytes());
            out.push(0);
        }
    }
    out
}
fn publication() -> RebasePublication {
    RebasePublication {
        project: project(),
        operation: operation(),
        plan: plan_id(),
        selected_range_commitment: range(),
        plan_checkpoint: cid(7),
        mapping_checkpoint: cid(16),
        event_transaction: TransactionId::from_bytes([15; 16]),
        event_id: hash("30c65cc5bd00ed6a894e5b5889e5944cf7f6feb587e16e1d70ea4ad84d4d04f6"),
        source_old_tip: cid(5),
        source_new_tip: cid(10),
        archive: "archive".into(),
        archive_head: cid(5),
    }
}
fn manual_publication() -> Vec<u8> {
    let mut out = b"GBRF\0\x01".to_vec();
    context(&mut out);
    out.extend(range().as_bytes());
    out.extend([7; 32]);
    out.extend([16; 32]);
    out.extend([15; 16]);
    out.extend(publication().event_id.as_bytes());
    out.extend([5; 32]);
    out.extend([10; 32]);
    name(&mut out, "archive");
    out.extend([5; 32]);
    out
}
#[test]
fn independent_plan_range_and_record_key_vectors_are_exact() {
    let plan = plan();
    let raw = manual_plan(&plan);
    assert_eq!(raw.len(), 288);
    assert_eq!(plan.canonical_bytes().unwrap(), raw);
    assert_eq!(RebasePlan::decode(&raw).unwrap(), plan);
    assert_eq!(plan.id().unwrap(), plan_id());
    assert_eq!(
        ContentId::hash(&raw).to_string(),
        "5bb1e2c8c3cc8e4272100d39dac02d8c4a6526f6082767084e10f8dbc68661f1"
    );
    assert_eq!(
        plan.blob_id().unwrap().to_string(),
        "d7f18a72ce2137aceeb8e74e222d0536c42c39021281ad7afb63a49c093143ed"
    );
    let expected = [
        b"bimv/rebase-range/v1\0".as_slice(),
        &[1; 16],
        &[2; 16],
        &[0],
        &[3; 32],
        &2u32.to_be_bytes(),
        &[4; 32],
        &[5; 32],
    ]
    .concat();
    assert_eq!(ContentId::hash(&expected), range());
    assert_eq!(
        rebase_data::range_commitment(project(), operation(), cid(3), &[cid(4), cid(5)]).unwrap(),
        range()
    );
    for (actual, expected) in [
        (rebase_data::plan_key(), "18878298ef9543c50ee61f1ddfb99b33"),
        (rebase_data::state_key(), "818d95e6a1e3c594ae0e9de93e689479"),
        (
            rebase_data::publication_key(),
            "a86d210277e26f9d93765f6ca03a705d",
        ),
        (
            rebase_data::mapping_key(0).unwrap(),
            "89293bacd81ba8890f4555891864d4b3",
        ),
        (
            rebase_data::decision_key(0).unwrap(),
            "94d29501d24f8261191d245c8615ce91",
        ),
    ] {
        assert_eq!(actual.to_string(), expected);
    }
    let keys = rebase_data::workspace_keys(4096).unwrap();
    assert_eq!(keys.len(), 8195);
    assert!(keys.windows(2).all(|pair| pair[0] < pair[1]));
    assert!(rebase_data::mapping_key(4096).is_err());
    assert!(rebase_data::decision_key(u32::MAX).is_err());
    assert!(rebase_data::workspace_keys(0).is_err());
    assert!(rebase_data::workspace_keys(4097).is_err());
}
#[test]
fn independent_state_decision_and_mapping_vectors_preserve_blob_identity() {
    let state = initial();
    assert_eq!(state.canonical_bytes().unwrap(), manual_state(&state));
    assert_eq!(RebaseState::decode(&manual_state(&state)).unwrap(), state);
    assert_eq!(
        state.blob_id().unwrap().to_string(),
        "267088d4994343258c9b46cd4bb073a67a9909e0e4184717c31fd442c9158004"
    );
    let decision = decision();
    let raw = manual_decision();
    assert_eq!(raw.len(), 307);
    assert_eq!(decision.canonical_bytes().unwrap(), raw);
    assert_eq!(RebaseDecision::decode(&raw).unwrap(), decision);
    assert_eq!(
        decision.blob_id().unwrap().to_string(),
        "9f2e09b1ed288576cb6b1bb3cb3a7183b149cb9750dba328a06366f22ecd5123"
    );
    for (mapping, len, expected) in [
        (
            applied(),
            315,
            "9817c58b62de6452c291719578c4e34ed1f9443c512627329e46bc471779d6a5",
        ),
        (
            skipped(),
            268,
            "a6e883fa1185310c32f6fb12da6c7c65b485619b3f8ca8aa094e586dfda64af1",
        ),
    ] {
        let raw = manual_mapping(&mapping);
        assert_eq!(raw.len(), len);
        assert_eq!(mapping.canonical_bytes().unwrap(), raw);
        assert_eq!(RebaseMapping::decode(&raw).unwrap(), mapping);
        assert_eq!(mapping.blob_id().unwrap().to_string(), expected);
    }
    assert_eq!(
        rebase_data::empty_mapping_digest(plan_id()),
        initial().mapping_digest
    );
    let next = applied().next_state(&plan(), &initial()).unwrap();
    assert_eq!(next.next_index, 1);
    assert_eq!(next.mapped_tip, cid(10));
    assert_eq!(
        next.mapping_digest.to_string(),
        "3a1aa6e5d45efecb7116cc9bccf91bce27053cd292d725124bde567e86305d6a"
    );
    assert_eq!(skipped().next_state(&plan(), &next).unwrap(), ready());
    assert_eq!(
        ready().blob_id().unwrap().to_string(),
        "e38048528c7cd05fae2c1870d8513b00bd6fef27151df6c257f933f9b61932d1"
    );
}
#[test]
fn exact_event_completion_is_derived_without_adapter_or_identity_cycle() {
    let event = event();
    assert_eq!(event.id().unwrap(), publication().event_id);
    let request =
        rebase_data::publication_completion_request(&plan(), cid(7), &ready(), cid(16), &event)
            .unwrap();
    assert_eq!(request.branch, "workspace");
    assert_eq!(request.transaction, TransactionId::from_bytes([17; 16]));
    assert_eq!(request.expected_head, Some(cid(16)));
    assert_eq!(request.message, "Complete é");
    assert_eq!(request.changes.len(), 2);
    assert!(request.changes[0].element < request.changes[1].element);
    let published = RebaseState {
        phase: RebasePhase::Published {
            event_transaction: publication().event_transaction,
            event_id: publication().event_id,
            source_old_tip: cid(5),
            source_new_tip: cid(10),
        },
        ..ready()
    };
    let state_bytes = manual_state(&published);
    let pub_bytes = manual_publication();
    assert_eq!(published.canonical_bytes().unwrap(), state_bytes);
    assert_eq!(publication().canonical_bytes().unwrap(), pub_bytes);
    assert_eq!(
        RebasePublication::decode(&pub_bytes).unwrap(),
        publication()
    );
    assert_eq!(
        publication().blob_id().unwrap().to_string(),
        "57850e4960a5db490e6b3b5f4ba2a265d09efa6f9154b4c0604512b73a1b2489"
    );
    assert_eq!(
        published.blob_id().unwrap().to_string(),
        "47436a9f78fa9063735648f32a09f9bd710962924dfcb06c0ffe50ce0d670583"
    );
    let mut expected = b"bimv/local-draft-request/v1\0".to_vec();
    expected.extend([1; 16]);
    expected.extend([17; 16]);
    expected.extend(9u64.to_be_bytes());
    expected.extend(b"workspace");
    expected.push(1);
    expected.extend([16; 32]);
    expected.extend(11u64.to_be_bytes());
    expected.extend("Complete é".as_bytes());
    expected.extend(2u64.to_be_bytes());
    let mut changes = vec![
        (
            rebase_data::state_key(),
            Some(hash(
                "e38048528c7cd05fae2c1870d8513b00bd6fef27151df6c257f933f9b61932d1",
            )),
            state_bytes,
        ),
        (rebase_data::publication_key(), None, pub_bytes),
    ];
    changes.sort_unstable_by_key(|entry| entry.0);
    for (key, old, new) in changes {
        let actual = request
            .changes
            .iter()
            .find(|change| change.element == key)
            .unwrap();
        assert_eq!(actual.expected, old);
        assert_eq!(actual.value, Some(new.clone()));
        expected.extend(key.as_bytes());
        match old {
            None => expected.push(0),
            Some(old) => {
                expected.push(1);
                expected.extend(old.as_bytes());
            }
        }
        expected.push(1);
        expected.extend((new.len() as u64).to_be_bytes());
        expected.extend(new);
    }
    assert_eq!(expected.len(), 822);
    assert_eq!(
        bimv_core::draft::request_bytes(project(), &request, bimv_core::Limits::default()).unwrap(),
        expected
    );
    assert_eq!(
        ContentId::hash(&expected).to_string(),
        "e78985a7322085f83849c2a952fc7e6320d2c23f6b7e898dc3151943eb9a08d0"
    );
}
#[test]
fn original_delta_exact_vector_distinguishes_absent_and_empty_blob() {
    let empty_blob = ContentId::hash(b"GB\x01\x00");
    let changes = [
        OriginalDeltaEntry {
            element: ElementId::from_bytes([1; 16]),
            old: None,
            new: Some(empty_blob),
        },
        OriginalDeltaEntry {
            element: ElementId::from_bytes([2; 16]),
            old: Some(cid(20)),
            new: None,
        },
        OriginalDeltaEntry {
            element: ElementId::from_bytes([3; 16]),
            old: Some(cid(21)),
            new: Some(cid(22)),
        },
    ];
    let bytes = [
        b"bimv/rebase-original-delta/v1\0".as_slice(),
        &[1; 16],
        &[3; 32],
        &[4; 32],
        &3u32.to_be_bytes(),
        &[1; 16],
        &[0, 1],
        empty_blob.as_bytes(),
        &[2; 16],
        &[1],
        &[20; 32],
        &[0],
        &[3; 16],
        &[1],
        &[21; 32],
        &[1],
        &[22; 32],
    ]
    .concat();
    assert_eq!(bytes.len(), 296);
    assert_eq!(
        ContentId::hash(&bytes).to_string(),
        "defa105b615e0590371443ae7d91433b90b45a8de4f2801befb935c9b841abf5"
    );
    assert_eq!(
        rebase_data::original_delta_commitment(project(), cid(3), cid(4), &changes, 3).unwrap(),
        ContentId::hash(&bytes)
    );
    assert!(matches!(
        rebase_data::original_delta_commitment(project(), cid(3), cid(4), &changes, 2),
        Err(Error::Limit(_))
    ));
    let mut bad = changes;
    bad.swap(0, 1);
    assert!(rebase_data::original_delta_commitment(project(), cid(3), cid(4), &bad, 3).is_err());
    let mut bad = changes;
    bad[1].element = bad[0].element;
    assert!(rebase_data::original_delta_commitment(project(), cid(3), cid(4), &bad, 3).is_err());
    let mut bad = changes;
    bad[0].new = None;
    assert!(rebase_data::original_delta_commitment(project(), cid(3), cid(4), &bad, 3).is_err());
    assert!(rebase_data::original_delta_commitment(project(), cid(4), cid(4), &[], 0).is_err());
    assert!(rebase_data::original_delta_commitment(project(), cid(3), cid(4), &[], 0).is_ok());
}
#[test]
fn all_record_truncations_unknown_profiles_tags_and_trailing_bytes_refuse() {
    type DecodeCase = (Vec<u8>, fn(&[u8]) -> bool);
    let cases: Vec<DecodeCase> = vec![
        (manual_plan(&plan()), |bytes| {
            RebasePlan::decode(bytes).is_err()
        }),
        (manual_state(&initial()), |bytes| {
            RebaseState::decode(bytes).is_err()
        }),
        (manual_decision(), |bytes| {
            RebaseDecision::decode(bytes).is_err()
        }),
        (manual_mapping(&applied()), |bytes| {
            RebaseMapping::decode(bytes).is_err()
        }),
        (manual_mapping(&skipped()), |bytes| {
            RebaseMapping::decode(bytes).is_err()
        }),
        (manual_publication(), |bytes| {
            RebasePublication::decode(bytes).is_err()
        }),
    ];
    for (raw, reject) in cases {
        for end in 0..raw.len() {
            assert!(reject(&raw[..end]), "prefix {end}");
        }
        for offset in [0, 4, 5] {
            let mut bad = raw.clone();
            bad[offset] = 255;
            assert!(reject(&bad));
        }
        let mut bad = raw;
        bad.push(0);
        assert!(reject(&bad));
    }
    let mut raw = manual_plan(&plan());
    raw[48] = 1;
    assert!(RebasePlan::decode(&raw).is_err());
    let mut raw = manual_plan(&plan());
    raw[49] = 129;
    assert!(RebasePlan::decode(&raw).is_err());
    let mut raw = manual_plan(&plan());
    raw[118] = 2;
    assert!(RebasePlan::decode(&raw).is_err());
    let mut raw = manual_plan(&plan());
    raw[188..192].copy_from_slice(&u32::MAX.to_be_bytes());
    assert!(RebasePlan::decode(&raw).is_err());
    let mut raw = manual_state(&initial());
    raw[170] = 255;
    assert!(RebaseState::decode(&raw).is_err());
    let mut raw = manual_decision();
    raw[300..304].copy_from_slice(&u32::MAX.to_be_bytes());
    assert!(RebaseDecision::decode(&raw).is_err());
    let mut raw = manual_mapping(&applied());
    raw[234] = 2;
    assert!(RebaseMapping::decode(&raw).is_err());
    let mut raw = manual_mapping(&skipped());
    raw[267] = 1;
    assert!(RebaseMapping::decode(&raw).is_err());
    let mut raw = manual_publication();
    raw[278] = 129;
    assert!(RebasePublication::decode(&raw).is_err());
}
#[test]
fn bounded_plan_and_payload_limits_are_checked_before_owned_copies() {
    let raw = manual_plan(&plan());
    assert!(RebasePlan::decode_with_limits(&raw, 2, raw.len()).is_ok());
    assert!(matches!(
        RebasePlan::decode_with_limits(&raw, 1, raw.len()),
        Err(Error::Limit(_))
    ));
    assert!(matches!(
        RebasePlan::decode_with_limits(&raw, 2, raw.len() - 1),
        Err(Error::Limit(_))
    ));
    assert!(RebasePlan::decode_with_limits(&raw, 4097, rebase_data::MAX_PLAN_BYTES).is_err());
    let mut maximum = plan();
    maximum.sources = (1u128..=4096)
        .map(|value| {
            let mut bytes = [0; 32];
            bytes[..16].copy_from_slice(&value.to_be_bytes());
            ContentId::from_bytes(bytes)
        })
        .collect();
    maximum.original_tip = *maximum.sources.last().unwrap();
    maximum.selected_range_commitment =
        rebase_data::range_commitment(project(), operation(), maximum.boundary, &maximum.sources)
            .unwrap();
    let raw = maximum.canonical_bytes().unwrap();
    assert_eq!(RebasePlan::decode(&raw).unwrap(), maximum);
    assert!(RebasePlan::decode_with_limits(&raw, 4095, rebase_data::MAX_PLAN_BYTES).is_err());
    maximum.sources.push(cid(99));
    assert!(maximum.validate().is_err());
    let raw = manual_decision();
    assert!(RebaseDecision::decode_with_payload_limit(&raw, 3).is_ok());
    assert!(matches!(
        RebaseDecision::decode_with_payload_limit(&raw, 2),
        Err(Error::Limit(_))
    ));
    let mut maximum = decision();
    maximum.payload = vec![0xC1; rebase_data::MAX_DECISION_PAYLOAD_BYTES];
    let raw = maximum.canonical_bytes().unwrap();
    assert_eq!(raw.len(), rebase_data::MAX_DECISION_BYTES);
    assert_eq!(RebaseDecision::decode(&raw).unwrap(), maximum);
    assert!(
        RebaseDecision::decode_with_payload_limit(
            &raw,
            rebase_data::MAX_DECISION_PAYLOAD_BYTES - 1
        )
        .is_err()
    );
    maximum.payload.push(0);
    assert!(maximum.canonical_bytes().is_err());
    assert!(RebasePlan::decode(&vec![0; rebase_data::MAX_PLAN_BYTES + 1]).is_err());
    assert!(RebaseState::decode(&vec![0; rebase_data::MAX_SMALL_RECORD_BYTES + 1]).is_err());
}
#[test]
fn typed_shape_and_state_context_cannot_skip_missing_mapping_or_retarget_steps() {
    let plan = plan();
    initial().validate_for(&plan).unwrap();
    ready().validate_for(&plan).unwrap();
    step().validate_for(&plan, &initial(), cid(7)).unwrap();
    let mut state = initial();
    state.phase = RebasePhase::Ready;
    assert!(state.validate_for(&plan).is_err());
    let mut state = ready();
    state.next_index = 1;
    assert!(state.validate_for(&plan).is_err());
    let mut state = initial();
    state.mapped_tip = cid(99);
    assert!(state.validate_for(&plan).is_err());
    let mut state = initial();
    state.mapping_digest = cid(99);
    assert!(state.validate_for(&plan).is_err());
    let mut state = initial();
    state.phase = RebasePhase::Cancelled { reason: 1 };
    assert!(state.validate().is_err());
    let mut context = step();
    context.original_parent = cid(99);
    assert!(context.validate_for(&plan, &initial(), cid(7)).is_err());
    let mut context = step();
    context.workspace_predecessor = cid(99);
    assert!(context.validate_for(&plan, &initial(), cid(7)).is_err());
    let mut context = step();
    context.adapter_context_commitment = cid(99);
    assert!(
        context.validate_for(&plan, &initial(), cid(7)).is_ok(),
        "opaque adapter bytes are not a core semantic certificate"
    );
    let mut mapping = applied();
    mapping.index = 1;
    assert!(mapping.next_state(&plan, &initial()).is_err());
    let mut mapping = applied();
    mapping.mapped_parent = cid(99);
    assert!(mapping.next_state(&plan, &initial()).is_err());
    let mut mapping = skipped();
    mapping.outcome = MappingOutcome::Skipped {
        equivalent_revision: cid(99),
        reason: SkipReason::EmptyResolvedDelta,
    };
    assert!(mapping.validate().is_err());
    assert!(applied().next_state(&plan, &ready()).is_err());
    let mut invalid_plan = plan.clone();
    invalid_plan.sources.reverse();
    assert!(invalid_plan.validate().is_err());
    let mut invalid_plan = plan.clone();
    invalid_plan.sources[1] = invalid_plan.sources[0];
    assert!(invalid_plan.validate().is_err());
    let mut invalid_plan = plan;
    invalid_plan.candidate = invalid_plan.archive.clone();
    assert!(invalid_plan.validate().is_err());
}
#[test]
fn publication_template_refuses_changed_context_and_non_ready_mapping() {
    let plan = plan();
    let event = event();
    assert!(
        rebase_data::publication_completion_request(&plan, cid(7), &initial(), cid(16), &event)
            .is_err()
    );
    assert!(
        rebase_data::publication_completion_request(&plan, cid(99), &ready(), cid(16), &event)
            .is_err()
    );
    assert!(
        rebase_data::publication_completion_request(&plan, cid(7), &ready(), cid(99), &event)
            .is_err()
    );
    for field in 0..5 {
        let mut changed = event.clone();
        match field {
            0 => changed.request.ownership_checkpoint = cid(99),
            1 => changed.request.plan_checkpoint = cid(99),
            2 => changed.request.selected_range_commitment = cid(99),
            3 => changed.request.source = "another".into(),
            _ => changed.request.operation = RebaseOperationId::from_bytes([99; 16]),
        }
        assert!(
            rebase_data::publication_completion_request(&plan, cid(7), &ready(), cid(16), &changed)
                .is_err()
        );
    }
    let mut changed = event;
    changed.request.completion_message = "A different explicit completion".into();
    let request =
        rebase_data::publication_completion_request(&plan, cid(7), &ready(), cid(16), &changed)
            .unwrap();
    assert_eq!(request.message, changed.request.completion_message);
    assert_ne!(
        changed.id().unwrap(),
        publication().event_id,
        "changed event input has a distinct identity, not a retry authorization"
    );
}

#[test]
fn original_revision_is_not_fresh_applied_but_new_mapping_is_repeatable() {
    let mapping = applied();
    let expected = mapping.next_state(&plan(), &initial()).unwrap();
    let retained_bytes = mapping.canonical_bytes().unwrap();
    let retained = RebaseMapping::decode(&retained_bytes).unwrap();
    assert_eq!(retained, mapping);
    assert_eq!(retained.next_state(&plan(), &initial()).unwrap(), expected);
    assert_ne!(
        match retained.outcome {
            MappingOutcome::Applied {
                result_revision, ..
            } => result_revision,
            _ => unreachable!("applied fixture"),
        },
        retained.original
    );
    // Portable deterministic revalidation remains valid for the original new
    // outcome. This is not a native transaction retry/closure qualification.
    let mut old_result = mapping;
    old_result.outcome = MappingOutcome::Applied {
        result_revision: old_result.original,
        model_transaction: TransactionId::from_bytes([11; 16]),
        request_commitment: cid(12),
    };
    assert!(old_result.validate().is_err());
    assert!(old_result.canonical_bytes().is_err());
    assert!(RebaseMapping::decode(&manual_mapping(&old_result)).is_err());
    assert!(old_result.next_state(&plan(), &initial()).is_err());
}
