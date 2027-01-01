// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Pure read-only inspection before any native backend may perform repair.
use crate::{
    ContentId, Error, NodeId, ProjectId, Repository, RepositoryProfile, Result,
    repository::META,
    storage_floor::{Floor, GuardFiles, Witness},
};
use redb::{
    ReadOnlyDatabase, ReadTransaction, ReadableDatabase, ReadableTableMetadata, TableHandle,
};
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
    pub supports_ref_events: Option<bool>,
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
    pub supports_ref_events: bool,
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
            supports_ref_events: Some(self.supports_ref_events),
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
    match fs::symlink_metadata(path.join(".bimv-storage")) {
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => Ok(true),
        Ok(_) => Err(quarantined("storage sidecar is not a real directory")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}
#[derive(Clone, Copy)]
enum SnapshotKind {
    Operational,
    Inventory,
}

fn open_snapshot(
    path: &Path,
    kind: SnapshotKind,
) -> Result<(ReadOnlyDatabase, ReadTransaction, OpenCheck)> {
    real_directory(path)?;
    match fs::symlink_metadata(path.join(".gitb-storage")) {
        Ok(_) => {
            return Err(quarantined(
                "legacy GitB repositories cannot be opened by BIMopen Versions",
            ));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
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
    let native_profile = match kind {
        SnapshotKind::Operational => crate::schema::read_profile(&transaction)?,
        SnapshotKind::Inventory => {
            let profile = crate::schema::read_verification_profile(&transaction)?;
            if profile != crate::schema::Profile::InventoryDraft || floor.is_none() {
                return Err(quarantined(
                    "inventory snapshot requires a protected inventory profile",
                ));
            }
            profile
        }
    };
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
    drop(metadata);
    let check = OpenCheck {
        project,
        profile,
        supports_merge_dag: native_profile.has_dag(),
        supports_ref_events: native_profile.has_ref_events(),
        floor,
    };
    Ok((database, transaction, check))
}

/// Missing repository paths remain ordinary I/O errors. Existing incomplete or
/// damaged repositories are quarantined before opening a repairing backend.
pub(crate) fn preflight(path: &Path) -> Result<OpenCheck> {
    let (_database, _transaction, check) = verified_read_snapshot(path)?;
    Ok(check)
}

pub(crate) fn inventory_preflight(path: &Path) -> Result<OpenCheck> {
    let (_, _, check) = open_snapshot(path, SnapshotKind::Inventory)?;
    Ok(check)
}

pub(crate) fn verified_read_snapshot(
    path: &Path,
) -> Result<(ReadOnlyDatabase, ReadTransaction, OpenCheck)> {
    fs::symlink_metadata(path)?;
    open_snapshot(path, SnapshotKind::Operational).map_err(|error| match error {
        Error::StorageQuarantined(_) | Error::StorageBusy(_) => error,
        _ => quarantined(error),
    })
}

/// Explicit read-only access to one pinned native inventory projection.
/// Opening it cannot repair the backend or publish any repository changes.
pub struct InventorySnapshot {
    _database: ReadOnlyDatabase,
    transaction: ReadTransaction,
    project: ProjectId,
}

impl InventorySnapshot {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let (_database, transaction, check) =
            open_snapshot(path.as_ref(), SnapshotKind::Inventory)?;
        Ok(Self {
            _database,
            transaction,
            project: check.project,
        })
    }

    pub(crate) fn backup_transaction(&self) -> &ReadTransaction {
        &self.transaction
    }

    pub fn project(&self) -> ProjectId {
        self.project
    }

    /// List branch names and heads from this pinned snapshot, optionally
    /// restricted to received references. The cursor is an exclusive name
    /// boundary. This checks reference framing, not revision closure.
    pub fn branch_page(
        &self,
        after: Option<&str>,
        limit: u16,
        received_only: bool,
    ) -> Result<crate::BranchPage> {
        crate::repository::read_branch_page(after, limit, received_only, || {
            Ok(self.transaction.open_table(crate::repository::REFS)?)
        })
    }

    pub fn head(&self, branch: &str) -> Result<Option<ContentId>> {
        crate::repository::branch_name(branch)?;
        let refs = self.transaction.open_table(crate::repository::REFS)?;
        match refs.get(branch)? {
            Some(row) => crate::repository::read_head(row.value()),
            None => Ok(None),
        }
    }

    /// Check the exact native revision envelope and its transaction receipt.
    /// Full descendant verification is separate.
    pub fn revision(&self, id: ContentId) -> Result<crate::revision::StoredRevisionEnvelope> {
        let objects = self.transaction.open_table(crate::repository::OBJECTS)?;
        let row = objects
            .get(id.as_bytes().as_slice())?
            .ok_or(Error::Missing(id))?;
        let bytes = row.value();
        if bytes.len() > crate::revision::MAX_REVISION_BYTES + 128 || ContentId::hash(bytes) != id {
            return Err(Error::Integrity(
                "invalid stored snapshot revision bytes".into(),
            ));
        }
        let revision = crate::revision::StoredRevisionEnvelope::decode(bytes)?;
        if revision.project() != self.project {
            return Err(Error::Integrity("foreign stored snapshot revision".into()));
        }
        let receipts = self
            .transaction
            .open_table(crate::repository::TRANSACTIONS)?;
        let transaction = revision.transaction();
        let receipt = receipts
            .get(transaction.as_bytes().as_slice())?
            .ok_or_else(|| Error::Integrity("missing stored snapshot receipt".into()))?;
        let bytes = receipt.value();
        if bytes.len() != 64
            || bytes[..32] != revision.request().as_bytes()[..]
            || bytes[32..] != id.as_bytes()[..]
        {
            return Err(Error::Integrity("stored snapshot receipt disagrees".into()));
        }
        Ok(revision)
    }

    pub fn verify(&self, limits: crate::MaintenanceLimits) -> Result<crate::VerificationReport> {
        crate::verification::verify_snapshot(
            &self.transaction,
            self.project,
            limits,
            std::time::Instant::now(),
        )
    }
}

impl Repository {
    /// Read the identity of this protected physical replica under its storage gate.
    pub fn physical_replica_id(&self) -> Result<NodeId> {
        let read = self.db.begin_read()?;
        let meta = read.open_table(META)?;
        let marker = meta.get("storage")?.ok_or(Error::LegacyStorageReadOnly)?;
        Ok(Floor::decode(marker.value())?.replica)
    }

    /// Inspect without repair, mutable native opening, cache publication, or
    /// creation of missing storage evidence. Damaged existing paths return a
    /// structured quarantine summary; no baseline is inferred or adopted.
    pub fn storage_status(path: impl AsRef<Path>) -> Result<StorageStatus> {
        let path = path.as_ref();
        fs::symlink_metadata(path)?;
        match preflight(path) {
            Ok(check) => check.status(),
            Err(error) => Ok(StorageStatus {
                state: if matches!(error, Error::StorageBusy(_)) {
                    "busy"
                } else {
                    "quarantined"
                },
                project: None,
                profile: None,
                supports_merge_dag: None,
                supports_ref_events: None,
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
    fn protected_inventory_snapshot_opens_only_through_read_only_gate() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("repo");
        let repo = Repository::create(&path, project()).unwrap();
        let receipt = repo
            .commit(&CommitRequest {
                branch: "main".into(),
                expected_head: None,
                transaction: TransactionId::from_bytes([82; 16]),
                message: "Retained legacy revision".into(),
                changes: vec![Change {
                    element: ElementId::from_bytes([83; 16]),
                    expected: None,
                    value: Some(b"retained contents".to_vec()),
                }],
            })
            .unwrap();
        let write = repo.db.begin_write().unwrap();
        write.open_table(crate::schema::REF_EVENTS).unwrap();
        write
            .open_table(META)
            .unwrap()
            .insert("format", crate::schema::Profile::InventoryDraft.marker())
            .unwrap();
        write.commit().unwrap();
        drop(repo);
        let witness = path.join(".bimv-storage/witness.json");
        let before = fs::read(&witness).unwrap();

        assert!(Repository::open(&path).is_err());
        let inventory = InventorySnapshot::open(&path).unwrap();
        assert_eq!(inventory.project(), project());
        assert_eq!(inventory.head("main").unwrap(), Some(receipt.revision));
        assert!(matches!(
            inventory.revision(receipt.revision).unwrap(),
            crate::revision::StoredRevisionEnvelope::Model(_)
        ));
        assert_eq!(
            inventory
                .verify(crate::MaintenanceLimits::default())
                .unwrap()
                .revisions,
            1
        );
        assert_eq!(fs::read(witness).unwrap(), before);
    }

    #[test]
    fn live_owner_is_busy_without_claiming_quarantine() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("repository");
        let owner = Repository::create(&path, project()).unwrap();
        assert!(matches!(
            Repository::open(&path),
            Err(Error::StorageBusy("repository"))
        ));
        assert_eq!(Repository::storage_status(&path).unwrap().state, "busy");
        drop(owner);
        assert_eq!(
            Repository::storage_status(&path).unwrap().state,
            "completed"
        );
    }

    #[test]
    fn completed_status_and_reopening_preserve_native_bytes() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("repository");
        let repository = Repository::create(&path, project()).unwrap();
        drop(repository);
        let database = path.join("repository.redb");
        let witness = path.join(".bimv-storage/witness.json");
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
    fn event_capability_status_is_read_only_and_matches_completed_inventory() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("event-format");
        let repository = Repository::create(&path, project()).unwrap();
        repository
            .upgrade_merge_dag(crate::MaintenanceLimits::default())
            .unwrap();
        repository
            .upgrade_ref_events(crate::MaintenanceLimits::default())
            .unwrap();
        drop(repository);
        let (_, witness) = GuardFiles::load(&path).unwrap();
        let Witness::Completed { floor } = witness else {
            panic!("migration must complete")
        };
        let expected = crate::schema::Profile::RefDraft;
        assert_eq!(floor.logical_profile.as_bytes(), expected.marker());
        floor.validate().unwrap();
        let database_path = path.join("repository.redb");
        let witness_path = path.join(".bimv-storage/witness.json");
        let before = fs::read(&database_path).unwrap();
        let evidence = fs::read(&witness_path).unwrap();
        let status = Repository::storage_status(&path).unwrap();
        assert_eq!(status.state, "completed");
        assert!(status.diagnostic_read_only);
        assert_eq!(status.supports_merge_dag, Some(true));
        assert_eq!(status.supports_ref_events, Some(true));
        assert_eq!(status.floor, Some(floor.id().unwrap()));
        assert_eq!(fs::read(&database_path).unwrap(), before);
        assert_eq!(fs::read(&witness_path).unwrap(), evidence);
        let reopened = Repository::open(&path).unwrap();
        assert!(reopened.supports_ref_events().unwrap());
        assert_eq!(
            reopened
                .verify(crate::MaintenanceLimits::default())
                .unwrap()
                .ref_events,
            0
        );
        drop(reopened);
        assert_eq!(fs::read(&witness_path).unwrap(), evidence);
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
        fs::remove_file(path.join(".bimv-storage/witness.json")).unwrap();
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
        fs::remove_dir_all(path.join(".bimv-storage")).unwrap();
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
        let witness = fs::read(path.join(".bimv-storage/witness.json")).unwrap();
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
            fs::read(path.join(".bimv-storage/witness.json")).unwrap(),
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
        assert!(!path.join(".bimv-storage").exists());
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_storage_sidecar_is_quarantined() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("repository");
        drop(Repository::create(&path, project()).unwrap());
        fs::rename(path.join(".bimv-storage"), path.join("evidence")).unwrap();
        std::os::unix::fs::symlink("evidence", path.join(".bimv-storage")).unwrap();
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
