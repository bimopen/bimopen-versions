// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Independent public trust and remembered-policy CLI behavior; no vault access.
use gitb_core::{
    ActionId, ContentId, DomainId, NodeId, ProjectId, Repository, SessionId, UserId,
    identity::{
        action::{ActionBody, Operation, SigningIntent, sign_action},
        crypto::{MemorySigner, Signer},
        dossier::AuthorityDossier,
        policy::{ControlChange, Permission, PolicyState, Subject, TrustAnchor},
        trust::{TRUST_PROFILE, TrustEnrollment},
    },
};
use serde_json::Value;
use std::{
    path::Path,
    process::{Command, Output},
};
fn call(args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_gitb"));
    command.args(args);
    #[cfg(target_os = "linux")]
    command.env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/dev/null");
    command.output().unwrap()
}
fn result(output: Output) -> Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice::<Value>(&output.stdout).unwrap()["result"].clone()
}
fn failure(output: Output, text: &str) {
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let error: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert!(error["error"].as_str().unwrap().contains(text), "{error}");
}
fn private_directory(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    #[cfg(not(unix))]
    let _ = path;
}
fn pin(store: &Path, context: &TrustEnrollment) {
    result(call(&[
        "trust",
        "init",
        "--trust-store",
        store.to_str().unwrap(),
    ]));
    result(call(&[
        "trust",
        "pin-root",
        "--trust-store",
        store.to_str().unwrap(),
        "--project",
        &context.project.to_string(),
        "--domain",
        &context.domain.to_string(),
        "--trusted-root",
        &context.root.to_string(),
        "--fingerprint",
        &context.fingerprint().to_string(),
        "--confirm",
        &context.digest().unwrap().to_string(),
    ]));
}
#[test]
fn root_pin_requires_exact_confirmation_and_never_overwrites_an_existing_root() {
    let temp = tempfile::tempdir().unwrap();
    private_directory(temp.path());
    let store = temp.path().join("account");
    let root = MemorySigner::from_seed([1; 32]);
    let context = TrustEnrollment {
        profile: TRUST_PROFILE,
        project: ProjectId::from_bytes([2; 16]),
        domain: DomainId::from_bytes([3; 16]),
        root: root.public_key(),
    };
    let prepared = result(call(&[
        "trust",
        "prepare-pin",
        "--trust-store",
        store.to_str().unwrap(),
        "--project",
        &context.project.to_string(),
        "--domain",
        &context.domain.to_string(),
        "--trusted-root",
        &context.root.to_string(),
    ]));
    assert_eq!(
        prepared["confirmation"],
        context.digest().unwrap().to_string()
    );
    assert!(!store.exists());
    result(call(&[
        "trust",
        "init",
        "--trust-store",
        store.to_str().unwrap(),
    ]));
    failure(
        call(&[
            "trust",
            "pin-root",
            "--trust-store",
            store.to_str().unwrap(),
            "--project",
            &context.project.to_string(),
            "--domain",
            &context.domain.to_string(),
            "--trusted-root",
            &context.root.to_string(),
            "--fingerprint",
            &context.fingerprint().to_string(),
            "--confirm",
            &ContentId::hash(b"wrong").to_string(),
        ]),
        "confirmation",
    );
    assert!(
        result(call(&[
            "trust",
            "status",
            "--trust-store",
            store.to_str().unwrap()
        ]))["pins"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    // This explicit call asserts the fixture's independently known fingerprint.
    result(call(&[
        "trust",
        "pin-root",
        "--trust-store",
        store.to_str().unwrap(),
        "--project",
        &context.project.to_string(),
        "--domain",
        &context.domain.to_string(),
        "--trusted-root",
        &context.root.to_string(),
        "--fingerprint",
        &context.fingerprint().to_string(),
        "--confirm",
        &context.digest().unwrap().to_string(),
    ]));
    let other = TrustEnrollment {
        root: MemorySigner::from_seed([9; 32]).public_key(),
        ..context.clone()
    };
    failure(
        call(&[
            "trust",
            "pin-root",
            "--trust-store",
            store.to_str().unwrap(),
            "--project",
            &other.project.to_string(),
            "--domain",
            &other.domain.to_string(),
            "--trusted-root",
            &other.root.to_string(),
            "--fingerprint",
            &other.fingerprint().to_string(),
            "--confirm",
            &other.digest().unwrap().to_string(),
        ]),
        "changed",
    );
    assert_eq!(
        result(call(&[
            "trust",
            "status",
            "--trust-store",
            store.to_str().unwrap()
        ]))["pins"][0]["root"],
        context.root.to_string()
    );
}
fn control(
    policy: &mut PolicyState,
    root: &mut MemorySigner,
    change: ControlChange,
) -> gitb_core::identity::policy::SignedControlRecord {
    let record = policy.prepare_control(change, root.public_key().credential_id());
    let digest = record.digest().unwrap();
    let signed =
        gitb_core::identity::policy::SignedControlRecord::sign_record(record, root, digest)
            .unwrap();
    policy.apply(signed.clone()).unwrap();
    signed
}
#[test]
fn valid_revocation_is_remembered_even_when_the_action_is_invalid_and_blocks_old_repository() {
    let temp = tempfile::tempdir().unwrap();
    private_directory(temp.path());
    let store = temp.path().join("account");
    let repo_path = temp.path().join("model");
    let mut root = MemorySigner::from_seed([1; 32]);
    let mut user = MemorySigner::from_seed([2; 32]);
    let project = ProjectId::from_bytes([3; 16]);
    let domain = DomainId::from_bytes([4; 16]);
    let anchor = TrustAnchor::new(project, domain, root.public_key());
    pin(
        &store,
        &TrustEnrollment {
            profile: TRUST_PROFILE,
            project,
            domain,
            root: root.public_key(),
        },
    );
    let repo = Repository::create(&repo_path, project).unwrap();
    repo.enable_authority_journal().unwrap();
    repo.register_authority(anchor.clone()).unwrap();
    let mut policy = PolicyState::new(anchor.clone());
    let actor = Subject::User(UserId::from_bytes([5; 16]));
    let previous = policy.head();
    let enroll = control(
        &mut policy,
        &mut root,
        ControlChange::Enroll {
            subject: actor,
            public_key: user.public_key(),
            permissions: vec![Permission::Comment],
        },
    );
    repo.append_control(&anchor, previous, enroll).unwrap();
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
            policy: policy.head(),
            claimed_timestamp: None,
            sources: vec![],
            operation: Operation::Comment {
                content_root: ContentId::hash(b"content"),
                anchor_root: ContentId::hash(b"anchor"),
            },
        },
        &mut user,
        SigningIntent::Routine,
    )
    .unwrap();
    let action_path = temp.path().join("action.json");
    std::fs::write(&action_path, serde_json::to_vec(&action).unwrap()).unwrap();
    control(
        &mut policy,
        &mut root,
        ControlChange::Revoke {
            credential: user.public_key().credential_id(),
        },
    );
    let mut invalid = action.clone();
    invalid.body.claimed_timestamp = Some(123);
    let dossier = AuthorityDossier {
        profile: 1,
        controls: policy.records().to_vec(),
        action: invalid,
    };
    let dossier_path = temp.path().join("dossier.json");
    std::fs::write(&dossier_path, serde_json::to_vec(&dossier).unwrap()).unwrap();
    failure(
        call(&[
            "inspect-action",
            dossier_path.to_str().unwrap(),
            "--trust-store",
            store.to_str().unwrap(),
            "--project",
            &project.to_string(),
            "--domain",
            &domain.to_string(),
            "--trusted-root",
            &root.public_key().to_string(),
        ]),
        "signature",
    );
    let status = result(call(&[
        "trust",
        "status",
        "--trust-store",
        store.to_str().unwrap(),
    ]));
    assert_eq!(
        status["pins"][0]["checkpoint"]["head"],
        policy.head().to_string()
    );
    drop(repo);
    failure(
        call(&[
            "retain-action",
            repo_path.to_str().unwrap(),
            "--trust-store",
            store.to_str().unwrap(),
            "--project",
            &project.to_string(),
            "--domain",
            &domain.to_string(),
            "--trusted-root",
            &root.public_key().to_string(),
            "--action",
            action_path.to_str().unwrap(),
        ]),
        "checkpoint",
    );
    assert_eq!(
        Repository::open(&repo_path)
            .unwrap()
            .verify(Default::default())
            .unwrap()
            .retained_actions,
        0
    );
}
#[test]
fn copied_repository_cannot_bootstrap_trust_and_in_repository_store_is_rejected() {
    let temp = tempfile::tempdir().unwrap();
    private_directory(temp.path());
    let path = temp.path().join("copied-model");
    let store = temp.path().join("account");
    let project = ProjectId::from_bytes([2; 16]);
    let domain = DomainId::from_bytes([3; 16]);
    let root = MemorySigner::from_seed([1; 32]);
    let repo = Repository::create(&path, project).unwrap();
    repo.enable_authority_journal().unwrap();
    drop(repo);
    result(call(&[
        "trust",
        "init",
        "--trust-store",
        store.to_str().unwrap(),
    ]));
    let unpinned = call(&[
        "register-authority",
        path.to_str().unwrap(),
        "--trust-store",
        store.to_str().unwrap(),
        "--project",
        &project.to_string(),
        "--domain",
        &domain.to_string(),
        "--trusted-root",
        &root.public_key().to_string(),
    ]);
    let diagnostic: Value = serde_json::from_slice(&unpinned.stderr).unwrap();
    assert_eq!(
        diagnostic["coordination"]["repository_write"],
        "not_attempted"
    );
    assert_eq!(diagnostic["coordination"]["pending_recovery"], false);
    failure(unpinned, "independently enrolled");
    assert!(
        result(call(&[
            "trust",
            "status",
            "--trust-store",
            store.to_str().unwrap()
        ]))["pins"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let missing = temp.path().join("missing-account");
    let output = call(&[
        "register-authority",
        path.to_str().unwrap(),
        "--trust-store",
        missing.to_str().unwrap(),
        "--project",
        &project.to_string(),
        "--domain",
        &domain.to_string(),
        "--trusted-root",
        &root.public_key().to_string(),
    ]);
    assert!(!output.status.success());
    assert!(!missing.exists());
    private_directory(&path);
    let embedded = path.join("account");
    pin(
        &embedded,
        &TrustEnrollment {
            profile: 1,
            project,
            domain,
            root: root.public_key(),
        },
    );
    failure(
        call(&[
            "register-authority",
            path.to_str().unwrap(),
            "--trust-store",
            embedded.to_str().unwrap(),
            "--project",
            &project.to_string(),
            "--domain",
            &domain.to_string(),
            "--trusted-root",
            &root.public_key().to_string(),
        ]),
        "outside the model repository",
    );
    assert_eq!(
        Repository::open(&path)
            .unwrap()
            .verify(Default::default())
            .unwrap()
            .authorities,
        0
    );
}
#[test]
fn offline_checkpoint_transport_requires_exact_current_floor_and_rejects_forks() {
    use gitb_core::identity::trust::{CheckpointAdvanceProof, PolicyCheckpoint};
    let directory = tempfile::tempdir().unwrap();
    private_directory(directory.path());
    let store = directory.path().join("account");
    let mut root = MemorySigner::from_seed([31; 32]);
    let project = ProjectId::from_bytes([32; 16]);
    let domain = DomainId::from_bytes([33; 16]);
    let anchor = TrustAnchor::new(project, domain, root.public_key());
    pin(
        &store,
        &TrustEnrollment {
            profile: 1,
            project,
            domain,
            root: root.public_key(),
        },
    );
    let mut first = PolicyState::new(anchor.clone());
    control(
        &mut first,
        &mut root,
        ControlChange::Enroll {
            subject: Subject::User(UserId::from_bytes([34; 16])),
            public_key: MemorySigner::from_seed([35; 32]).public_key(),
            permissions: vec![Permission::Comment],
        },
    );
    let first_checkpoint = PolicyCheckpoint {
        sequence: 1,
        head: first.head(),
    };
    let proof = CheckpointAdvanceProof {
        profile: 1,
        project,
        domain,
        anchor: anchor.head(),
        previous: PolicyCheckpoint {
            sequence: 0,
            head: anchor.head(),
        },
        target: first_checkpoint,
        controls: first.records().to_vec(),
    };
    let file = directory.path().join("checkpoint.json");
    std::fs::write(&file, proof.canonical_bytes().unwrap()).unwrap();
    let root_text = root.public_key().to_string();
    let observe = || {
        call(&[
            "trust",
            "observe-checkpoint",
            "--trust-store",
            store.to_str().unwrap(),
            "--project",
            &project.to_string(),
            "--domain",
            &domain.to_string(),
            "--trusted-root",
            &root_text,
            "--proof",
            file.to_str().unwrap(),
        ])
    };
    assert_eq!(
        result(observe())["pin"]["checkpoint"]["head"],
        first.head().to_string()
    );
    failure(observe(), "context differs");
    let mut fork = PolicyState::new(anchor.clone());
    control(
        &mut fork,
        &mut root,
        ControlChange::Enroll {
            subject: Subject::User(UserId::from_bytes([36; 16])),
            public_key: MemorySigner::from_seed([37; 32]).public_key(),
            permissions: vec![Permission::Comment],
        },
    );
    control(
        &mut fork,
        &mut root,
        ControlChange::Enroll {
            subject: Subject::User(UserId::from_bytes([38; 16])),
            public_key: MemorySigner::from_seed([39; 32]).public_key(),
            permissions: vec![Permission::Comment],
        },
    );
    let proof = CheckpointAdvanceProof {
        profile: 1,
        project,
        domain,
        anchor: anchor.head(),
        previous: first_checkpoint,
        target: PolicyCheckpoint {
            sequence: 2,
            head: fork.head(),
        },
        controls: fork.records().to_vec(),
    };
    std::fs::write(&file, proof.canonical_bytes().unwrap()).unwrap();
    failure(observe(), "diverges");
    let status = result(call(&[
        "trust",
        "status",
        "--trust-store",
        store.to_str().unwrap(),
    ]));
    assert_eq!(
        status["pins"][0]["checkpoint"]["head"],
        first.head().to_string()
    );
}
