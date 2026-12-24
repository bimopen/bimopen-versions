// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Explicit reference-event capability migration without rewriting retained objects.
use crate::{
    Error, MaintenanceLimits, Repository, Result,
    repository::META,
    schema::{self, REF_EVENTS},
    verification::verify_snapshot,
};
use redb::{Durability, ReadableTable};
use std::time::Instant;

impl Repository {
    /// Verify the complete old snapshot, then opt into the same-role event family.
    ///
    /// DAG capability must already be explicit. The target must be operational;
    /// this method cannot bypass the native lifecycle gate. The old protected
    /// floor, project and exact format are compared again under the writer.
    /// Existing event-capable storage is a healthy schema-checked no-op.
    pub fn upgrade_ref_events(&self, limits: MaintenanceLimits) -> Result<()> {
        self.check_storage_health()?;
        let start = Instant::now();
        let read = self.db.begin_read()?;
        let profile = schema::read_profile(&read)?;
        let metadata = read.open_table(META)?;
        if metadata
            .get("project")?
            .is_none_or(|value| value.value() != self.project.as_bytes())
        {
            return Err(Error::Integrity(
                "reference-event upgrade project mismatch".into(),
            ));
        }
        if profile.has_ref_events() {
            return Ok(());
        }
        // Preserve the shared operational-family check; this migration must
        // never independently enable a capability rejected by native readers.
        let target = profile.with_ref_events()?.require_operational()?;
        let previous_floor = metadata
            .get("storage")?
            .ok_or(Error::LegacyStorageReadOnly)?
            .value()
            .to_vec();
        verify_snapshot(&read, self.project, limits, start)?;
        drop(metadata);
        drop(read);
        limits.deadline(start)?;

        let mut write = self.db.begin_write()?;
        write.set_durability(Durability::Immediate)?;
        write.set_two_phase_commit(true);
        if schema::write_profile(&write)? != profile {
            return Err(Error::HeadChanged);
        }
        {
            let metadata = write.open_table(META)?;
            if metadata
                .get("project")?
                .is_none_or(|value| value.value() != self.project.as_bytes())
                || metadata.get("storage")?.as_ref().map(|value| value.value())
                    != Some(previous_floor.as_slice())
            {
                return Err(Error::HeadChanged);
            }
        }
        limits.deadline(start)?;
        // Record the new binary table before the format marker. Recovery uses
        // that ordered CreateTable event when replaying the exact old floor.
        drop(write.open_table(REF_EVENTS)?);
        write.open_table(META)?.insert("format", target.marker())?;
        write.commit()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        BranchBinding, BranchId, Change, CommitRequest, ContentId, DomainId, ElementId,
        PreparedActualState, PreparedRecoveryLimits, ProjectId, TransactionId,
        identity::{
            crypto::{MemorySigner, Signer},
            policy::{ControlChange, PolicyState, TrustAnchor},
        },
        native_write::read_marker,
        storage_floor::Witness,
    };
    use serde::Serialize;
    use sha2::{Digest, Sha256};
    use std::{fs, path::Path};

    fn authority_role(repository: &Repository, role: usize) {
        if role == 0 {
            return;
        }
        repository.enable_authority_journal().unwrap();
        let mut signer = MemorySigner::from_seed([191; 32]);
        let domain = DomainId::from_bytes([192; 16]);
        let anchor = TrustAnchor::new(repository.project(), domain, signer.public_key());
        repository.register_authority(anchor.clone()).unwrap();
        if role == 1 {
            return;
        }
        repository
            .enable_signed_realization(&[BranchBinding {
                name: "main".into(),
                branch: BranchId::from_bytes([193; 16]),
                domain,
            }])
            .unwrap();
        if role == 2 {
            return;
        }
        let state = PolicyState::new(anchor);
        let change = ControlChange::RequireCredentialProofs;
        let confirmation = state
            .prepare_control(change.clone(), signer.public_key().credential_id())
            .digest()
            .unwrap();
        let activation = state
            .create_control(change, &mut signer, confirmation)
            .unwrap();
        repository
            .enable_credential_lifecycle(&[activation])
            .unwrap();
    }

    fn prepared_witness(path: &Path, witness: &Witness) -> Vec<u8> {
        #[derive(Serialize)]
        struct Body<'a> {
            version: u16,
            witness: &'a Witness,
        }
        #[derive(Serialize)]
        struct Envelope<'a> {
            version: u16,
            witness: &'a Witness,
            checksum: ContentId,
        }
        let mut hash = Sha256::new();
        hash.update(b"bimv/storage-witness/v1\0");
        hash.update(
            serde_json::to_vec(&Body {
                version: 1,
                witness,
            })
            .unwrap(),
        );
        let bytes = serde_json::to_vec(&Envelope {
            version: 1,
            witness,
            checksum: ContentId::from_bytes(hash.finalize().into()),
        })
        .unwrap();
        fs::write(path.join(".bimv-storage/witness.json"), &bytes).unwrap();
        bytes
    }

    #[test]
    fn prepared_migration_reconstructs_exact_prior_and_proposed_for_every_role() {
        for role in 0..4 {
            for actual_is_prior in [true, false] {
                let directory = tempfile::tempdir().unwrap();
                let path = directory.path().join("source");
                let repository =
                    Repository::create(&path, ProjectId::from_bytes([194; 16])).unwrap();
                let revision = repository
                    .commit(&CommitRequest {
                        branch: "main".into(),
                        transaction: TransactionId::from_bytes([195; 16]),
                        expected_head: None,
                        changes: vec![Change {
                            element: ElementId::from_bytes([196; 16]),
                            expected: None,
                            value: Some(vec![0, 255, 17]),
                        }],
                        message: "Exact model before event migration".into(),
                    })
                    .unwrap()
                    .revision;
                authority_role(&repository, role);
                repository
                    .upgrade_merge_dag(MaintenanceLimits::default())
                    .unwrap();
                let profile = repository.profile().unwrap();
                let old_revision = repository.revision(revision).unwrap();
                let prior = read_marker(&repository.db.begin_read().unwrap()).unwrap();
                drop(repository);
                let prior_image = fs::read(path.join("repository.redb")).unwrap();
                let repository = Repository::open(&path).unwrap();
                repository
                    .upgrade_ref_events(MaintenanceLimits::default())
                    .unwrap();
                let next = read_marker(&repository.db.begin_read().unwrap()).unwrap();
                assert_eq!(next.previous, Some(prior.id().unwrap()));
                assert_eq!(next.sequence, prior.sequence + 1);
                assert_eq!(next.tables.len(), prior.tables.len() + 1);
                drop(repository);
                // Recreate the exact independently retained Prepared evidence
                // on either side of NativeCommit; no operational gate bypass.
                if actual_is_prior {
                    fs::write(path.join("repository.redb"), &prior_image).unwrap();
                }
                let witness = prepared_witness(&path, &Witness::Prepared { prior, next });
                let source_image = fs::read(path.join("repository.redb")).unwrap();
                assert!(matches!(
                    Repository::open(&path),
                    Err(Error::StorageQuarantined(_))
                ));
                let prepared =
                    Repository::prepare_storage_recovery(&path, PreparedRecoveryLimits::default())
                        .unwrap();
                assert_eq!(
                    prepared.summary().actual,
                    if actual_is_prior {
                        PreparedActualState::Prior
                    } else {
                        PreparedActualState::Proposed
                    }
                );
                assert!(
                    !prepared
                        .prior_repository()
                        .unwrap()
                        .supports_ref_events()
                        .unwrap()
                );
                assert!(
                    prepared
                        .proposed_repository()
                        .supports_ref_events()
                        .unwrap()
                );
                assert_eq!(prepared.proposed_repository().profile().unwrap(), profile);
                assert_eq!(
                    prepared.proposed_repository().revision(revision).unwrap(),
                    old_revision
                );
                let confirmation = prepared.summary().confirmation;
                let (recovered, _) = prepared
                    .publish_proposed(directory.path().join("recovered"), confirmation)
                    .unwrap();
                assert!(recovered.supports_ref_events().unwrap());
                assert_eq!(recovered.profile().unwrap(), profile);
                assert_eq!(recovered.revision(revision).unwrap(), old_revision);
                assert_eq!(
                    recovered
                        .verify(MaintenanceLimits::default())
                        .unwrap()
                        .ref_events,
                    0
                );
                assert_eq!(
                    fs::read(path.join("repository.redb")).unwrap(),
                    source_image
                );
                assert_eq!(
                    fs::read(path.join(".bimv-storage/witness.json")).unwrap(),
                    witness
                );
                assert!(matches!(
                    Repository::open(&path),
                    Err(Error::StorageQuarantined(_))
                ));
            }
        }
    }
}
