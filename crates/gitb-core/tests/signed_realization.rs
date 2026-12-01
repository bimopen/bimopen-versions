// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
#![cfg(all(feature = "native-store", not(target_family = "wasm")))]
use gitb_core::{
    ActionId, BranchBinding, BranchId, Change, CommitRequest, ContentId, DomainId, ElementId,
    MaintenanceLimits, NodeId, ProjectId, RealizationContext, Repository, SessionId,
    SignedEditRequest, TransactionId, UserId,
    edit::{EditPackage, ReadExpectation, Resource, ResourceDependency, ResourceKind},
    identity::{
        action::{ActionBody, Operation, SigningIntent, sign_action},
        crypto::{MemorySigner, Signer},
        dossier::PresentedPolicyDecision,
        policy::{ControlChange, Permission, PolicyState, Subject, TrustAnchor},
    },
};
struct Fixture {
    temp: tempfile::TempDir,
    repo: Repository,
    anchor: TrustAnchor,
    root: MemorySigner,
    user: MemorySigner,
    policy: PolicyState,
    branch: BranchId,
}
impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let project = ProjectId::from_bytes([1; 16]);
        let repo = Repository::create(temp.path().join("source"), project).unwrap();
        repo.enable_authority_journal().unwrap();
        let mut root = MemorySigner::from_seed([2; 32]);
        let user = MemorySigner::from_seed([3; 32]);
        let anchor = TrustAnchor::new(project, DomainId::from_bytes([4; 16]), root.public_key());
        repo.register_authority(anchor.clone()).unwrap();
        let mut policy = PolicyState::new(anchor.clone());
        let change = ControlChange::Enroll {
            subject: Subject::User(UserId::from_bytes([5; 16])),
            public_key: user.public_key(),
            permissions: vec![Permission::Edit, Permission::Comment],
        };
        let digest = policy
            .prepare_control(change.clone(), root.public_key().credential_id())
            .digest()
            .unwrap();
        let record = policy.create_control(change, &mut root, digest).unwrap();
        repo.append_control(&anchor, policy.head(), record.clone())
            .unwrap();
        policy.apply(record).unwrap();
        let branch = BranchId::from_bytes([6; 16]);
        repo.enable_signed_realization(&[BranchBinding {
            name: "main".into(),
            branch,
            domain: anchor.domain(),
        }])
        .unwrap();
        Self {
            temp,
            repo,
            anchor,
            root,
            user,
            policy,
            branch,
        }
    }

    fn edit(
        &mut self,
        n: u128,
        expected: Option<ContentId>,
        value: Option<&[u8]>,
        resources: Vec<Resource>,
    ) -> SignedEditRequest {
        let package = EditPackage {
            project: self.anchor.project(),
            branch: self.branch,
            request: CommitRequest {
                branch: "main".into(),
                transaction: TransactionId::from_bytes((n + 1000).to_be_bytes()),
                expected_head: self.repo.head("main").unwrap(),
                message: format!("Signed edit {n}"),
                changes: vec![Change {
                    element: ElementId::from_bytes([9; 16]),
                    expected,
                    value: value.map(|v| v.to_vec()),
                }],
            },
            reads: vec![ReadExpectation {
                element: ElementId::from_bytes([9; 16]),
                expected,
            }],
            resources,
        };
        self.sign(n, package)
    }
    fn sign(&mut self, n: u128, package: EditPackage) -> SignedEditRequest {
        let operation = Operation::Edit(package.edit_intent(gitb_core::Limits::default()).unwrap());
        let action = sign_action(
            ActionBody {
                version: 1,
                profile: 1,
                project: self.anchor.project(),
                domain: self.anchor.domain(),
                id: ActionId::from_bytes(n.to_be_bytes()),
                actor: Subject::User(UserId::from_bytes([5; 16])),
                credential: self.user.public_key().credential_id(),
                node: NodeId::from_bytes([7; 16]),
                session: SessionId::from_bytes([8; 16]),
                policy: self.policy.head(),
                claimed_timestamp: None,
                sources: vec![],
                operation,
            },
            &mut self.user,
            SigningIntent::Routine,
        )
        .unwrap();
        SignedEditRequest { action, package }
    }
    fn apply(
        &self,
        request: &SignedEditRequest,
    ) -> gitb_core::Result<gitb_core::RealizationReceipt> {
        self.repo.realize_edit(
            RealizationContext {
                anchor: &self.anchor,
                remembered_policy: Some(self.policy.head()),
                expected_policy: self.policy.head(),
            },
            request,
        )
    }
    fn revoke(&mut self) {
        let change = ControlChange::Revoke {
            credential: self.user.public_key().credential_id(),
        };
        let digest = self
            .policy
            .prepare_control(change.clone(), self.root.public_key().credential_id())
            .digest()
            .unwrap();
        let record = self
            .policy
            .create_control(change, &mut self.root, digest)
            .unwrap();
        self.repo
            .append_control(&self.anchor, self.policy.head(), record.clone())
            .unwrap();
        self.policy.apply(record).unwrap();
    }
}

#[test]
fn signed_realization_branch_deletion_requires_a_protected_control_event() {
    let fixture = Fixture::new();
    let before = fixture.repo.head("main").unwrap();
    assert!(matches!(
        fixture.repo.delete_branch("main", before),
        Err(gitb_core::Error::Invalid(_))
    ));
    assert_eq!(fixture.repo.head("main").unwrap(), before);
}

fn resources() -> Vec<Resource> {
    let blob = Resource {
        kind: ResourceKind::Blob,
        bytes: b"shared texture fixture".to_vec(),
        dependencies: vec![],
    };
    let manifest = Resource {
        kind: ResourceKind::Manifest,
        bytes: vec![],
        dependencies: vec![ResourceDependency {
            kind: ResourceKind::Blob,
            id: blob.content_id().unwrap(),
        }],
    };
    let mut resources = vec![blob, manifest];
    resources.sort_by_key(|r| r.content_id().unwrap());
    resources
}
#[test]
fn actual_signed_changes_are_atomic_and_resources_are_deduplicated() {
    let mut f = Fixture::new();
    let first = f.edit(1, None, Some(b"wall"), resources());
    let a = f.apply(&first).unwrap();
    assert!(a.model_applied);
    assert!(a.declared_content_closure_verified);
    assert!(!a.shared_admission);
    assert!(!a.semantic_dependencies_inferred);
    assert_eq!(
        f.repo
            .value(a.revision, ElementId::from_bytes([9; 16]))
            .unwrap(),
        Some(b"wall".to_vec())
    );
    let second = f.edit(
        2,
        Some(Repository::blob_id(b"wall")),
        Some(b"changed wall"),
        resources(),
    );
    let b = f.apply(&second).unwrap();
    assert_ne!(a.revision, b.revision);
    assert_ne!(a.descriptor_id, b.descriptor_id);
    let report = f.repo.verify(MaintenanceLimits::default()).unwrap();
    assert_eq!(report.edit_resources, 2);
    assert_eq!(report.edit_descriptors, 2);
    assert_eq!(report.edit_realizations, 2);
    let retry = f.apply(&first).unwrap();
    assert!(retry.replayed);
    assert_eq!(retry.revision, a.revision);
    assert_eq!(f.repo.head("main").unwrap(), Some(b.revision));
    assert!(f.repo.commit(&first.package.request).is_err());
}
#[test]
fn changed_payload_and_additional_false_read_do_not_move_branch_or_retain_partial_evidence() {
    let mut f = Fixture::new();
    let first = f.edit(1, None, Some(b"wall"), vec![]);
    let a = f.apply(&first).unwrap();
    let mut changed = f.edit(
        2,
        Some(Repository::blob_id(b"wall")),
        Some(b"next"),
        resources(),
    );
    changed.package.request.changes[0].value = Some(b"forged next".to_vec());
    assert!(f.apply(&changed).is_err());
    let mut package = f
        .edit(3, Some(Repository::blob_id(b"wall")), Some(b"next"), vec![])
        .package;
    package.reads.push(ReadExpectation {
        element: ElementId::from_bytes([10; 16]),
        expected: Some(Repository::blob_id(b"does not exist")),
    });
    let bad = f.sign(3, package);
    assert!(f.apply(&bad).is_err());
    assert_eq!(f.repo.head("main").unwrap(), Some(a.revision));
    let report = f.repo.verify(MaintenanceLimits::default()).unwrap();
    assert_eq!(report.edit_realizations, 1);
    assert_eq!(report.edit_resources, 0);
    assert_eq!(report.retained_actions, 1);
}
#[test]
fn successful_retry_survives_revocation_but_proposal_only_is_not_a_model_receipt() {
    let mut f = Fixture::new();
    let first = f.edit(1, None, Some(b"wall"), vec![]);
    let original = f.apply(&first).unwrap();
    let pending = f.edit(
        2,
        Some(Repository::blob_id(b"wall")),
        Some(b"pending"),
        vec![],
    );
    f.repo
        .retain_action(&f.anchor, pending.action.clone())
        .unwrap();
    f.revoke();
    let retry = f.apply(&first).unwrap();
    assert!(retry.replayed);
    assert_eq!(retry.revision, original.revision);
    assert_eq!(retry.realized_policy, original.realized_policy);
    assert!(matches!(
        retry.presented_policy_decision,
        PresentedPolicyDecision::Denied { .. }
    ));
    assert!(f.apply(&pending).is_err());
    assert_eq!(f.repo.head("main").unwrap(), Some(original.revision));
    assert_eq!(
        f.repo
            .verify(MaintenanceLimits::default())
            .unwrap()
            .edit_realizations,
        1
    );
}
#[test]
fn full_snapshot_recovers_signed_payloads_after_source_deletion_and_current_model_deletion() {
    let mut f = Fixture::new();
    let first = f.edit(1, None, Some(b"wall"), resources());
    let original = f.apply(&first).unwrap();
    let deletion = f.edit(2, Some(Repository::blob_id(b"wall")), None, vec![]);
    let deleted = f.apply(&deletion).unwrap();
    let file = f.temp.path().join("full.backup");
    let backup = f
        .repo
        .export_backup(&file, MaintenanceLimits::default())
        .unwrap();
    assert_eq!(&std::fs::read(&file).unwrap()[..8], b"GBBACK\x03\0");
    let destination = f.temp.path().join("restored");
    let source = f.temp.path().join("source");
    drop(f.repo);
    std::fs::remove_dir_all(source).unwrap();
    let (restored, report) = Repository::restore_backup(
        &file,
        &destination,
        Some(backup.snapshot),
        MaintenanceLimits::default(),
    )
    .unwrap();
    assert_eq!(report.verification.edit_resources, 2);
    assert_eq!(report.verification.edit_realizations, 2);
    assert_eq!(
        restored
            .value(deleted.revision, ElementId::from_bytes([9; 16]))
            .unwrap(),
        None
    );
    assert_eq!(
        restored
            .value(original.revision, ElementId::from_bytes([9; 16]))
            .unwrap(),
        Some(b"wall".to_vec())
    );
    let retry = restored
        .realize_edit(
            RealizationContext {
                anchor: &f.anchor,
                remembered_policy: Some(f.policy.head()),
                expected_policy: f.policy.head(),
            },
            &first,
        )
        .unwrap();
    assert!(retry.replayed);
    let mut output = Vec::new();
    restored
        .write_backup(&mut output, MaintenanceLimits::default())
        .unwrap();
    assert_eq!(output, std::fs::read(file).unwrap());
}
#[test]
fn signed_profile_branch_creation_requires_unique_explicit_identities() {
    let f = Fixture::new();
    assert!(f.repo.create_branch("implicit", None).is_err());
    let other = BranchBinding {
        name: "variant".into(),
        branch: BranchId::from_bytes([20; 16]),
        domain: f.anchor.domain(),
    };
    f.repo
        .create_branch_with_identity(other.clone(), None)
        .unwrap();
    assert!(
        f.repo
            .create_branch_with_identity(
                BranchBinding {
                    name: "duplicate".into(),
                    ..other
                },
                None
            )
            .is_err()
    );
    assert_eq!(f.repo.head("variant").unwrap(), None);
    assert_eq!(
        f.repo
            .verify(MaintenanceLimits::default())
            .unwrap()
            .realization_branches,
        2
    );
}
#[test]
fn unsigned_drafts_remain_possible_without_fabricating_a_signed_author() {
    let mut f = Fixture::new();
    let signed = f.edit(1, None, Some(b"wall"), vec![]);
    let head = f.apply(&signed).unwrap().revision;
    let request = CommitRequest {
        branch: "main".into(),
        transaction: TransactionId::from_bytes([99; 16]),
        expected_head: Some(head),
        message: "Offline unattributed draft".into(),
        changes: vec![Change {
            element: ElementId::from_bytes([9; 16]),
            expected: Some(Repository::blob_id(b"wall")),
            value: Some(b"draft".to_vec()),
        }],
    };
    let saved = f.repo.commit(&request).unwrap();
    assert_eq!(saved.attribution, "unattributed-draft");
    let report = f.repo.verify(MaintenanceLimits::default()).unwrap();
    assert_eq!(report.revisions, 2);
    assert_eq!(report.edit_realizations, 1);
}

struct ConcurrentSignedWriter<'a> {
    fixture: &'a Fixture,
    next: Option<SignedEditRequest>,
    bytes: Vec<u8>,
    realized: Option<ContentId>,
}
impl std::io::Write for ConcurrentSignedWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if let Some(next) = self.next.take() {
            self.realized = Some(
                self.fixture
                    .apply(&next)
                    .map_err(std::io::Error::other)?
                    .revision,
            );
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
#[test]
fn signed_backup_pins_model_evidence_and_resource_tables_during_a_concurrent_edit() {
    let mut f = Fixture::new();
    let first = f.edit(1, None, Some(b"wall"), resources());
    let original = f.apply(&first).unwrap();
    let second = f.edit(
        2,
        Some(Repository::blob_id(b"wall")),
        Some(b"later"),
        vec![],
    );
    let mut output = ConcurrentSignedWriter {
        fixture: &f,
        next: Some(second),
        bytes: vec![],
        realized: None,
    };
    let report = f
        .repo
        .write_backup(&mut output, MaintenanceLimits::default())
        .unwrap();
    let later = output.realized.unwrap();
    assert_eq!(f.repo.head("main").unwrap(), Some(later));
    let file = f.temp.path().join("pinned.backup");
    std::fs::write(&file, output.bytes).unwrap();
    let (restored, evidence) = Repository::restore_backup(
        &file,
        f.temp.path().join("pinned-restored"),
        Some(report.snapshot),
        MaintenanceLimits::default(),
    )
    .unwrap();
    assert_eq!(restored.head("main").unwrap(), Some(original.revision));
    assert!(matches!(
        restored.revision(later),
        Err(gitb_core::Error::Missing(_))
    ));
    assert_eq!(evidence.verification.edit_realizations, 1);
    assert_eq!(evidence.verification.edit_descriptors, 1);
    assert_eq!(evidence.verification.retained_actions, 1);
    assert_eq!(evidence.verification.edit_resources, 2);
}
#[test]
fn valid_backup_checksum_cannot_hide_a_broken_realization_reverse_link() {
    let mut f = Fixture::new();
    let first = f.edit(1, None, Some(b"wall"), resources());
    f.apply(&first).unwrap();
    let mut bytes = Vec::new();
    f.repo
        .write_backup(&mut bytes, MaintenanceLimits::default())
        .unwrap();
    // The single final reverse-index value precedes the 32-byte checksum.
    let body_end = bytes.len() - 32;
    bytes[body_end - 32..body_end].fill(0);
    let digest = ContentId::hash(&bytes[..body_end]);
    bytes[body_end..].copy_from_slice(digest.as_bytes());
    let file = f.temp.path().join("broken-link.backup");
    let destination = f.temp.path().join("must-not-publish");
    std::fs::write(&file, &bytes).unwrap();
    let before = std::fs::read_dir(f.temp.path()).unwrap().count();
    assert!(
        Repository::restore_backup(&file, &destination, None, MaintenanceLimits::default())
            .is_err()
    );
    assert!(!destination.exists());
    assert_eq!(std::fs::read_dir(f.temp.path()).unwrap().count(), before);
    assert_eq!(
        f.repo
            .verify(MaintenanceLimits::default())
            .unwrap()
            .edit_realizations,
        1
    );
}
#[test]
fn signed_resource_restore_limits_reject_without_publishing() {
    let mut f = Fixture::new();
    let first = f.edit(1, None, Some(b"wall"), resources());
    f.apply(&first).unwrap();
    let file = f.temp.path().join("bounded.backup");
    f.repo
        .export_backup(&file, MaintenanceLimits::default())
        .unwrap();
    let destination = f.temp.path().join("limited-restored");
    let limits = MaintenanceLimits {
        max_resource_bytes: 8,
        ..Default::default()
    };
    assert!(Repository::restore_backup(&file, &destination, None, limits).is_err());
    assert!(!destination.exists());
}
