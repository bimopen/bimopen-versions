// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Pure read-only inspection before any native backend may perform repair.
use crate::{
    ContentId, Error, NodeId, ProjectId, Repository, RepositoryProfile, Result,
    repository::META,
    storage_floor::{Floor, GuardFiles, Witness},
};
use redb::{ReadOnlyDatabase, ReadableDatabase, ReadableTableMetadata, TableHandle};
use serde::Serialize;
use std::{fs, path::Path};

/// Small diagnostic summary. A completed local floor is not an authentication,
/// arbitrary-row membership proof, or proof that no newer remote history exists.
#[derive(Clone, Debug, Serialize)]
pub struct StorageStatus {
    pub state: &'static str,
    pub project: Option<ProjectId>,
    pub profile: Option<RepositoryProfile>,
    pub supports_merge_dag: Option<bool>,
    pub replica: Option<NodeId>,
    pub sequence: Option<u64>,
    pub floor: Option<ContentId>,
    pub reason: Option<String>,
    pub diagnostic_read_only: bool,
}

pub(crate) struct OpenCheck {
    pub project: ProjectId,
    pub profile: RepositoryProfile,
    pub supports_merge_dag: bool,
    pub floor: Option<Floor>,
}
impl OpenCheck {
    fn status(&self) -> Result<StorageStatus> {
        Ok(StorageStatus {
            state: if self.floor.is_some() {
                "completed"
            } else {
                "legacy_read_only"
            },
            project: Some(self.project),
            profile: Some(self.profile),
            supports_merge_dag: Some(self.supports_merge_dag),
            replica: self.floor.as_ref().map(|floor| floor.replica),
            sequence: self.floor.as_ref().map(|floor| floor.sequence),
            floor: self.floor.as_ref().map(Floor::id).transpose()?,
            reason: None,
            diagnostic_read_only: true,
        })
    }
}
fn quarantined(error: impl std::fmt::Display) -> Error {
    Error::StorageQuarantined(error.to_string())
}
fn real_directory(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(quarantined("repository is not a real directory"));
    }
    Ok(())
}
fn sidecar_present(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path.join(".gitb-storage")) {
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => Ok(true),
        Ok(_) => Err(quarantined("storage sidecar is not a real directory")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}
fn inspect(path: &Path) -> Result<OpenCheck> {
    real_directory(path)?;
    let database_path = path.join("repository.redb");
    let metadata = fs::symlink_metadata(&database_path)?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(quarantined("repository database is not a regular file"));
    }
    let witness = if sidecar_present(path)? {
        let (_, witness) = GuardFiles::load(path)?;
        if !matches!(witness, Witness::Completed { .. }) {
            return Err(quarantined("prepared storage requires explicit recovery"));
        }
        Some(witness)
    } else {
        None
    };
    // This backend cannot repair the native header, selector or pages.
    let database = ReadOnlyDatabase::open(database_path)?;
    let transaction = database.begin_read()?;
    if transaction.list_multimap_tables()?.next().is_some() {
        return Err(quarantined("unsupported multimap inventory"));
    }
    for (index, table) in transaction.list_tables()?.enumerate() {
        if index >= 64 || table.name().len() > 128 {
            return Err(Error::Limit("native storage inventory"));
        }
    }
    let metadata = transaction.open_table(META)?;
    let marker = metadata.get("storage")?;
    let floor = match (marker, witness) {
        (None, None) if metadata.len()? == 2 => None,
        (Some(marker), Some(Witness::Completed { floor })) if metadata.len()? == 3 => {
            if Floor::decode(marker.value())? != floor {
                return Err(quarantined("native marker differs from independent floor"));
            }
            crate::native_write::validate_read(&transaction, &floor, true)?;
            Some(floor)
        }
        _ => {
            return Err(quarantined(
                "storage marker and sidecar do not form a complete pair",
            ));
        }
    };
    let native_profile = crate::schema::read_profile(&transaction)?;
    let profile = match native_profile.base() {
        crate::schema::Profile::Draft => RepositoryProfile::LocalDraft,
        crate::schema::Profile::Journal => RepositoryProfile::AuthorityJournal,
        crate::schema::Profile::Realization => RepositoryProfile::SignedRealization,
        crate::schema::Profile::CredentialLifecycle => RepositoryProfile::CredentialLifecycle,
        _ => unreachable!("base role is linear"),
    };
    let project = metadata
        .get("project")?
        .ok_or_else(|| quarantined("missing project identity"))?;
    let project = ProjectId::from_bytes(
        project
            .value()
            .try_into()
            .map_err(|_| quarantined("invalid project identity"))?,
    );
    Ok(OpenCheck {
        project,
        profile,
        supports_merge_dag: native_profile.has_dag(),
        floor,
    })
}

/// Missing repository paths remain ordinary I/O errors. Existing incomplete or
/// damaged repositories are quarantined before opening a repairing backend.
pub(crate) fn preflight(path: &Path) -> Result<OpenCheck> {
    fs::symlink_metadata(path)?;
    inspect(path).map_err(|error| match error {
        Error::StorageQuarantined(_) => error,
        _ => quarantined(error),
    })
}

impl Repository {
    /// Inspect without repair, mutable native opening, cache publication, or
    /// creation of missing storage evidence. Damaged existing paths return a
    /// structured quarantine summary; no baseline is inferred or adopted.
    pub fn storage_status(path: impl AsRef<Path>) -> Result<StorageStatus> {
        let path = path.as_ref();
        fs::symlink_metadata(path)?;
        match preflight(path) {
            Ok(check) => check.status(),
            Err(error) => Ok(StorageStatus {
                state: "quarantined",
                project: None,
                profile: None,
                supports_merge_dag: None,
                replica: None,
                sequence: None,
                floor: None,
                reason: Some(error.to_string().chars().take(2048).collect()),
                diagnostic_read_only: true,
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Change, CommitRequest, ElementId, TransactionId};

    fn project() -> ProjectId {
        ProjectId::from_bytes([81; 16])
    }

    #[test]
    fn completed_status_and_reopening_preserve_native_bytes() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("repository");
        let repository = Repository::create(&path, project()).unwrap();
        drop(repository);
        let database = path.join("repository.redb");
        let witness = path.join(".gitb-storage/witness.json");
        let before = fs::read(&database).unwrap();
        let evidence = fs::read(&witness).unwrap();
        let status = Repository::storage_status(&path).unwrap();
        assert_eq!(status.state, "completed");
        assert_eq!(status.project, Some(project()));
        assert_eq!(status.sequence, Some(1));
        assert_eq!(fs::read(&database).unwrap(), before);
        assert_eq!(fs::read(&witness).unwrap(), evidence);
        let reopened = Repository::open(&path).unwrap();
        assert_eq!(reopened.head("main").unwrap(), None);
    }

    #[test]
    fn protected_future_v6_is_quarantined_without_repair_or_witness_changes() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("future-format");
        let repository = Repository::create(&path, project()).unwrap();
        let future = crate::schema::Profile::DagDraft.with_ref_events().unwrap();
        // Test-only crate-private construction of a coherent protected future
        // image. This is not a public migration or an operational v6 writer.
        let mut write = repository.db.begin_write().unwrap();
        write.set_durability(redb::Durability::Immediate).unwrap();
        write.open_table(crate::schema::REF_EVENTS).unwrap();
        write
            .open_table(META)
            .unwrap()
            .insert("format", future.marker())
            .unwrap();
        write.commit().unwrap();
        drop(repository);

        let (_, witness) = GuardFiles::load(&path).unwrap();
        let Witness::Completed { floor } = witness else {
            panic!("the synthetic protected fixture must be complete");
        };
        assert_eq!(floor.logical_profile.as_bytes(), future.marker());
        floor.validate().unwrap();
        // Prove this is an exact marker/count/witness match rather than an
        // unrelated malformed-floor refusal, before testing the public gates.
        {
            let database = ReadOnlyDatabase::open(path.join("repository.redb")).unwrap();
            let pinned = database.begin_read().unwrap();
            crate::native_write::validate_read(&pinned, &floor, true).unwrap();
            assert!(
                crate::schema::read_profile(&pinned)
                    .unwrap_err()
                    .to_string()
                    .contains("not operational")
            );
        }
        // All database owners are closed before byte reads, including on
        // systems whose native backend takes mandatory file locks.
        let database_path = path.join("repository.redb");
        let witness_path = path.join(".gitb-storage/witness.json");
        let database_before = fs::read(&database_path).unwrap();
        let witness_before = fs::read(&witness_path).unwrap();
        let status = Repository::storage_status(&path).unwrap();
        assert_eq!(status.state, "quarantined");
        assert!(status.diagnostic_read_only);
        assert!(status.project.is_none());
        assert!(status.profile.is_none());
        assert!(status.floor.is_none());
        assert!(
            status
                .reason
                .as_deref()
                .is_some_and(|reason| reason.contains("not operational"))
        );
        assert_eq!(fs::read(&database_path).unwrap(), database_before);
        assert_eq!(fs::read(&witness_path).unwrap(), witness_before);
        let error = match Repository::open(&path) {
            Ok(_) => panic!("future v6 must not become an operational repository"),
            Err(error) => error,
        };
        assert!(matches!(error, Error::StorageQuarantined(_)));
        assert!(error.to_string().contains("not operational"));
        assert_eq!(fs::read(&database_path).unwrap(), database_before);
        assert_eq!(fs::read(&witness_path).unwrap(), witness_before);
        assert_eq!(
            GuardFiles::load(&path).unwrap().1,
            Witness::Completed { floor }
        );
    }

    #[test]
    fn missing_independent_evidence_never_downgrades_a_protected_database() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("repository");
        drop(Repository::create(&path, project()).unwrap());
        fs::remove_file(path.join(".gitb-storage/witness.json")).unwrap();
        let before = fs::read(path.join("repository.redb")).unwrap();
        assert_eq!(
            Repository::storage_status(&path).unwrap().state,
            "quarantined"
        );
        assert!(matches!(
            Repository::open(&path),
            Err(Error::StorageQuarantined(_))
        ));
        assert_eq!(fs::read(path.join("repository.redb")).unwrap(), before);
        fs::remove_dir_all(path.join(".gitb-storage")).unwrap();
        assert_eq!(
            Repository::storage_status(&path).unwrap().state,
            "quarantined"
        );
        assert!(matches!(
            Repository::open(&path),
            Err(Error::StorageQuarantined(_))
        ));
        assert_eq!(fs::read(path.join("repository.redb")).unwrap(), before);
    }

    #[test]
    fn an_older_valid_database_is_quarantined_before_backend_repair() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("repository");
        drop(Repository::create(&path, project()).unwrap());
        let original = fs::read(path.join("repository.redb")).unwrap();
        let repository = Repository::open(&path).unwrap();
        repository
            .commit(&CommitRequest {
                branch: "main".into(),
                transaction: TransactionId::from_bytes([82; 16]),
                expected_head: None,
                changes: vec![Change {
                    element: ElementId::from_bytes([83; 16]),
                    expected: None,
                    value: Some(b"acknowledged value".to_vec()),
                }],
                message: "A completed model change".into(),
            })
            .unwrap();
        drop(repository);
        let witness = fs::read(path.join(".gitb-storage/witness.json")).unwrap();
        fs::write(path.join("repository.redb"), &original).unwrap();
        assert_eq!(
            Repository::storage_status(&path).unwrap().state,
            "quarantined"
        );
        assert!(matches!(
            Repository::open(&path),
            Err(Error::StorageQuarantined(_))
        ));
        assert_eq!(fs::read(path.join("repository.redb")).unwrap(), original);
        assert_eq!(
            fs::read(path.join(".gitb-storage/witness.json")).unwrap(),
            witness
        );
    }

    #[test]
    fn exact_legacy_storage_opens_read_only_without_creating_evidence() {
        use crate::repository::{FORMAT, OBJECTS, REFS, TRANSACTIONS};
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("legacy");
        fs::create_dir(&path).unwrap();
        let database = redb::Database::create(path.join("repository.redb")).unwrap();
        let transaction = database.begin_write().unwrap();
        {
            let mut metadata = transaction.open_table(META).unwrap();
            metadata.insert("format", FORMAT).unwrap();
            metadata
                .insert("project", project().as_bytes().as_slice())
                .unwrap();
            transaction.open_table(OBJECTS).unwrap();
            transaction.open_table(TRANSACTIONS).unwrap();
            transaction
                .open_table(REFS)
                .unwrap()
                .insert("main", &[][..])
                .unwrap();
        }
        transaction.commit().unwrap();
        drop(database);
        assert_eq!(
            Repository::storage_status(&path).unwrap().state,
            "legacy_read_only"
        );
        let repository = Repository::open(&path).unwrap();
        assert_eq!(repository.head("main").unwrap(), None);
        assert!(matches!(
            repository.create_branch("new", None),
            Err(Error::LegacyStorageReadOnly)
        ));
        drop(repository);
        assert!(!path.join(".gitb-storage").exists());
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_storage_sidecar_is_quarantined() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("repository");
        drop(Repository::create(&path, project()).unwrap());
        fs::rename(path.join(".gitb-storage"), path.join("evidence")).unwrap();
        std::os::unix::fs::symlink("evidence", path.join(".gitb-storage")).unwrap();
        assert_eq!(
            Repository::storage_status(&path).unwrap().state,
            "quarantined"
        );
        assert!(matches!(
            Repository::open(&path),
            Err(Error::StorageQuarantined(_))
        ));
    }
}
