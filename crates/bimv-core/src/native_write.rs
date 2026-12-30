// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Non-bypassable sequential mutation capture for native repository writers.
//!
//! Guarded repositories publish immutable redo and an independent local floor
//! before acknowledging a native commit. Pending or mismatched storage is
//! quarantined; this module never automatically replays a pending mutation.
use crate::{
    Error, Result,
    repository::META,
    shape_cache::{DEFAULT_CAPACITY, HeightCache, HeightStage, ShapeContext},
    storage_delta::{DeltaReport, Encoder, KeyEncoding, MutationLimits},
    storage_floor::{Floor, GuardFiles, TableCount, Witness},
};
use redb::{
    AccessGuard, Database, ReadTransaction, ReadableDatabase, ReadableTable, ReadableTableMetadata,
    Table, TableDefinition, TableHandle, TableStats, WriteTransaction,
};
use std::{
    borrow::Borrow,
    cell::{Cell, RefCell},
    collections::BTreeSet,
    io::{BufWriter, Write},
    ops::RangeBounds,
    sync::{
        Arc, Mutex, TryLockError,
        atomic::{AtomicBool, Ordering},
    },
};

#[cfg(test)]
pub(crate) mod recovery_fault {
    use std::cell::Cell;
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum Boundary {
        Prepared,
        NativeCommitted,
        Completed,
    }
    thread_local! { static ARMED: Cell<Option<Boundary>> = const { Cell::new(None) }; }
    pub(crate) fn arm(boundary: Boundary) {
        ARMED.with(|value| value.set(Some(boundary)));
    }
    pub(crate) fn hit(boundary: Boundary) {
        if ARMED.with(|value| value.get() == Some(boundary)) {
            std::process::exit(87);
        }
    }
}

const MAX_TABLES: usize = 64;
fn native_limits() -> MutationLimits {
    MutationLimits {
        max_records: 50_000_000,
        max_key_bytes: 4096,
        max_value_bytes: 1 << 30,
        max_bytes: 8 << 30,
    }
}
mod sealed {
    pub trait Sealed {}
    impl Sealed for &'static str {}
    impl Sealed for &'static [u8] {}
}
/// Only the two existing authoritative key encodings are writable.
pub(crate) trait NativeKey: redb::Key + sealed::Sealed + 'static {
    const ENCODING: KeyEncoding;
    fn bytes<'a, 'b>(value: &'b Self::SelfType<'a>) -> &'b [u8];
}
impl NativeKey for &'static str {
    const ENCODING: KeyEncoding = KeyEncoding::Utf8;
    fn bytes<'a, 'b>(value: &'b Self::SelfType<'a>) -> &'b [u8] {
        value.as_bytes()
    }
}
impl NativeKey for &'static [u8] {
    const ENCODING: KeyEncoding = KeyEncoding::Binary;
    fn bytes<'a, 'b>(value: &'b Self::SelfType<'a>) -> &'b [u8] {
        value
    }
}
type Tape = BufWriter<tempfile::NamedTempFile>;
struct Recorder {
    encoder: Encoder<Tape>,
}
impl Recorder {
    fn new(limits: MutationLimits) -> Result<Self> {
        let file = tempfile::NamedTempFile::new()?;
        Ok(Self {
            encoder: Encoder::new(BufWriter::new(file), limits)?,
        })
    }
    fn finish(self) -> Result<(Tape, DeltaReport)> {
        let (mut tape, report) = self.encoder.finish()?;
        tape.flush()?;
        Ok((tape, report))
    }
}
#[cfg(test)]
#[derive(Default)]
struct Observation {
    commits: u64,
    last: Option<DeltaReport>,
}
#[cfg(test)]
type Observer = std::sync::Arc<std::sync::Mutex<Observation>>;

struct GuardContext {
    files: GuardFiles,
    floor: Mutex<Floor>,
}
fn uncertain() -> Error {
    Error::StorageUncertain(
        "storage outcome is uncertain; close and inspect retained recovery evidence".into(),
    )
}
fn quarantine(reason: &str) -> Error {
    Error::StorageQuarantined(reason.into())
}

/// A write epoch invalidates process-local read caches around every native
/// commit. Odd generations mean a commit is in progress; the guard always
/// returns the generation to even, including on an uncertain commit result.
struct CacheEpochWrite {
    generation: Arc<Mutex<u64>>,
}
impl CacheEpochWrite {
    fn begin(generation: Arc<Mutex<u64>>) -> Result<Self> {
        let mut current = generation
            .lock()
            .map_err(|_| Error::Storage("repository cache epoch lock poisoned".into()))?;
        if *current & 1 != 0 {
            return Err(Error::Integrity(
                "overlapping repository cache write epochs".into(),
            ));
        }
        *current = current
            .checked_add(1)
            .filter(|_| current.checked_add(2).is_some())
            .ok_or(Error::Limit("repository cache generation"))?;
        drop(current);
        Ok(Self { generation })
    }
}
impl Drop for CacheEpochWrite {
    fn drop(&mut self) {
        if let Ok(mut generation) = self.generation.lock() {
            debug_assert_eq!(*generation & 1, 1, "cache write epoch must be odd");
            if let Some(next) = generation.checked_add(1) {
                *generation = next;
            }
        }
    }
}
fn validate_witness(guard: &GuardContext, expected: &Floor) -> Result<()> {
    let witness = guard
        .files
        .witness()
        .map_err(|error| quarantine(&format!("invalid independent storage witness: {error}")))?;
    match witness {
        Witness::Completed { floor } if floor == *expected => Ok(()),
        _ => Err(quarantine(
            "independent witness is pending or differs from cached floor",
        )),
    }
}
pub(crate) fn read_counts(tx: &ReadTransaction) -> Result<Vec<TableCount>> {
    if tx.list_multimap_tables()?.next().is_some() {
        return Err(quarantine("unsupported multimap inventory"));
    }
    let mut counts = Vec::new();
    for table in tx.list_tables()? {
        if counts.len() == MAX_TABLES {
            return Err(Error::Limit("native table inventory"));
        }
        let name = table.name().to_owned();
        let mut rows = tx.open_untyped_table(table)?.len()?;
        if name == "metadata" && tx.open_table(META)?.get("storage")?.is_some() {
            rows = rows
                .checked_sub(1)
                .ok_or_else(|| quarantine("invalid metadata count"))?;
        }
        counts.push(TableCount { name, rows });
    }
    counts.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(counts)
}
pub(crate) fn write_counts(tx: &WriteTransaction) -> Result<Vec<TableCount>> {
    if tx.list_multimap_tables()?.next().is_some() {
        return Err(quarantine("unsupported multimap inventory"));
    }
    let mut counts = Vec::new();
    for table in tx.list_tables()? {
        if counts.len() == MAX_TABLES {
            return Err(Error::Limit("native table inventory"));
        }
        let name = table.name().to_owned();
        let rows = if name == "metadata" {
            let table = tx.open_table(META)?;
            table
                .len()?
                .checked_sub(u64::from(table.get("storage")?.is_some()))
                .ok_or_else(|| quarantine("invalid metadata count"))?
        } else if matches!(name.as_str(), "branches" | "branch_identities") {
            tx.open_table(TableDefinition::<&str, &[u8]>::new(&name))?
                .len()?
        } else {
            tx.open_table(TableDefinition::<&[u8], &[u8]>::new(&name))?
                .len()?
        };
        counts.push(TableCount { name, rows });
    }
    counts.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(counts)
}
pub(crate) fn read_marker(tx: &ReadTransaction) -> Result<Floor> {
    let meta = tx.open_table(META)?;
    let value = meta
        .get("storage")?
        .ok_or_else(|| quarantine("missing protected storage marker"))?;
    let floor = Floor::decode(value.value())?;
    if meta
        .get("project")?
        .is_none_or(|v| v.value() != floor.project.as_bytes())
        || meta
            .get("format")?
            .is_none_or(|v| v.value() != floor.logical_profile.as_bytes())
    {
        return Err(quarantine("storage marker and project/profile differ"));
    }
    Ok(floor)
}
pub(crate) fn validate_read(tx: &ReadTransaction, expected: &Floor, counts: bool) -> Result<()> {
    if read_marker(tx)? != *expected {
        return Err(quarantine("native snapshot differs from independent floor"));
    }
    if counts && read_counts(tx)? != expected.tables {
        return Err(quarantine(
            "native inventory differs from independent floor",
        ));
    }
    Ok(())
}
fn validate_write(tx: &WriteTransaction, expected: &Floor, initializing: bool) -> Result<()> {
    if initializing && expected.sequence == 0 && tx.list_tables()?.next().is_none() {
        return Ok(());
    }
    let meta = tx.open_table(META)?;
    let value = meta
        .get("storage")?
        .ok_or_else(|| quarantine("missing protected storage marker"))?;
    if Floor::decode(value.value())? != *expected
        || meta
            .get("project")?
            .is_none_or(|v| v.value() != expected.project.as_bytes())
        || meta
            .get("format")?
            .is_none_or(|v| v.value() != expected.logical_profile.as_bytes())
    {
        return Err(quarantine("native writer differs from independent floor"));
    }
    Ok(())
}

/// The database has no production escape to a raw native writer.
pub(crate) struct NativeDatabase {
    database: Arc<Database>,
    limits: MutationLimits,
    guard: Option<Arc<GuardContext>>,
    healthy: Arc<AtomicBool>,
    initializing: Arc<AtomicBool>,
    shape_cache: Arc<HeightCache>,
    cache_scope: Arc<()>,
    write_generation: Arc<Mutex<u64>>,
    read_only: bool,
    #[cfg(test)]
    observer: Observer,
}
impl NativeDatabase {
    fn new(
        database: Database,
        guard: Option<Arc<GuardContext>>,
        read_only: bool,
        initializing: bool,
    ) -> Self {
        let shape_capacity = if guard.is_some() { DEFAULT_CAPACITY } else { 0 };
        Self {
            database: Arc::new(database),
            limits: native_limits(),
            guard,
            healthy: Arc::new(AtomicBool::new(true)),
            initializing: Arc::new(AtomicBool::new(initializing)),
            shape_cache: HeightCache::new(shape_capacity),
            cache_scope: Arc::new(()),
            write_generation: Arc::new(Mutex::new(0)),
            read_only,
            #[cfg(test)]
            observer: Default::default(),
        }
    }
    pub(crate) fn from_guarded(
        database: Database,
        files: GuardFiles,
        witness: Witness,
    ) -> Result<Self> {
        let Witness::Completed { floor } = witness else {
            return Err(quarantine("prepared storage requires explicit recovery"));
        };
        floor.validate()?;
        let tx = database.begin_read()?;
        validate_read(&tx, &floor, true)?;
        drop(tx);
        let result = Self::new(
            database,
            Some(Arc::new(GuardContext {
                files,
                floor: Mutex::new(floor),
            })),
            false,
            false,
        );
        result.check_health()?;
        Ok(result)
    }
    pub(crate) fn initializing(
        database: Database,
        files: GuardFiles,
        genesis: Floor,
    ) -> Result<Self> {
        genesis.validate()?;
        if genesis.sequence != 0
            || genesis.previous.is_some()
            || genesis.delta.is_some()
            || !genesis.tables.is_empty()
        {
            return Err(quarantine("invalid initial storage floor"));
        }
        let initial = database.begin_read()?;
        if initial.list_tables()?.next().is_some()
            || initial.list_multimap_tables()?.next().is_some()
        {
            return Err(quarantine("initializing storage is not empty"));
        }
        drop(initial);
        let result = Self::new(
            database,
            Some(Arc::new(GuardContext {
                files,
                floor: Mutex::new(genesis),
            })),
            false,
            true,
        );
        result.check_health()?;
        Ok(result)
    }
    pub(crate) fn from_legacy(database: Database) -> Self {
        Self::new(database, None, true, false)
    }
    #[cfg(test)]
    pub(crate) fn from_database(database: Database) -> Self {
        Self::from_database_with_limits(database, native_limits())
    }
    #[cfg(test)]
    pub(crate) fn from_database_with_limits(database: Database, limits: MutationLimits) -> Self {
        let mut result = Self::new(database, None, false, false);
        result.limits = limits;
        result
    }
    fn check_atomic(&self) -> Result<()> {
        if !self.healthy.load(Ordering::Acquire) {
            return Err(uncertain());
        }
        Ok(())
    }
    pub(crate) fn check_health(&self) -> Result<()> {
        self.check_atomic()?;
        if let Some(guard) = &self.guard {
            let floor = guard.floor.lock().map_err(|_| uncertain())?;
            self.check_atomic()?;
            if let Err(error) = validate_witness(guard, &floor) {
                self.healthy.store(false, Ordering::Release);
                return Err(error);
            }
        }
        Ok(())
    }
    /// Deliberate corruption injection for fixtures; never available to production callers.
    #[cfg(test)]
    pub(crate) fn raw_write_for_test(&self) -> Result<WriteTransaction> {
        Ok(self.database.begin_write()?)
    }
    #[cfg(test)]
    pub(crate) fn force_uncertain_for_test(&self) {
        self.healthy.store(false, Ordering::Release);
    }
    pub(crate) fn begin_read(&self) -> Result<ReadTransaction> {
        self.begin_read_with_floor_wait(true)
    }
    pub(crate) fn try_begin_read(&self) -> Result<ReadTransaction> {
        self.begin_read_with_floor_wait(false)
    }
    fn begin_read_with_floor_wait(&self, wait: bool) -> Result<ReadTransaction> {
        self.check_atomic()?;
        if let Some(guard) = &self.guard {
            let floor = if wait {
                guard.floor.lock().map_err(|_| uncertain())?
            } else {
                guard.floor.try_lock().map_err(|error| match error {
                    TryLockError::WouldBlock => Error::StorageBusy("repository storage floor"),
                    TryLockError::Poisoned(_) => uncertain(),
                })?
            };
            self.check_atomic()?;
            validate_witness(guard, &floor)
                .inspect_err(|_| self.healthy.store(false, Ordering::Release))?;
            let tx = self.database.begin_read()?;
            if let Err(error) = validate_read(&tx, &floor, false) {
                self.healthy.store(false, Ordering::Release);
                return Err(error);
            }
            Ok(tx)
        } else {
            Ok(self.database.begin_read()?)
        }
    }
    pub(crate) fn require_write_access(&self) -> Result<()> {
        self.check_atomic()?;
        if self.read_only {
            return Err(Error::LegacyStorageReadOnly);
        }
        Ok(())
    }
    pub(crate) fn begin_write(&self) -> Result<NativeWrite> {
        self.require_write_access()?;
        let raw = self.database.begin_write()?;
        let prior = if let Some(guard) = &self.guard {
            let floor = guard.floor.lock().map_err(|_| uncertain())?;
            self.check_atomic()?;
            validate_witness(guard, &floor)
                .inspect_err(|_| self.healthy.store(false, Ordering::Release))?;
            validate_write(&raw, &floor, self.initializing.load(Ordering::Acquire))
                .inspect_err(|_| self.healthy.store(false, Ordering::Release))?;
            Some(floor.clone())
        } else {
            None
        };
        let mut write = NativeWrite::recording(
            raw,
            self.limits,
            self.database.clone(),
            Arc::clone(&self.shape_cache),
            Arc::clone(&self.write_generation),
        )?;
        write.guard = self.guard.clone();
        write.prior = prior;
        write.healthy = self.healthy.clone();
        write.initializing = self.initializing.clone();
        #[cfg(test)]
        {
            write.observer = Some(self.observer.clone());
        }
        Ok(write)
    }
    pub(crate) fn cache_epoch(&self) -> Option<(Arc<()>, u64)> {
        let generation = *self.write_generation.lock().ok()?;
        (generation & 1 == 0).then(|| (Arc::clone(&self.cache_scope), generation))
    }
    #[cfg(test)]
    pub(crate) fn capture_count(&self) -> u64 {
        self.observer.lock().expect("capture observer").commits
    }
    #[cfg(test)]
    pub(crate) fn last_capture(&self) -> Option<DeltaReport> {
        self.observer.lock().expect("capture observer").last.clone()
    }
}

/// Owns both the native transaction and every sequential mutation event.
/// Dropping aborts. A capture or mutation error poisons this transaction even
/// if a caller subsequently ignores that error and asks to commit.
pub(crate) struct NativeWrite {
    transaction: Option<WriteTransaction>,
    recorder: RefCell<Recorder>,
    names: RefCell<BTreeSet<String>>,
    poisoned: Cell<bool>,
    database: Arc<Database>,
    guard: Option<Arc<GuardContext>>,
    prior: Option<Floor>,
    healthy: Arc<AtomicBool>,
    initializing: Arc<AtomicBool>,
    shape_cache: Arc<HeightCache>,
    write_generation: Arc<Mutex<u64>>,
    shape_stage: RefCell<HeightStage>,
    #[cfg(test)]
    observer: Option<Observer>,
}
impl NativeWrite {
    fn recording(
        transaction: WriteTransaction,
        limits: MutationLimits,
        database: Arc<Database>,
        shape_cache: Arc<HeightCache>,
        write_generation: Arc<Mutex<u64>>,
    ) -> Result<Self> {
        let mut names = BTreeSet::new();
        for table in transaction.list_tables()? {
            if names.len() == MAX_TABLES {
                return Err(Error::Limit("native table inventory"));
            }
            names.insert(table.name().to_owned());
        }
        Ok(Self {
            transaction: Some(transaction),
            recorder: RefCell::new(Recorder::new(limits)?),
            names: RefCell::new(names),
            poisoned: Cell::new(false),
            database,
            guard: None,
            prior: None,
            healthy: Arc::new(AtomicBool::new(true)),
            initializing: Arc::new(AtomicBool::new(false)),
            shape_stage: RefCell::new(HeightStage::new(Arc::clone(&shape_cache), DEFAULT_CAPACITY)),
            shape_cache,
            write_generation,
            #[cfg(test)]
            observer: None,
        })
    }
    /// Private transaction-associated shape observations. No borrow or lock
    /// survives an individual lookup/remember call into native object I/O.
    pub(crate) fn shape_context(&self) -> ShapeContext<'_> {
        ShapeContext::new(&self.shape_stage)
    }
    fn raw(&self) -> &WriteTransaction {
        self.transaction.as_ref().expect("live native transaction")
    }
    pub(crate) fn set_durability(&mut self, durability: redb::Durability) -> Result<()> {
        self.transaction
            .as_mut()
            .expect("live native transaction")
            .set_durability(durability)
            .inspect_err(|_| self.poisoned.set(true))?;
        Ok(())
    }
    pub(crate) fn set_two_phase_commit(&mut self, enabled: bool) {
        self.transaction
            .as_mut()
            .expect("live native transaction")
            .set_two_phase_commit(enabled);
    }
    pub(crate) fn list_tables(
        &self,
    ) -> redb::Result<impl Iterator<Item = redb::UntypedTableHandle> + '_> {
        self.raw().list_tables()
    }
    pub(crate) fn list_multimap_tables(
        &self,
    ) -> redb::Result<impl Iterator<Item = redb::UntypedMultimapTableHandle> + '_> {
        self.raw().list_multimap_tables()
    }
    pub(crate) fn open_table<K: NativeKey>(
        &self,
        definition: TableDefinition<K, &'static [u8]>,
    ) -> Result<LoggedTable<'_, K>> {
        if self.poisoned.get() {
            return Err(Error::Storage("native mutation capture is poisoned".into()));
        }
        if definition.name().len() > 128 {
            self.poisoned.set(true);
            return Err(Error::Limit("native table name bytes"));
        }
        let name = definition.name().to_owned();
        if !self.names.borrow().contains(&name) {
            if self.names.borrow().len() == MAX_TABLES {
                self.poisoned.set(true);
                return Err(Error::Limit("native table inventory"));
            }
            if let Err(error) = self
                .recorder
                .borrow_mut()
                .encoder
                .append_create(&name, K::ENCODING)
            {
                self.poisoned.set(true);
                return Err(error);
            }
            self.names.borrow_mut().insert(name.clone());
        }
        let table = self
            .raw()
            .open_table(definition)
            .inspect_err(|_| self.poisoned.set(true))?;
        Ok(LoggedTable {
            table,
            name,
            recorder: &self.recorder,
            poisoned: &self.poisoned,
        })
    }
    /// Deliberately unrecorded corruption hook for malformed-schema tests only.
    #[cfg(test)]
    pub(crate) fn delete_table(&self, definition: impl TableHandle) -> Result<bool> {
        Ok(self.raw().delete_table(definition)?)
    }
    pub(crate) fn commit(mut self) -> Result<()> {
        if self.poisoned.get() {
            return Err(Error::Storage("native mutation capture is poisoned".into()));
        }
        if !self.healthy.load(Ordering::Acquire) {
            return Err(uncertain());
        }
        // Extract optional advisory state before partially moving the recorder.
        // A contradictory trusted fact is an internal integrity failure; ordinary
        // reservation/lock-poison fallback must remain a successful cold path.
        let shape_stage = self.shape_stage.into_inner();
        if !shape_stage.consistent() {
            return Err(Error::Integrity(
                "contradictory private tree shape facts".into(),
            ));
        }
        let shape_cache = Arc::clone(&self.shape_cache);
        let shape_snapshot = shape_stage.into_snapshot();
        let (tape, report) = self.recorder.into_inner().finish()?;
        let mut raw = self.transaction.take().expect("live native transaction");
        let _cache_epoch = CacheEpochWrite::begin(Arc::clone(&self.write_generation))?;
        if let Some(guard) = &self.guard {
            let mut current = guard.floor.lock().map_err(|_| uncertain())?;
            if !self.healthy.load(Ordering::Acquire) {
                return Err(uncertain());
            }
            let prior = self
                .prior
                .as_ref()
                .ok_or_else(|| quarantine("missing writer storage floor"))?;
            if *current != *prior {
                return Err(quarantine("writer storage floor changed"));
            }
            validate_witness(guard, &current)
                .inspect_err(|_| self.healthy.store(false, Ordering::Release))?;
            let logical_profile = {
                let meta = raw.open_table(META)?;
                if meta
                    .get("project")?
                    .is_none_or(|v| v.value() != prior.project.as_bytes())
                {
                    return Err(quarantine("writer project changed"));
                }
                if !self.initializing.load(Ordering::Acquire) {
                    let marker = meta
                        .get("storage")?
                        .ok_or_else(|| quarantine("missing writer marker"))?;
                    if Floor::decode(marker.value())? != *prior {
                        return Err(quarantine("writer marker changed"));
                    }
                }
                let profile = meta
                    .get("format")?
                    .ok_or_else(|| quarantine("missing writer profile"))?;
                std::str::from_utf8(profile.value())
                    .map_err(|_| quarantine("invalid writer profile"))?
                    .to_owned()
            };
            let next = Floor {
                version: 1,
                project: prior.project,
                replica: prior.replica,
                sequence: prior
                    .sequence
                    .checked_add(1)
                    .ok_or(Error::Limit("storage floor sequence"))?,
                previous: Some(prior.id()?),
                delta: Some(report.clone()),
                logical_profile,
                tables: write_counts(&raw)?,
            };
            next.validate()?;
            raw.open_table(META)?
                .insert("storage", next.canonical_bytes()?.as_slice())?;
            raw.set_durability(redb::Durability::Immediate)?;
            raw.set_two_phase_commit(true);
            if let Err(error) =
                guard
                    .files
                    .publish_prepared(prior, &next, tape.get_ref().path(), &report)
            {
                self.healthy.store(false, Ordering::Release);
                return Err(Error::StorageUncertain(format!(
                    "storage preparation uncertain: {error}"
                )));
            }
            #[cfg(test)]
            recovery_fault::hit(recovery_fault::Boundary::Prepared);
            if let Err(error) = raw.commit() {
                self.healthy.store(false, Ordering::Release);
                return Err(Error::StorageUncertain(format!(
                    "native commit uncertain: {error}"
                )));
            }
            #[cfg(test)]
            recovery_fault::hit(recovery_fault::Boundary::NativeCommitted);
            let finalized: Result<()> = (|| {
                let tx = self.database.begin_read()?;
                validate_read(&tx, &next, true)?;
                guard.files.publish_completed(&next)?;
                #[cfg(test)]
                recovery_fault::hit(recovery_fault::Boundary::Completed);
                Ok(())
            })();
            if let Err(error) = finalized {
                self.healthy.store(false, Ordering::Release);
                return Err(Error::StorageUncertain(format!(
                    "storage completion uncertain: {error}"
                )));
            }
            *current = next;
            self.initializing.store(false, Ordering::Release);
        } else {
            raw.commit()?;
        }
        // The guarded floor lock above is released before advisory publication.
        // Unguarded fixtures never publish facts. Any earlier error/drop aborts
        // this stage, including physically committed but uncertain outcomes.
        if self.guard.is_some() && self.healthy.load(Ordering::Acquire) {
            shape_cache.publish(shape_snapshot);
        }
        #[cfg(test)]
        if let Some(observer) = self.observer {
            let mut observation = observer.lock().expect("capture observer");
            observation.commits += 1;
            observation.last = Some(report);
        }
        #[cfg(not(test))]
        let _ = report;
        drop(tape);
        Ok(())
    }
}

pub(crate) struct LoggedTable<'a, K: NativeKey> {
    table: Table<'a, K, &'static [u8]>,
    name: String,
    recorder: &'a RefCell<Recorder>,
    poisoned: &'a Cell<bool>,
}
impl<K: NativeKey> LoggedTable<'_, K> {
    pub(crate) fn insert<'k>(
        &mut self,
        key: impl Borrow<K::SelfType<'k>>,
        value: &[u8],
    ) -> Result<Option<AccessGuard<'_, &'static [u8]>>> {
        if self.poisoned.get() {
            return Err(Error::Storage("native mutation capture is poisoned".into()));
        }
        // Resolve caller-controlled Borrow exactly once. Capture and mutation
        // must use the identical key even for a stateful safe implementation.
        let key = key.borrow();
        if self.name == "metadata" && K::bytes(key) == b"storage" {
            self.poisoned.set(true);
            return Err(Error::Invalid(
                "storage marker is private native bookkeeping".into(),
            ));
        }
        let equal = {
            let old = self
                .table
                .get(key)
                .inspect_err(|_| self.poisoned.set(true))?;
            if old.as_ref().is_some_and(|old| old.value() == value) {
                true
            } else {
                self.recorder
                    .borrow_mut()
                    .encoder
                    .append_set(
                        &self.name,
                        K::ENCODING,
                        K::bytes(key),
                        old.as_ref().map(|old| old.value()),
                        Some(value),
                    )
                    .inspect_err(|_| self.poisoned.set(true))?;
                false
            }
        };
        if equal {
            return Ok(self
                .table
                .get(key)
                .inspect_err(|_| self.poisoned.set(true))?);
        }
        Ok(self
            .table
            .insert(key, value)
            .inspect_err(|_| self.poisoned.set(true))?)
    }
    pub(crate) fn remove<'k>(
        &mut self,
        key: impl Borrow<K::SelfType<'k>>,
    ) -> Result<Option<AccessGuard<'_, &'static [u8]>>> {
        if self.poisoned.get() {
            return Err(Error::Storage("native mutation capture is poisoned".into()));
        }
        let key = key.borrow();
        if self.name == "metadata" && K::bytes(key) == b"storage" {
            self.poisoned.set(true);
            return Err(Error::Invalid(
                "storage marker is private native bookkeeping".into(),
            ));
        }
        {
            let old = self
                .table
                .get(key)
                .inspect_err(|_| self.poisoned.set(true))?;
            let Some(old) = old else {
                return Ok(None);
            };
            self.recorder
                .borrow_mut()
                .encoder
                .append_set(
                    &self.name,
                    K::ENCODING,
                    K::bytes(key),
                    Some(old.value()),
                    None,
                )
                .inspect_err(|_| self.poisoned.set(true))?;
        }
        Ok(self
            .table
            .remove(key)
            .inspect_err(|_| self.poisoned.set(true))?)
    }
}
impl<K: NativeKey> ReadableTableMetadata for LoggedTable<'_, K> {
    fn stats(&self) -> redb::Result<TableStats> {
        self.table.stats()
    }
    fn len(&self) -> redb::Result<u64> {
        self.table.len()
    }
}
impl<K: NativeKey> ReadableTable<K, &'static [u8]> for LoggedTable<'_, K> {
    fn get<'a>(
        &self,
        key: impl Borrow<K::SelfType<'a>>,
    ) -> redb::Result<Option<AccessGuard<'_, &'static [u8]>>> {
        self.table.get(key)
    }
    fn range<'a, KR>(
        &self,
        range: impl RangeBounds<KR> + 'a,
    ) -> redb::Result<redb::Range<'_, K, &'static [u8]>>
    where
        KR: Borrow<K::SelfType<'a>> + 'a,
    {
        self.table.range(range)
    }
    fn first(&self) -> redb::Result<Option<(AccessGuard<'_, K>, AccessGuard<'_, &'static [u8]>)>> {
        self.table.first()
    }
    fn last(&self) -> redb::Result<Option<(AccessGuard<'_, K>, AccessGuard<'_, &'static [u8]>)>> {
        self.table.last()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage_delta::{Event, decode};
    use std::io::Seek;
    const TEXT: TableDefinition<&str, &[u8]> = TableDefinition::new("text");
    const BINARY: TableDefinition<&[u8], &[u8]> = TableDefinition::new("binary");
    fn database() -> (tempfile::TempDir, NativeDatabase) {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::create(dir.path().join("database")).unwrap();
        (dir, NativeDatabase::from_database(db))
    }
    fn captured(write: NativeWrite) -> (DeltaReport, Vec<String>) {
        let (mut tape, report) = write.recorder.into_inner().finish().unwrap();
        // This helper inspects an aborted, private capture, not an acknowledged
        // transaction or a persisted recovery source.
        drop(write.transaction);
        tape.get_mut().as_file_mut().rewind().unwrap();
        let mut trace = Vec::new();
        let decoded = decode(tape.get_mut().as_file_mut(), native_limits(), |event| {
            trace.push(match event {
                Event::CreateTable { table, key } => format!("create:{table}:{key:?}"),
                Event::Set {
                    table,
                    key_encoding,
                    key,
                    before,
                    after,
                } => format!("set:{table}:{key_encoding:?}:{key:?}:{before:?}:{after:?}"),
            });
            Ok(())
        })
        .unwrap();
        assert_eq!(decoded, report);
        (report, trace)
    }
    struct SwitchingKey {
        first: &'static str,
        later: &'static str,
        calls: std::rc::Rc<Cell<usize>>,
    }
    impl Borrow<&'static str> for SwitchingKey {
        fn borrow(&self) -> &&'static str {
            let calls = self.calls.get();
            self.calls.set(calls + 1);
            if calls == 0 { &self.first } else { &self.later }
        }
    }
    #[test]
    fn stateful_borrow_cannot_change_the_captured_or_applied_key() {
        let (_dir, db) = database();
        let write = db.begin_write().unwrap();
        {
            let mut table = write.open_table(TEXT).unwrap();
            let key = |calls: &std::rc::Rc<Cell<usize>>| SwitchingKey {
                first: "first",
                later: "second",
                calls: calls.clone(),
            };
            let calls = std::rc::Rc::new(Cell::new(0));
            table.insert(key(&calls), b"value").unwrap();
            assert_eq!(calls.get(), 1);
            assert_eq!(table.get("first").unwrap().unwrap().value(), b"value");
            assert!(table.get("second").unwrap().is_none());
            table.insert("second", b"untouched").unwrap();
            calls.set(0);
            assert_eq!(
                table
                    .insert(key(&calls), b"value")
                    .unwrap()
                    .unwrap()
                    .value(),
                b"value"
            );
            assert_eq!(calls.get(), 1);
            calls.set(0);
            assert_eq!(
                table.remove(key(&calls)).unwrap().unwrap().value(),
                b"value"
            );
            assert_eq!(calls.get(), 1);
            assert!(table.get("first").unwrap().is_none());
            assert_eq!(table.get("second").unwrap().unwrap().value(), b"untouched");
        }
        let (report, trace) = captured(write);
        assert_eq!((report.creates, report.sets), (1, 3));
        assert!(trace[1].starts_with("set:text:Utf8:[102, 105, 114, 115, 116]:None:"));
        assert!(trace[3].starts_with("set:text:Utf8:[102, 105, 114, 115, 116]:Some("));
        assert!(trace[3].ends_with(":None"));
    }
    #[test]
    fn captures_exact_sequential_preimages_and_preserves_empty_vs_absent() {
        let (_dir, db) = database();
        let write = db.begin_write().unwrap();
        {
            let mut table = write.open_table(TEXT).unwrap();
            assert!(table.insert("key", b"").unwrap().is_none());
            assert_eq!(table.insert("key", b"").unwrap().unwrap().value(), b"");
            assert_eq!(table.insert("key", b"value").unwrap().unwrap().value(), b"");
            assert_eq!(table.remove("key").unwrap().unwrap().value(), b"value");
            assert!(table.remove("key").unwrap().is_none());
        }
        write.open_table(TEXT).unwrap();
        write
            .open_table(BINARY)
            .unwrap()
            .insert([0_u8, 255].as_slice(), b"binary")
            .unwrap();
        let (report, trace) = captured(write);
        assert_eq!((report.records, report.creates, report.sets), (6, 2, 4));
        assert_eq!(trace[0], "create:text:Utf8");
        assert_eq!(trace[1], "set:text:Utf8:[107, 101, 121]:None:Some([])");
        assert_eq!(
            trace[2],
            "set:text:Utf8:[107, 101, 121]:Some([]):Some([118, 97, 108, 117, 101])"
        );
        assert_eq!(
            trace[3],
            "set:text:Utf8:[107, 101, 121]:Some([118, 97, 108, 117, 101]):None"
        );
        assert_eq!(trace[4], "create:binary:Binary");
        assert!(trace[5].starts_with("set:binary:Binary:[0, 255]:None:"));
        assert_eq!(db.capture_count(), 0);
        assert!(db.begin_read().unwrap().open_table(TEXT).is_err());
    }
    #[test]
    fn records_creation_only_once_and_publishes_observation_after_commit() {
        let (_dir, db) = database();
        let mut write = db.begin_write().unwrap();
        write.set_durability(redb::Durability::Immediate).unwrap();
        write.set_two_phase_commit(true);
        write
            .open_table(TEXT)
            .unwrap()
            .insert("key", b"value")
            .unwrap();
        assert_eq!(db.capture_count(), 0);
        write.commit().unwrap();
        assert_eq!(db.capture_count(), 1);
        assert_eq!(db.last_capture().unwrap().creates, 1);
        let write = db.begin_write().unwrap();
        write
            .open_table(TEXT)
            .unwrap()
            .insert("key", b"next")
            .unwrap();
        let (report, trace) = captured(write);
        assert_eq!((report.creates, report.sets), (0, 1));
        assert!(trace[0].contains("Some([118, 97, 108, 117, 101]):Some([110, 101, 120, 116])"));
        assert_eq!(db.capture_count(), 1);
        assert_eq!(
            db.begin_read()
                .unwrap()
                .open_table(TEXT)
                .unwrap()
                .get("key")
                .unwrap()
                .unwrap()
                .value(),
            b"value"
        );
    }
    #[test]
    fn ignored_key_value_count_and_total_capture_failures_poison_native_commit() {
        for mode in 0..4 {
            let dir = tempfile::tempdir().unwrap();
            let raw = Database::create(dir.path().join("database")).unwrap();
            let mut limits = native_limits();
            match mode {
                0 => limits.max_key_bytes = 1,
                1 => limits.max_value_bytes = 1,
                2 => limits.max_records = 1,
                _ => limits.max_bytes = 110,
            }
            let db = NativeDatabase::from_database_with_limits(raw, limits);
            let write = db.begin_write().unwrap();
            let result = match write.open_table(TEXT) {
                Ok(mut table) => table.insert("longkey", b"longvalue").map(|_| ()),
                Err(error) => Err(error),
            };
            assert!(result.is_err());
            assert!(write.commit().is_err());
            assert_eq!(db.capture_count(), 0);
            assert!(db.begin_read().unwrap().open_table(TEXT).is_err());
        }
    }
    #[test]
    fn failed_native_open_after_create_event_cannot_be_committed() {
        let dir = tempfile::tempdir().unwrap();
        let raw = Database::create(dir.path().join("database")).unwrap();
        let multi: redb::MultimapTableDefinition<&str, &[u8]> =
            redb::MultimapTableDefinition::new("text");
        let tx = raw.begin_write().unwrap();
        tx.open_multimap_table(multi)
            .unwrap()
            .insert("original", b"row".as_slice())
            .unwrap();
        tx.commit().unwrap();
        let db = NativeDatabase::from_database(raw);
        let write = db.begin_write().unwrap();
        assert!(write.open_table(TEXT).is_err());
        assert!(write.commit().is_err());
        assert_eq!(db.capture_count(), 0);
        assert_eq!(
            db.begin_read()
                .unwrap()
                .open_multimap_table(multi)
                .unwrap()
                .len()
                .unwrap(),
            1
        );
    }
    #[test]
    fn table_inventory_limit_rejects_and_aborts_all_prior_staged_creations() {
        let (_dir, db) = database();
        let write = db.begin_write().unwrap();
        for index in 0..MAX_TABLES {
            let name = format!("t{index}");
            write
                .open_table(TableDefinition::<&str, &[u8]>::new(&name))
                .unwrap();
        }
        assert!(write.open_table(TEXT).is_err());
        assert!(write.commit().is_err());
        assert_eq!(db.begin_read().unwrap().list_tables().unwrap().count(), 0);
    }
    #[test]
    fn full_native_inventory_is_bounded_before_new_capture() {
        let dir = tempfile::tempdir().unwrap();
        let raw = Database::create(dir.path().join("database")).unwrap();
        let tx = raw.begin_write().unwrap();
        for index in 0..=MAX_TABLES {
            let name = format!("t{index}");
            tx.open_table(TableDefinition::<&str, &[u8]>::new(&name))
                .unwrap();
        }
        tx.commit().unwrap();
        let db = NativeDatabase::from_database(raw);
        assert!(matches!(db.begin_write(), Err(Error::Limit(_))));
        assert_eq!(db.capture_count(), 0);
        assert_eq!(
            db.begin_read().unwrap().list_tables().unwrap().count(),
            MAX_TABLES + 1
        );
    }
}

#[cfg(test)]
mod persistence_tests {
    use super::*;
    use redb::{StorageBackend, backends::InMemoryBackend};
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    #[derive(Debug)]
    struct FailingSync {
        inner: InMemoryBackend,
        fail: Arc<AtomicBool>,
    }
    impl StorageBackend for FailingSync {
        fn len(&self) -> std::io::Result<u64> {
            self.inner.len()
        }
        fn read(&self, offset: u64, out: &mut [u8]) -> std::io::Result<()> {
            self.inner.read(offset, out)
        }
        fn set_len(&self, len: u64) -> std::io::Result<()> {
            self.inner.set_len(len)
        }
        fn write(&self, offset: u64, bytes: &[u8]) -> std::io::Result<()> {
            self.inner.write(offset, bytes)
        }
        fn sync_data(&self) -> std::io::Result<()> {
            if self.fail.load(Ordering::SeqCst) {
                return Err(std::io::Error::other("injected native sync failure"));
            }
            self.inner.sync_data()
        }
    }
    #[test]
    fn native_commit_failure_does_not_publish_completed_capture() {
        let fail = Arc::new(AtomicBool::new(false));
        let raw = Database::builder()
            .create_with_backend(FailingSync {
                inner: InMemoryBackend::new(),
                fail: fail.clone(),
            })
            .unwrap();
        let db = NativeDatabase::from_database(raw);
        let mut write = db.begin_write().unwrap();
        write.set_durability(redb::Durability::Immediate).unwrap();
        write
            .open_table(TableDefinition::<&str, &[u8]>::new("data"))
            .unwrap()
            .insert("key", b"value")
            .unwrap();
        fail.store(true, Ordering::SeqCst);
        let result = write.commit();
        fail.store(false, Ordering::SeqCst);
        assert!(result.is_err());
        assert_eq!(db.capture_count(), 0);
        assert!(db.last_capture().is_none());
    }
    #[test]
    fn guarded_native_failure_retains_prepared_evidence_and_poison_all_access() {
        let dir = tempfile::tempdir().unwrap();
        let fail = Arc::new(AtomicBool::new(false));
        let raw = Database::builder()
            .create_with_backend(FailingSync {
                inner: InMemoryBackend::new(),
                fail: fail.clone(),
            })
            .unwrap();
        let db = super::guarded_tests::initialize(raw, dir.path());
        let mut bytes = crate::codec::header(crate::codec::BLOB);
        bytes.extend_from_slice(b"guarded persistence failure");
        let id = crate::ContentId::hash(&bytes);
        let tx = db.begin_write().unwrap();
        tx.open_table(crate::repository::OBJECTS)
            .unwrap()
            .insert(id.as_bytes().as_slice(), &bytes)
            .unwrap();
        let (shape_id, _) = super::guarded_tests::stage_leaf(&tx, 73);
        assert_eq!(db.shape_cache.lookup(shape_id), None);
        fail.store(true, Ordering::SeqCst);
        let result = tx.commit();
        fail.store(false, Ordering::SeqCst);
        assert!(matches!(result, Err(Error::StorageUncertain(_))));
        assert_eq!(
            db.shape_cache.lookup(shape_id),
            None,
            "uncertain native commit must not publish its stage"
        );
        assert_eq!(db.capture_count(), 1);
        assert!(matches!(db.check_health(), Err(Error::StorageUncertain(_))));
        assert!(matches!(db.begin_read(), Err(Error::StorageUncertain(_))));
        assert!(matches!(db.begin_write(), Err(Error::StorageUncertain(_))));
        let (_, witness) = GuardFiles::load(dir.path()).unwrap();
        assert!(
            matches!(witness,Witness::Prepared{prior,next} if prior.sequence==1 && next.sequence==2)
        );
    }
    #[test]
    fn oversized_table_name_poison_cannot_publish_a_schema_change() {
        let dir = tempfile::tempdir().unwrap();
        let db =
            NativeDatabase::from_database(Database::create(dir.path().join("database")).unwrap());
        let write = db.begin_write().unwrap();
        let name = "x".repeat(129);
        assert!(
            write
                .open_table(TableDefinition::<&str, &[u8]>::new(&name))
                .is_err()
        );
        assert!(write.commit().is_err());
        assert_eq!(db.capture_count(), 0);
        assert_eq!(db.begin_read().unwrap().list_tables().unwrap().count(), 0);
    }
}

#[cfg(test)]
mod guarded_tests {
    use super::*;
    use crate::{
        NodeId, ProjectId,
        repository::{FORMAT, OBJECTS, REFS, TRANSACTIONS},
    };
    fn genesis() -> Floor {
        Floor {
            version: 1,
            project: ProjectId::from_bytes([1; 16]),
            replica: NodeId::from_bytes([2; 16]),
            sequence: 0,
            previous: None,
            delta: None,
            logical_profile: std::str::from_utf8(FORMAT).unwrap().into(),
            tables: Vec::new(),
        }
    }
    pub(super) fn initialize(raw: Database, path: &std::path::Path) -> NativeDatabase {
        let first = genesis();
        let files = GuardFiles::bootstrap(path, &first).unwrap();
        let db = NativeDatabase::initializing(raw, files, first).unwrap();
        let mut tx = db.begin_write().unwrap();
        tx.set_durability(redb::Durability::Immediate).unwrap();
        tx.open_table(META)
            .unwrap()
            .insert("format", FORMAT)
            .unwrap();
        tx.open_table(META)
            .unwrap()
            .insert("project", ProjectId::from_bytes([1; 16]).as_bytes())
            .unwrap();
        tx.open_table(OBJECTS).unwrap();
        tx.open_table(TRANSACTIONS).unwrap();
        tx.open_table(REFS).unwrap().insert("main", b"").unwrap();
        tx.commit().unwrap();
        db
    }
    fn fixture() -> (tempfile::TempDir, NativeDatabase) {
        let dir = tempfile::tempdir().unwrap();
        let db = initialize(
            Database::create(dir.path().join("database")).unwrap(),
            dir.path(),
        );
        (dir, db)
    }
    fn reopen(path: &std::path::Path) -> Result<NativeDatabase> {
        let (files, witness) = GuardFiles::load(path)?;
        NativeDatabase::from_guarded(Database::open(path.join("database"))?, files, witness)
    }
    fn put_blob(db: &NativeDatabase) -> Result<()> {
        let mut bytes = crate::codec::header(crate::codec::BLOB);
        bytes.extend_from_slice(b"retained value");
        let id = crate::ContentId::hash(&bytes);
        let tx = db.begin_write()?;
        tx.open_table(OBJECTS)?
            .insert(id.as_bytes().as_slice(), &bytes)?;
        tx.commit()
    }
    #[test]
    fn try_begin_read_reports_floor_contention_then_observes_verified_storage() {
        let (_directory, db) = fixture();
        let floor = db.guard.as_ref().unwrap().floor.lock().unwrap();
        assert!(matches!(db.try_begin_read(), Err(Error::StorageBusy(_))));
        drop(floor);
        let read = db.try_begin_read().unwrap();
        assert!(
            read.open_table(REFS)
                .unwrap()
                .get("main")
                .unwrap()
                .is_some()
        );
        db.force_uncertain_for_test();
        assert!(matches!(
            db.try_begin_read(),
            Err(Error::StorageUncertain(_))
        ));
    }

    #[test]
    fn received_page_reports_contention_without_advancing_its_cursor() {
        let directory = tempfile::tempdir().unwrap();
        let repo = crate::Repository::create(
            directory.path().join("repo"),
            crate::ProjectId::from_bytes([82; 16]),
        )
        .unwrap();
        for name in ["received/a", "received/b"] {
            repo.create_branch(name, None).unwrap();
        }
        let first = repo.try_received_branch_page(None, 1).unwrap();
        let cursor = first.next_after.as_deref();
        assert_eq!(cursor, Some("received/a"));

        let floor = repo.db.guard.as_ref().unwrap().floor.lock().unwrap();
        assert!(matches!(
            repo.try_received_branch_page(cursor, 1),
            Err(Error::StorageBusy("repository storage floor"))
        ));
        drop(floor);

        let next = repo.try_received_branch_page(cursor, 1).unwrap();
        assert_eq!(next.branches.len(), 1);
        assert_eq!(next.branches[0].name, "received/b");
        assert_eq!(next.next_after, None);
    }

    #[test]
    fn first_initialization_and_later_write_publish_complete_floors_and_redo() {
        let (dir, db) = fixture();
        assert_eq!(db.capture_count(), 1);
        let report = db.last_capture().unwrap();
        assert_eq!((report.creates, report.sets, report.records), (4, 3, 7));
        let (files, witness) = GuardFiles::load(dir.path()).unwrap();
        let Witness::Completed { floor: first } = witness else {
            panic!("completed initialization")
        };
        assert_eq!(first.sequence, 1);
        assert_eq!(first.delta.as_ref(), Some(&report));
        assert_eq!(read_marker(&db.begin_read().unwrap()).unwrap(), first);
        let decoded = crate::storage_delta::decode(
            files.read_redo(report.digest).unwrap(),
            native_limits(),
            |_| Ok(()),
        )
        .unwrap();
        assert_eq!(decoded, report);
        put_blob(&db).unwrap();
        let (_, witness) = GuardFiles::load(dir.path()).unwrap();
        let Witness::Completed { floor: next } = witness else {
            panic!("completed model write")
        };
        assert_eq!(next.sequence, 2);
        assert_eq!(next.previous, Some(first.id().unwrap()));
        assert_eq!(db.capture_count(), 2);
        assert!(files.read_floor(first.id().unwrap()).is_ok());
        drop(db);
        reopen(dir.path()).unwrap().check_health().unwrap();
    }
    pub(super) fn stage_leaf(
        tx: &NativeWrite,
        marker: u8,
    ) -> (crate::ContentId, crate::tree::ExactHeight) {
        let node = crate::tree::Node {
            key: crate::ElementId::from_bytes([marker; 16]),
            value: crate::ContentId::hash(&[marker]),
            left: None,
            right: None,
        };
        let bytes = node.encode();
        let id = crate::ContentId::hash(&bytes);
        tx.open_table(OBJECTS)
            .unwrap()
            .insert(id.as_bytes().as_slice(), bytes.as_slice())
            .unwrap();
        let height = crate::tree::ExactHeight::leaf();
        tx.shape_stage.borrow_mut().observe(id, height);
        (id, height)
    }
    #[test]
    fn shape_facts_publish_only_after_completed_and_aborted_stage_stays_private() {
        let (dir, db) = fixture();
        let tx = db.begin_write().unwrap();
        let (id, height) = stage_leaf(&tx, 71);
        assert_eq!(tx.shape_stage.borrow().lookup(id), Some(height));
        assert_eq!(db.shape_cache.lookup(id), None);
        drop(tx);
        assert_eq!(db.shape_cache.lookup(id), None);
        assert!(
            db.begin_read()
                .unwrap()
                .open_table(OBJECTS)
                .unwrap()
                .get(id.as_bytes().as_slice())
                .unwrap()
                .is_none()
        );

        let tx = db.begin_write().unwrap();
        assert_eq!(stage_leaf(&tx, 71), (id, height));
        assert_eq!(db.shape_cache.lookup(id), None);
        tx.commit().unwrap();
        let (_, witness) = GuardFiles::load(dir.path()).unwrap();
        assert!(matches!(witness, Witness::Completed { floor } if floor.sequence == 2));
        assert_eq!(db.shape_cache.lookup(id), Some(height));
        drop(db);
        let reopened = reopen(dir.path()).unwrap();
        assert_eq!(
            reopened.shape_cache.lookup(id),
            None,
            "new handles begin cold"
        );
    }
    #[test]
    fn contradictory_shape_facts_abort_before_native_or_witness_publication() {
        let (dir, db) = fixture();
        let before = std::fs::read(dir.path().join(".bimv-storage/witness.json")).unwrap();
        let tx = db.begin_write().unwrap();
        let (id, height) = stage_leaf(&tx, 72);
        let wrong = crate::tree::ExactHeight::node(Some(height), None).unwrap();
        // Deliberate private invariant violation: production constructors cannot
        // claim a different exact height for the same verified encoded node.
        tx.shape_stage.borrow_mut().observe(id, wrong);
        assert!(!tx.shape_stage.borrow().consistent());
        assert!(matches!(tx.commit(), Err(Error::Integrity(_))));
        assert_eq!(
            std::fs::read(dir.path().join(".bimv-storage/witness.json")).unwrap(),
            before
        );
        assert!(
            db.begin_read()
                .unwrap()
                .open_table(OBJECTS)
                .unwrap()
                .get(id.as_bytes().as_slice())
                .unwrap()
                .is_none()
        );
    }
    #[test]
    fn warm_shape_facts_do_not_hide_node_or_value_corruption_from_full_verification() {
        use crate::{Change, CommitRequest, MaintenanceLimits, Repository, TransactionId};
        for corrupt_node in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let repository =
                Repository::create(dir.path().join("repo"), ProjectId::from_bytes([76; 16]))
                    .unwrap();
            let receipt = repository
                .commit(&CommitRequest {
                    branch: "main".into(),
                    transaction: TransactionId::from_bytes([77; 16]),
                    expected_head: None,
                    changes: (1..=16u8)
                        .map(|marker| Change {
                            element: crate::ElementId::from_bytes([marker; 16]),
                            expected: None,
                            value: Some(vec![marker]),
                        })
                        .collect(),
                    message: "Warm cache closure fixture".into(),
                })
                .unwrap();
            let root = repository
                .bounded_revision(receipt.revision)
                .unwrap()
                .root
                .unwrap();
            assert!(
                repository.db.shape_cache.lookup(root).is_some(),
                "initial build must hydrate private exact heights"
            );
            repository.verify(MaintenanceLimits::default()).unwrap();
            let damaged = if corrupt_node {
                root
            } else {
                Repository::blob_id(&[1])
            };
            let raw = repository.db.raw_write_for_test().unwrap();
            raw.open_table(OBJECTS)
                .unwrap()
                .insert(damaged.as_bytes().as_slice(), b"corrupt".as_slice())
                .unwrap();
            raw.commit().unwrap();
            assert!(
                repository.db.shape_cache.lookup(root).is_some(),
                "verification must not rely on the warm fact"
            );
            assert!(
                repository.verify(MaintenanceLimits::default()).is_err(),
                "full verification must read required nodes and values independently"
            );
        }
    }
    #[test]
    fn earlier_valid_database_with_newer_witness_cannot_open_as_working_storage() {
        let (dir, db) = fixture();
        drop(db);
        let old = std::fs::read(dir.path().join("database")).unwrap();
        let db = reopen(dir.path()).unwrap();
        put_blob(&db).unwrap();
        drop(db);
        std::fs::write(dir.path().join("database"), old).unwrap();
        assert!(matches!(
            reopen(dir.path()),
            Err(Error::StorageQuarantined(_))
        ));
    }
    #[test]
    fn prepared_prior_state_is_quarantined_without_automatic_replay() {
        let (dir, db) = fixture();
        let (files, witness) = GuardFiles::load(dir.path()).unwrap();
        let Witness::Completed { floor: prior } = witness else {
            panic!("completed")
        };
        let (tape, report) = Recorder::new(native_limits()).unwrap().finish().unwrap();
        let next = Floor {
            sequence: 2,
            previous: Some(prior.id().unwrap()),
            delta: Some(report.clone()),
            ..prior.clone()
        };
        files
            .publish_prepared(&prior, &next, tape.get_ref().path(), &report)
            .unwrap();
        assert!(matches!(
            db.check_health(),
            Err(Error::StorageQuarantined(_))
        ));
        assert!(matches!(db.begin_read(), Err(Error::StorageUncertain(_))));
        drop(db);
        assert!(matches!(
            reopen(dir.path()),
            Err(Error::StorageQuarantined(_))
        ));
        let raw = Database::open(dir.path().join("database")).unwrap();
        assert_eq!(read_marker(&raw.begin_read().unwrap()).unwrap(), prior);
    }
    #[test]
    fn missing_live_witness_poison_refuses_cached_receipts_reads_and_writes() {
        let (dir, db) = fixture();
        std::fs::remove_file(dir.path().join(".bimv-storage/witness.json")).unwrap();
        assert!(matches!(
            db.check_health(),
            Err(Error::StorageQuarantined(_))
        ));
        assert!(matches!(db.check_health(), Err(Error::StorageUncertain(_))));
        assert!(matches!(db.begin_read(), Err(Error::StorageUncertain(_))));
        assert!(matches!(db.begin_write(), Err(Error::StorageUncertain(_))));
    }
    #[test]
    fn marker_key_is_private_and_rejected_attempts_cannot_publish() {
        let (dir, db) = fixture();
        for remove in [false, true] {
            let tx = db.begin_write().unwrap();
            let mut meta = tx.open_table(META).unwrap();
            let result = if remove {
                meta.remove("storage").map(|_| ())
            } else {
                meta.insert("storage", b"forged").map(|_| ())
            };
            assert!(result.is_err());
            drop(meta);
            assert!(tx.commit().is_err());
            db.check_health().unwrap();
        }
        assert_eq!(db.capture_count(), 1);
        let (_, witness) = GuardFiles::load(dir.path()).unwrap();
        assert!(matches!(witness,Witness::Completed{floor} if floor.sequence==1));
    }
    #[test]
    fn legacy_constructor_allows_reads_but_never_native_writes() {
        let dir = tempfile::tempdir().unwrap();
        let raw = Database::create(dir.path().join("database")).unwrap();
        let tx = raw.begin_write().unwrap();
        tx.open_table(META)
            .unwrap()
            .insert("format", FORMAT)
            .unwrap();
        tx.commit().unwrap();
        let db = NativeDatabase::from_legacy(raw);
        assert!(db.begin_read().is_ok());
        assert!(matches!(
            db.begin_write(),
            Err(Error::LegacyStorageReadOnly)
        ));
    }
}
