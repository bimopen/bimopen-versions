// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Explicit capability upgrade; old immutable objects and archive encodings are never rewritten.
use crate::{
    Error, MaintenanceLimits, Repository, Result, repository::META, verification::verify_snapshot,
};
use redb::{Durability, ReadableTable};
use std::time::Instant;
impl Repository {
    /// Verify the complete retained repository, then atomically opt into DAG revision objects.
    /// Verification is read-only; any concurrent write makes the floor preimage stale.
    pub fn upgrade_merge_dag(&self, limits: MaintenanceLimits) -> Result<()> {
        self.check_storage_health()?;
        let start = Instant::now();
        let read = self.db.begin_read()?;
        let profile = crate::schema::read_profile(&read)?;
        let metadata = read.open_table(META)?;
        if metadata
            .get("project")?
            .is_none_or(|value| value.value() != self.project.as_bytes())
        {
            return Err(Error::Integrity("DAG upgrade project mismatch".into()));
        }
        if profile.has_dag() {
            return Ok(());
        }
        let previous_floor = metadata.get("storage")?.map(|value| value.value().to_vec());
        verify_snapshot(&read, self.project, limits, start)?;
        drop(metadata);
        drop(read);
        limits.deadline(start)?;
        let mut write = self.db.begin_write()?;
        write.set_durability(Durability::Immediate)?;
        if crate::schema::write_profile(&write)? != profile {
            return Err(Error::HeadChanged);
        }
        {
            let metadata = write.open_table(META)?;
            if metadata
                .get("project")?
                .is_none_or(|value| value.value() != self.project.as_bytes())
                || metadata.get("storage")?.as_ref().map(|value| value.value())
                    != previous_floor.as_deref()
            {
                return Err(Error::HeadChanged);
            }
        }
        limits.deadline(start)?;
        write
            .open_table(META)?
            .insert("format", profile.with_dag().marker())?;
        write.commit()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Change, CommitRequest, ElementId, PreparedActualState, PreparedRecoveryLimits,
        TransactionId, native_write::read_marker, storage_floor::Witness,
    };
    use serde::Serialize;
    use sha2::{Digest, Sha256};
    use std::fs;
    #[test]
    fn prepared_capability_upgrade_reconstructs_both_exact_states_without_source_repair() {
        for actual_is_prior in [true, false] {
            let directory = tempfile::tempdir().unwrap();
            let path = directory.path().join("source");
            let repository =
                Repository::create(&path, crate::ProjectId::from_bytes([101; 16])).unwrap();
            let revision = repository
                .commit(&CommitRequest {
                    branch: "main".into(),
                    transaction: TransactionId::from_bytes([102; 16]),
                    expected_head: None,
                    changes: vec![Change {
                        element: ElementId::from_bytes([1; 16]),
                        expected: None,
                        value: Some(vec![1]),
                    }],
                    message: "Prior capability".into(),
                })
                .unwrap()
                .revision;
            let prior = read_marker(&repository.db.begin_read().unwrap()).unwrap();
            drop(repository);
            let prior_bytes = fs::read(path.join("repository.redb")).unwrap();
            let repository = Repository::open(&path).unwrap();
            repository
                .upgrade_merge_dag(MaintenanceLimits::default())
                .unwrap();
            let next = read_marker(&repository.db.begin_read().unwrap()).unwrap();
            drop(repository);
            if actual_is_prior {
                fs::write(path.join("repository.redb"), &prior_bytes).unwrap();
            }
            let witness = Witness::Prepared { prior, next };
            #[derive(Serialize)]
            struct Body<'a> {
                version: u16,
                witness: &'a Witness,
            }
            #[derive(Serialize)]
            struct Envelope<'a> {
                version: u16,
                witness: &'a Witness,
                checksum: crate::ContentId,
            }
            let mut hash = Sha256::new();
            hash.update(b"bimv/storage-witness/v1\0");
            hash.update(
                serde_json::to_vec(&Body {
                    version: 1,
                    witness: &witness,
                })
                .unwrap(),
            );
            let bytes = serde_json::to_vec(&Envelope {
                version: 1,
                witness: &witness,
                checksum: crate::ContentId::from_bytes(hash.finalize().into()),
            })
            .unwrap();
            fs::write(path.join(".bimv-storage/witness.json"), &bytes).unwrap();
            let source_image = fs::read(path.join("repository.redb")).unwrap();
            assert!(Repository::open(&path).is_err());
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
                    .supports_merge_dag()
                    .unwrap()
            );
            assert!(prepared.proposed_repository().supports_merge_dag().unwrap());
            let confirmation = prepared.summary().confirmation;
            let (recovered, _) = prepared
                .publish_proposed(directory.path().join("recovered"), confirmation)
                .unwrap();
            assert!(recovered.supports_merge_dag().unwrap());
            assert_eq!(
                recovered.revision(revision).unwrap().project,
                recovered.project()
            );
            assert_eq!(
                fs::read(path.join("repository.redb")).unwrap(),
                source_image
            );
            assert_eq!(
                fs::read(path.join(".bimv-storage/witness.json")).unwrap(),
                bytes
            );
            assert!(Repository::open(&path).is_err());
        }
    }
}
