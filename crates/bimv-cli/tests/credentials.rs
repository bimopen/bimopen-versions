// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Public-file and known-invalid-context CLI tests. No native store is touched.
#[cfg(target_os = "linux")]
mod common;
#[cfg(target_os = "linux")]
use bimv_core::{
    ActionId, BranchBinding, BranchId, ContentId, DomainId, EnrollmentId, Repository, SessionId,
    UserId,
    identity::{
        action::{ActionBody, Operation},
        enrollment::{ENROLLMENT_PROFILE, EnrollmentChallenge, EnrollmentPurpose},
        policy::{
            ControlChange, Permission, PolicyState, SignedControlRecord, Subject, TrustAnchor,
        },
    },
};
use bimv_core::{
    NodeId, ProjectId,
    identity::crypto::{MemorySigner, Signer},
};
use bimv_credentials::{CredentialOwner, CredentialScope, LocalSlot, PendingCredential};
use serde_json::{Value, json};
#[cfg(target_os = "linux")]
use std::path::PathBuf;
use std::{
    path::Path,
    process::{Command, Output},
};
fn call(args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_bimv"));
    command.args(args);
    // No usable Linux bus exists at this endpoint. A preflight regression
    // fails before touching any real credential entry, and the exact expected
    // public-context error below still makes the test fail.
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
fn failure(output: Output, expected: &str) {
    assert!(!output.status.success());
    let error: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert!(
        error["error"].as_str().unwrap().contains(expected),
        "{error}"
    );
    assert!(output.stdout.is_empty());
}
#[cfg(target_os = "linux")]
fn failure_code(output: Output, expected: &str) {
    assert!(!output.status.success());
    let error: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(error["code"], expected, "{error}");
    assert!(output.stdout.is_empty());
}
fn write(path: &Path, value: &impl serde::Serialize) {
    std::fs::write(path, serde_json::to_vec(value).unwrap()).unwrap();
}
fn handle(
    path: &Path,
    key: &MemorySigner,
    owner: CredentialOwner,
    project: ProjectId,
    node: NodeId,
) {
    let pending = PendingCredential::from_local_configuration(
        LocalSlot::from_hex(&"ab".repeat(32)).unwrap(),
        CredentialScope {
            project,
            owner,
            node,
        },
        key.public_key(),
    );
    write(path, &json!({"profile":1,"pending":pending}));
}
#[cfg(target_os = "linux")]
fn control(
    policy: &mut PolicyState,
    root: &mut MemorySigner,
    change: ControlChange,
) -> SignedControlRecord {
    let record = policy.prepare_control(change, root.public_key().credential_id());
    let digest = record.digest().unwrap();
    let signed = SignedControlRecord::sign_record(record, root, digest).unwrap();
    policy.apply(signed.clone()).unwrap();
    signed
}
#[cfg(target_os = "linux")]
struct Fixture {
    directory: tempfile::TempDir,
    path: PathBuf,
    project: ProjectId,
    a: PolicyState,
    b: PolicyState,
    root_b: MemorySigner,
    user: MemorySigner,
    user_subject: Subject,
    node: NodeId,
}
#[cfg(target_os = "linux")]
fn fixture() -> Fixture {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("repository");
    let project = ProjectId::from_bytes([4; 16]);
    let domain_a = DomainId::from_bytes([6; 16]);
    let domain_b = DomainId::from_bytes([7; 16]);
    let mut root_a = MemorySigner::from_seed([1; 32]);
    let mut root_b = MemorySigner::from_seed([2; 32]);
    let user = MemorySigner::from_seed([9; 32]);
    let user_subject = Subject::User(UserId::from_bytes([3; 16]));
    let node = NodeId::from_bytes([5; 16]);
    let mut a = PolicyState::new(TrustAnchor::new(project, domain_a, root_a.public_key()));
    let mut b = PolicyState::new(TrustAnchor::new(project, domain_b, root_b.public_key()));
    let repository = Repository::create(&path, project).unwrap();
    repository.enable_authority_journal().unwrap();
    repository
        .register_authority(TrustAnchor::new(project, domain_a, root_a.public_key()))
        .unwrap();
    repository
        .register_authority(TrustAnchor::new(project, domain_b, root_b.public_key()))
        .unwrap();
    let previous = a.head();
    let enrolled = control(
        &mut a,
        &mut root_a,
        ControlChange::Enroll {
            subject: user_subject,
            public_key: user.public_key(),
            permissions: vec![Permission::Comment, Permission::Administer],
        },
    );
    repository
        .append_control(
            &TrustAnchor::new(project, domain_a, root_a.public_key()),
            previous,
            enrolled,
        )
        .unwrap();
    repository
        .enable_signed_realization(&[BranchBinding {
            name: "main".to_string(),
            branch: BranchId::from_bytes([8; 16]),
            domain: domain_a,
        }])
        .unwrap();
    let activate_a = control(&mut a, &mut root_a, ControlChange::RequireCredentialProofs);
    let activate_b = control(&mut b, &mut root_b, ControlChange::RequireCredentialProofs);
    repository
        .enable_credential_lifecycle(&[activate_a, activate_b])
        .unwrap();
    common::pin(
        &directory.path().join("account-trust"),
        &[
            TrustAnchor::new(project, domain_a, root_a.public_key()),
            TrustAnchor::new(project, domain_b, root_b.public_key()),
        ],
    );
    drop(repository);
    Fixture {
        directory,
        path,
        project,
        a,
        b,
        root_b,
        user,
        user_subject,
        node,
    }
}
#[test]
fn public_inspection_and_existing_output_creation_never_need_native_access() {
    let directory = tempfile::tempdir().unwrap();
    let scope = directory.path().join("scope.json");
    let public = directory.path().join("handle.json");
    let key = MemorySigner::from_seed([17; 32]);
    let project = ProjectId::from_bytes([4; 16]);
    let node = NodeId::from_bytes([5; 16]);
    handle(&public, &key, CredentialOwner::AuthorityRoot, project, node);
    let inspected = result(call(&["credentials", "inspect", public.to_str().unwrap()]));
    assert_eq!(inspected["secret_entry_accessed"], false);
    assert_eq!(inspected["authority_enrollment_verified"], false);
    write(
        &scope,
        &CredentialScope {
            project,
            owner: CredentialOwner::AuthorityRoot,
            node,
        },
    );
    let original = std::fs::read(&public).unwrap();
    failure(
        call(&[
            "credentials",
            "create",
            "--scope",
            scope.to_str().unwrap(),
            "--handle",
            public.to_str().unwrap(),
        ]),
        "output already exists",
    );
    assert_eq!(std::fs::read(&public).unwrap(), original);
}
#[test]
#[cfg(target_os = "linux")]
fn cross_domain_reserved_challenge_key_is_rejected_before_authority_provider() {
    let f = fixture();
    let public = f.directory.path().join("root-handle.json");
    handle(
        &public,
        &f.root_b,
        CredentialOwner::AuthorityRoot,
        f.project,
        f.node,
    );
    let challenge = f.directory.path().join("challenge.json");
    let output = f.directory.path().join("never-signed.json");
    let body = EnrollmentChallenge {
        profile: ENROLLMENT_PROFILE,
        project: f.project,
        domain: f.b.domain(),
        anchor: f.b.anchor_head(),
        policy: f.b.head(),
        id: EnrollmentId::from_bytes([11; 16]),
        subject: Subject::User(UserId::from_bytes([12; 16])),
        public_key: f.user.public_key(),
        device: NodeId::from_bytes([13; 16]),
        permissions: vec![Permission::Comment],
        purpose: EnrollmentPurpose::FirstEnrollment,
        issuer: f.root_b.public_key().credential_id(),
    };
    body.validate_at(&f.b).unwrap();
    write(&challenge, &body);
    failure(
        call(&[
            "credentials",
            "sign-challenge",
            f.path.to_str().unwrap(),
            "--project",
            &f.project.to_string(),
            "--domain",
            &f.b.domain().to_string(),
            "--trust-store",
            f.directory.path().join("account-trust").to_str().unwrap(),
            "--trusted-root",
            &f.root_b.public_key().to_string(),
            "--expected-policy",
            &f.b.head().to_string(),
            "--remembered-policy",
            &f.b.head().to_string(),
            "--node",
            &f.node.to_string(),
            "--handle",
            public.to_str().unwrap(),
            "--challenge",
            challenge.to_str().unwrap(),
            "--confirm",
            &body.digest().unwrap().to_string(),
            "--output",
            output.to_str().unwrap(),
        ]),
        "permanent project credential reservation",
    );
    assert!(!output.exists());
}
#[test]
#[cfg(target_os = "linux")]
fn missing_known_registry_row_is_rejected_before_action_provider() {
    let f = fixture();
    let public = f.directory.path().join("user-handle.json");
    handle(
        &public,
        &f.user,
        CredentialOwner::Subject(f.user_subject),
        f.project,
        f.node,
    );
    let input = f.directory.path().join("body.json");
    let output = f.directory.path().join("never-signed.json");
    let body = ActionBody {
        version: 1,
        profile: 1,
        project: f.project,
        domain: f.a.domain(),
        id: ActionId::from_bytes([14; 16]),
        actor: f.user_subject,
        credential: f.user.public_key().credential_id(),
        node: f.node,
        session: SessionId::from_bytes([15; 16]),
        policy: f.a.head(),
        claimed_timestamp: None,
        sources: vec![],
        operation: Operation::Comment {
            content_root: ContentId::hash(b"comment"),
            anchor_root: ContentId::hash(b"anchor"),
        },
    };
    write(&input, &body);
    let database = redb::Database::open(f.path.join("repository.redb")).unwrap();
    let tx = database.begin_write().unwrap();
    {
        let mut table = tx
            .open_table(redb::TableDefinition::<&[u8], &[u8]>::new(
                "project_credentials",
            ))
            .unwrap();
        table
            .remove(f.user.public_key().credential_id().as_bytes().as_slice())
            .unwrap();
    }
    tx.commit().unwrap();
    drop(database);
    failure_code(
        call(&[
            "credentials",
            "sign-action",
            f.path.to_str().unwrap(),
            "--project",
            &f.project.to_string(),
            "--domain",
            &f.a.domain().to_string(),
            "--trust-store",
            f.directory.path().join("account-trust").to_str().unwrap(),
            "--trusted-root",
            &MemorySigner::from_seed([1; 32]).public_key().to_string(),
            "--expected-policy",
            &f.a.head().to_string(),
            "--remembered-policy",
            &f.a.head().to_string(),
            "--node",
            &f.node.to_string(),
            "--handle",
            public.to_str().unwrap(),
            "--body",
            input.to_str().unwrap(),
            "--confirm",
            &body.digest().unwrap().to_string(),
            "--output",
            output.to_str().unwrap(),
        ]),
        "storage_quarantined",
    );
    assert!(!output.exists());
}
#[test]
#[cfg(target_os = "linux")]
fn existing_domain_bootstrap_is_rejected_before_any_handle_or_provider_lookup() {
    let f = fixture();
    let missing = f.directory.path().join("missing.json");
    let output = f.directory.path().join("never-signed.json");
    let record = PolicyState::new(TrustAnchor::new(
        f.project,
        f.b.domain(),
        f.root_b.public_key(),
    ))
    .prepare_control(
        ControlChange::RequireCredentialProofs,
        f.root_b.public_key().credential_id(),
    );
    let input = f.directory.path().join("activation.json");
    write(&input, &record);
    failure(
        call(&[
            "credentials",
            "sign-control",
            f.path.to_str().unwrap(),
            "--project",
            &f.project.to_string(),
            "--domain",
            &f.b.domain().to_string(),
            "--trust-store",
            f.directory.path().join("account-trust").to_str().unwrap(),
            "--trusted-root",
            &f.root_b.public_key().to_string(),
            "--expected-policy",
            &record.previous.to_string(),
            "--node",
            &f.node.to_string(),
            "--handle",
            missing.to_str().unwrap(),
            "--record",
            input.to_str().unwrap(),
            "--confirm",
            &record.digest().unwrap().to_string(),
            "--new-authority",
            "--output",
            output.to_str().unwrap(),
        ]),
        "already",
    );
    assert!(!output.exists());
}

#[test]
#[cfg(target_os = "linux")]
fn missing_delegated_challenge_issuer_reservation_prevents_new_device_unlock() {
    let f = fixture();
    let mut issuer = MemorySigner::from_seed([9; 32]);
    let candidate = MemorySigner::from_seed([17; 32]);
    let node = NodeId::from_bytes([19; 16]);
    let subject = Subject::User(UserId::from_bytes([18; 16]));
    let public = f.directory.path().join("new-device-handle.json");
    handle(
        &public,
        &candidate,
        CredentialOwner::Subject(subject),
        f.project,
        node,
    );
    let body = EnrollmentChallenge {
        profile: ENROLLMENT_PROFILE,
        project: f.project,
        domain: f.a.domain(),
        anchor: f.a.anchor_head(),
        policy: f.a.head(),
        id: EnrollmentId::from_bytes([20; 16]),
        subject,
        public_key: candidate.public_key(),
        device: node,
        permissions: vec![Permission::Comment],
        purpose: EnrollmentPurpose::FirstEnrollment,
        issuer: issuer.public_key().credential_id(),
    };
    body.validate_at(&f.a).unwrap();
    let digest = body.digest().unwrap();
    let challenge =
        bimv_core::identity::enrollment::SignedEnrollmentChallenge::sign(body, &mut issuer, digest)
            .unwrap();
    challenge.verify_at(&f.a).unwrap();
    let input = f.directory.path().join("signed-challenge.json");
    write(&input, &challenge);
    let output = f.directory.path().join("never-proved.json");
    let database = redb::Database::open(f.path.join("repository.redb")).unwrap();
    let tx = database.begin_write().unwrap();
    {
        let mut table = tx
            .open_table(redb::TableDefinition::<&[u8], &[u8]>::new(
                "project_credentials",
            ))
            .unwrap();
        table
            .remove(issuer.public_key().credential_id().as_bytes().as_slice())
            .unwrap();
    }
    tx.commit().unwrap();
    drop(database);
    failure_code(
        call(&[
            "credentials",
            "prove-enrollment",
            f.path.to_str().unwrap(),
            "--project",
            &f.project.to_string(),
            "--domain",
            &f.a.domain().to_string(),
            "--trust-store",
            f.directory.path().join("account-trust").to_str().unwrap(),
            "--trusted-root",
            &MemorySigner::from_seed([1; 32]).public_key().to_string(),
            "--expected-policy",
            &f.a.head().to_string(),
            "--remembered-policy",
            &f.a.head().to_string(),
            "--node",
            &node.to_string(),
            "--handle",
            public.to_str().unwrap(),
            "--challenge",
            input.to_str().unwrap(),
            "--confirm",
            &digest.to_string(),
            "--output",
            output.to_str().unwrap(),
        ]),
        "storage_quarantined",
    );
    assert!(!output.exists());
}
