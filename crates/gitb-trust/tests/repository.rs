// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Cross-store policy coordination with deterministic public fixtures only.
use gitb_core::{
    BranchBinding, BranchId, DomainId, MaintenanceLimits, PreparedPolicyWrite, ProjectId,
    Repository, UserId,
    identity::{
        crypto::{MemorySigner, Signer},
        policy::{
            ControlChange, Permission, PolicyState, SignedControlRecord, Subject, TrustAnchor,
        },
        trust::{TRUST_PROFILE, TrustEnrollment},
    },
};
use gitb_trust::{PendingIntent, PendingPolicyOperation, TrustStore, repository as coordinated};
use std::path::Path;
fn private_directory(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    #[cfg(not(unix))]
    let _ = path;
}
fn pin(store: &TrustStore, anchor: &TrustAnchor) {
    let enrollment = TrustEnrollment {
        profile: TRUST_PROFILE,
        project: anchor.project(),
        domain: anchor.domain(),
        root: *anchor.root(),
    };
    store
        .bootstrap(
            &enrollment,
            enrollment.fingerprint(),
            enrollment.digest().unwrap(),
        )
        .unwrap();
}
fn sign(
    policy: &PolicyState,
    root: &mut MemorySigner,
    change: ControlChange,
) -> SignedControlRecord {
    let record = policy.prepare_control(change, root.public_key().credential_id());
    let confirmation = record.digest().unwrap();
    SignedControlRecord::sign_record(record, root, confirmation).unwrap()
}
fn enroll(
    policy: &PolicyState,
    root: &mut MemorySigner,
    seed: u8,
    subject: u8,
) -> SignedControlRecord {
    sign(
        policy,
        root,
        ControlChange::Enroll {
            subject: Subject::User(UserId::from_bytes([subject; 16])),
            public_key: MemorySigner::from_seed([seed; 32]).public_key(),
            permissions: vec![Permission::Comment],
        },
    )
}
struct Fixture {
    directory: tempfile::TempDir,
    store: TrustStore,
    repo: Repository,
    anchor: TrustAnchor,
    root: MemorySigner,
    policy: PolicyState,
}
impl Fixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        private_directory(directory.path());
        let project = ProjectId::from_bytes([1; 16]);
        let domain = DomainId::from_bytes([2; 16]);
        let root = MemorySigner::from_seed([3; 32]);
        let anchor = TrustAnchor::new(project, domain, root.public_key());
        let store = TrustStore::create_new(directory.path().join("account")).unwrap();
        pin(&store, &anchor);
        let repo = Repository::create(directory.path().join("model"), project).unwrap();
        repo.enable_authority_journal().unwrap();
        coordinated::register_authority(&store, &repo, &anchor).unwrap();
        let policy = PolicyState::new(anchor.clone());
        Self {
            directory,
            store,
            repo,
            anchor,
            root,
            policy,
        }
    }
    fn append(&mut self, record: SignedControlRecord) -> gitb_trust::CompletionReceipt {
        let receipt = coordinated::append_control(
            &self.store,
            &self.repo,
            &self.anchor,
            None,
            record.record.previous,
            record.clone(),
        )
        .unwrap();
        self.policy.apply(record).unwrap();
        receipt
    }
}
fn stage_control<'a>(
    fixture: &'a Fixture,
    record: SignedControlRecord,
) -> (PendingIntent, PreparedPolicyWrite<'a>) {
    let guard = fixture.store.guard().unwrap();
    let pin = guard
        .pin(fixture.anchor.project(), fixture.anchor.domain())
        .unwrap();
    let current = fixture
        .repo
        .authority_policy_snapshot(&fixture.anchor, Some(pin.checkpoint().head))
        .unwrap();
    let observed = pin.advance_verified_policy(&current).unwrap();
    let mut next = current;
    next.apply(record.clone()).unwrap();
    let projected = observed.next().advance_verified_policy(&next).unwrap();
    let operation = PendingPolicyOperation::AppendControl {
        anchor: fixture.anchor.clone(),
        remembered: None,
        expected_policy: record.record.previous,
        record: record.clone(),
    };
    let prepared = fixture
        .repo
        .prepare_control_with_checkpoint(
            &fixture.anchor,
            Some(pin.checkpoint().head),
            record.record.previous,
            record,
        )
        .unwrap();
    let pending = guard.stage(operation, &[observed], &[projected]).unwrap();
    (pending, prepared)
}
#[test]
fn confirmed_registration_and_control_receipts_are_immutable_after_new_policy() {
    let mut f = Fixture::new();
    let record = enroll(&f.policy, &mut f.root, 5, 6);
    let retained = record.id().unwrap();
    let first = f.append(record.clone());
    assert_eq!(first.operation_targets[0].checkpoint.head, retained);
    assert!(first.local_durable_host_trust);
    let revoked = sign(
        &f.policy,
        &mut f.root,
        ControlChange::Revoke {
            credential: MemorySigner::from_seed([5; 32])
                .public_key()
                .credential_id(),
        },
    );
    f.append(revoked);
    let retry = coordinated::append_control(
        &f.store,
        &f.repo,
        &f.anchor,
        None,
        record.record.previous,
        record,
    )
    .unwrap();
    assert_eq!(retry, first);
    assert_eq!(
        f.store
            .pin(f.anchor.project(), f.anchor.domain())
            .unwrap()
            .checkpoint()
            .head,
        f.policy.head()
    );
    assert_eq!(f.store.receipt(first.id).unwrap(), Some(first));
    assert!(f.store.pending(f.anchor.project()).unwrap().is_none());
}
#[test]
fn restored_old_repository_cannot_lower_the_automatic_account_floor() {
    let mut f = Fixture::new();
    let backup = f.directory.path().join("old.backup");
    f.repo
        .export_backup(&backup, MaintenanceLimits::default())
        .unwrap();
    let record = enroll(&f.policy, &mut f.root, 5, 6);
    f.append(record.clone());
    let (old, _) = Repository::restore_backup(
        &backup,
        f.directory.path().join("old-model"),
        None,
        MaintenanceLimits::default(),
    )
    .unwrap();
    let generation = f.store.status().unwrap().generation;
    // Even an exact retained operation replay cannot acknowledge an old copy.
    assert!(coordinated::register_authority(&f.store, &old, &f.anchor).is_err());
    assert_eq!(f.store.status().unwrap().generation, generation);
    assert!(f.store.pending(f.anchor.project()).unwrap().is_none());
}
#[test]
fn unknown_root_and_wrong_native_profile_fail_before_durable_staging() {
    let f = Fixture::new();
    let empty = TrustStore::create_new(f.directory.path().join("unconfigured-account")).unwrap();
    let generation = empty.status().unwrap().generation;
    assert!(coordinated::register_authority(&empty, &f.repo, &f.anchor).is_err());
    assert_eq!(empty.status().unwrap().generation, generation);
    assert!(empty.pending(f.anchor.project()).unwrap().is_none());
    let draft = Repository::create(f.directory.path().join("draft"), f.anchor.project()).unwrap();
    let generation = f.store.status().unwrap().generation;
    assert!(coordinated::register_authority(&f.store, &draft, &f.anchor).is_err());
    assert_eq!(f.store.status().unwrap().generation, generation);
    assert!(f.store.pending(f.anchor.project()).unwrap().is_none());
}
#[test]
fn staged_before_commit_requires_exact_recovery_and_blocks_competing_operation() {
    let f = Fixture::new();
    let mut root = MemorySigner::from_seed([3; 32]);
    let record = enroll(&f.policy, &mut root, 5, 6);
    let (pending, prepared) = stage_control(&f, record.clone());
    drop(prepared); // Simulated process death before the native commit.
    let generation = f.store.status().unwrap().generation;
    assert!(f.store.pin(f.anchor.project(), f.anchor.domain()).is_err());
    let competing = enroll(&f.policy, &mut root, 7, 8);
    assert!(
        coordinated::append_control(
            &f.store,
            &f.repo,
            &f.anchor,
            None,
            competing.record.previous,
            competing
        )
        .is_err()
    );
    assert_eq!(f.store.status().unwrap().generation, generation);
    assert!(
        coordinated::recover_policy_operation(
            &f.store,
            &f.repo,
            gitb_core::ContentId::hash(b"wrong-operation")
        )
        .is_err()
    );
    let receipt = coordinated::recover_policy_operation(&f.store, &f.repo, pending.id).unwrap();
    assert_eq!(receipt.id, pending.id);
    assert_eq!(
        receipt.operation_targets[0].checkpoint.head,
        record.id().unwrap()
    );
    assert_eq!(
        f.repo
            .authority_policy_snapshot(&f.anchor, None)
            .unwrap()
            .head(),
        record.id().unwrap()
    );
    assert!(f.store.pending(f.anchor.project()).unwrap().is_none());
}
#[test]
fn committed_native_policy_before_finalization_recovers_to_verified_later_floor() {
    let f = Fixture::new();
    let mut root = MemorySigner::from_seed([3; 32]);
    let record = enroll(&f.policy, &mut root, 5, 6);
    let (pending, prepared) = stage_control(&f, record.clone());
    prepared.commit().unwrap();
    // A later received native control is allowed to extend the retained target.
    let mut current = f.policy.clone();
    current.apply(record.clone()).unwrap();
    let later = sign(
        &current,
        &mut root,
        ControlChange::SetPermissions {
            credential: MemorySigner::from_seed([5; 32])
                .public_key()
                .credential_id(),
            permissions: vec![Permission::Edit, Permission::Comment],
        },
    );
    f.repo
        .append_control(&f.anchor, current.head(), later.clone())
        .unwrap();
    current.apply(later).unwrap();
    let receipt = coordinated::recover_policy_operation(&f.store, &f.repo, pending.id).unwrap();
    assert_eq!(
        receipt.operation_targets[0].checkpoint.head,
        record.id().unwrap()
    );
    assert_eq!(receipt.targets[0].checkpoint.head, current.head());
    assert_eq!(
        f.store
            .pin(f.anchor.project(), f.anchor.domain())
            .unwrap()
            .checkpoint()
            .head,
        current.head()
    );
    let retry = coordinated::append_control(
        &f.store,
        &f.repo,
        &f.anchor,
        None,
        record.record.previous,
        record,
    )
    .unwrap();
    assert_eq!(retry, receipt);
}
#[test]
fn competing_native_fork_cannot_clear_a_pending_policy_barrier() {
    let f = Fixture::new();
    let mut root = MemorySigner::from_seed([3; 32]);
    let wanted = enroll(&f.policy, &mut root, 5, 6);
    let (pending, prepared) = stage_control(&f, wanted);
    drop(prepared);
    let conflicting = enroll(&f.policy, &mut root, 7, 8);
    let conflicting_head = conflicting.id().unwrap();
    f.repo
        .append_control(&f.anchor, conflicting.record.previous, conflicting)
        .unwrap();
    assert!(coordinated::recover_policy_operation(&f.store, &f.repo, pending.id).is_err());
    assert_eq!(f.store.pending(f.anchor.project()).unwrap(), Some(pending));
    assert_eq!(
        f.store
            .recovery_pin(f.anchor.project(), f.anchor.domain())
            .unwrap()
            .checkpoint()
            .head,
        conflicting_head
    );
}
#[test]
fn fresh_host_can_record_existing_history_without_reapplying_native_controls() {
    let mut f = Fixture::new();
    let record = enroll(&f.policy, &mut f.root, 5, 6);
    f.append(record.clone());
    let fresh = TrustStore::create_new(f.directory.path().join("fresh-account")).unwrap();
    pin(&fresh, &f.anchor);
    let before = f.repo.verify(MaintenanceLimits::default()).unwrap();
    let receipt = coordinated::append_control(
        &fresh,
        &f.repo,
        &f.anchor,
        None,
        record.record.previous,
        record,
    )
    .unwrap();
    let after = f.repo.verify(MaintenanceLimits::default()).unwrap();
    assert_eq!(before.authority_controls, after.authority_controls);
    assert_eq!(before.object_bytes, after.object_bytes);
    assert_eq!(receipt.targets[0].checkpoint.head, f.policy.head());
    assert_eq!(
        fresh
            .pin(f.anchor.project(), f.anchor.domain())
            .unwrap()
            .checkpoint()
            .head,
        f.policy.head()
    );
    assert!(fresh.pending(f.anchor.project()).unwrap().is_none());
}
#[test]
fn profile3_historical_subject_collision_is_rejected_before_any_host_stage() {
    let mut f = Fixture::new();
    f.repo
        .enable_signed_realization(&[BranchBinding {
            name: "main".into(),
            branch: BranchId::from_bytes([9; 16]),
            domain: f.anchor.domain(),
        }])
        .unwrap();
    let mut root_b = MemorySigner::from_seed([10; 32]);
    let anchor_b = TrustAnchor::new(
        f.anchor.project(),
        DomainId::from_bytes([11; 16]),
        root_b.public_key(),
    );
    pin(&f.store, &anchor_b);
    coordinated::register_authority(&f.store, &f.repo, &anchor_b).unwrap();
    let mut policy_b = PolicyState::new(anchor_b.clone());
    let a = enroll(&f.policy, &mut f.root, 50, 51);
    f.append(a);
    let b = enroll(&policy_b, &mut root_b, 50, 52);
    f.repo
        .append_control(&anchor_b, policy_b.head(), b.clone())
        .unwrap();
    policy_b.apply(b).unwrap();
    let a = sign(
        &f.policy,
        &mut f.root,
        ControlChange::RequireCredentialProofs,
    );
    let b = sign(
        &policy_b,
        &mut root_b,
        ControlChange::RequireCredentialProofs,
    );
    // This case isolates invalid migration from newly received policy facts.
    let guard = f.store.guard().unwrap();
    let known = guard.pin(anchor_b.project(), anchor_b.domain()).unwrap();
    guard
        .advance(&known.advance_verified_policy(&policy_b).unwrap())
        .unwrap();
    drop(guard);
    let generation = f.store.status().unwrap().generation;
    let error = coordinated::enable_credential_lifecycle(&f.store, &f.repo, &[a, b]).unwrap_err();
    assert_eq!(
        error.repository_write,
        coordinated::RepositoryWriteStatus::NotAttempted
    );
    assert!(!error.pending_recovery);
    assert_eq!(f.store.status().unwrap().generation, generation);
    assert!(f.store.pending(f.anchor.project()).unwrap().is_none());
    assert_eq!(
        f.repo.profile().unwrap(),
        gitb_core::RepositoryProfile::SignedRealization
    );
    assert_eq!(
        f.repo
            .verify(MaintenanceLimits::default())
            .unwrap()
            .authority_controls,
        2
    );
}
#[test]
fn multi_domain_activation_retries_exactly_after_an_additional_profile4_domain() {
    let mut f = Fixture::new();
    f.repo
        .enable_signed_realization(&[BranchBinding {
            name: "main".into(),
            branch: BranchId::from_bytes([9; 16]),
            domain: f.anchor.domain(),
        }])
        .unwrap();
    let mut root_b = MemorySigner::from_seed([20; 32]);
    let anchor_b = TrustAnchor::new(
        f.anchor.project(),
        DomainId::from_bytes([21; 16]),
        root_b.public_key(),
    );
    pin(&f.store, &anchor_b);
    coordinated::register_authority(&f.store, &f.repo, &anchor_b).unwrap();
    let policy_b = PolicyState::new(anchor_b.clone());
    let a = sign(
        &f.policy,
        &mut f.root,
        ControlChange::RequireCredentialProofs,
    );
    let b = sign(
        &policy_b,
        &mut root_b,
        ControlChange::RequireCredentialProofs,
    );
    let activations = vec![a, b];
    let first = coordinated::enable_credential_lifecycle(&f.store, &f.repo, &activations).unwrap();
    assert_eq!(first.operation_targets.len(), 2);
    assert_eq!(
        f.repo.profile().unwrap(),
        gitb_core::RepositoryProfile::CredentialLifecycle
    );
    let mut root_c = MemorySigner::from_seed([30; 32]);
    let anchor_c = TrustAnchor::new(
        f.anchor.project(),
        DomainId::from_bytes([31; 16]),
        root_c.public_key(),
    );
    pin(&f.store, &anchor_c);
    let policy_c = PolicyState::new(anchor_c.clone());
    let c = sign(
        &policy_c,
        &mut root_c,
        ControlChange::RequireCredentialProofs,
    );
    coordinated::register_lifecycle_authority(&f.store, &f.repo, &anchor_c, c).unwrap();
    let retry = coordinated::enable_credential_lifecycle(&f.store, &f.repo, &activations).unwrap();
    assert_eq!(retry, first);
    let report = f.repo.verify(MaintenanceLimits::default()).unwrap();
    assert_eq!(report.authorities, 3);
    assert_eq!(report.authority_controls, 3);
    assert!(f.store.pending(f.anchor.project()).unwrap().is_none());
}

#[test]
fn invalid_control_cannot_hide_a_valid_newly_received_revocation() {
    let mut f = Fixture::new();
    let enrolled = enroll(&f.policy, &mut f.root, 5, 6);
    f.append(enrolled);
    let backup = f.directory.path().join("before-revocation.backup");
    f.repo
        .export_backup(&backup, MaintenanceLimits::default())
        .unwrap();
    let old_head = f.policy.head();
    let revoke = sign(
        &f.policy,
        &mut f.root,
        ControlChange::Revoke {
            credential: MemorySigner::from_seed([5; 32])
                .public_key()
                .credential_id(),
        },
    );
    f.repo
        .append_control(&f.anchor, old_head, revoke.clone())
        .unwrap();
    f.policy.apply(revoke).unwrap();
    assert_eq!(
        f.store
            .pin(f.anchor.project(), f.anchor.domain())
            .unwrap()
            .checkpoint()
            .head,
        old_head
    );
    let mut invalid = enroll(&f.policy, &mut f.root, 7, 8);
    invalid.signature = gitb_core::identity::crypto::Signature::from_bytes([0; 64]);
    let error = coordinated::append_control(
        &f.store,
        &f.repo,
        &f.anchor,
        None,
        invalid.record.previous,
        invalid,
    )
    .unwrap_err();
    assert_eq!(
        error.repository_write,
        coordinated::RepositoryWriteStatus::NotAttempted
    );
    assert!(!error.pending_recovery);
    assert!(f.store.pending(f.anchor.project()).unwrap().is_none());
    assert_eq!(
        f.store
            .pin(f.anchor.project(), f.anchor.domain())
            .unwrap()
            .checkpoint()
            .head,
        f.policy.head()
    );
    let (old, _) = Repository::restore_backup(
        &backup,
        f.directory.path().join("old-after-invalid-request"),
        None,
        MaintenanceLimits::default(),
    )
    .unwrap();
    assert!(coordinated::register_authority(&f.store, &old, &f.anchor).is_err());
    assert_eq!(
        f.store
            .pin(f.anchor.project(), f.anchor.domain())
            .unwrap()
            .checkpoint()
            .head,
        f.policy.head()
    );
}

#[test]
fn recovery_retains_a_competing_revocation_floor_and_rejects_later_old_copy() {
    let mut f = Fixture::new();
    let enrolled = enroll(&f.policy, &mut f.root, 5, 6);
    f.append(enrolled);
    let base = f.policy.head();
    let backup = f.directory.path().join("base-before-pending.backup");
    f.repo
        .export_backup(&backup, MaintenanceLimits::default())
        .unwrap();
    let (old, _) = Repository::restore_backup(
        &backup,
        f.directory.path().join("base-copy"),
        None,
        MaintenanceLimits::default(),
    )
    .unwrap();
    let target = enroll(&f.policy, &mut f.root, 7, 8);
    let target_id = target.id().unwrap();
    let (pending, prepared) = stage_control(&f, target);
    drop(prepared);
    // This signed revocation and the pending target compete at the same slot.
    let revocation = sign(
        &f.policy,
        &mut f.root,
        ControlChange::Revoke {
            credential: MemorySigner::from_seed([5; 32])
                .public_key()
                .credential_id(),
        },
    );
    let revoked = revocation.id().unwrap();
    f.repo.append_control(&f.anchor, base, revocation).unwrap();
    assert!(coordinated::recover_policy_operation(&f.store, &f.repo, pending.id).is_err());
    assert_eq!(
        f.store
            .recovery_pin(f.anchor.project(), f.anchor.domain())
            .unwrap()
            .checkpoint()
            .head,
        revoked
    );
    assert_eq!(
        f.store.pending(f.anchor.project()).unwrap(),
        Some(pending.clone())
    );
    assert!(f.store.receipt(pending.id).unwrap().is_none());
    // An older copy cannot make the host forget the valid conflicting policy,
    // apply the pending target, or silently clear the unresolved operation.
    assert!(coordinated::recover_policy_operation(&f.store, &old, pending.id).is_err());
    assert_eq!(
        old.authority_policy_snapshot(&f.anchor, None)
            .unwrap()
            .head(),
        base
    );
    assert_eq!(
        old.verify(MaintenanceLimits::default())
            .unwrap()
            .authority_controls,
        1
    );
    assert_ne!(
        old.authority_policy_snapshot(&f.anchor, None)
            .unwrap()
            .head(),
        target_id
    );
    assert_eq!(
        f.store
            .recovery_pin(f.anchor.project(), f.anchor.domain())
            .unwrap()
            .checkpoint()
            .head,
        revoked
    );
    assert_eq!(f.store.pending(f.anchor.project()).unwrap(), Some(pending));
}
