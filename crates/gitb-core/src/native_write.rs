// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Non-bypassable sequential mutation capture for native repository writers.
//!
//! Capture is currently temporary. It is not a durable checkpoint, recovery
//! journal, or model/history freshness witness.
use crate::{
    Error, Result,
    storage_delta::{DeltaReport, Encoder, KeyEncoding, MutationLimits},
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
};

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

/// The database has no production escape to a raw native writer.
pub(crate) struct NativeDatabase {
    database: Database,
    limits: MutationLimits,
    #[cfg(test)]
    observer: Observer,
}
impl NativeDatabase {
    pub(crate) fn from_database(database: Database) -> Self {
        Self::from_database_with_limits(database, native_limits())
    }
    pub(crate) fn from_database_with_limits(database: Database, limits: MutationLimits) -> Self {
        Self {
            database,
            limits,
            #[cfg(test)]
            observer: Default::default(),
        }
    }
    pub(crate) fn begin_read(&self) -> Result<ReadTransaction> {
        Ok(self.database.begin_read()?)
    }
    pub(crate) fn begin_write(&self) -> Result<NativeWrite> {
        let write = NativeWrite::recording(self.database.begin_write()?, self.limits)?;
        #[cfg(test)]
        let write = NativeWrite {
            observer: Some(self.observer.clone()),
            ..write
        };
        Ok(write)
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
    #[cfg(test)]
    observer: Option<Observer>,
}
impl NativeWrite {
    fn recording(transaction: WriteTransaction, limits: MutationLimits) -> Result<Self> {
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
            #[cfg(test)]
            observer: None,
        })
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
        let (tape, report) = self.recorder.into_inner().finish()?;
        self.transaction
            .take()
            .expect("live native transaction")
            .commit()?;
        #[cfg(test)]
        if let Some(observer) = self.observer {
            let mut observation = observer.lock().expect("capture observer");
            observation.commits += 1;
            observation.last = Some(report);
        }
        #[cfg(not(test))]
        let _ = report;
        // Keep the private spool open until the native commit has completed.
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
