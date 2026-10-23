// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
mod common;
use gitb_core::{
    ActionId, BranchBinding, BranchId, Change, CommitRequest, ContentId, DomainId, ElementId,
    NodeId, ProjectId, Repository, SessionId, SignedEditRequest, TransactionId, UserId,
    edit::{EditPackage, ReadExpectation},
    identity::{
        action::{ActionBody, Operation, SigningIntent, sign_action},
        crypto::{MemorySigner, Signer},
        policy::{ControlChange, Permission, PolicyState, Subject, TrustAnchor},
    },
};
use serde_json::Value;
use std::process::{Command, Output};
fn call(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_gitb"))
        .args(args)
        .output()
        .unwrap()
}
fn result(output: Output) -> Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());
    serde_json::from_slice::<Value>(&output.stdout).unwrap()["result"].clone()
}
#[test]
fn cli_applies_exact_signed_bytes_and_restores_their_complete_history() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("repo");
    let project = ProjectId::from_bytes([1; 16]);
    let repo = Repository::create(&path, project).unwrap();
    repo.enable_authority_journal().unwrap();
    let mut root = MemorySigner::from_seed([2; 32]);
    let mut user = MemorySigner::from_seed([3; 32]);
    let domain = DomainId::from_bytes([4; 16]);
    let branch = BranchId::from_bytes([5; 16]);
    let anchor = TrustAnchor::new(project, domain, root.public_key());
    let trust = temp.path().join("account-trust");
    common::pin(&trust, std::slice::from_ref(&anchor));
    repo.register_authority(anchor.clone()).unwrap();
    let mut policy = PolicyState::new(anchor.clone());
    let change = ControlChange::Enroll {
        subject: Subject::User(UserId::from_bytes([6; 16])),
        public_key: user.public_key(),
        permissions: vec![Permission::Edit],
    };
    let digest = policy
        .prepare_control(change.clone(), root.public_key().credential_id())
        .digest()
        .unwrap();
    let control = policy.create_control(change, &mut root, digest).unwrap();
    repo.append_control(&anchor, policy.head(), control.clone())
        .unwrap();
    policy.apply(control).unwrap();
    drop(repo);
    let bindings = temp.path().join("bindings.json");
    std::fs::write(
        &bindings,
        serde_json::to_vec(&vec![BranchBinding {
            name: "main".into(),
            branch,
            domain,
        }])
        .unwrap(),
    )
    .unwrap();
    let path = path.to_str().unwrap();
    let project_text = project.to_string();
    let domain_text = domain.to_string();
    let root_text = root.public_key().to_string();
    let head = policy.head().to_string();
    let upgraded = result(call(&[
        "enable-signed-realization",
        path,
        "--project",
        &project_text,
        "--bindings",
        bindings.to_str().unwrap(),
    ]));
    assert_eq!(upgraded["profile"], "gitb-signed-realization-v3");
    let package = EditPackage {
        project,
        branch,
        request: CommitRequest {
            branch: "main".into(),
            transaction: TransactionId::from_bytes([8; 16]),
            expected_head: None,
            message: "Create exact signed model value".into(),
            changes: vec![Change {
                element: ElementId::from_bytes([9; 16]),
                expected: None,
                value: Some(b"wall".to_vec()),
            }],
        },
        reads: vec![ReadExpectation {
            element: ElementId::from_bytes([9; 16]),
            expected: None,
        }],
        resources: vec![],
    };
    let action = sign_action(
        ActionBody {
            version: 1,
            profile: 1,
            project,
            domain,
            id: ActionId::from_bytes([7; 16]),
            actor: Subject::User(UserId::from_bytes([6; 16])),
            credential: user.public_key().credential_id(),
            node: NodeId::from_bytes([10; 16]),
            session: SessionId::from_bytes([11; 16]),
            policy: policy.head(),
            claimed_timestamp: None,
            sources: vec![],
            operation: Operation::Edit(package.edit_intent(gitb_core::Limits::default()).unwrap()),
        },
        &mut user,
        SigningIntent::Routine,
    )
    .unwrap();
    let request = SignedEditRequest { action, package };
    let file = temp.path().join("signed-edit.json");
    std::fs::write(&file, serde_json::to_vec(&request).unwrap()).unwrap();
    let first = result(call(&[
        "realize-edit",
        path,
        "--project",
        &project_text,
        "--domain",
        &domain_text,
        "--trust-store",
        trust.to_str().unwrap(),
        "--trusted-root",
        &root_text,
        "--remembered-policy",
        &head,
        "--expected-policy",
        &head,
        "--edit",
        file.to_str().unwrap(),
    ]));
    assert_eq!(first["model_applied"], true);
    assert_eq!(first["shared_admission"], false);
    assert_eq!(first["declared_content_closure_verified"], true);
    let revision = first["revision"].as_str().unwrap();
    assert_eq!(
        result(call(&[
            "get",
            path,
            revision,
            &ElementId::from_bytes([9; 16]).to_string()
        ]))["value"],
        serde_json::json!([119, 97, 108, 108])
    );
    let retry = result(call(&[
        "realize-edit",
        path,
        "--project",
        &project_text,
        "--domain",
        &domain_text,
        "--trust-store",
        trust.to_str().unwrap(),
        "--trusted-root",
        &root_text,
        "--expected-policy",
        &ContentId::hash(b"old expected checkpoint").to_string(),
        "--edit",
        file.to_str().unwrap(),
    ]));
    assert_eq!(retry["replayed"], true);
    assert_eq!(retry["revision"], first["revision"]);
    let backup = temp.path().join("signed.backup");
    result(call(&["backup", path, backup.to_str().unwrap()]));
    let restored = temp.path().join("restored");
    let restored = restored.to_str().unwrap();
    let restored_report = result(call(&["restore", backup.to_str().unwrap(), restored]));
    assert_eq!(restored_report["verification"]["edit_realizations"], 1);
    assert_eq!(result(call(&["verify", restored]))["edit_descriptors"], 1);
    let mut tampered = request.clone();
    tampered.package.request.message = "Changed unsigned message".into();
    std::fs::write(&file, serde_json::to_vec(&tampered).unwrap()).unwrap();
    let bad = call(&[
        "realize-edit",
        restored,
        "--project",
        &project_text,
        "--domain",
        &domain_text,
        "--trust-store",
        trust.to_str().unwrap(),
        "--trusted-root",
        &root_text,
        "--expected-policy",
        &head,
        "--edit",
        file.to_str().unwrap(),
    ]);
    assert!(!bad.status.success());
    assert!(bad.stdout.is_empty());
    assert_eq!(result(call(&["head", restored]))["head"], first["revision"]);
}
