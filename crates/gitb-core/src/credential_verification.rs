// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Rebuild public project credential indexes from verified retained controls.
use crate::{
    ContentId, CredentialId, Error, MaintenanceLimits, Result,
    credential_store::{
        ENROLLMENT_CHALLENGES, MAX_PROJECT_CREDENTIAL_JSON_BYTES, PROJECT_CREDENTIALS,
        ProjectCredential, ProjectCredentialBinding, challenge_key, decode_project_credential,
    },
    identity::{
        crypto::PublicKey,
        policy::{ControlChange, SignedControlRecord},
    },
};
use redb::{
    ReadTransaction, ReadableTable, ReadableTableMetadata, TableDefinition, WriteTransaction,
};
use std::time::Instant;

const EXPECTED_CREDENTIALS: TableDefinition<&[u8], &[u8]> =
    TableDefinition::new("expected_project_credentials");
const EXPECTED_CHALLENGES: TableDefinition<&[u8], &[u8]> =
    TableDefinition::new("expected_enrollment_challenges");

pub(crate) struct CredentialInspection<'a> {
    expected: redb::Table<'a, &'static [u8], &'static [u8]>,
    challenges: redb::Table<'a, &'static [u8], &'static [u8]>,
    actual: redb::ReadOnlyTable<&'static [u8], &'static [u8]>,
    actual_challenges: redb::ReadOnlyTable<&'static [u8], &'static [u8]>,
}
impl<'a> CredentialInspection<'a> {
    pub(crate) fn new(source: &ReadTransaction, scratch: &'a WriteTransaction) -> Result<Self> {
        Ok(Self {
            expected: scratch.open_table(EXPECTED_CREDENTIALS)?,
            challenges: scratch.open_table(EXPECTED_CHALLENGES)?,
            actual: source.open_table(PROJECT_CREDENTIALS)?,
            actual_challenges: source.open_table(ENROLLMENT_CHALLENGES)?,
        })
    }
    fn reserve(&mut self, expected: ProjectCredential) -> Result<()> {
        let key = expected.credential();
        let bytes = expected.canonical_bytes()?;
        if let Some(old) = self.expected.get(key.as_bytes().as_slice())? {
            if old.value() != bytes {
                return Err(Error::Integrity(
                    "conflicting permanent project credential histories".into(),
                ));
            }
            return Ok(());
        }
        self.expected
            .insert(key.as_bytes().as_slice(), bytes.as_slice())?;
        Ok(())
    }
    pub(crate) fn root(&mut self, public_key: PublicKey) -> Result<()> {
        self.reserve(ProjectCredential {
            public_key,
            binding: ProjectCredentialBinding::AuthorityRoot,
        })
    }
    /// Called only after the complete public control was verified and applied.
    pub(crate) fn control(&mut self, control: &SignedControlRecord, id: ContentId) -> Result<()> {
        match &control.record.change {
            ControlChange::Enroll {
                subject,
                public_key,
                ..
            } => {
                self.reserve(ProjectCredential {
                    public_key: *public_key,
                    binding: ProjectCredentialBinding::Subject {
                        subject: *subject,
                        device: None,
                    },
                })?;
            }
            ControlChange::CredentialLifecycle { ceremony } => {
                let body = &ceremony.challenge.body;
                self.reserve(ProjectCredential {
                    public_key: body.public_key,
                    binding: ProjectCredentialBinding::Subject {
                        subject: body.subject,
                        device: Some(body.device),
                    },
                })?;
                let key = challenge_key(control.record.domain, body.id);
                if self.challenges.get(key.as_slice())?.is_some() {
                    return Err(Error::Integrity(
                        "enrollment challenge occurs more than once in retained history".into(),
                    ));
                }
                self.challenges
                    .insert(key.as_slice(), id.as_bytes().as_slice())?;
            }
            _ => {}
        }
        Ok(())
    }
    /// Compare every stored row, including otherwise unreferenced reservations.
    /// The supplied byte budget is independent of the disk-backed scratch index.
    pub(crate) fn finish(&self, limits: MaintenanceLimits, start: Instant) -> Result<u64> {
        if self.expected.len()? != self.actual.len()?
            || self.challenges.len()? != self.actual_challenges.len()?
        {
            return Err(Error::Integrity(
                "credential lifecycle index inventory differs from retained evidence".into(),
            ));
        }
        let mut bytes = 0u64;
        for entry in self.actual.iter()? {
            limits.deadline(start)?;
            let (key, value) = entry?;
            if key.value().len() != 32 {
                return Err(Error::Integrity(
                    "invalid credential reservation key".into(),
                ));
            }
            if value.value().len() as u64
                > limits
                    .max_object_bytes
                    .min(MAX_PROJECT_CREDENTIAL_JSON_BYTES as u64)
            {
                return Err(Error::Limit("credential reservation bytes"));
            }
            let credential = decode_project_credential(value.value())?;
            let id = CredentialId::from_bytes(key.value().try_into().expect("length checked"));
            if credential.credential() != id
                || self
                    .expected
                    .get(key.value())?
                    .is_none_or(|row| row.value() != value.value())
            {
                return Err(Error::Integrity(
                    "project credential reservation differs from verified history".into(),
                ));
            }
            bytes = account(bytes, key.value().len(), value.value().len(), limits)?;
        }
        for entry in self.actual_challenges.iter()? {
            limits.deadline(start)?;
            let (key, value) = entry?;
            if key.value().len() != 32 || value.value().len() != 32 {
                return Err(Error::Integrity(
                    "invalid enrollment challenge index row".into(),
                ));
            }
            if value.value().len() as u64 > limits.max_object_bytes {
                return Err(Error::Limit("enrollment challenge receipt bytes"));
            }
            if self
                .challenges
                .get(key.value())?
                .is_none_or(|row| row.value() != value.value())
            {
                return Err(Error::Integrity(
                    "enrollment challenge receipt differs from verified history".into(),
                ));
            }
            bytes = account(bytes, key.value().len(), value.value().len(), limits)?;
        }
        Ok(bytes)
    }
}
fn account(total: u64, key: usize, value: usize, limits: MaintenanceLimits) -> Result<u64> {
    let next = total
        .checked_add(key as u64)
        .and_then(|sum| sum.checked_add(value as u64))
        .ok_or(Error::Limit("credential lifecycle bytes"))?;
    if next > limits.max_bytes {
        return Err(Error::Limit("credential lifecycle bytes"));
    }
    Ok(next)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        BranchBinding, BranchId, DomainId, EnrollmentId, NodeId, ProjectId, Repository, UserId,
        authority_store::{ANCHORS, CONTROLS},
        identity::{
            crypto::{MemorySigner, Signer},
            enrollment::{
                ENROLLMENT_PROFILE, EnrollmentCeremony, EnrollmentChallenge, EnrollmentPurpose,
                SignedEnrollmentChallenge,
            },
            policy::{Permission, PolicyState, Subject, TrustAnchor},
        },
        repository::{FORMAT_V3, META},
    };
    use redb::ReadableDatabase;
    use std::time::Duration;

    struct Fixture {
        directory: tempfile::TempDir,
        repo: Repository,
        anchor: TrustAnchor,
        root: MemorySigner,
        key: MemorySigner,
        record: SignedControlRecord,
    }
    impl Fixture {
        fn new() -> Self {
            let directory = tempfile::tempdir().unwrap();
            let project = ProjectId::from_bytes([1; 16]);
            let repo = Repository::create(directory.path().join("repo"), project).unwrap();
            repo.enable_authority_journal().unwrap();
            let mut root = MemorySigner::from_seed([2; 32]);
            let anchor =
                TrustAnchor::new(project, DomainId::from_bytes([3; 16]), root.public_key());
            repo.register_authority(anchor.clone()).unwrap();
            repo.enable_signed_realization(&[BranchBinding {
                name: "main".into(),
                branch: BranchId::from_bytes([4; 16]),
                domain: anchor.domain(),
            }])
            .unwrap();
            let mut policy = PolicyState::new(anchor.clone());
            let activation = control(&policy, &mut root, ControlChange::RequireCredentialProofs);
            repo.enable_credential_lifecycle(std::slice::from_ref(&activation))
                .unwrap();
            policy.apply(activation).unwrap();
            let mut key = MemorySigner::from_seed([5; 32]);
            let body = EnrollmentChallenge {
                profile: ENROLLMENT_PROFILE,
                project,
                domain: anchor.domain(),
                anchor: anchor.head(),
                policy: policy.head(),
                id: EnrollmentId::from_bytes([6; 16]),
                subject: Subject::User(UserId::from_bytes([7; 16])),
                public_key: key.public_key(),
                device: NodeId::from_bytes([8; 16]),
                permissions: vec![Permission::Edit],
                purpose: EnrollmentPurpose::FirstEnrollment,
                issuer: root.public_key().credential_id(),
            };
            let digest = body.digest().unwrap();
            let challenge = SignedEnrollmentChallenge::sign(body, &mut root, digest).unwrap();
            let ceremony = EnrollmentCeremony::sign(challenge, &mut key, None).unwrap();
            let record = control(
                &policy,
                &mut root,
                ControlChange::CredentialLifecycle {
                    ceremony: Box::new(ceremony),
                },
            );
            repo.append_control(&anchor, policy.head(), record.clone())
                .unwrap();
            Self {
                directory,
                repo,
                anchor,
                root,
                key,
                record,
            }
        }
        fn inspect(&self) -> crate::VerificationReport {
            self.repo.verify(MaintenanceLimits::default()).unwrap()
        }
        fn error(&self) -> String {
            self.repo
                .verify(MaintenanceLimits::default())
                .unwrap_err()
                .to_string()
        }
        fn write(&self, table: TableDefinition<&[u8], &[u8]>, key: &[u8], value: &[u8]) {
            let tx = self.repo.db.begin_write().unwrap();
            tx.open_table(table).unwrap().insert(key, value).unwrap();
            tx.commit().unwrap();
        }
        fn remove(&self, table: TableDefinition<&[u8], &[u8]>, key: &[u8]) {
            let tx = self.repo.db.begin_write().unwrap();
            tx.open_table(table).unwrap().remove(key).unwrap();
            tx.commit().unwrap();
        }
        fn challenge(&self) -> [u8; 32] {
            challenge_key(self.anchor.domain(), EnrollmentId::from_bytes([6; 16]))
        }
    }
    fn control(
        policy: &PolicyState,
        root: &mut MemorySigner,
        change: ControlChange,
    ) -> SignedControlRecord {
        let body = policy.prepare_control(change, root.public_key().credential_id());
        let digest = body.digest().unwrap();
        SignedControlRecord::sign_record(body, root, digest).unwrap()
    }
    fn control_key(domain: DomainId, sequence: u64) -> [u8; 24] {
        let mut key = [0; 24];
        key[..16].copy_from_slice(domain.as_bytes());
        key[16..].copy_from_slice(&sequence.to_be_bytes());
        key
    }

    #[test]
    fn verified_history_reconstructs_exact_public_indexes_without_extra_controls() {
        let f = Fixture::new();
        let report = f.inspect();
        assert_eq!(report.project_credentials, 2);
        assert_eq!(report.enrollment_challenges, 1);
        assert_eq!(report.authority_controls, 2);
        let tx = f.repo.db.begin_read().unwrap();
        assert_eq!(
            crate::authority_verification::verification_work_counts(
                &tx,
                f.anchor.project(),
                MaintenanceLimits::default(),
                Instant::now()
            )
            .unwrap(),
            (2, 0, 0, 0)
        );
    }

    #[test]
    fn missing_forged_and_unreferenced_reservations_are_rejected() {
        let f = Fixture::new();
        f.remove(
            PROJECT_CREDENTIALS,
            f.key.public_key().credential_id().as_bytes(),
        );
        assert!(f.error().contains("inventory"));
        let f = Fixture::new();
        let forged = ProjectCredential {
            public_key: f.key.public_key(),
            binding: ProjectCredentialBinding::Subject {
                subject: Subject::User(UserId::from_bytes([99; 16])),
                device: Some(NodeId::from_bytes([8; 16])),
            },
        };
        f.write(
            PROJECT_CREDENTIALS,
            forged.credential().as_bytes(),
            &forged.canonical_bytes().unwrap(),
        );
        assert!(f.error().contains("differs from verified history"));
        let f = Fixture::new();
        let extra = ProjectCredential {
            public_key: MemorySigner::from_seed([98; 32]).public_key(),
            binding: ProjectCredentialBinding::AuthorityRoot,
        };
        f.write(
            PROJECT_CREDENTIALS,
            extra.credential().as_bytes(),
            &extra.canonical_bytes().unwrap(),
        );
        assert!(f.error().contains("inventory"));
    }

    #[test]
    fn wrong_public_key_index_key_and_noncanonical_reservations_fail() {
        let f = Fixture::new();
        let old = f
            .repo
            .project_credential(f.key.public_key().credential_id())
            .unwrap();
        f.remove(PROJECT_CREDENTIALS, old.credential().as_bytes());
        f.write(
            PROJECT_CREDENTIALS,
            CredentialId::from_bytes([97; 32]).as_bytes(),
            &old.canonical_bytes().unwrap(),
        );
        assert!(f.error().contains("differs from verified history"));
        let f = Fixture::new();
        let old = f
            .repo
            .project_credential(f.key.public_key().credential_id())
            .unwrap();
        let mut bytes = old.canonical_bytes().unwrap();
        bytes.push(b' ');
        f.write(PROJECT_CREDENTIALS, old.credential().as_bytes(), &bytes);
        assert!(f.error().contains("noncanonical"));
    }

    #[test]
    fn missing_repointed_unreferenced_and_malformed_challenge_rows_fail() {
        let f = Fixture::new();
        f.remove(ENROLLMENT_CHALLENGES, &f.challenge());
        assert!(f.error().contains("inventory"));
        let f = Fixture::new();
        f.write(
            ENROLLMENT_CHALLENGES,
            &f.challenge(),
            ContentId::hash(b"wrong result").as_bytes(),
        );
        assert!(f.error().contains("differs from verified history"));
        let f = Fixture::new();
        f.write(
            ENROLLMENT_CHALLENGES,
            &[96; 32],
            f.record.id().unwrap().as_bytes(),
        );
        assert!(f.error().contains("inventory"));
        let f = Fixture::new();
        f.write(ENROLLMENT_CHALLENGES, &f.challenge(), &[0; 31]);
        assert!(f.error().contains("invalid enrollment challenge"));
    }

    #[test]
    fn valid_signed_revoked_subject_collision_is_not_hidden_by_the_indexes() {
        let mut f = Fixture::new();
        // This additional domain carries valid historical controls, including
        // revocation. Its conflicting permanent role must still be detected.
        let mut root2 = MemorySigner::from_seed([90; 32]);
        let anchor2 = TrustAnchor::new(
            f.anchor.project(),
            DomainId::from_bytes([91; 16]),
            root2.public_key(),
        );
        let policy2 = PolicyState::new(anchor2.clone());
        let enroll = control(
            &policy2,
            &mut root2,
            ControlChange::Enroll {
                subject: Subject::Node(NodeId::from_bytes([92; 16])),
                public_key: f.key.public_key(),
                permissions: vec![Permission::Connect],
            },
        );
        let mut policy2 = policy2;
        policy2.apply(enroll.clone()).unwrap();
        let revoke = control(
            &policy2,
            &mut root2,
            ControlChange::Revoke {
                credential: f.key.public_key().credential_id(),
            },
        );
        policy2.apply(revoke.clone()).unwrap();
        f.write(
            ANCHORS,
            anchor2.domain().as_bytes(),
            root2.public_key().as_bytes(),
        );
        f.write(
            CONTROLS,
            &control_key(anchor2.domain(), 1),
            &serde_json::to_vec(&enroll).unwrap(),
        );
        f.write(
            CONTROLS,
            &control_key(anchor2.domain(), 2),
            &serde_json::to_vec(&revoke).unwrap(),
        );
        let root_reservation = ProjectCredential {
            public_key: root2.public_key(),
            binding: ProjectCredentialBinding::AuthorityRoot,
        };
        f.write(
            PROJECT_CREDENTIALS,
            root_reservation.credential().as_bytes(),
            &root_reservation.canonical_bytes().unwrap(),
        );
        assert!(
            f.error()
                .contains("conflicting permanent project credential histories")
        );
        // Keep the original fixture authority itself cryptographically active.
        let mut current = PolicyState::new(f.anchor.clone());
        let activation = {
            let tx = f.repo.db.begin_read().unwrap();
            let table = tx.open_table(CONTROLS).unwrap();
            let row = table
                .get(control_key(f.anchor.domain(), 1).as_slice())
                .unwrap()
                .unwrap();
            crate::authority_store::decode_control(row.value()).unwrap()
        };
        current.apply(activation).unwrap();
        current.apply(f.record.clone()).unwrap();
        let revoke = control(
            &current,
            &mut f.root,
            ControlChange::Revoke {
                credential: f.key.public_key().credential_id(),
            },
        );
        current.apply(revoke.clone()).unwrap();
        f.write(
            CONTROLS,
            &control_key(f.anchor.domain(), revoke.record.sequence),
            &serde_json::to_vec(&revoke).unwrap(),
        );
        assert!(
            f.error()
                .contains("conflicting permanent project credential histories")
        );
    }

    #[test]
    fn stripped_lifecycle_tables_and_marker_cannot_downgrade_signed_controls() {
        let f = Fixture::new();
        let tx = f.repo.db.begin_write().unwrap();
        tx.delete_table(PROJECT_CREDENTIALS).unwrap();
        tx.delete_table(ENROLLMENT_CHALLENGES).unwrap();
        tx.open_table(META)
            .unwrap()
            .insert("format", FORMAT_V3)
            .unwrap();
        tx.commit().unwrap();
        assert!(
            f.error()
                .contains("requires the lifecycle repository profile")
        );
    }

    #[test]
    fn counts_bytes_value_and_deadline_bounds_cover_lifecycle_evidence() {
        let f = Fixture::new();
        let report = f.inspect();
        let total_bytes = report.object_bytes + report.realization_bytes + report.authority_bytes;
        let total_objects = report.objects
            + report.edit_descriptors
            + report.edit_resources
            + report.edit_realizations
            + report.authority_controls
            + report.retained_actions
            + report.project_credentials;
        let exact = MaintenanceLimits {
            max_bytes: total_bytes,
            max_objects: total_objects,
            ..MaintenanceLimits::default()
        };
        assert!(f.repo.verify(exact).is_ok());
        for limits in [
            MaintenanceLimits {
                max_bytes: total_bytes - 1,
                ..MaintenanceLimits::default()
            },
            MaintenanceLimits {
                max_objects: total_objects - 1,
                ..MaintenanceLimits::default()
            },
            MaintenanceLimits {
                max_transactions: 0,
                ..MaintenanceLimits::default()
            },
            MaintenanceLimits {
                max_object_bytes: 31,
                ..MaintenanceLimits::default()
            },
            MaintenanceLimits {
                max_duration: Duration::ZERO,
                ..MaintenanceLimits::default()
            },
        ] {
            assert!(matches!(f.repo.verify(limits), Err(Error::Limit(_))));
        }
    }

    #[test]
    fn signed_activation_rejects_fresh_legacy_enrollment_with_matching_index() {
        let mut f = Fixture::new();
        let mut policy = PolicyState::new(f.anchor.clone());
        let activation = {
            let tx = f.repo.db.begin_read().unwrap();
            let table = tx.open_table(CONTROLS).unwrap();
            let row = table
                .get(control_key(f.anchor.domain(), 1).as_slice())
                .unwrap()
                .unwrap();
            crate::authority_store::decode_control(row.value()).unwrap()
        };
        policy.apply(activation).unwrap();
        policy.apply(f.record.clone()).unwrap();
        let public_key = MemorySigner::from_seed([93; 32]).public_key();
        let subject = Subject::User(UserId::from_bytes([94; 16]));
        let legacy = control(
            &policy,
            &mut f.root,
            ControlChange::Enroll {
                subject,
                public_key,
                permissions: vec![Permission::Edit],
            },
        );
        f.write(
            CONTROLS,
            &control_key(f.anchor.domain(), legacy.record.sequence),
            &serde_json::to_vec(&legacy).unwrap(),
        );
        let reservation = ProjectCredential {
            public_key,
            binding: ProjectCredentialBinding::Subject {
                subject,
                device: None,
            },
        };
        f.write(
            PROJECT_CREDENTIALS,
            reservation.credential().as_bytes(),
            &reservation.canonical_bytes().unwrap(),
        );
        // Even a valid authority signature and a consistent forged derived row
        // cannot bypass the retained one-way signed enrollment mode.
        assert!(f.error().contains("invalid authority control history"));
    }

    #[test]
    fn complete_backup_recovers_public_indexes_after_source_removal() {
        let f = Fixture::new();
        let backup = f.directory.path().join("complete.backup");
        let exported = f
            .repo
            .export_backup(&backup, MaintenanceLimits::default())
            .unwrap();
        let key = f.key.public_key().credential_id();
        let expected = f.repo.project_credential(key).unwrap();
        let challenge_id = f
            .repo
            .enrollment_receipt(f.anchor.domain(), EnrollmentId::from_bytes([6; 16]))
            .unwrap();
        let domain = f.anchor.domain();
        let destination = f.directory.path().join("restored");
        let source = f.directory.path().join("repo");
        drop(f.repo);
        std::fs::remove_dir_all(source).unwrap();
        let (restored, receipt) = Repository::restore_backup(
            &backup,
            &destination,
            Some(exported.snapshot),
            MaintenanceLimits::default(),
        )
        .unwrap();
        assert_eq!(receipt.snapshot, exported.snapshot);
        assert_eq!(restored.project_credential(key).unwrap(), expected);
        assert_eq!(
            restored
                .enrollment_receipt(domain, EnrollmentId::from_bytes([6; 16]))
                .unwrap(),
            challenge_id
        );
        let second = f.directory.path().join("second.backup");
        restored
            .export_backup(&second, MaintenanceLimits::default())
            .unwrap();
        assert_eq!(
            std::fs::read(backup).unwrap(),
            std::fs::read(second).unwrap()
        );
    }
}
