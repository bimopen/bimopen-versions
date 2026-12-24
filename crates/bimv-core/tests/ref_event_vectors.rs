// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Hand-framed portable vectors. No native repository/format is created.
use bimv_core::{
    ContentId, Error, ProjectId, RebaseOperationId, TransactionId,
    ref_event::{
        MAX_REF_GUARDS, MAX_REF_UPDATE_EVENT_BYTES, MAX_REF_UPDATE_REQUEST_BYTES, RefGuard,
        RefOnto, RefState, RefUpdateEvent, RefUpdateRequest,
    },
};
fn cid(byte: u8) -> ContentId {
    ContentId::from_bytes([byte; 32])
}
fn guard(branch: &str, state: RefState) -> RefGuard {
    RefGuard {
        branch: branch.into(),
        state,
    }
}
fn fixture() -> RefUpdateRequest {
    RefUpdateRequest {
        project: ProjectId::from_bytes([1; 16]),
        transaction: TransactionId::from_bytes([2; 16]),
        operation: RebaseOperationId::from_bytes([3; 16]),
        source: "main".into(),
        expected_source: RefState::Present(cid(4)),
        replacement_source: RefState::Present(cid(5)),
        plan_checkpoint: cid(6),
        mapping_checkpoint: cid(7),
        ownership_checkpoint: cid(8),
        selected_range_commitment: cid(9),
        archive: "archive/old".into(),
        archive_head: cid(4),
        onto: RefOnto::ObservedHead {
            branch: "upstream".into(),
            revision: cid(10),
        },
        candidate: "candidate/result".into(),
        workspace: "workspace/rebase".into(),
        completion_transaction: TransactionId::from_bytes([11; 16]),
        completion_message: "Apply é".into(),
        read_guards: vec![
            guard("archive/old", RefState::Present(cid(4))),
            guard("candidate/result", RefState::Present(cid(5))),
            guard("extra/absent", RefState::Absent),
            guard("extra/empty", RefState::PresentEmpty),
            guard("upstream", RefState::Present(cid(10))),
            guard("workspace/rebase", RefState::Present(cid(7))),
        ],
    }
}
fn name(out: &mut Vec<u8>, text: &str) {
    out.push(text.len() as u8);
    out.extend(text.as_bytes());
}
fn state(out: &mut Vec<u8>, value: RefState) {
    match value {
        RefState::Absent => out.push(0),
        RefState::PresentEmpty => out.push(1),
        RefState::Present(value) => {
            out.push(2);
            out.extend(value.as_bytes());
        }
    }
}
fn independent_bytes(request: &RefUpdateRequest) -> Vec<u8> {
    // Explicit profile and field order, independent of the implementation's
    // reader, writer, validation helpers and hash-domain methods.
    let mut out = b"GBRU\x00\x01\x01".to_vec();
    out.extend(request.project.as_bytes());
    out.extend(request.transaction.as_bytes());
    out.extend(request.operation.as_bytes());
    name(&mut out, &request.source);
    state(&mut out, request.expected_source);
    state(&mut out, request.replacement_source);
    for id in [
        request.plan_checkpoint,
        request.mapping_checkpoint,
        request.ownership_checkpoint,
        request.selected_range_commitment,
    ] {
        out.extend(id.as_bytes());
    }
    name(&mut out, &request.archive);
    out.extend(request.archive_head.as_bytes());
    match &request.onto {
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
    name(&mut out, &request.candidate);
    name(&mut out, &request.workspace);
    out.extend(request.completion_transaction.as_bytes());
    out.extend((request.completion_message.len() as u16).to_be_bytes());
    out.extend(request.completion_message.as_bytes());
    out.push(request.read_guards.len() as u8);
    for guard in &request.read_guards {
        name(&mut out, &guard.branch);
        state(&mut out, guard.state);
    }
    out
}
fn independent_event(bytes: &[u8]) -> Vec<u8> {
    [
        b"GBRE\x00\x01".as_slice(),
        &(bytes.len() as u32).to_be_bytes(),
        bytes,
    ]
    .concat()
}
fn assert_vector(
    request: RefUpdateRequest,
    request_len: usize,
    request_hash: &str,
    event_hash: &str,
) {
    let raw = independent_bytes(&request);
    assert_eq!(raw.len(), request_len);
    assert_eq!(request.canonical_bytes().unwrap(), raw);
    assert_eq!(RefUpdateRequest::decode(&raw).unwrap(), request);
    assert_eq!(request.commitment().unwrap().to_string(), request_hash);
    assert_eq!(
        ContentId::hash(&[b"bimv/ref-update-request/v1\0".as_slice(), &raw].concat()),
        request.commitment().unwrap()
    );
    let event = RefUpdateEvent::new(request.clone()).unwrap();
    let expected = independent_event(&raw);
    assert_eq!(event.canonical_bytes().unwrap(), expected);
    assert_eq!(expected.len(), request_len + 10);
    assert_eq!(RefUpdateEvent::decode(&expected).unwrap(), event);
    assert_eq!(event.id().unwrap().to_string(), event_hash);
    assert_eq!(
        ContentId::hash(&[b"bimv/ref-update-event/v1\0".as_slice(), &expected].concat()),
        event.id().unwrap()
    );
    assert_ne!(event.id().unwrap(), request.commitment().unwrap());
}
#[test]
fn independently_framed_observed_and_pinned_vectors_include_all_guard_states() {
    assert_vector(
        fixture(),
        615,
        "477ecaf36261283633f2d7984f3a0243936e5ee5d57cf9aa0f54f50a46712c82",
        "5f2547be0ab5f719639e60cef137c24ef4226e55275cdcba3d7ca57d1a5e4f6b",
    );
    let mut pinned = fixture();
    pinned.onto = RefOnto::PinnedRevision { revision: cid(10) };
    pinned
        .read_guards
        .retain(|guard| guard.branch != "upstream");
    assert_vector(
        pinned,
        564,
        "cdd9eba275c546900656f078812805a7ed536ef6367b42198c8e6ca55e8e8897",
        "380849fa174c242ca7226e9101a69c067dc4f71b6c8453f26b4c433f391f3285",
    );
}
fn maximum() -> RefUpdateRequest {
    let mut request = fixture();
    request.source = "s".repeat(128);
    request.archive = "a".repeat(128);
    request.candidate = "c".repeat(128);
    request.workspace = "w".repeat(128);
    let onto = "o".repeat(128);
    request.onto = RefOnto::ObservedHead {
        branch: onto.clone(),
        revision: cid(10),
    };
    request.completion_message = "é".repeat(2048);
    request.read_guards = vec![
        guard(&request.archive, RefState::Present(cid(4))),
        guard(&request.candidate, RefState::Present(cid(5))),
        guard(&onto, RefState::Present(cid(10))),
        guard(&request.workspace, RefState::Present(cid(7))),
    ];
    for index in 0..28 {
        request.read_guards.push(guard(
            &format!("g{index:02}{}", "x".repeat(125)),
            RefState::Present(cid(12)),
        ));
    }
    request
        .read_guards
        .sort_unstable_by(|a, b| a.branch.cmp(&b.branch));
    request
}
#[test]
fn exact_maximum_widths_unicode_and_one_more_are_bounded() {
    assert_eq!(MAX_REF_GUARDS, 32);
    assert_eq!(MAX_REF_UPDATE_REQUEST_BYTES, 10258);
    assert_eq!(MAX_REF_UPDATE_EVENT_BYTES, 10268);
    let request = maximum();
    assert_eq!(request.read_guards.len(), 32);
    assert_vector(
        request.clone(),
        10258,
        "d112afd124f73e8818ec5e20c6a52ddc5646d1461e2e8ac190b3821f4ab63172",
        "6103af86c89e6d28c6dee95291183c7f965b72e68a9758470cd670792146bcca",
    );
    let mut bad = request.clone();
    bad.completion_message.push('x');
    assert!(matches!(bad.validate(), Err(Error::Limit(_))));
    assert!(bad.canonical_bytes().is_err());
    let mut bad = request.clone();
    bad.source.push('x');
    assert!(bad.validate().is_err());
    let mut bad = request.clone();
    bad.read_guards.push(guard("z", RefState::Absent));
    assert!(matches!(bad.validate(), Err(Error::Limit(_))));
    let mut raw = request.canonical_bytes().unwrap();
    raw.push(0);
    assert!(matches!(
        RefUpdateRequest::decode(&raw),
        Err(Error::Integrity(_))
    ));
    let mut event = independent_event(&raw[..raw.len() - 1]);
    event.push(0);
    assert!(RefUpdateEvent::decode(&event).is_err());
}
fn reject(request: RefUpdateRequest) {
    assert!(request.validate().is_err());
    assert!(request.canonical_bytes().is_err());
    assert!(RefUpdateRequest::decode(&independent_bytes(&request)).is_err());
    assert!(RefUpdateEvent::new(request).is_err());
}
#[test]
fn missing_contradictory_duplicate_and_noncanonical_guards_never_normalize() {
    let valid = fixture();
    for name in [
        "archive/old",
        "candidate/result",
        "upstream",
        "workspace/rebase",
    ] {
        let mut request = valid.clone();
        request.read_guards.retain(|guard| guard.branch != name);
        reject(request);
        for value in [
            RefState::Absent,
            RefState::PresentEmpty,
            RefState::Present(cid(99)),
        ] {
            let mut request = valid.clone();
            request
                .read_guards
                .iter_mut()
                .find(|guard| guard.branch == name)
                .unwrap()
                .state = value;
            reject(request);
        }
    }
    let mut request = valid.clone();
    request.read_guards.reverse();
    reject(request);
    let mut request = valid.clone();
    request
        .read_guards
        .insert(1, request.read_guards[0].clone());
    reject(request);
    let mut request = valid.clone();
    request
        .read_guards
        .push(guard("main", RefState::Present(cid(4))));
    request
        .read_guards
        .sort_unstable_by(|a, b| a.branch.cmp(&b.branch));
    reject(request);
    let mut request = valid.clone();
    request.read_guards[2].state = RefState::PresentEmpty;
    assert_ne!(
        request.commitment().unwrap(),
        valid.commitment().unwrap(),
        "absent is not occupied-empty"
    );
    let mut request = valid;
    request.read_guards[2].state = RefState::Present(cid(4));
    assert!(request.validate().is_ok());
}
#[test]
fn publication_roles_source_retention_and_distinct_transaction_semantics_are_strict() {
    let valid = fixture();
    for state in [RefState::Absent, RefState::PresentEmpty] {
        let mut request = valid.clone();
        request.expected_source = state;
        reject(request);
        let mut request = valid.clone();
        request.replacement_source = state;
        reject(request);
    }
    let mut request = valid.clone();
    request.archive_head = cid(99);
    reject(request);
    let mut request = valid.clone();
    request.completion_transaction = request.transaction;
    reject(request);
    for role in 0..4 {
        let mut request = valid.clone();
        match role {
            0 => request.archive = request.source.clone(),
            1 => request.candidate = request.archive.clone(),
            2 => request.workspace = request.candidate.clone(),
            _ => {
                request.onto = RefOnto::ObservedHead {
                    branch: request.workspace.clone(),
                    revision: cid(10),
                }
            }
        }
        reject(request);
    }
    for branch in ["", "../escape", "a//b", "a/..", "café"] {
        let mut request = valid.clone();
        request.source = branch.into();
        reject(request);
    }
    // An explicitly equivalent outcome is shape-valid, not proof that a rebase
    // changed topology or that any private ownership/mapping was established.
    let mut request = valid;
    request.replacement_source = request.expected_source;
    request.read_guards[1].state = request.expected_source;
    assert!(request.validate().is_ok());
}
#[test]
fn malformed_profiles_purpose_tags_lengths_utf8_and_every_truncation_refuse() {
    let raw = independent_bytes(&fixture());
    let event = independent_event(&raw);
    for end in 0..raw.len() {
        assert!(
            RefUpdateRequest::decode(&raw[..end]).is_err(),
            "request prefix {end}"
        );
    }
    for end in 0..event.len() {
        assert!(
            RefUpdateEvent::decode(&event[..end]).is_err(),
            "event prefix {end}"
        );
    }
    for (offset, value) in [
        (0, b'X'),
        (4, 1),
        (5, 2),
        (6, 0),
        (6, 2),
        (55, 0),
        (55, 129),
        (60, 3),
        (93, 255),
        (298, 2),
    ] {
        let mut bad = raw.clone();
        bad[offset] = value;
        assert!(RefUpdateRequest::decode(&bad).is_err(), "offset {offset}");
    }
    // Explicit known fixture offsets: completion message length390, payload392,
    // guard count400. Field limits are checked before owned payload allocations.
    let mut bad = raw.clone();
    bad[390..392].copy_from_slice(&4097u16.to_be_bytes());
    assert!(RefUpdateRequest::decode(&bad).is_err());
    let mut bad = raw.clone();
    bad[392] = 255;
    assert!(RefUpdateRequest::decode(&bad).is_err());
    let mut bad = raw.clone();
    bad[400] = 33;
    assert!(RefUpdateRequest::decode(&bad).is_err());
    let mut bad = raw.clone();
    bad.push(0);
    assert!(RefUpdateRequest::decode(&bad).is_err());
    for (offset, value) in [(0, b'X'), (4, 1), (5, 2)] {
        let mut bad = event.clone();
        bad[offset] = value;
        assert!(RefUpdateEvent::decode(&bad).is_err());
    }
    let mut bad = event.clone();
    bad[6..10].copy_from_slice(&u32::MAX.to_be_bytes());
    assert!(RefUpdateEvent::decode(&bad).is_err());
    let mut bad = event;
    bad.push(0);
    assert!(RefUpdateEvent::decode(&bad).is_err());
    assert!(RefUpdateRequest::decode(&[0; MAX_REF_UPDATE_REQUEST_BYTES + 1]).is_err());
    assert!(RefUpdateEvent::decode(&[0; MAX_REF_UPDATE_EVENT_BYTES + 1]).is_err());
}
#[test]
fn independently_changed_context_and_guard_fields_change_commitments() {
    let valid = fixture();
    let original = valid.commitment().unwrap();
    for field in 0..15 {
        let mut request = valid.clone();
        match field {
            0 => request.project = ProjectId::from_bytes([20; 16]),
            1 => request.transaction = TransactionId::from_bytes([20; 16]),
            2 => request.operation = RebaseOperationId::from_bytes([20; 16]),
            3 => request.source = "other-main".into(),
            4 => request.plan_checkpoint = cid(20),
            5 => {
                request.mapping_checkpoint = cid(20);
                request.read_guards[5].state = RefState::Present(cid(20));
            }
            6 => request.ownership_checkpoint = cid(20),
            7 => request.selected_range_commitment = cid(20),
            8 => {
                request.expected_source = RefState::Present(cid(20));
                request.archive_head = cid(20);
                request.read_guards[0].state = RefState::Present(cid(20));
            }
            9 => {
                request.replacement_source = RefState::Present(cid(20));
                request.read_guards[1].state = RefState::Present(cid(20));
            }
            10 => {
                request.onto = RefOnto::ObservedHead {
                    branch: "upstream".into(),
                    revision: cid(20),
                };
                request.read_guards[4].state = RefState::Present(cid(20));
            }
            11 => request.completion_transaction = TransactionId::from_bytes([20; 16]),
            12 => request.completion_message.push('!'),
            13 => request.read_guards[2].state = RefState::PresentEmpty,
            _ => {
                request.onto = RefOnto::PinnedRevision { revision: cid(10) };
                request.read_guards.remove(4);
            }
        }
        assert_ne!(
            request.commitment().unwrap(),
            original,
            "context field {field}"
        );
        let raw = independent_bytes(&request);
        assert_eq!(RefUpdateRequest::decode(&raw).unwrap(), request);
    }
}
#[test]
fn portable_operation_id_and_json_inputs_cannot_bypass_canonical_validation() {
    let id = RebaseOperationId::from_bytes([0xab; 16]);
    assert_eq!(id.to_string().parse::<RebaseOperationId>().unwrap(), id);
    assert!(
        id.to_string()
            .to_uppercase()
            .parse::<RebaseOperationId>()
            .is_err()
    );
    let valid = fixture();
    let mut json = serde_json::to_value(&valid).unwrap();
    json["unknown"] = true.into();
    assert!(serde_json::from_value::<RefUpdateRequest>(json).is_err());
    let mut json = serde_json::to_value(&valid).unwrap();
    json["read_guards"] = serde_json::json!([]);
    let invalid: RefUpdateRequest = serde_json::from_value(json).unwrap();
    assert!(invalid.canonical_bytes().is_err());
}
