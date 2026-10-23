// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
mod common;
use gitb_core::{
    ActionId, ContentId, DomainId, NodeId, ProjectId, SessionId, UserId,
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
fn journal_cli_preserves_revoked_intent_and_full_backup_without_moving_model_heads() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    let path = repo.to_str().unwrap();
    let project = ProjectId::from_bytes([1; 16]);
    let domain = DomainId::from_bytes([2; 16]);
    let mut root = MemorySigner::from_seed([3; 32]);
    let mut user = MemorySigner::from_seed([4; 32]);
    let anchor = TrustAnchor::new(project, domain, root.public_key());
    let trust = temp.path().join("account-trust");
    common::pin(&trust, std::slice::from_ref(&anchor));
    let domain_text = domain.to_string();
    let root_text = root.public_key().to_string();
    result(call(&["init", path, "--project", &project.to_string()]));
    assert!(
        !call(&[
            "register-authority",
            path,
            "--domain",
            &domain_text,
            "--project",
            &project.to_string(),
            "--trust-store",
            trust.to_str().unwrap(),
            "--trusted-root",
            &root_text
        ])
        .status
        .success()
    );
    result(call(&["enable-journal", path]));
    let registered = result(call(&[
        "register-authority",
        path,
        "--domain",
        &domain_text,
        "--project",
        &project.to_string(),
        "--trust-store",
        trust.to_str().unwrap(),
        "--trusted-root",
        &root_text,
    ]));
    assert_eq!(registered["declared_policy"], anchor.head().to_string());
    let mut policy = PolicyState::new(anchor.clone());
    let change = ControlChange::Enroll {
        subject: Subject::User(UserId::from_bytes([5; 16])),
        public_key: user.public_key(),
        permissions: vec![Permission::Comment],
    };
    let digest = policy
        .prepare_control(change.clone(), root.public_key().credential_id())
        .digest()
        .unwrap();
    let signed = policy.create_control(change, &mut root, digest).unwrap();
    let record = temp.path().join("control.json");
    std::fs::write(&record, serde_json::to_vec(&signed).unwrap()).unwrap();
    result(call(&[
        "append-control",
        path,
        "--domain",
        &domain_text,
        "--project",
        &project.to_string(),
        "--trust-store",
        trust.to_str().unwrap(),
        "--trusted-root",
        &root_text,
        "--expected-policy",
        &policy.head().to_string(),
        "--record",
        record.to_str().unwrap(),
    ]));
    policy.apply(signed).unwrap();
    let registered_again = result(call(&[
        "register-authority",
        path,
        "--domain",
        &domain_text,
        "--project",
        &project.to_string(),
        "--trust-store",
        trust.to_str().unwrap(),
        "--trusted-root",
        &root_text,
    ]));
    assert_eq!(
        registered_again["declared_policy"],
        policy.head().to_string()
    );
    assert_eq!(registered_again["receipt"], registered["receipt"]);
    let action = sign_action(
        ActionBody {
            version: 1,
            profile: 1,
            project,
            domain,
            id: ActionId::from_bytes([6; 16]),
            actor: Subject::User(UserId::from_bytes([5; 16])),
            credential: user.public_key().credential_id(),
            node: NodeId::from_bytes([7; 16]),
            session: SessionId::from_bytes([8; 16]),
            policy: policy.head(),
            claimed_timestamp: None,
            sources: vec![],
            operation: Operation::Comment {
                content_root: ContentId::hash(b"body"),
                anchor_root: ContentId::hash(b"anchor"),
            },
        },
        &mut user,
        SigningIntent::Routine,
    )
    .unwrap();
    let action_file = temp.path().join("action.json");
    std::fs::write(&action_file, serde_json::to_vec(&action).unwrap()).unwrap();
    let first = result(call(&[
        "retain-action",
        path,
        "--domain",
        &domain_text,
        "--project",
        &project.to_string(),
        "--trust-store",
        trust.to_str().unwrap(),
        "--trusted-root",
        &root_text,
        "--action",
        action_file.to_str().unwrap(),
    ]));
    assert_eq!(first["shared_admission"], false);
    assert_eq!(first["presented_policy_decision"]["status"], "eligible");
    let change = ControlChange::Revoke {
        credential: user.public_key().credential_id(),
    };
    let digest = policy
        .prepare_control(change.clone(), root.public_key().credential_id())
        .digest()
        .unwrap();
    let signed = policy.create_control(change, &mut root, digest).unwrap();
    std::fs::write(&record, serde_json::to_vec(&signed).unwrap()).unwrap();
    result(call(&[
        "append-control",
        path,
        "--domain",
        &domain_text,
        "--project",
        &project.to_string(),
        "--trust-store",
        trust.to_str().unwrap(),
        "--trusted-root",
        &root_text,
        "--expected-policy",
        &policy.head().to_string(),
        "--record",
        record.to_str().unwrap(),
    ]));
    let retry = result(call(&[
        "retain-action",
        path,
        "--domain",
        &domain_text,
        "--project",
        &project.to_string(),
        "--trust-store",
        trust.to_str().unwrap(),
        "--trusted-root",
        &root_text,
        "--action",
        action_file.to_str().unwrap(),
    ]));
    assert_eq!(retry["replayed"], true);
    assert_eq!(retry["retained_policy"], first["retained_policy"]);
    assert_eq!(retry["presented_policy_decision"]["status"], "denied");
    let wrong_project = ProjectId::from_bytes([99; 16]).to_string();
    let wrong = call(&[
        "register-authority",
        path,
        "--project",
        &wrong_project,
        "--domain",
        &domain_text,
        "--trust-store",
        trust.to_str().unwrap(),
        "--trusted-root",
        &root_text,
    ]);
    assert!(!wrong.status.success());
    assert!(wrong.stdout.is_empty());
    let missing = ContentId::hash(b"unreceived-checkpoint").to_string();
    let guarded = call(&[
        "retain-action",
        path,
        "--project",
        &project.to_string(),
        "--domain",
        &domain_text,
        "--trust-store",
        trust.to_str().unwrap(),
        "--trusted-root",
        &root_text,
        "--remembered-policy",
        &missing,
        "--action",
        action_file.to_str().unwrap(),
    ]);
    assert!(!guarded.status.success());
    assert!(guarded.stdout.is_empty());
    let batch_file = temp.path().join("batch.json");
    std::fs::write(
        &batch_file,
        serde_json::to_vec(&vec![action.clone()]).unwrap(),
    )
    .unwrap();
    let batch = result(call(&[
        "retain-actions",
        path,
        "--project",
        &project.to_string(),
        "--domain",
        &domain_text,
        "--trust-store",
        trust.to_str().unwrap(),
        "--trusted-root",
        &root_text,
        "--remembered-policy",
        &signed.id().unwrap().to_string(),
        "--actions",
        batch_file.to_str().unwrap(),
    ]));
    assert_eq!(batch[0]["replayed"], true);
    assert_eq!(batch[0]["content_closure_verified"], false);
    assert!(result(call(&["head", path]))["head"].is_null());
    let report = result(call(&["verify", path]));
    assert_eq!(report["retained_actions"], 1);
    let backup = temp.path().join("full.backup");
    result(call(&["backup", path, backup.to_str().unwrap()]));
    let restored = temp.path().join("restored");
    result(call(&[
        "restore",
        backup.to_str().unwrap(),
        restored.to_str().unwrap(),
    ]));
    let evidence = result(call(&[
        "retained-action",
        restored.to_str().unwrap(),
        "--domain",
        &domain_text,
        "--action",
        &action.body.id.to_string(),
    ]));
    assert_eq!(evidence["interpretation"], "stored-evidence-only");
    assert_eq!(
        evidence["evidence"]["action"],
        serde_json::to_value(action).unwrap()
    );
}

#[test]
fn edit_inspection_binds_payload_and_requires_coherent_read_expectations() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("edit.json");
    let mut value = serde_json::json!({"project":"01010101010101010101010101010101","branch":"02020202020202020202020202020202","request":{"branch":"main","transaction":"03030303030303030303030303030303","expected_head":null,"message":"Create wall","changes":[{"element":"04040404040404040404040404040404","expected":null,"value":[1,2,3]}]},"reads":[{"element":"04040404040404040404040404040404","expected":null}],"resources":[]});
    std::fs::write(&file, serde_json::to_vec(&value).unwrap()).unwrap();
    let first = result(call(&["inspect-edit", file.to_str().unwrap()]));
    assert_eq!(first["model_applied"], false);
    value["request"]["changes"][0]["value"] = serde_json::json!([1, 2, 4]);
    std::fs::write(&file, serde_json::to_vec(&value).unwrap()).unwrap();
    let changed = result(call(&["inspect-edit", file.to_str().unwrap()]));
    assert_ne!(
        first["intent"]["change_set"],
        changed["intent"]["change_set"]
    );
    value["reads"] = serde_json::json!([]);
    std::fs::write(&file, serde_json::to_vec(&value).unwrap()).unwrap();
    let bad = call(&["inspect-edit", file.to_str().unwrap()]);
    assert!(!bad.status.success());
    assert!(bad.stdout.is_empty());
}
