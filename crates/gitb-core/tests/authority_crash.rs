// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
#![cfg(all(feature = "native-store", not(target_family = "wasm")))]
use gitb_core::{
    ActionId, Change, CommitRequest, ContentId, DomainId, ElementId, MaintenanceLimits, NodeId,
    ProjectId, Repository, SessionId, TransactionId, UserId,
    identity::{
        action::{ActionBody, Operation, SignedAction, SigningIntent, sign_action},
        crypto::{MemorySigner, Signer},
        policy::{
            ControlChange, Permission, PolicyState, SignedControlRecord, Subject, TrustAnchor,
        },
    },
};
use std::{
    io::{BufRead, BufReader, Write},
    process::{Command, Stdio},
};
fn project() -> ProjectId {
    ProjectId::from_bytes([1; 16])
}
fn evidence() -> (TrustAnchor, SignedControlRecord, SignedAction) {
    let mut root = MemorySigner::from_seed([2; 32]);
    let mut user = MemorySigner::from_seed([3; 32]);
    let anchor = TrustAnchor::new(project(), DomainId::from_bytes([4; 16]), root.public_key());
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
    let control = policy.create_control(change, &mut root, digest).unwrap();
    policy.apply(control.clone()).unwrap();
    let action = sign_action(
        ActionBody {
            version: 1,
            profile: 1,
            project: project(),
            domain: anchor.domain(),
            id: ActionId::from_bytes([6; 16]),
            actor: Subject::User(UserId::from_bytes([5; 16])),
            credential: user.public_key().credential_id(),
            node: NodeId::from_bytes([7; 16]),
            session: SessionId::from_bytes([8; 16]),
            policy: policy.head(),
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
    (anchor, control, action)
}
fn ready_and_wait() {
    println!("JOURNAL_READY");
    std::io::stdout().flush().unwrap();
    loop {
        std::thread::park();
    }
}
#[test]
#[ignore = "subprocess worker invoked by journal crash recovery test"]
fn journal_crash_worker() {
    let path = std::env::var_os("GITB_JOURNAL_CRASH_PATH").expect("worker path");
    let mode = std::env::var("GITB_JOURNAL_CRASH_MODE").expect("worker mode");
    let repo = Repository::open(path).unwrap();
    if mode == "before-upgrade" {
        ready_and_wait();
    }
    repo.enable_authority_journal().unwrap();
    if mode == "after-upgrade" {
        ready_and_wait();
    }
    let (anchor, control, action) = evidence();
    repo.register_authority(anchor.clone()).unwrap();
    repo.append_control(&anchor, anchor.head(), control)
        .unwrap();
    if mode == "after-control" || mode == "before-proposal" {
        ready_and_wait();
    }
    let receipt = repo.retain_action(&anchor, action).unwrap();
    assert_eq!(receipt.durability, "local-durable-proposal");
    ready_and_wait();
}
#[test]
fn killed_process_retains_only_acknowledged_upgrade_control_and_proposal_boundaries() {
    for mode in [
        "before-upgrade",
        "after-upgrade",
        "after-control",
        "before-proposal",
        "after-proposal",
    ] {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("repo");
        let repo = Repository::create(&path, project()).unwrap();
        let request = CommitRequest {
            branch: "main".into(),
            transaction: TransactionId::from_bytes([1; 16]),
            expected_head: None,
            message: "Baseline".into(),
            changes: vec![Change {
                element: ElementId::from_bytes([1; 16]),
                expected: None,
                value: Some(b"model".to_vec()),
            }],
        };
        let revision = repo.commit(&request).unwrap().revision;
        drop(repo);
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "journal_crash_worker",
                "--nocapture",
            ])
            .env("GITB_JOURNAL_CRASH_PATH", &path)
            .env("GITB_JOURNAL_CRASH_MODE", mode)
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let (sender, receiver) = std::sync::mpsc::channel();
        let reader = std::thread::spawn(move || {
            let ready = BufReader::new(stdout)
                .lines()
                .any(|line| line.is_ok_and(|line| line.trim() == "JOURNAL_READY"));
            let _ = sender.send(ready);
        });
        if receiver.recv_timeout(std::time::Duration::from_secs(30)) != Ok(true) {
            let _ = child.kill();
            let _ = child.wait();
            let _ = reader.join();
            panic!("journal worker did not reach checkpoint: {mode}");
        }
        reader.join().unwrap();
        let killed = child.kill();
        let waited = child.wait();
        assert!(killed.is_ok(), "failed to terminate worker: {mode}");
        assert!(waited.is_ok(), "failed to collect worker: {mode}");
        assert!(matches!(
            Repository::open(&path),
            Err(gitb_core::Error::StorageQuarantined(_))
        ));
        let (reopened, recovery) = Repository::recover_completed_storage(
            &path,
            temp.path().join("recovered"),
            gitb_core::RecoveryLimits::default(),
        )
        .unwrap();
        assert!(recovery.replayed_floors > 0);
        assert!(matches!(
            Repository::open(&path),
            Err(gitb_core::Error::StorageQuarantined(_))
        ));
        assert_eq!(reopened.head("main").unwrap(), Some(revision));
        assert_eq!(reopened.commit(&request).unwrap().revision, revision);
        let report = reopened.verify(MaintenanceLimits::default()).unwrap();
        let control_exists = matches!(mode, "after-control" | "before-proposal" | "after-proposal");
        assert_eq!(report.authority_controls, u64::from(control_exists));
        assert_eq!(report.retained_actions, u64::from(mode == "after-proposal"));
        if mode == "after-proposal" {
            let (anchor, control, action) = evidence();
            assert!(reopened.retain_action(&anchor, action).unwrap().replayed);
            assert_eq!(
                reopened
                    .append_control(&anchor, anchor.head(), control.clone())
                    .unwrap(),
                control.id().unwrap()
            );
        }
    }
}
