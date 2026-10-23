// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
#![cfg(all(feature = "native-store", not(target_family = "wasm")))]
//! Process termination around completed public API boundaries. These tests do
//! not simulate physical power loss or interruption inside storage instructions.
use gitb_core::{
    ActionId, BranchBinding, BranchId, Change, CommitRequest, ContentId, DomainId, ElementId,
    Limits, MaintenanceLimits, NodeId, ProjectId, RealizationContext, Repository, SessionId,
    SignedEditRequest, TransactionId, UserId,
    edit::{EditPackage, ReadExpectation, Resource, ResourceDependency, ResourceKind},
    identity::{
        action::{ActionBody, Operation, SigningIntent, sign_action},
        crypto::{MemorySigner, Signer},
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

const READY: &str = "SIGNED_REALIZATION_READY ";
const BASELINE_VALUE: &[u8] = b"existing model baseline";
const SIGNED_VALUE: &[u8] = b"new signed wall";

fn project() -> ProjectId {
    ProjectId::from_bytes([1; 16])
}

fn baseline_request() -> CommitRequest {
    CommitRequest {
        branch: "main".into(),
        transaction: TransactionId::from_bytes([1; 16]),
        expected_head: None,
        message: "Preserved unattributed baseline".into(),
        changes: vec![Change {
            element: ElementId::from_bytes([1; 16]),
            expected: None,
            value: Some(BASELINE_VALUE.to_vec()),
        }],
    }
}

struct Evidence {
    anchor: TrustAnchor,
    control: SignedControlRecord,
    policy: PolicyState,
    binding: BranchBinding,
    edit: SignedEditRequest,
}

fn evidence(baseline: ContentId) -> Evidence {
    // Fixed seeds belong to this isolated test fixture; production enrollment
    // and protected credential storage are outside this crash-test boundary.
    let mut root = MemorySigner::from_seed([2; 32]);
    let mut user = MemorySigner::from_seed([3; 32]);
    let anchor = TrustAnchor::new(project(), DomainId::from_bytes([4; 16]), root.public_key());
    let mut policy = PolicyState::new(anchor.clone());
    let actor = Subject::User(UserId::from_bytes([5; 16]));
    let change = ControlChange::Enroll {
        subject: actor,
        public_key: user.public_key(),
        permissions: vec![Permission::Edit],
    };
    let confirmation = policy
        .prepare_control(change.clone(), root.public_key().credential_id())
        .digest()
        .unwrap();
    let control = policy
        .create_control(change, &mut root, confirmation)
        .unwrap();
    policy.apply(control.clone()).unwrap();
    let binding = BranchBinding {
        name: "main".into(),
        branch: BranchId::from_bytes([6; 16]),
        domain: anchor.domain(),
    };
    let blob = Resource {
        kind: ResourceKind::Blob,
        bytes: b"durably retained texture fixture".to_vec(),
        dependencies: vec![],
    };
    let manifest = Resource {
        kind: ResourceKind::Manifest,
        bytes: vec![],
        dependencies: vec![ResourceDependency {
            id: blob.content_id().unwrap(),
            kind: ResourceKind::Blob,
        }],
    };
    let mut resources = vec![blob, manifest];
    resources.sort_by_key(|resource| resource.content_id().unwrap());
    let package = EditPackage {
        project: project(),
        branch: binding.branch,
        request: CommitRequest {
            branch: binding.name.clone(),
            transaction: TransactionId::from_bytes([10; 16]),
            expected_head: Some(baseline),
            message: "Realize signed wall with declared resources".into(),
            changes: vec![Change {
                element: ElementId::from_bytes([9; 16]),
                expected: None,
                value: Some(SIGNED_VALUE.to_vec()),
            }],
        },
        reads: vec![
            ReadExpectation {
                element: ElementId::from_bytes([1; 16]),
                expected: Some(Repository::blob_id(BASELINE_VALUE)),
            },
            ReadExpectation {
                element: ElementId::from_bytes([9; 16]),
                expected: None,
            },
        ],
        resources,
    };
    let action = sign_action(
        ActionBody {
            version: 1,
            profile: 1,
            project: project(),
            domain: anchor.domain(),
            id: ActionId::from_bytes([11; 16]),
            actor,
            credential: user.public_key().credential_id(),
            node: NodeId::from_bytes([7; 16]),
            session: SessionId::from_bytes([8; 16]),
            policy: policy.head(),
            claimed_timestamp: None,
            sources: vec![],
            operation: Operation::Edit(package.edit_intent(Limits::default()).unwrap()),
        },
        &mut user,
        SigningIntent::Routine,
    )
    .unwrap();
    Evidence {
        anchor,
        control,
        policy,
        binding,
        edit: SignedEditRequest { action, package },
    }
}

fn ready_and_wait(revision: Option<ContentId>) -> ! {
    let value = revision.map_or_else(|| "none".into(), |id| id.to_string());
    println!("{READY}{value}");
    std::io::stdout().flush().unwrap();
    loop {
        std::thread::park();
    }
}

#[test]
#[ignore = "subprocess worker invoked by signed realization crash recovery test"]
fn signed_realization_crash_worker() {
    let path = std::env::var_os("GITB_SIGNED_CRASH_PATH").expect("worker repository path");
    let mode = std::env::var("GITB_SIGNED_CRASH_MODE").expect("worker mode");
    let baseline = std::env::var("GITB_SIGNED_CRASH_BASE")
        .expect("worker baseline revision")
        .parse()
        .unwrap();
    let repo = Repository::open(path).unwrap();
    let evidence = evidence(baseline);
    if mode == "before-migration" {
        ready_and_wait(None);
    }
    repo.enable_signed_realization(std::slice::from_ref(&evidence.binding))
        .unwrap();
    if mode == "after-migration" {
        ready_and_wait(None);
    }
    assert_eq!(mode, "after-realization", "unknown worker boundary");
    let receipt = repo
        .realize_edit(
            RealizationContext {
                anchor: &evidence.anchor,
                remembered_policy: Some(evidence.policy.head()),
                expected_policy: evidence.policy.head(),
            },
            &evidence.edit,
        )
        .unwrap();
    assert!(receipt.model_applied);
    assert!(receipt.declared_content_closure_verified);
    assert!(!receipt.shared_admission);
    assert!(!receipt.replayed);
    // The parent terminates us after this successful API return. It checks that
    // the committed revision and exact retry receipt survive process restart.
    ready_and_wait(Some(receipt.revision));
}

fn terminate_at_boundary(
    path: &std::path::Path,
    mode: &str,
    baseline: ContentId,
) -> Option<ContentId> {
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--ignored",
            "--exact",
            "signed_realization_crash_worker",
            "--nocapture",
        ])
        .env("GITB_SIGNED_CRASH_PATH", path)
        .env("GITB_SIGNED_CRASH_MODE", mode)
        .env("GITB_SIGNED_CRASH_BASE", baseline.to_string())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let (sender, receiver) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if let Some(value) = line.strip_prefix(READY) {
                let revision = if value == "none" {
                    Ok(None)
                } else {
                    value.parse::<ContentId>().map(Some).map_err(|_| ())
                };
                let _ = sender.send(revision);
                return;
            }
        }
        let _ = sender.send(Err(()));
    });
    let ready = receiver.recv_timeout(Duration::from_secs(30));
    // Clean up before asserting readiness, including timeout and early-exit
    // paths. No failed assertion may leave an intentionally parked child alive.
    let killed = child.kill();
    let waited = child.wait();
    let joined = reader.join();
    let revision = match ready {
        Ok(Ok(revision)) => revision,
        _ => panic!("signed realization worker did not reach boundary: {mode}"),
    };
    assert!(killed.is_ok(), "failed to terminate worker: {mode}");
    assert!(waited.is_ok(), "failed to collect worker: {mode}");
    assert!(joined.is_ok(), "failed to collect readiness reader: {mode}");
    revision
}

#[test]
fn terminated_process_preserves_migration_and_signed_realization_api_boundaries() {
    for mode in ["before-migration", "after-migration", "after-realization"] {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("repo");
        let repo = Repository::create(&path, project()).unwrap();
        let baseline_request = baseline_request();
        let baseline = repo.commit(&baseline_request).unwrap().revision;
        let evidence = evidence(baseline);
        repo.enable_authority_journal().unwrap();
        repo.register_authority(evidence.anchor.clone()).unwrap();
        repo.append_control(
            &evidence.anchor,
            evidence.anchor.head(),
            evidence.control.clone(),
        )
        .unwrap();
        drop(repo);

        let acknowledged_revision = terminate_at_boundary(&path, mode, baseline);
        assert!(matches!(
            Repository::open(&path),
            Err(gitb_core::Error::StorageQuarantined(_))
        ));
        let (reopened, recovery) = Repository::recover_completed_storage(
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
        let applied = mode == "after-realization";
        let migrated = mode != "before-migration";
        assert_eq!(acknowledged_revision.is_some(), applied);
        assert_eq!(
            reopened.head("main").unwrap(),
            Some(acknowledged_revision.unwrap_or(baseline))
        );
        let original = reopened.commit(&baseline_request).unwrap();
        assert!(original.replayed);
        assert_eq!(original.revision, baseline);
        assert_eq!(original.attribution, "unattributed-draft");
        assert_eq!(
            reopened
                .value(baseline, ElementId::from_bytes([1; 16]))
                .unwrap(),
            Some(BASELINE_VALUE.to_vec())
        );
        assert_eq!(
            reopened
                .value(baseline, ElementId::from_bytes([9; 16]))
                .unwrap(),
            None
        );
        let report = reopened.verify(MaintenanceLimits::default()).unwrap();
        assert_eq!(report.authorities, 1);
        assert_eq!(report.authority_controls, 1);
        assert_eq!(report.retained_actions, u64::from(applied));
        assert_eq!(report.revisions, 1 + u64::from(applied));
        assert_eq!(report.transactions, 1 + u64::from(applied));
        assert_eq!(report.realization_branches, u64::from(migrated));
        assert_eq!(report.edit_descriptors, u64::from(applied));
        assert_eq!(report.edit_resources, 2 * u64::from(applied));
        assert_eq!(report.edit_realizations, u64::from(applied));
        assert_eq!(report.realization_transactions, u64::from(applied));
        let mut backup = Vec::new();
        reopened
            .write_backup(&mut backup, MaintenanceLimits::default())
            .unwrap();
        assert_eq!(
            &backup[..8],
            if migrated {
                b"GBBACK\x03\0"
            } else {
                b"GBBACK\x02\0"
            }
        );
        if let Some(revision) = acknowledged_revision {
            assert_eq!(
                reopened
                    .value(revision, ElementId::from_bytes([9; 16]))
                    .unwrap(),
                Some(SIGNED_VALUE.to_vec())
            );
            assert_eq!(
                reopened
                    .value(revision, ElementId::from_bytes([1; 16]))
                    .unwrap(),
                Some(BASELINE_VALUE.to_vec())
            );
            let retry = reopened
                .realize_edit(
                    RealizationContext {
                        anchor: &evidence.anchor,
                        remembered_policy: Some(evidence.policy.head()),
                        expected_policy: evidence.policy.head(),
                    },
                    &evidence.edit,
                )
                .unwrap();
            assert!(retry.replayed);
            assert_eq!(retry.revision, revision);
            assert_eq!(
                retry.signed_content,
                evidence.edit.action.content_id().unwrap()
            );
            assert_eq!(retry.realized_policy, evidence.policy.head());
            assert_eq!(reopened.head("main").unwrap(), Some(revision));
            assert_eq!(
                reopened
                    .verify(MaintenanceLimits::default())
                    .unwrap()
                    .edit_realizations,
                1
            );
        }
    }
}
