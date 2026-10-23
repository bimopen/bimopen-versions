// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Authoritatively validated, uncommitted native policy writes.
//!
//! Preparing holds the native writer through the host's short durable pending
//! barrier. Never retain a prepared write across a provider prompt, network
//! operation, or unrelated repository access. Dropping it aborts its changes.
use crate::native_write::{NativeDatabase, NativeWrite};
use crate::{ContentId, Result};

/// Opaque native write prepared after all policy/profile/reservation checks.
/// No new policy or cache state is published until successful commit. Exact
/// retained replays carry no transaction and do not create another commit.
#[must_use = "commit the validated write or drop it to abort"]
pub struct PreparedPolicyWrite<'a> {
    transaction: Option<NativeWrite>,
    replay_health: Option<&'a NativeDatabase>,
    after_commit: Option<Box<dyn FnOnce() + 'a>>,
    head: Option<ContentId>,
    replayed: bool,
}

impl<'a> PreparedPolicyWrite<'a> {
    pub(crate) fn pending(
        transaction: NativeWrite,
        head: Option<ContentId>,
        after_commit: Option<Box<dyn FnOnce() + 'a>>,
    ) -> Self {
        Self {
            transaction: Some(transaction),
            replay_health: None,
            after_commit,
            head,
            replayed: false,
        }
    }

    pub(crate) fn replay(head: Option<ContentId>, database: &'a NativeDatabase) -> Self {
        Self {
            transaction: None,
            replay_health: Some(database),
            after_commit: None,
            head,
            replayed: true,
        }
    }

    /// Describes the prepared result; it is not an acknowledgment of health or durability.
    /// Call `commit` to validate storage health and complete the operation.
    pub const fn replayed(&self) -> bool {
        self.replayed
    }

    /// Original control identity, or registration's existing current head.
    /// Project-wide lifecycle migration has no single domain head. This metadata
    /// is provisional until `commit` successfully acknowledges the operation.
    pub const fn head(&self) -> Option<ContentId> {
        self.head
    }

    /// Commit using the transaction's configured immediate durability, then
    /// publish its disposable verified cache. A storage failure publishes none.
    pub fn commit(mut self) -> Result<()> {
        if let Some(database) = self.replay_health {
            database.check_health()?;
        }
        if let Some(transaction) = self.transaction.take() {
            transaction.commit()?;
        }
        if let Some(after_commit) = self.after_commit.take() {
            after_commit();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        BranchBinding, BranchId, DomainId, ProjectId, Repository, RepositoryProfile, UserId,
        authority_store::{ANCHORS, CONTROLS},
        identity::{
            crypto::{MemorySigner, Signer},
            policy::{
                ControlChange, Permission, PolicyState, SignedControlRecord, Subject, TrustAnchor,
            },
        },
    };
    use redb::{
        Database, ReadableTableMetadata, StorageBackend, TableDefinition, backends::InMemoryBackend,
    };
    use std::{
        cell::Cell,
        io,
        sync::{
            Arc,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        },
    };

    struct Fixture {
        _directory: tempfile::TempDir,
        repo: Repository,
        anchor: TrustAnchor,
        root: MemorySigner,
        policy: PolicyState,
    }
    impl Fixture {
        fn new() -> Self {
            let directory = tempfile::tempdir().unwrap();
            let project = ProjectId::from_bytes([41; 16]);
            let repo = Repository::create(directory.path().join("repository"), project).unwrap();
            repo.enable_authority_journal().unwrap();
            let root = MemorySigner::from_seed([42; 32]);
            let anchor =
                TrustAnchor::new(project, DomainId::from_bytes([43; 16]), root.public_key());
            repo.register_authority(anchor.clone()).unwrap();
            repo.enable_signed_realization(&[BranchBinding {
                name: "main".into(),
                branch: BranchId::from_bytes([44; 16]),
                domain: anchor.domain(),
            }])
            .unwrap();
            Self {
                _directory: directory,
                repo,
                policy: PolicyState::new(anchor.clone()),
                anchor,
                root,
            }
        }
        fn record(&mut self, change: ControlChange) -> SignedControlRecord {
            sign(&self.policy, &mut self.root, change)
        }
    }
    fn sign(
        policy: &PolicyState,
        signer: &mut impl Signer,
        change: ControlChange,
    ) -> SignedControlRecord {
        let record = policy.prepare_control(change, signer.public_key().credential_id());
        let digest = record.digest().unwrap();
        SignedControlRecord::sign_record(record, signer, digest).unwrap()
    }
    fn enroll(key: &impl Signer, user: u8) -> ControlChange {
        ControlChange::Enroll {
            subject: Subject::User(UserId::from_bytes([user; 16])),
            public_key: key.public_key(),
            permissions: vec![Permission::Edit],
        }
    }
    #[test]
    fn prepared_exact_replay_rechecks_storage_health_before_acknowledgment() {
        let f = Fixture::new();
        let replay = f.repo.prepare_register_authority(f.anchor.clone()).unwrap();
        assert!(replay.replayed());
        let captures = f.repo.db.capture_count();
        f.repo.db.force_uncertain_for_test();
        assert!(matches!(
            replay.commit(),
            Err(crate::Error::StorageUncertain(_))
        ));
        assert_eq!(f.repo.db.capture_count(), captures);
    }

    #[test]
    fn dropped_control_never_publishes_rows_or_cache_and_commit_publishes_once() {
        let mut f = Fixture::new();
        let user = MemorySigner::from_seed([45; 32]);
        let record = f.record(enroll(&user, 46));
        let head = record.id().unwrap();
        let captures = f.repo.db.capture_count();
        let prepared = f
            .repo
            .prepare_control_with_checkpoint(
                &f.anchor,
                Some(f.policy.head()),
                f.policy.head(),
                record.clone(),
            )
            .unwrap();
        assert!(!prepared.replayed());
        assert_eq!(prepared.head(), Some(head));
        {
            let read = f.repo.db.begin_read().unwrap();
            assert_eq!(read.open_table(CONTROLS).unwrap().len().unwrap(), 0);
        }
        drop(prepared);
        assert_eq!(f.repo.db.capture_count(), captures);
        let current = f.repo.authority_policy_snapshot(&f.anchor, None).unwrap();
        assert_eq!(current.head(), f.policy.head());
        assert!(current.binding(user.public_key().credential_id()).is_none());
        let prepared = f
            .repo
            .prepare_control_with_checkpoint(&f.anchor, None, f.policy.head(), record.clone())
            .unwrap();
        prepared.commit().unwrap();
        assert_eq!(f.repo.db.capture_count(), captures + 1);
        let capture = f.repo.db.last_capture().unwrap();
        assert_eq!((capture.creates, capture.sets, capture.records), (0, 1, 1));
        assert_eq!(
            f.repo
                .authority_policy_snapshot(&f.anchor, None)
                .unwrap()
                .head(),
            head
        );
        let replay = f
            .repo
            .prepare_control_with_checkpoint(&f.anchor, None, f.policy.head(), record)
            .unwrap();
        assert!(replay.replayed());
        assert_eq!(replay.head(), Some(head));
        // Replay must retain neither the native writer nor the cache guard.
        let independent = f.repo.db.begin_write().unwrap();
        drop(independent);
        assert_eq!(
            f.repo
                .authority_policy_snapshot(&f.anchor, None)
                .unwrap()
                .head(),
            head
        );
        replay.commit().unwrap();
        assert_eq!(f.repo.db.capture_count(), captures + 1);
    }
    #[test]
    fn dropped_registration_leaves_no_declaration_or_cached_domain() {
        let f = Fixture::new();
        let key = MemorySigner::from_seed([47; 32]);
        let anchor = TrustAnchor::new(
            f.anchor.project(),
            DomainId::from_bytes([48; 16]),
            key.public_key(),
        );
        let prepared = f.repo.prepare_register_authority(anchor.clone()).unwrap();
        assert!(!prepared.replayed());
        assert_eq!(prepared.head(), Some(anchor.head()));
        drop(prepared);
        assert!(f.repo.authority_policy_snapshot(&anchor, None).is_err());
        f.repo
            .prepare_register_authority(anchor.clone())
            .unwrap()
            .commit()
            .unwrap();
        assert_eq!(
            f.repo
                .authority_policy_snapshot(&anchor, None)
                .unwrap()
                .head(),
            anchor.head()
        );
        let replay = f.repo.prepare_register_authority(anchor).unwrap();
        assert!(replay.replayed());
        replay.commit().unwrap();
    }
    #[test]
    fn lifecycle_upgrade_drop_discards_profile_derived_rows_and_signed_activation() {
        let mut f = Fixture::new();
        let activation = f.record(ControlChange::RequireCredentialProofs);
        let prepared = f
            .repo
            .prepare_credential_lifecycle(std::slice::from_ref(&activation))
            .unwrap();
        assert!(!prepared.replayed());
        assert_eq!(prepared.head(), None);
        drop(prepared);
        assert_eq!(
            f.repo.profile().unwrap(),
            RepositoryProfile::SignedRealization
        );
        assert!(
            f.repo
                .find_project_credential(f.root.public_key().credential_id())
                .unwrap()
                .is_none()
        );
        assert_eq!(
            f.repo
                .authority_policy_snapshot(&f.anchor, None)
                .unwrap()
                .head(),
            f.policy.head()
        );
        f.repo
            .prepare_credential_lifecycle(std::slice::from_ref(&activation))
            .unwrap()
            .commit()
            .unwrap();
        assert_eq!(
            f.repo.profile().unwrap(),
            RepositoryProfile::CredentialLifecycle
        );
        assert!(
            f.repo
                .authority_policy_snapshot(&f.anchor, None)
                .unwrap()
                .credential_proofs_required()
        );
        let replay = f.repo.prepare_credential_lifecycle(&[activation]).unwrap();
        assert!(replay.replayed());
        assert_eq!(replay.head(), None);
        replay.commit().unwrap();
    }
    #[test]
    fn dropped_lifecycle_registration_does_not_reserve_root_or_activation() {
        let mut f = Fixture::new();
        let activation = f.record(ControlChange::RequireCredentialProofs);
        f.repo.enable_credential_lifecycle(&[activation]).unwrap();
        let mut root = MemorySigner::from_seed([49; 32]);
        let anchor = TrustAnchor::new(
            f.anchor.project(),
            DomainId::from_bytes([50; 16]),
            root.public_key(),
        );
        let state = PolicyState::new(anchor.clone());
        let activation = sign(&state, &mut root, ControlChange::RequireCredentialProofs);
        let expected = activation.id().unwrap();
        let prepared = f
            .repo
            .prepare_register_lifecycle_authority(anchor.clone(), activation.clone())
            .unwrap();
        assert!(!prepared.replayed());
        assert_eq!(prepared.head(), Some(expected));
        drop(prepared);
        assert!(
            f.repo
                .find_project_credential(root.public_key().credential_id())
                .unwrap()
                .is_none()
        );
        assert!(f.repo.authority_policy_snapshot(&anchor, None).is_err());
        f.repo
            .prepare_register_lifecycle_authority(anchor.clone(), activation.clone())
            .unwrap()
            .commit()
            .unwrap();
        assert!(
            f.repo
                .find_project_credential(root.public_key().credential_id())
                .unwrap()
                .is_some()
        );
        let replay = f
            .repo
            .prepare_register_lifecycle_authority(anchor, activation)
            .unwrap();
        assert!(replay.replayed());
        assert_eq!(replay.head(), Some(expected));
        replay.commit().unwrap();
    }
    #[test]
    fn historical_cross_domain_conflict_is_rejected_before_any_prepared_write_exists() {
        let mut f = Fixture::new();
        let shared = MemorySigner::from_seed([51; 32]);
        let record = f.record(enroll(&shared, 52));
        f.repo
            .append_control(&f.anchor, f.policy.head(), record.clone())
            .unwrap();
        f.policy.apply(record).unwrap();
        let mut second_root = MemorySigner::from_seed([53; 32]);
        let second = TrustAnchor::new(
            f.anchor.project(),
            DomainId::from_bytes([54; 16]),
            second_root.public_key(),
        );
        f.repo.register_authority(second.clone()).unwrap();
        let mut second_policy = PolicyState::new(second.clone());
        let record = sign(&second_policy, &mut second_root, enroll(&shared, 55));
        f.repo
            .append_control(&second, second_policy.head(), record.clone())
            .unwrap();
        second_policy.apply(record).unwrap();
        let a = f.record(ControlChange::RequireCredentialProofs);
        let b = sign(
            &second_policy,
            &mut second_root,
            ControlChange::RequireCredentialProofs,
        );
        assert!(f.repo.prepare_credential_lifecycle(&[a, b]).is_err());
        assert_eq!(
            f.repo.profile().unwrap(),
            RepositoryProfile::SignedRealization
        );
        assert_eq!(
            f.repo
                .authority_policy_snapshot(&f.anchor, None)
                .unwrap()
                .head(),
            f.policy.head()
        );
        assert_eq!(
            f.repo
                .authority_policy_snapshot(&second, None)
                .unwrap()
                .head(),
            second_policy.head()
        );
        assert!(
            f.repo
                .find_project_credential(shared.public_key().credential_id())
                .unwrap()
                .is_none()
        );
    }
    #[test]
    fn wrong_profile_and_v4_root_subject_collision_fail_during_prepare() {
        let mut f = Fixture::new();
        let shared = MemorySigner::from_seed([56; 32]);
        let record = f.record(enroll(&shared, 57));
        f.repo
            .append_control(&f.anchor, f.policy.head(), record.clone())
            .unwrap();
        f.policy.apply(record).unwrap();
        let activation = f.record(ControlChange::RequireCredentialProofs);
        assert!(
            f.repo
                .prepare_register_lifecycle_authority(f.anchor.clone(), activation.clone())
                .is_err()
        );
        f.repo.enable_credential_lifecycle(&[activation]).unwrap();
        let anchor = TrustAnchor::new(
            f.anchor.project(),
            DomainId::from_bytes([58; 16]),
            shared.public_key(),
        );
        let mut shared = shared;
        let activation = sign(
            &PolicyState::new(anchor.clone()),
            &mut shared,
            ControlChange::RequireCredentialProofs,
        );
        assert!(
            f.repo
                .prepare_register_lifecycle_authority(anchor.clone(), activation)
                .is_err()
        );
        assert!(f.repo.authority_policy_snapshot(&anchor, None).is_err());
        let read = f.repo.db.begin_read().unwrap();
        assert_eq!(read.open_table(ANCHORS).unwrap().len().unwrap(), 1);
    }

    #[derive(Debug)]
    struct FailingSync {
        inner: InMemoryBackend,
        fail: Arc<AtomicBool>,
        failures: Arc<AtomicUsize>,
    }
    impl StorageBackend for FailingSync {
        fn len(&self) -> io::Result<u64> {
            self.inner.len()
        }
        fn read(&self, offset: u64, out: &mut [u8]) -> io::Result<()> {
            self.inner.read(offset, out)
        }
        fn set_len(&self, len: u64) -> io::Result<()> {
            self.inner.set_len(len)
        }
        fn write(&self, offset: u64, data: &[u8]) -> io::Result<()> {
            self.inner.write(offset, data)
        }
        fn sync_data(&self) -> io::Result<()> {
            if self.fail.load(Ordering::SeqCst) {
                self.failures.fetch_add(1, Ordering::SeqCst);
                Err(io::Error::other("injected prepared-commit sync failure"))
            } else {
                self.inner.sync_data()
            }
        }
    }
    #[test]
    fn post_commit_callback_runs_only_after_success_never_on_abort_or_sync_failure() {
        const TABLE: TableDefinition<&str, &[u8]> = TableDefinition::new("prepared");
        let fail = Arc::new(AtomicBool::new(false));
        let failures = Arc::new(AtomicUsize::new(0));
        let db = crate::native_write::NativeDatabase::from_database(
            Database::builder()
                .create_with_backend(FailingSync {
                    inner: InMemoryBackend::new(),
                    fail: fail.clone(),
                    failures: failures.clone(),
                })
                .unwrap(),
        );
        let published = Cell::new(0);
        let tx = db.begin_write().unwrap();
        tx.open_table(TABLE)
            .unwrap()
            .insert("value", [1_u8].as_slice())
            .unwrap();
        let pending = PreparedPolicyWrite::pending(tx, None, Some(Box::new(|| published.set(1))));
        assert_eq!(published.get(), 0);
        drop(pending);
        assert_eq!(published.get(), 0);
        assert_eq!(db.capture_count(), 0);
        let tx = db.begin_write().unwrap();
        tx.open_table(TABLE)
            .unwrap()
            .insert("value", [2_u8].as_slice())
            .unwrap();
        let pending = PreparedPolicyWrite::pending(tx, None, Some(Box::new(|| published.set(2))));
        pending.commit().unwrap();
        assert_eq!(published.get(), 2);
        assert_eq!(db.capture_count(), 1);
        let capture = db.last_capture().unwrap();
        assert_eq!((capture.creates, capture.sets, capture.records), (1, 1, 2));
        assert_eq!(
            db.begin_read()
                .unwrap()
                .open_table(TABLE)
                .unwrap()
                .get("value")
                .unwrap()
                .unwrap()
                .value(),
            [2_u8].as_slice()
        );
        let tx = db.begin_write().unwrap();
        tx.open_table(TABLE)
            .unwrap()
            .insert("value", [3_u8].as_slice())
            .unwrap();
        let pending = PreparedPolicyWrite::pending(tx, None, Some(Box::new(|| published.set(3))));
        fail.store(true, Ordering::SeqCst);
        assert!(pending.commit().is_err());
        assert!(failures.load(Ordering::SeqCst) > 0);
        assert_eq!(published.get(), 2);
        assert_eq!(db.capture_count(), 1);
        fail.store(false, Ordering::SeqCst);
    }
}
