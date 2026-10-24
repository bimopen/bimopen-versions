// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Explicit recovery of an independently completed floor into a new replica.
//! The original database is never opened mutably or repaired. Retained deltas
//! are replayed mechanically in isolated staging, not as new business actions.
use crate::{
    ContentId, Error, MaintenanceLimits, NodeId, ProjectId, Repository, Result,
    native_write::{NativeDatabase, read_counts, validate_read, write_counts},
    repository::{META, sync_directory},
    storage_delta::{self, Event, KeyEncoding, MutationLimits},
    storage_floor::{Floor, GuardFiles, Witness},
};
use redb::{
    Database, Durability, ReadableDatabase, ReadableTable, TableDefinition, TableHandle,
    WriteTransaction,
};
use serde::Serialize;
use std::{
    fs,
    io::{BufReader, Write},
    path::Path,
    time::Instant,
};

/// Cooperative bounds; operating-system calls cannot be interrupted.
#[derive(Clone, Copy, Debug)]
pub struct RecoveryLimits {
    pub max_floors: usize,
    pub max_redo_bytes: u64,
    pub maintenance: MaintenanceLimits,
}
impl Default for RecoveryLimits {
    fn default() -> Self {
        Self {
            max_floors: 10_000,
            max_redo_bytes: 8 << 30,
            maintenance: MaintenanceLimits::default(),
        }
    }
}
#[derive(Clone, Debug, Serialize)]
pub struct RecoveryReport {
    pub version: u16,
    pub project: ProjectId,
    pub source_replica: NodeId,
    pub source_floor: ContentId,
    pub source_sequence: u64,
    pub destination_replica: NodeId,
    pub snapshot: ContentId,
    pub replayed_floors: usize,
    pub redo_bytes: u64,
}
fn integrity(message: &str) -> Error {
    Error::StorageQuarantined(message.into())
}
// Replay permits the declared table/key union, including a table created before
// its same-transaction format update. Every next floor still has an exact
// inventory, and the phase-A operational barrier denies incomplete v6 support.
fn encoding(table: &str) -> Result<KeyEncoding> {
    if !crate::schema::Profile::RefCredentialLifecycle
        .tables()
        .contains(&table)
    {
        return Err(integrity("redo names an unsupported native table"));
    }
    if table == crate::schema::REF_EVENTS.name() {
        return Ok(KeyEncoding::Binary);
    }
    Ok(
        if matches!(table, "metadata" | "branches" | "branch_identities") {
            KeyEncoding::Utf8
        } else {
            KeyEncoding::Binary
        },
    )
}
fn apply(tx: &WriteTransaction, event: Event<'_>) -> Result<()> {
    let (name, key_encoding) = match event {
        Event::CreateTable { table, key } => (table, key),
        Event::Set {
            table,
            key_encoding,
            ..
        } => (table, key_encoding),
    };
    if encoding(name)? != key_encoding {
        return Err(integrity("redo table key encoding mismatch"));
    }
    let present = tx.list_tables()?.any(|table| table.name() == name);
    match event {
        Event::CreateTable { .. } => {
            if present {
                return Err(integrity("redo creates an existing table"));
            }
            match key_encoding {
                KeyEncoding::Utf8 => {
                    tx.open_table(TableDefinition::<&str, &[u8]>::new(name))?;
                }
                KeyEncoding::Binary => {
                    tx.open_table(TableDefinition::<&[u8], &[u8]>::new(name))?;
                }
            }
        }
        Event::Set {
            key, before, after, ..
        } => {
            if !present || (name == "metadata" && key == b"storage") {
                return Err(integrity("redo targets absent table or protected marker"));
            }
            match key_encoding {
                KeyEncoding::Utf8 => {
                    let key = std::str::from_utf8(key)
                        .map_err(|_| integrity("redo text key is invalid"))?;
                    let mut table = tx.open_table(TableDefinition::<&str, &[u8]>::new(name))?;
                    if table.get(key)?.as_ref().map(|value| value.value()) != before {
                        return Err(integrity("redo text before-image mismatch"));
                    }
                    if let Some(value) = after {
                        table.insert(key, value)?;
                    } else {
                        table.remove(key)?;
                    }
                }
                KeyEncoding::Binary => {
                    let mut table = tx.open_table(TableDefinition::<&[u8], &[u8]>::new(name))?;
                    if table.get(key)?.as_ref().map(|value| value.value()) != before {
                        return Err(integrity("redo binary before-image mismatch"));
                    }
                    if let Some(value) = after {
                        table.insert(key, value)?;
                    } else {
                        table.remove(key)?;
                    }
                }
            }
        }
    }
    Ok(())
}
pub(crate) fn replay(
    database: &Database,
    files: &GuardFiles,
    prior: &Floor,
    next: &Floor,
    start: Instant,
    limits: RecoveryLimits,
) -> Result<()> {
    limits.maintenance.deadline(start)?;
    let mut tx = database.begin_write()?;
    tx.set_durability(Durability::Immediate)?;
    tx.set_two_phase_commit(true);
    let report = next
        .delta
        .as_ref()
        .ok_or_else(|| integrity("missing recovery delta"))?;
    let redo = files.read_redo(report.digest)?;
    if redo.metadata()?.len() != report.bytes {
        return Err(integrity(
            "recovery redo length differs from retained floor",
        ));
    }
    // Decoder callbacks are provisional: the transaction remains uncommitted
    // until the complete digest, counters, EOF and resulting state are checked.
    let actual = storage_delta::decode(
        BufReader::new(redo),
        MutationLimits {
            max_records: report.records.min(50_000_000),
            max_bytes: report.bytes.min(8 << 30),
            max_value_bytes: 1 << 30,
            ..MutationLimits::default()
        },
        |event| {
            limits.maintenance.deadline(start)?;
            apply(&tx, event)
        },
    )?;
    if actual != *report {
        return Err(integrity("recovery delta report mismatch"));
    }
    if next.previous != Some(prior.id()?)
        || Some(next.sequence) != prior.sequence.checked_add(1)
        || next.project != prior.project
        || next.replica != prior.replica
    {
        return Err(integrity("recovery floor chain mismatch"));
    }
    if write_counts(&tx)? != next.tables {
        return Err(integrity("recovery table counts differ"));
    }
    {
        let mut meta = tx.open_table(META)?;
        if meta
            .get("project")?
            .is_none_or(|value| value.value() != next.project.as_bytes())
            || meta
                .get("format")?
                .is_none_or(|value| value.value() != next.logical_profile.as_bytes())
        {
            return Err(integrity("recovery project/profile differs"));
        }
        meta.insert("storage", next.canonical_bytes()?.as_slice())?;
    }
    tx.commit()?;
    let read = database.begin_read()?;
    validate_read(&read, next, true)?;
    crate::schema::read_profile(&read)?;
    Ok(())
}
/// Reconstruct one exact retained floor in private staging only. It may be a
/// Prepared candidate, but is never a working publication or permission grant.
pub(crate) fn reconstruct_at(
    files: &GuardFiles,
    target: &Floor,
    destination: &Path,
    limits: RecoveryLimits,
    start: Instant,
) -> Result<(Database, usize, u64)> {
    target.validate()?;
    if files.read_floor(target.id()?)? != *target {
        return Err(integrity(
            "reconstruction target differs from retained floor",
        ));
    }
    let mut chain = Vec::new();
    let mut cursor = target.clone();
    let mut redo_bytes = 0u64;
    while cursor.sequence != 0 {
        limits.maintenance.deadline(start)?;
        if chain.len() >= limits.max_floors {
            return Err(Error::Limit("recovery floor count"));
        }
        redo_bytes = redo_bytes
            .checked_add(
                cursor
                    .delta
                    .as_ref()
                    .ok_or_else(|| integrity("missing delta report"))?
                    .bytes,
            )
            .filter(|total| *total <= limits.max_redo_bytes)
            .ok_or(Error::Limit("recovery redo bytes"))?;
        let prior = files.read_floor(
            cursor
                .previous
                .ok_or_else(|| integrity("missing previous floor"))?,
        )?;
        if prior.sequence.checked_add(1) != Some(cursor.sequence)
            || prior.project != target.project
            || prior.replica != target.replica
        {
            return Err(integrity("noncontiguous or foreign recovery floor"));
        }
        chain.push(cursor);
        cursor = prior;
    }
    if !cursor.tables.is_empty() {
        return Err(integrity("recovery requires the retained empty genesis"));
    }
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(destination)?;
    let database = Database::builder().create_file(file)?;
    for next in chain.iter().rev() {
        replay(&database, files, &cursor, next, start, limits)?;
        cursor = next.clone();
    }
    Ok((database, chain.len(), redo_bytes))
}

impl Repository {
    /// Rebuild the captured completed floor using retained exact deltas, verify
    /// all logical history, and publish a fresh physical replica. This is an
    /// explicit operation on trusted local directories, not pending admission.
    /// Pending witnesses are preserved and require a separate policy decision.
    pub fn recover_completed_storage(
        source: impl AsRef<Path>,
        destination: impl AsRef<Path>,
        limits: RecoveryLimits,
    ) -> Result<(Self, RecoveryReport)> {
        let source = source.as_ref();
        let destination = destination.as_ref();
        if fs::symlink_metadata(destination).is_ok() {
            return Err(Error::Io(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "recovery destination exists",
            )));
        }
        let parent = destination
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let start = Instant::now();
        let (files, witness) = GuardFiles::load(source)?;
        let canonical_source = fs::canonicalize(source)?;
        let canonical_target =
            fs::canonicalize(parent)?.join(destination.file_name().ok_or_else(|| {
                Error::Invalid("recovery destination requires a directory name".into())
            })?);
        if canonical_source.starts_with(&canonical_target)
            || canonical_target.starts_with(&canonical_source)
        {
            return Err(Error::Invalid(
                "recovery source and destination must be disjoint".into(),
            ));
        }
        let Witness::Completed { floor: target } = &witness else {
            return Err(integrity(
                "pending storage requires explicit coordinated resolution",
            ));
        };
        if target.sequence == 0 {
            return Err(integrity("repository initialization was not completed"));
        }
        let staging = crate::private_temp::directory(".gitb-recovery-", Some(parent))?;
        let (database, replayed_floors, redo_bytes) = reconstruct_at(
            &files,
            target,
            &staging.path().join("reconstructed.redb"),
            limits,
            start,
        )?;
        if files.witness()? != witness {
            return Err(integrity("source witness changed during recovery"));
        }
        let replica = Repository {
            db: NativeDatabase::from_guarded(database, files.clone(), witness.clone())?,
            project: target.project,
            limits: crate::Limits::default(),
            authority_cache: Default::default(),
        };
        let archive = staging.path().join("verified.backup");
        let remaining = || -> Result<MaintenanceLimits> {
            Ok(MaintenanceLimits {
                max_duration: limits
                    .maintenance
                    .max_duration
                    .checked_sub(start.elapsed())
                    .ok_or(Error::Limit("recovery duration"))?,
                ..limits.maintenance
            })
        };
        let backup = replica.export_backup(&archive, remaining()?)?;
        if files.witness()? != witness {
            return Err(integrity(
                "source witness changed before recovery publication",
            ));
        }
        let recovered_path = staging.path().join("verified-replica");
        let (result, restored) = Repository::restore_backup(
            &archive,
            &recovered_path,
            Some(backup.snapshot),
            remaining()?,
        )?;
        let tx = result.db.begin_read()?;
        let destination_floor = crate::native_write::read_marker(&tx)?;
        // Read counts once more before issuing the independently bound report.
        if read_counts(&tx)? != destination_floor.tables {
            return Err(integrity("recovered destination inventory differs"));
        }
        drop(tx);
        let report = RecoveryReport {
            version: 1,
            project: target.project,
            source_replica: target.replica,
            source_floor: target.id()?,
            source_sequence: target.sequence,
            destination_replica: destination_floor.replica,
            snapshot: restored.snapshot,
            replayed_floors,
            redo_bytes,
        };
        let mut evidence = tempfile::NamedTempFile::new_in(recovered_path.join(".gitb-storage"))?;
        evidence.write_all(
            &serde_json::to_vec(&report)
                .map_err(|_| integrity("recovery report encoding failed"))?,
        )?;
        evidence.as_file().sync_all()?;
        evidence
            .persist_noclobber(recovered_path.join(".gitb-storage").join("recovery.json"))
            .map_err(|error| Error::Io(error.error))?;
        sync_directory(&recovered_path.join(".gitb-storage"))?;
        drop(result);
        if files.witness()? != witness {
            return Err(integrity(
                "source witness changed before recovered container publication",
            ));
        }
        crate::backup::publish_closed_repository(&recovered_path, destination)?;
        Ok((Repository::open(destination)?, report))
    }
}

#[cfg(test)]
mod recovery_tests {
    use super::*;
    use crate::{
        Change, CommitRequest, ElementId, TransactionId, storage_delta::Encoder,
        storage_floor::TableCount,
    };
    use redb::ReadableTableMetadata;
    use std::{collections::BTreeMap, path::PathBuf};
    fn request(
        transaction: u8,
        parent: Option<ContentId>,
        old: Option<&[u8]>,
        value: &[u8],
    ) -> CommitRequest {
        CommitRequest {
            branch: "main".into(),
            transaction: TransactionId::from_bytes([transaction; 16]),
            expected_head: parent,
            message: format!("Retained fixture {transaction}"),
            changes: vec![Change {
                element: ElementId::from_bytes([4; 16]),
                expected: old.map(Repository::blob_id),
                value: Some(value.to_vec()),
            }],
        }
    }
    struct Fixture {
        _dir: tempfile::TempDir,
        source: PathBuf,
        first: CommitRequest,
        second: CommitRequest,
        first_id: ContentId,
        second_id: ContentId,
        older: Vec<u8>,
        floor: Floor,
    }
    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        let repository = Repository::create(&source, ProjectId::from_bytes([9; 16])).unwrap();
        let first = request(1, None, None, b"initial");
        let first_id = repository.commit(&first).unwrap().revision;
        drop(repository);
        let older = fs::read(source.join("repository.redb")).unwrap();
        let repository = Repository::open(&source).unwrap();
        let second = request(2, Some(first_id), Some(b"initial"), b"latest");
        let second_id = repository.commit(&second).unwrap().revision;
        let floor = crate::native_write::read_marker(&repository.db.begin_read().unwrap()).unwrap();
        drop(repository);
        Fixture {
            _dir: dir,
            source,
            first,
            second,
            first_id,
            second_id,
            older,
            floor,
        }
    }
    fn snapshot(root: &Path) -> BTreeMap<PathBuf, ContentId> {
        fn walk(root: &Path, path: &Path, result: &mut BTreeMap<PathBuf, ContentId>) {
            for entry in fs::read_dir(path).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    walk(root, &path, result);
                } else {
                    result.insert(
                        path.strip_prefix(root).unwrap().to_path_buf(),
                        ContentId::hash(&fs::read(path).unwrap()),
                    );
                }
            }
        }
        let mut result = BTreeMap::new();
        walk(root, root, &mut result);
        result
    }
    fn destination(source: &Path, name: &str) -> PathBuf {
        source.parent().unwrap().join(name)
    }
    fn verify_recovered(repository: &Repository, fixture: &Fixture) {
        assert_eq!(repository.head("main").unwrap(), Some(fixture.second_id));
        assert_eq!(
            repository
                .value(fixture.first_id, ElementId::from_bytes([4; 16]))
                .unwrap(),
            Some(b"initial".to_vec())
        );
        assert_eq!(
            repository
                .value(fixture.second_id, ElementId::from_bytes([4; 16]))
                .unwrap(),
            Some(b"latest".to_vec())
        );
        let before =
            crate::native_write::read_marker(&repository.db.begin_read().unwrap()).unwrap();
        for request in [&fixture.first, &fixture.second] {
            let receipt = repository.commit(request).unwrap();
            assert!(receipt.replayed);
            assert_eq!(
                receipt.revision,
                if request.transaction == fixture.first.transaction {
                    fixture.first_id
                } else {
                    fixture.second_id
                }
            );
        }
        assert_eq!(
            crate::native_write::read_marker(&repository.db.begin_read().unwrap()).unwrap(),
            before
        );
        assert_eq!(repository.head("main").unwrap(), Some(fixture.second_id));
        repository.verify(MaintenanceLimits::default()).unwrap();
    }
    #[test]
    fn older_database_is_reconstructed_to_exact_acknowledged_history_without_source_writes() {
        let fixture = fixture();
        fs::write(fixture.source.join("repository.redb"), &fixture.older).unwrap();
        let original = snapshot(&fixture.source);
        let output = destination(&fixture.source, "recovered");
        let (repository, report) = Repository::recover_completed_storage(
            &fixture.source,
            &output,
            RecoveryLimits::default(),
        )
        .unwrap();
        assert_eq!(report.source_floor, fixture.floor.id().unwrap());
        assert_eq!(report.source_sequence, fixture.floor.sequence);
        assert_eq!(report.source_replica, fixture.floor.replica);
        assert_ne!(report.destination_replica, report.source_replica);
        verify_recovered(&repository, &fixture);
        assert_eq!(snapshot(&fixture.source), original);
        assert_eq!(
            repository
                .write_backup(&mut Vec::new(), MaintenanceLimits::default())
                .unwrap()
                .snapshot,
            report.snapshot
        );
        assert!(output.join(".gitb-storage/recovery.json").is_file());
    }
    #[test]
    fn completed_evidence_can_recover_without_any_source_database_file() {
        let fixture = fixture();
        fs::remove_file(fixture.source.join("repository.redb")).unwrap();
        let original = snapshot(&fixture.source);
        let output = destination(&fixture.source, "without-database");
        let (repository, _) = Repository::recover_completed_storage(
            &fixture.source,
            &output,
            RecoveryLimits::default(),
        )
        .unwrap();
        verify_recovered(&repository, &fixture);
        assert!(!fixture.source.join("repository.redb").exists());
        assert_eq!(snapshot(&fixture.source), original);
    }
    #[test]
    fn same_length_corrupted_redo_never_publishes_a_destination_or_modifies_source() {
        let fixture = fixture();
        let delta = fixture.floor.delta.as_ref().unwrap();
        let path = fixture
            .source
            .join(".gitb-storage/redo")
            .join(format!("{}.delta", delta.digest));
        let mut bytes = fs::read(&path).unwrap();
        let index = bytes.len() / 2;
        bytes[index] ^= 1;
        fs::write(path, &bytes).unwrap();
        let original = snapshot(&fixture.source);
        let output = destination(&fixture.source, "corrupt");
        assert!(
            Repository::recover_completed_storage(
                &fixture.source,
                &output,
                RecoveryLimits::default()
            )
            .is_err()
        );
        assert!(!output.exists());
        assert_eq!(snapshot(&fixture.source), original);
    }
    fn empty_genesis() -> Floor {
        Floor {
            version: 1,
            project: ProjectId::from_bytes([1; 16]),
            replica: NodeId::from_bytes([2; 16]),
            sequence: 0,
            previous: None,
            delta: None,
            logical_profile: "gitb-local-draft-v1".into(),
            tables: vec![],
        }
    }
    fn counts() -> Vec<TableCount> {
        vec![
            TableCount {
                name: "branches".into(),
                rows: 1,
            },
            TableCount {
                name: "metadata".into(),
                rows: 2,
            },
            TableCount {
                name: "objects".into(),
                rows: 0,
            },
            TableCount {
                name: "transactions".into(),
                rows: 0,
            },
        ]
    }
    fn evidence(source: &Path, prior: &Floor, events: &[Event<'_>]) -> Floor {
        let (files, _) = GuardFiles::load(source).unwrap();
        let mut tape = tempfile::NamedTempFile::new_in(source).unwrap();
        let mut encoder = Encoder::new(tape.as_file_mut(), MutationLimits::default()).unwrap();
        for event in events {
            encoder.append(event).unwrap();
        }
        let (_, delta) = encoder.finish().unwrap();
        let next = Floor {
            sequence: prior.sequence + 1,
            previous: Some(prior.id().unwrap()),
            delta: Some(delta.clone()),
            tables: counts(),
            ..prior.clone()
        };
        files
            .publish_prepared(prior, &next, tape.path(), &delta)
            .unwrap();
        files.publish_completed(&next).unwrap();
        next
    }
    #[test]
    fn nonempty_genesis_is_refused_instead_of_inventing_missing_baseline_rows() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        fs::create_dir(&source).unwrap();
        let mut genesis = empty_genesis();
        genesis.tables = counts();
        GuardFiles::bootstrap(&source, &genesis).unwrap();
        evidence(
            &source,
            &genesis,
            &[Event::Set {
                table: "branches",
                key_encoding: KeyEncoding::Utf8,
                key: b"main",
                before: Some(b""),
                after: Some(b""),
            }],
        );
        let original = snapshot(&source);
        let output = dir.path().join("destination");
        let error =
            Repository::recover_completed_storage(&source, &output, RecoveryLimits::default())
                .err()
                .unwrap();
        assert!(error.to_string().contains("empty genesis"));
        assert!(!output.exists());
        assert_eq!(snapshot(&source), original);
    }
    #[test]
    fn prepared_intent_is_preserved_and_not_implicitly_admitted_by_recovery() {
        let fixture = fixture();
        let (files, _) = GuardFiles::load(&fixture.source).unwrap();
        let mut tape = tempfile::NamedTempFile::new_in(&fixture.source).unwrap();
        let mut encoder = Encoder::new(tape.as_file_mut(), MutationLimits::default()).unwrap();
        encoder
            .append_set(
                "branches",
                KeyEncoding::Utf8,
                b"main",
                Some(fixture.second_id.as_bytes()),
                Some(fixture.second_id.as_bytes()),
            )
            .unwrap();
        let (_, delta) = encoder.finish().unwrap();
        let next = Floor {
            sequence: fixture.floor.sequence + 1,
            previous: Some(fixture.floor.id().unwrap()),
            delta: Some(delta.clone()),
            ..fixture.floor.clone()
        };
        files
            .publish_prepared(&fixture.floor, &next, tape.path(), &delta)
            .unwrap();
        drop(tape);
        let original = snapshot(&fixture.source);
        let output = destination(&fixture.source, "pending");
        assert!(
            Repository::recover_completed_storage(
                &fixture.source,
                &output,
                RecoveryLimits::default()
            )
            .is_err()
        );
        assert!(!output.exists());
        assert_eq!(snapshot(&fixture.source), original);
        assert_eq!(
            files.witness().unwrap(),
            Witness::Prepared {
                prior: fixture.floor,
                next
            }
        );
    }
    #[test]
    fn unknown_tables_wrong_key_types_and_protected_floor_updates_are_not_replayable() {
        for mode in 0..3 {
            let dir = tempfile::tempdir().unwrap();
            let source = dir.path().join("source");
            fs::create_dir(&source).unwrap();
            let genesis = empty_genesis();
            GuardFiles::bootstrap(&source, &genesis).unwrap();
            let events = match mode {
                0 => vec![Event::CreateTable {
                    table: "unknown_namespace",
                    key: KeyEncoding::Binary,
                }],
                1 => vec![Event::CreateTable {
                    table: "metadata",
                    key: KeyEncoding::Binary,
                }],
                _ => vec![
                    Event::CreateTable {
                        table: "metadata",
                        key: KeyEncoding::Utf8,
                    },
                    Event::Set {
                        table: "metadata",
                        key_encoding: KeyEncoding::Utf8,
                        key: b"storage",
                        before: None,
                        after: Some(b"forged marker"),
                    },
                ],
            };
            evidence(&source, &genesis, &events);
            let original = snapshot(&source);
            let output = dir.path().join("destination");
            assert!(
                Repository::recover_completed_storage(&source, &output, RecoveryLimits::default())
                    .is_err()
            );
            assert!(!output.exists());
            assert_eq!(snapshot(&source), original);
        }
    }
    #[test]
    fn recovery_limits_refuse_work_before_publication_and_preserve_evidence() {
        let fixture = fixture();
        let original = snapshot(&fixture.source);
        for (mode, limits) in [
            RecoveryLimits {
                max_floors: 1,
                ..RecoveryLimits::default()
            },
            RecoveryLimits {
                max_redo_bytes: 1,
                ..RecoveryLimits::default()
            },
        ]
        .into_iter()
        .enumerate()
        {
            let output = destination(&fixture.source, &format!("limited-{mode}"));
            assert!(
                Repository::recover_completed_storage(&fixture.source, &output, limits).is_err()
            );
            assert!(!output.exists());
        }
        assert_eq!(snapshot(&fixture.source), original);
    }
    #[test]
    fn completed_recovery_refuses_nested_destination_without_source_artifacts() {
        let fixture = fixture();
        let before = snapshot(&fixture.source);
        let target = fixture.source.join("nested-recovery");
        assert!(
            Repository::recover_completed_storage(
                &fixture.source,
                &target,
                RecoveryLimits::default()
            )
            .is_err()
        );
        assert!(!target.exists());
        assert_eq!(snapshot(&fixture.source), before);
    }

    #[test]
    fn expanded_historical_redo_is_refused_at_its_recorded_byte_bound() {
        let fixture = fixture();
        let (files, _) = GuardFiles::load(&fixture.source).unwrap();
        let prior = files.read_floor(fixture.floor.previous.unwrap()).unwrap();
        let report = prior.delta.as_ref().unwrap();
        let path = fixture
            .source
            .join(".gitb-storage/redo")
            .join(format!("{}.delta", report.digest));
        let file = fs::OpenOptions::new().write(true).open(path).unwrap();
        file.set_len(report.bytes + 1).unwrap();
        drop(file);
        let before = snapshot(&fixture.source);
        let target = destination(&fixture.source, "expanded-redo");
        let error = Repository::recover_completed_storage(
            &fixture.source,
            &target,
            RecoveryLimits::default(),
        )
        .err()
        .unwrap();
        assert!(
            error
                .to_string()
                .contains("redo length differs from retained floor")
        );
        assert!(!target.exists());
        assert_eq!(snapshot(&fixture.source), before);
    }

    #[test]
    fn mechanical_reference_table_creation_precedes_marker_but_does_not_enable_native_v6() {
        assert_eq!(
            encoding(crate::schema::REF_EVENTS_NAME).unwrap(),
            KeyEncoding::Binary
        );
        assert!(encoding("ref_events_future").is_err());
        let directory = tempfile::tempdir().unwrap();
        let database = Database::create(directory.path().join("synthetic.redb")).unwrap();
        let tx = database.begin_write().unwrap();
        tx.open_table(META)
            .unwrap()
            .insert(
                "project",
                ProjectId::from_bytes([1; 16]).as_bytes().as_slice(),
            )
            .unwrap();
        tx.open_table(META)
            .unwrap()
            .insert("format", crate::schema::FORMAT_DAG_DRAFT)
            .unwrap();
        tx.open_table(TableDefinition::<&str, &[u8]>::new("branches"))
            .unwrap();
        for name in ["objects", "transactions"] {
            tx.open_table(TableDefinition::<&[u8], &[u8]>::new(name))
                .unwrap();
        }
        assert!(
            apply(
                &tx,
                Event::CreateTable {
                    table: crate::schema::REF_EVENTS_NAME,
                    key: KeyEncoding::Utf8
                }
            )
            .is_err()
        );
        apply(
            &tx,
            Event::CreateTable {
                table: crate::schema::REF_EVENTS_NAME,
                key: KeyEncoding::Binary,
            },
        )
        .unwrap();
        assert_eq!(
            tx.open_table(META)
                .unwrap()
                .get("format")
                .unwrap()
                .unwrap()
                .value(),
            crate::schema::FORMAT_DAG_DRAFT
        );
        let profile = crate::schema::Profile::DagDraft.with_ref_events().unwrap();
        apply(
            &tx,
            Event::Set {
                table: "metadata",
                key_encoding: KeyEncoding::Utf8,
                key: b"format",
                before: Some(crate::schema::FORMAT_DAG_DRAFT),
                after: Some(profile.marker()),
            },
        )
        .unwrap();
        tx.commit().unwrap();
        let read = database.begin_read().unwrap();
        assert_eq!(
            read.open_table(crate::schema::REF_EVENTS)
                .unwrap()
                .len()
                .unwrap(),
            0
        );
        assert!(
            crate::schema::read_profile(&read)
                .unwrap_err()
                .to_string()
                .contains("not operational")
        );
    }
}
