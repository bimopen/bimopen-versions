// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Independently framed old/new request vectors; no native storage is required.
use gitb_core::{
    Change, CommitRequest, ContentId, ElementId, Error, Limits, ProjectId, TransactionId,
    merge_commit::{MergeCommitRequest, request_bytes},
};
fn project() -> ProjectId {
    ProjectId::from_bytes([1; 16])
}
fn cid(byte: u8) -> ContentId {
    ContentId::from_bytes([byte; 32])
}
fn request() -> MergeCommitRequest {
    MergeCommitRequest {
        branch: "main".into(),
        transaction: TransactionId::from_bytes([2; 16]),
        expected_head: cid(9),
        additional_parents: vec![cid(3)],
        changes: vec![
            Change {
                element: ElementId::from_bytes([8; 16]),
                expected: None,
                value: Some(Vec::new()),
            },
            Change {
                element: ElementId::from_bytes([7; 16]),
                expected: Some(cid(5)),
                value: None,
            },
            Change {
                element: ElementId::from_bytes([4; 16]),
                expected: Some(cid(6)),
                value: Some(vec![0, 255, 193]),
            },
        ],
        message: "Aé".into(),
    }
}
fn framed_changes() -> Vec<u8> {
    // Explicit ascending IDs4,7,8; absent, present-empty and delete differ.
    [
        3u64.to_be_bytes().as_slice(),
        &[4; 16],
        &[1],
        &[6; 32],
        &[1],
        &3u64.to_be_bytes(),
        &[0, 255, 193],
        &[7; 16],
        &[1],
        &[5; 32],
        &[0],
        &[8; 16],
        &[0],
        &[1],
        &0u64.to_be_bytes(),
    ]
    .concat()
}
#[test]
fn frozen_legacy_and_two_parent_merge_preimages_are_distinct_and_exact() {
    let merge = request();
    let expected = [
        b"gitb/local-merge-request/v2\0".as_slice(),
        &[1; 16],
        &[2; 16],
        &4u64.to_be_bytes(),
        b"main",
        &[9; 32],
        &[1],
        &[3; 32],
        &3u64.to_be_bytes(),
        b"A\xc3\xa9",
        &framed_changes(),
    ]
    .concat();
    let actual = request_bytes(project(), &merge, Limits::default()).unwrap();
    assert_eq!(actual, expected);
    assert_eq!(
        ContentId::hash(&actual).to_string(),
        "507ab30331cdfcf9da46ea88f8f8a529a913c08cf2a50952cbac6c2be4860f18"
    );
    let legacy = CommitRequest {
        branch: merge.branch,
        transaction: merge.transaction,
        expected_head: Some(merge.expected_head),
        changes: merge.changes,
        message: merge.message,
    };
    let expected = [
        b"gitb/local-draft-request/v1\0".as_slice(),
        &[1; 16],
        &[2; 16],
        &4u64.to_be_bytes(),
        b"main",
        &[1],
        &[9; 32],
        &3u64.to_be_bytes(),
        b"A\xc3\xa9",
        &framed_changes(),
    ]
    .concat();
    let actual = gitb_core::draft::request_bytes(project(), &legacy, Limits::default()).unwrap();
    assert_eq!(actual, expected);
    assert_eq!(
        ContentId::hash(&actual).to_string(),
        "c1572dacf1cb1e3c366951afe42f4b0592cd304157d90996d833efc77869925e"
    );
}
#[test]
fn eight_parent_empty_merge_and_unicode_maximum_vectors_are_exact() {
    let mut merge = request();
    merge.additional_parents = (1..=7).map(cid).collect();
    merge.changes.clear();
    merge.message.clear();
    let mut expected = [
        b"gitb/local-merge-request/v2\0".as_slice(),
        &[1; 16],
        &[2; 16],
        &4u64.to_be_bytes(),
        b"main",
        &[9; 32],
        &[7],
    ]
    .concat();
    for byte in 1..=7 {
        expected.extend([byte; 32]);
    }
    expected.extend(0u64.to_be_bytes());
    expected.extend(0u64.to_be_bytes());
    assert_eq!(
        request_bytes(project(), &merge, Limits::default()).unwrap(),
        expected
    );
    assert_eq!(
        ContentId::hash(&expected).to_string(),
        "5a8f5f16d28ac51e61e3bf3dc3efddae3cb839ba44f425712d8d23e47a25cf42"
    );
    merge.message = "é".repeat(2048);
    let mut expected = [
        b"gitb/local-merge-request/v2\0".as_slice(),
        &[1; 16],
        &[2; 16],
        &4u64.to_be_bytes(),
        b"main",
        &[9; 32],
        &[7],
    ]
    .concat();
    for byte in 1..=7 {
        expected.extend([byte; 32]);
    }
    expected.extend(4096u64.to_be_bytes());
    expected.extend("é".repeat(2048).as_bytes());
    expected.extend(0u64.to_be_bytes());
    assert_eq!(
        request_bytes(project(), &merge, Limits::default()).unwrap(),
        expected
    );
    assert_eq!(
        ContentId::hash(&expected).to_string(),
        "103f1d8b5f428487809b26458e664b7863148dc3faff86abb502484c034ee9dc"
    );
    merge.message.push('x');
    assert!(matches!(
        request_bytes(project(), &merge, Limits::default()),
        Err(Error::Limit(_))
    ));
}
#[test]
fn caller_change_order_is_canonical_but_parent_order_is_never_silently_rewritten() {
    let original = request();
    let expected = request_bytes(project(), &original, Limits::default()).unwrap();
    let mut reordered = original.clone();
    reordered.changes.reverse();
    assert_eq!(
        request_bytes(project(), &reordered, Limits::default()).unwrap(),
        expected
    );
    let mut merge = original.clone();
    merge.additional_parents = vec![cid(4), cid(3)];
    assert!(request_bytes(project(), &merge, Limits::default()).is_err());
    merge.additional_parents = vec![cid(3), cid(4)];
    assert!(request_bytes(project(), &merge, Limits::default()).is_ok());
    merge.additional_parents = vec![cid(4)];
    assert_ne!(
        request_bytes(project(), &merge, Limits::default()).unwrap(),
        expected
    );
    merge = original.clone();
    merge.transaction = TransactionId::from_bytes([3; 16]);
    assert_ne!(
        request_bytes(project(), &merge, Limits::default()).unwrap(),
        expected
    );
    merge = original;
    merge.expected_head = cid(8);
    assert_ne!(
        request_bytes(project(), &merge, Limits::default()).unwrap(),
        expected
    );
}
#[test]
fn zero_changes_are_legal_only_for_new_merge_profile_and_parents_are_strictly_bounded() {
    let mut merge = request();
    merge.changes.clear();
    merge.message.clear();
    let zero = Limits {
        max_changes: 0,
        max_value_bytes: 0,
        max_commit_bytes: 0,
        max_message_bytes: 0,
    };
    assert!(request_bytes(project(), &merge, zero).is_ok());
    let old = CommitRequest {
        branch: merge.branch.clone(),
        transaction: merge.transaction,
        expected_head: Some(merge.expected_head),
        changes: Vec::new(),
        message: String::new(),
    };
    assert!(gitb_core::draft::request_bytes(project(), &old, zero).is_err());
    for parents in [
        Vec::new(),
        vec![cid(9)],
        vec![cid(3), cid(3)],
        vec![cid(4), cid(3)],
        (1..=8).map(cid).collect(),
    ] {
        merge.additional_parents = parents;
        assert!(matches!(
            request_bytes(project(), &merge, zero),
            Err(Error::Invalid(_))
        ));
    }
    merge.additional_parents = (1..=7).map(cid).collect();
    assert!(request_bytes(project(), &merge, zero).is_ok());
}
#[test]
fn exact_value_message_change_and_total_caps_pass_and_one_below_fails() {
    let merge = request();
    let exact = Limits {
        max_changes: 3,
        max_value_bytes: 3,
        max_commit_bytes: 3,
        max_message_bytes: 3,
    };
    assert!(request_bytes(project(), &merge, exact).is_ok());
    for cap in 0..4 {
        let mut limits = exact;
        match cap {
            0 => limits.max_changes = 2,
            1 => limits.max_value_bytes = 2,
            2 => limits.max_commit_bytes = 2,
            _ => limits.max_message_bytes = 2,
        }
        assert!(matches!(
            request_bytes(project(), &merge, limits),
            Err(Error::Limit(_))
        ));
    }
    let mut merge = merge;
    merge.changes.push(merge.changes[0].clone());
    assert!(matches!(
        request_bytes(project(), &merge, Limits::default()),
        Err(Error::Invalid(_))
    ));
    let limits = Limits {
        max_message_bytes: 4097,
        ..Default::default()
    };
    assert!(matches!(
        request_bytes(project(), &request(), limits),
        Err(Error::Invalid(_))
    ));
}
#[test]
fn invalid_portable_branch_context_cannot_acquire_a_fingerprint() {
    let mut merge = request();
    for branch in ["", "../main", "a//b", "a/..", "café"] {
        merge.branch = branch.into();
        assert!(request_bytes(project(), &merge, Limits::default()).is_err());
    }
    merge.branch = "x".repeat(128);
    assert!(request_bytes(project(), &merge, Limits::default()).is_ok());
    merge.branch.push('x');
    assert!(request_bytes(project(), &merge, Limits::default()).is_err());
}
