// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
mod common;
use bimv_core::{
    ActionId, ContentId, DomainId, NodeId, ProjectId, SessionId, UserId,
    identity::{
        action::{ActionBody, Operation, SigningIntent, sign_action},
        crypto::{MemorySigner, Signer},
        dossier::AuthorityDossier,
        policy::{ControlChange, Permission, PolicyState, Subject, TrustAnchor},
    },
};
use serde_json::Value;
use std::process::{Command, Output};

fn call(
    path: &std::path::Path,
    project: ProjectId,
    domain: DomainId,
    root: &str,
    remembered: Option<ContentId>,
) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_bimv"));
    cmd.arg("inspect-action")
        .arg(path)
        .arg("--trust-store")
        .arg(path.parent().unwrap().join("account-trust"))
        .arg("--project")
        .arg(project.to_string())
        .arg("--domain")
        .arg(domain.to_string())
        .arg("--trusted-root")
        .arg(root);
    if let Some(head) = remembered {
        cmd.arg("--remembered-policy").arg(head.to_string());
    }
    cmd.output().unwrap()
}

fn confirm_control(
    policy: &PolicyState,
    change: ControlChange,
    signer: &mut impl Signer,
) -> bimv_core::identity::policy::SignedControlRecord {
    let digest = policy
        .prepare_control(change.clone(), signer.public_key().credential_id())
        .digest()
        .unwrap();
    policy.create_control(change, signer, digest).unwrap()
}

#[test]
fn public_inspection_reports_revocation_without_erasing_historical_authorship() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("public-evidence.json");
    let mut root = MemorySigner::from_seed([1; 32]);
    let mut user = MemorySigner::from_seed([2; 32]);
    let project = ProjectId::from_bytes([3; 16]);
    let domain = DomainId::from_bytes([4; 16]);
    let actor = Subject::User(UserId::from_bytes([5; 16]));
    let root_hex = serde_json::to_value(root.public_key())
        .unwrap()
        .as_str()
        .unwrap()
        .to_owned();
    let anchor = TrustAnchor::new(project, domain, root.public_key());
    common::pin(
        &temp.path().join("account-trust"),
        std::slice::from_ref(&anchor),
    );
    let mut policy = PolicyState::new(anchor);
    let enroll = confirm_control(
        &policy,
        ControlChange::Enroll {
            subject: actor,
            public_key: user.public_key(),
            permissions: vec![Permission::Comment],
        },
        &mut root,
    );
    policy.apply(enroll).unwrap();
    let signed_at = policy.head();
    let action = sign_action(
        ActionBody {
            version: 1,
            profile: 1,
            project,
            domain,
            id: ActionId::from_bytes([6; 16]),
            actor,
            credential: user.public_key().credential_id(),
            node: NodeId::from_bytes([7; 16]),
            session: SessionId::from_bytes([8; 16]),
            policy: signed_at,
            claimed_timestamp: None,
            sources: vec![],
            operation: Operation::Comment {
                content_root: ContentId::hash(b"comment"),
                anchor_root: ContentId::hash(b"anchor"),
            },
        },
        &mut user,
        SigningIntent::Routine,
    )
    .unwrap();
    let mut dossier = AuthorityDossier {
        profile: 1,
        controls: policy.records().to_vec(),
        action,
    };
    std::fs::write(&path, serde_json::to_vec(&dossier).unwrap()).unwrap();
    let output = call(&path, project, domain, &root_hex, Some(signed_at));
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        result["result"]["evaluation"]["presented_policy_decision"]["status"],
        "eligible"
    );
    assert_eq!(result["result"]["shared_admission"], false);
    assert_eq!(result["result"]["freshness_scope"], "presented-policy-only");
    let revoke = confirm_control(
        &policy,
        ControlChange::Revoke {
            credential: dossier.action.body.credential,
        },
        &mut root,
    );
    policy.apply(revoke).unwrap();
    // A previously remembered newer checkpoint prevents accepting a truncated tail.
    assert!(
        !call(&path, project, domain, &root_hex, Some(policy.head()))
            .status
            .success()
    );
    dossier.controls = policy.records().to_vec();
    std::fs::write(&path, serde_json::to_vec(&dossier).unwrap()).unwrap();
    let output = call(&path, project, domain, &root_hex, Some(policy.head()));
    assert!(output.status.success());
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        result["result"]["evaluation"]["presented_policy_decision"]["status"],
        "denied"
    );
    assert_eq!(
        result["result"]["evaluation"]["historical"]["actor"]["id"],
        UserId::from_bytes([5; 16]).to_string()
    );
    let other_root = MemorySigner::from_seed([99; 32]);
    let wrong_hex = serde_json::to_value(other_root.public_key()).unwrap();
    let output = call(&path, project, domain, wrong_hex.as_str().unwrap(), None);
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stderr).unwrap()["ok"],
        false
    );
}

#[test]
fn oversized_dossier_is_rejected_before_json_parsing() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("oversized.json");
    let file = std::fs::File::create(&path).unwrap();
    file.set_len((16 << 20) + 1).unwrap();
    drop(file);
    let root = MemorySigner::from_seed([1; 32]);
    let root_hex = serde_json::to_value(root.public_key()).unwrap();
    common::pin(
        &temp.path().join("account-trust"),
        &[TrustAnchor::new(
            ProjectId::from_bytes([1; 16]),
            DomainId::from_bytes([1; 16]),
            root.public_key(),
        )],
    );
    let output = call(
        &path,
        ProjectId::from_bytes([1; 16]),
        DomainId::from_bytes([1; 16]),
        root_hex.as_str().unwrap(),
        None,
    );
    assert!(!output.status.success());
    let error: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert!(error.to_string().contains("byte limit"));
}
