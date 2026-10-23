// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
#![cfg(all(feature = "native-store", not(target_family = "wasm")))]
//! Process termination at completed lifecycle API boundaries, not physical
//! power-loss simulation or interruption inside a storage instruction.
use gitb_core::{
    BranchBinding, BranchId, DomainId, EnrollmentId, MaintenanceLimits, NodeId, ProjectId,
    Repository, UserId,
    identity::{
        crypto::{MemorySigner, Signer},
        enrollment::{
            ENROLLMENT_PROFILE, EnrollmentCeremony, EnrollmentChallenge, EnrollmentPurpose,
            SignedEnrollmentChallenge,
        },
        policy::{
            ControlChange, Permission, PolicyState, SignedControlRecord, Subject, TrustAnchor,
        },
    },
};
use std::{
    io::{BufRead, BufReader, Write},
    process::{Command, Stdio},
    time::Duration,
};

struct Evidence {
    anchor: TrustAnchor,
    records: Vec<SignedControlRecord>,
}
fn control(
    policy: &mut PolicyState,
    root: &mut MemorySigner,
    change: ControlChange,
) -> SignedControlRecord {
    let body = policy.prepare_control(change, root.public_key().credential_id());
    let digest = body.digest().unwrap();
    let signed = SignedControlRecord::sign_record(body, root, digest).unwrap();
    policy.apply(signed.clone()).unwrap();
    signed
}
fn evidence() -> Evidence {
    // These deterministic software credentials are isolated public test fixtures.
    let mut root = MemorySigner::from_seed([2; 32]);
    let mut old = MemorySigner::from_seed([3; 32]);
    let mut rotated = MemorySigner::from_seed([4; 32]);
    let mut recovered = MemorySigner::from_seed([5; 32]);
    let anchor = TrustAnchor::new(
        ProjectId::from_bytes([1; 16]),
        DomainId::from_bytes([6; 16]),
        root.public_key(),
    );
    let mut policy = PolicyState::new(anchor.clone());
    let mut records = vec![];
    records.push(control(
        &mut policy,
        &mut root,
        ControlChange::RequireCredentialProofs,
    ));
    for step in 0..3 {
        let (public_key, purpose, device) = match step {
            0 => (
                old.public_key(),
                EnrollmentPurpose::FirstEnrollment,
                NodeId::from_bytes([7; 16]),
            ),
            1 => (
                rotated.public_key(),
                EnrollmentPurpose::Rotation {
                    previous: old.public_key().credential_id(),
                },
                NodeId::from_bytes([7; 16]),
            ),
            _ => (
                recovered.public_key(),
                EnrollmentPurpose::Recovery {
                    previous: rotated.public_key().credential_id(),
                },
                NodeId::from_bytes([8; 16]),
            ),
        };
        let body = EnrollmentChallenge {
            profile: ENROLLMENT_PROFILE,
            project: anchor.project(),
            domain: anchor.domain(),
            anchor: anchor.head(),
            policy: policy.head(),
            id: EnrollmentId::from_bytes([step + 10; 16]),
            subject: Subject::User(UserId::from_bytes([9; 16])),
            public_key,
            device,
            permissions: vec![Permission::Edit],
            purpose,
            issuer: root.public_key().credential_id(),
        };
        let digest = body.digest().unwrap();
        let challenge = SignedEnrollmentChallenge::sign(body, &mut root, digest).unwrap();
        let ceremony = match step {
            0 => EnrollmentCeremony::sign(challenge, &mut old, None),
            1 => EnrollmentCeremony::sign(challenge, &mut rotated, Some(&mut old)),
            _ => EnrollmentCeremony::sign(challenge, &mut recovered, None),
        }
        .unwrap();
        records.push(control(
            &mut policy,
            &mut root,
            ControlChange::CredentialLifecycle {
                ceremony: Box::new(ceremony),
            },
        ));
    }
    Evidence { anchor, records }
}
fn pause() -> ! {
    println!("CREDENTIAL_LIFECYCLE_READY");
    std::io::stdout().flush().unwrap();
    loop {
        std::thread::park();
    }
}

#[test]
#[ignore = "subprocess worker invoked by credential lifecycle recovery test"]
fn credential_crash_worker() {
    let path = std::env::var_os("GITB_CREDENTIAL_CRASH_PATH").unwrap();
    let boundary: usize = std::env::var("GITB_CREDENTIAL_CRASH_BOUNDARY")
        .unwrap()
        .parse()
        .unwrap();
    let repo = Repository::open(path).unwrap();
    let evidence = evidence();
    if boundary == 0 {
        pause();
    }
    repo.enable_credential_lifecycle(std::slice::from_ref(&evidence.records[0]))
        .unwrap();
    if boundary == 1 {
        pause();
    }
    for (index, record) in evidence.records.iter().enumerate().skip(1) {
        repo.append_control(&evidence.anchor, record.record.previous, record.clone())
            .unwrap();
        if boundary == index + 1 {
            pause();
        }
    }
    panic!("unknown lifecycle crash boundary");
}
fn terminate(path: &std::path::Path, boundary: usize) {
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--ignored",
            "--exact",
            "credential_crash_worker",
            "--nocapture",
        ])
        .env("GITB_CREDENTIAL_CRASH_PATH", path)
        .env("GITB_CREDENTIAL_CRASH_BOUNDARY", boundary.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let output = child.stdout.take().unwrap();
    let (send, receive) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        let ready = BufReader::new(output)
            .lines()
            .any(|line| line.is_ok_and(|line| line.trim() == "CREDENTIAL_LIFECYCLE_READY"));
        let _ = send.send(ready);
    });
    if receive.recv_timeout(Duration::from_secs(15)) != Ok(true) {
        let _ = child.kill();
        let _ = child.wait();
        let _ = reader.join();
        panic!("credential worker did not reach lifecycle boundary {boundary}");
    }
    reader.join().unwrap();
    child.kill().unwrap();
    child.wait().unwrap();
}

#[test]
fn killed_at_lifecycle_boundaries_preserves_activation_credentials_and_receipts() {
    for boundary in 0..=4 {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("repo");
        let evidence = evidence();
        let repo = Repository::create(&path, evidence.anchor.project()).unwrap();
        repo.enable_authority_journal().unwrap();
        repo.register_authority(evidence.anchor.clone()).unwrap();
        repo.enable_signed_realization(&[BranchBinding {
            name: "main".into(),
            branch: BranchId::from_bytes([20; 16]),
            domain: evidence.anchor.domain(),
        }])
        .unwrap();
        drop(repo);
        terminate(&path, boundary);
        assert!(matches!(
            Repository::open(&path),
            Err(gitb_core::Error::StorageQuarantined(_))
        ));
        let (repo, recovery) = Repository::recover_completed_storage(
            &path,
            directory.path().join("recovered"),
            gitb_core::RecoveryLimits::default(),
        )
        .unwrap();
        assert!(recovery.replayed_floors > 0);
        assert!(matches!(
            Repository::open(&path),
            Err(gitb_core::Error::StorageQuarantined(_))
        ));
        let report = repo.verify(MaintenanceLimits::default()).unwrap();
        assert_eq!(report.authority_controls, boundary as u64);
        if boundary == 0 {
            assert_eq!(report.project_credentials, 0);
            continue;
        }
        assert_eq!(report.project_credentials, boundary as u64);
        assert_eq!(report.enrollment_challenges, (boundary - 1) as u64);
        repo.enable_credential_lifecycle(std::slice::from_ref(&evidence.records[0]))
            .unwrap();
        let mut expected = PolicyState::new(evidence.anchor.clone());
        for record in evidence.records.iter().take(boundary) {
            expected.apply(record.clone()).unwrap();
        }
        let policy = repo
            .authority_policy_snapshot(&evidence.anchor, Some(expected.head()))
            .unwrap();
        assert_eq!(policy.head(), expected.head());
        assert!(policy.credential_proofs_required());
        for record in evidence.records.iter().take(boundary).skip(1) {
            let id = record.id().unwrap();
            assert_eq!(
                repo.append_control_with_checkpoint(
                    &evidence.anchor,
                    Some(expected.head()),
                    record.record.previous,
                    record.clone()
                )
                .unwrap(),
                id
            );
            if let ControlChange::CredentialLifecycle { ceremony } = &record.record.change {
                assert_eq!(
                    repo.enrollment_receipt(evidence.anchor.domain(), ceremony.challenge.body.id)
                        .unwrap(),
                    id
                );
                assert_eq!(
                    repo.project_credential(ceremony.challenge.body.public_key.credential_id())
                        .unwrap()
                        .public_key,
                    ceremony.challenge.body.public_key
                );
            }
        }
        if boundary >= 3 {
            assert!(
                policy
                    .binding(
                        MemorySigner::from_seed([3; 32])
                            .public_key()
                            .credential_id()
                    )
                    .unwrap()
                    .revoked_at
                    .is_some()
            );
        }
        if boundary == 4 {
            assert!(
                policy
                    .binding(
                        MemorySigner::from_seed([4; 32])
                            .public_key()
                            .credential_id()
                    )
                    .unwrap()
                    .revoked_at
                    .is_some()
            );
        }
    }
}
