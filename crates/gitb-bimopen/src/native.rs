// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Raw, bounded I/O for quiescent exported native version-2 copies.
//!
//! Reading uses redb's read-only backend, which refuses files needing repair.
//! Callers must supply an exported/quiescent copy, rather than a live editor file.
//! Writing preserves table rows, not the database's physical page layout.

use crate::{AdapterLimits, Error, NativeSnapshot, RecordKey, Result};
use redb::{
    Database, Durability, ReadOnlyDatabase, ReadableDatabase, ReadableTable, ReadableTableMetadata,
    TableDefinition, TableHandle,
};
#[cfg(unix)]
use std::fs::File;
use std::path::Path;

const META: TableDefinition<&str, &[u8]> = TableDefinition::new("meta");
const ELEMENTS: TableDefinition<u64, &[u8]> = TableDefinition::new("elements");
const TYPES: TableDefinition<u64, &[u8]> = TableDefinition::new("types");
const VIEWS: TableDefinition<u64, &[u8]> = TableDefinition::new("views");
const BLOBS: TableDefinition<&[u8], &[u8]> = TableDefinition::new("blobs");
const FAMILIES: TableDefinition<u64, &[u8]> = TableDefinition::new("families");
const JOURNAL: TableDefinition<u64, &[u8]> = TableDefinition::new("journal");
const TABLES: [&str; 7] = [
    "blobs", "elements", "families", "journal", "meta", "types", "views",
];
const CACHE_BYTES: usize = 16 * 1024 * 1024;

fn storage(error: impl std::fmt::Display) -> Error {
    Error::Storage(error.to_string())
}

#[derive(Default)]
struct Budget {
    rows: usize,
    bytes: usize,
}
impl Budget {
    fn add(&mut self, key: usize, value: usize, limits: AdapterLimits) -> Result<()> {
        if key > limits.max_key_bytes {
            return Err(Error::Limit("native record key bytes"));
        }
        if value > limits.max_record_bytes {
            return Err(Error::Limit("native record bytes"));
        }
        self.rows = self
            .rows
            .checked_add(1)
            .ok_or(Error::Limit("native record count"))?;
        self.bytes = self
            .bytes
            .checked_add(key)
            .and_then(|n| n.checked_add(value))
            .ok_or(Error::Limit("native total bytes"))?;
        if self.rows > limits.max_records {
            return Err(Error::Limit("native record count"));
        }
        if self.bytes > limits.max_total_bytes {
            return Err(Error::Limit("native total bytes"));
        }
        Ok(())
    }
}

/// Read all raw rows from one pinned snapshot without repairing or writing the file.
/// Unknown metadata and opaque payload bytes remain unchanged. Unsupported table
/// layouts and unsupported record envelopes are rejected instead of discarded.
pub fn read_exported_copy(path: impl AsRef<Path>, limits: AdapterLimits) -> Result<NativeSnapshot> {
    let path = path.as_ref();
    if std::fs::metadata(path)?.len() > limits.max_file_bytes {
        return Err(Error::Limit("native database file bytes"));
    }
    let mut builder = Database::builder();
    builder.set_cache_size(CACHE_BYTES);
    let db: ReadOnlyDatabase = builder.open_read_only(path).map_err(storage)?;
    let tx = db.begin_read().map_err(storage)?;
    if tx.list_multimap_tables().map_err(storage)?.next().is_some() {
        return Err(Error::Invalid("native database contains multimap tables"));
    }
    let mut names = Vec::with_capacity(TABLES.len());
    for table in tx.list_tables().map_err(storage)? {
        if names.len() == TABLES.len() || !TABLES.contains(&table.name()) {
            return Err(Error::Invalid("native database table inventory"));
        }
        names.push(table.name().to_owned());
    }
    names.sort();
    if names.iter().map(String::as_str).ne(TABLES) {
        return Err(Error::Invalid("native database table inventory"));
    }
    let meta = tx.open_table(META).map_err(storage)?;
    let format = meta.get("format").map_err(storage)?;
    if format.as_ref().map(|v| v.value()) != Some(b"bimopen".as_slice()) {
        return Err(Error::Invalid("native format marker"));
    }
    let version = meta.get("version").map_err(storage)?;
    let bytes: [u8; 4] = version
        .as_ref()
        .ok_or(Error::Invalid("missing native version"))?
        .value()
        .try_into()
        .map_err(|_| Error::Invalid("native version encoding"))?;
    let version = u32::from_le_bytes(bytes);
    if version != 2 {
        return Err(Error::UnsupportedVersion(version));
    }
    let mut row_count = meta.len().map_err(storage)?;
    for definition in [ELEMENTS, TYPES, VIEWS, FAMILIES, JOURNAL] {
        row_count = row_count
            .checked_add(
                tx.open_table(definition)
                    .map_err(storage)?
                    .len()
                    .map_err(storage)?,
            )
            .ok_or(Error::Limit("native record count"))?;
    }
    row_count = row_count
        .checked_add(
            tx.open_table(BLOBS)
                .map_err(storage)?
                .len()
                .map_err(storage)?,
        )
        .ok_or(Error::Limit("native record count"))?;
    if row_count > limits.max_records as u64 {
        return Err(Error::Limit("native record count"));
    }
    let mut snapshot = NativeSnapshot {
        records: Default::default(),
    };
    let mut budget = Budget::default();
    for row in meta.iter().map_err(storage)? {
        let (key, value) = row.map_err(storage)?;
        budget.add(key.value().len(), value.value().len(), limits)?;
        snapshot.records.insert(
            RecordKey::Meta(key.value().to_owned()),
            value.value().to_vec(),
        );
    }
    for (definition, kind) in [
        (ELEMENTS, RecordKey::Element as fn(u64) -> RecordKey),
        (TYPES, RecordKey::Type),
        (VIEWS, RecordKey::View),
        (FAMILIES, RecordKey::Family),
        (JOURNAL, RecordKey::Journal),
    ] {
        let table = tx.open_table(definition).map_err(storage)?;
        for row in table.iter().map_err(storage)? {
            let (key, value) = row.map_err(storage)?;
            budget.add(8, value.value().len(), limits)?;
            snapshot
                .records
                .insert(kind(key.value()), value.value().to_vec());
        }
    }
    let blobs = tx.open_table(BLOBS).map_err(storage)?;
    for row in blobs.iter().map_err(storage)? {
        let (key, value) = row.map_err(storage)?;
        budget.add(key.value().len(), value.value().len(), limits)?;
        snapshot.records.insert(
            RecordKey::Blob(key.value().to_vec()),
            value.value().to_vec(),
        );
    }
    snapshot.validate(limits)?;
    Ok(snapshot)
}

/// Publish a newly created native file without replacing any existing path.
/// All seven tables are created, including empty tables. Failed preparation is
/// confined to an automatically removed staging file in the output directory.
/// The file-size limit is checked before publication, after staging allocation;
/// it does not reserve or cap temporary disk allocation during construction.
/// An error after publication can leave the complete output present; callers
/// must inspect that outcome rather than assume the path remains absent.
pub fn write_new(
    snapshot: &NativeSnapshot,
    path: impl AsRef<Path>,
    limits: AdapterLimits,
) -> Result<()> {
    snapshot.validate(limits)?;
    let path = path.as_ref();
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let temporary = tempfile::NamedTempFile::new_in(parent)?;
    {
        let mut builder = Database::builder();
        builder.set_cache_size(CACHE_BYTES);
        let db = builder.create_file(temporary.reopen()?).map_err(storage)?;
        let mut tx = db.begin_write().map_err(storage)?;
        tx.set_durability(Durability::Immediate).map_err(storage)?;
        tx.set_two_phase_commit(true);
        {
            let mut meta = tx.open_table(META).map_err(storage)?;
            let mut blobs = tx.open_table(BLOBS).map_err(storage)?;
            let mut elements = tx.open_table(ELEMENTS).map_err(storage)?;
            let mut types = tx.open_table(TYPES).map_err(storage)?;
            let mut views = tx.open_table(VIEWS).map_err(storage)?;
            let mut families = tx.open_table(FAMILIES).map_err(storage)?;
            let mut journal = tx.open_table(JOURNAL).map_err(storage)?;
            for (key, value) in &snapshot.records {
                let value = value.as_slice();
                match key {
                    RecordKey::Meta(key) => {
                        meta.insert(key.as_str(), value).map_err(storage)?;
                    }
                    RecordKey::Blob(key) => {
                        blobs.insert(key.as_slice(), value).map_err(storage)?;
                    }
                    RecordKey::Element(key) => {
                        elements.insert(*key, value).map_err(storage)?;
                    }
                    RecordKey::Type(key) => {
                        types.insert(*key, value).map_err(storage)?;
                    }
                    RecordKey::View(key) => {
                        views.insert(*key, value).map_err(storage)?;
                    }
                    RecordKey::Family(key) => {
                        families.insert(*key, value).map_err(storage)?;
                    }
                    RecordKey::Journal(key) => {
                        journal.insert(*key, value).map_err(storage)?;
                    }
                }
            }
        }
        tx.commit().map_err(storage)?;
    }
    if temporary.as_file().metadata()?.len() > limits.max_file_bytes {
        return Err(Error::Limit("native database file bytes"));
    }
    temporary.as_file().sync_all()?;
    let published = temporary
        .persist_noclobber(path)
        .map_err(|error| Error::Io(error.error))?;
    drop(published);
    sync_directory(parent)?;
    Ok(())
}

fn sync_directory(path: &Path) -> Result<()> {
    #[cfg(unix)]
    File::open(path)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn element(id: u8) -> Vec<u8> {
        // Schema 1 followed by a named MessagePack map. Unknown binary fields
        // are deliberately retained rather than normalized by this adapter.
        vec![
            1, 0x82, 0xa2, b'i', b'd', id, 0xa6, b'o', b'p', b'a', b'q', b'u', b'e', 0xc4, 2, 0xff,
            0,
        ]
    }

    fn fixture() -> NativeSnapshot {
        NativeSnapshot {
            records: BTreeMap::from([
                (RecordKey::Meta("format".into()), b"bimopen".to_vec()),
                (
                    RecordKey::Meta("version".into()),
                    2u32.to_le_bytes().to_vec(),
                ),
                (
                    RecordKey::Meta("header".into()),
                    vec![0x81, 0xa7, b'n', b'e', b'x', b't', b'_', b'i', b'd', 100],
                ),
                (
                    RecordKey::Meta("journal_header".into()),
                    vec![0x81, 0xa7, b'n', b'e', b'x', b't', b'_', b'i', b'd', 101],
                ),
                (
                    RecordKey::Meta("future_extension".into()),
                    vec![0xff, 0, 0xc1],
                ),
                (RecordKey::Element(1), element(1)),
                (RecordKey::Type(2), element(2)),
                (RecordKey::View(3), element(3)),
                (RecordKey::Blob(vec![0xff, 0, 0x80]), vec![0, 0xff, 0, 0x80]),
                (RecordKey::Family(8), vec![0xff, 0, 0xc1]),
                (RecordKey::Journal(1), vec![]),
                (RecordKey::Journal(4), element(4)),
            ]),
        }
    }

    #[test]
    fn all_raw_tables_roundtrip_and_read_leaves_source_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.bimopen");
        let output = dir.path().join("roundtrip.bimopen");
        let snapshot = fixture();
        write_new(&snapshot, &source, AdapterLimits::default()).unwrap();
        let before = std::fs::read(&source).unwrap();
        let read = read_exported_copy(&source, AdapterLimits::default()).unwrap();
        assert_eq!(read.records, snapshot.records);
        assert_eq!(std::fs::read(&source).unwrap(), before);
        write_new(&read, &output, AdapterLimits::default()).unwrap();
        assert_eq!(
            read_exported_copy(&output, AdapterLimits::default())
                .unwrap()
                .records,
            snapshot.records
        );
        let db = ReadOnlyDatabase::open(output).unwrap();
        let tx = db.begin_read().unwrap();
        assert_eq!(tx.list_tables().unwrap().count(), 7);
    }

    #[test]
    fn absent_empty_and_invalid_sources_are_never_initialized() {
        let dir = tempfile::tempdir().unwrap();
        let absent = dir.path().join("absent");
        assert!(read_exported_copy(&absent, AdapterLimits::default()).is_err());
        assert!(!absent.exists());
        for (name, bytes) in [
            ("empty", b"".as_slice()),
            ("invalid", b"not a database".as_slice()),
        ] {
            let path = dir.path().join(name);
            std::fs::write(&path, bytes).unwrap();
            assert!(read_exported_copy(&path, AdapterLimits::default()).is_err());
            assert_eq!(std::fs::read(path).unwrap(), bytes);
        }
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn unknown_header_fields_do_not_inherit_element_field_types() {
        // Header field names can coincide with element-envelope fields while
        // retaining different opaque types. Both header forms remain raw maps.
        let header = vec![
            0x82, 0xa2, b'i', b'd', 0xc4, 2, 0xff, 0, 0xa7, b'e', b'l', b'e', b'm', b'e', b'n',
            b't', 0x81, 0xa6, b'o', b'p', b'a', b'q', b'u', b'e', 0xc4, 2, 0xff, 0,
        ];
        let mut snapshot = fixture();
        snapshot
            .records
            .insert(RecordKey::Meta("header".into()), header.clone());
        snapshot
            .records
            .insert(RecordKey::Meta("journal_header".into()), header.clone());
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("opaque-headers");
        let output = dir.path().join("opaque-roundtrip");
        write_new(&snapshot, &source, AdapterLimits::default()).unwrap();
        let read = read_exported_copy(&source, AdapterLimits::default()).unwrap();
        assert_eq!(read.records, snapshot.records);
        write_new(&read, &output, AdapterLimits::default()).unwrap();
        assert_eq!(
            read_exported_copy(&output, AdapterLimits::default())
                .unwrap()
                .records,
            snapshot.records
        );
    }

    #[test]
    fn empty_data_tables_are_preserved() {
        let mut snapshot = fixture();
        snapshot
            .records
            .retain(|key, _| matches!(key, RecordKey::Meta(_)));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("empty.bimopen");
        write_new(&snapshot, &path, AdapterLimits::default()).unwrap();
        let db = ReadOnlyDatabase::open(&path).unwrap();
        let tx = db.begin_read().unwrap();
        assert_eq!(tx.list_tables().unwrap().count(), 7);
        assert_eq!(tx.open_table(ELEMENTS).unwrap().len().unwrap(), 0);
        drop(tx);
        drop(db);
        assert_eq!(
            read_exported_copy(path, AdapterLimits::default())
                .unwrap()
                .records,
            snapshot.records
        );
    }

    #[cfg(unix)]
    #[test]
    fn read_accepts_read_only_file_without_write_access() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("read-only.bimopen");
        write_new(&fixture(), &path, AdapterLimits::default()).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o400)).unwrap();
        let before = std::fs::read(&path).unwrap();
        assert_eq!(
            read_exported_copy(&path, AdapterLimits::default())
                .unwrap()
                .records,
            fixture().records
        );
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o400
        );
    }

    #[test]
    fn existing_destination_and_symlink_are_never_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("existing");
        std::fs::write(&path, b"keep exact bytes").unwrap();
        assert!(write_new(&fixture(), &path, AdapterLimits::default()).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"keep exact bytes");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        #[cfg(unix)]
        {
            let link = dir.path().join("link");
            std::os::unix::fs::symlink(&path, &link).unwrap();
            assert!(write_new(&fixture(), &link, AdapterLimits::default()).is_err());
            assert!(link.is_symlink());
            assert_eq!(std::fs::read(&path).unwrap(), b"keep exact bytes");
        }
    }

    #[test]
    fn exact_raw_row_and_file_quotas_are_accepted() {
        let snapshot = fixture();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("exact-quota");
        write_new(&snapshot, &path, AdapterLimits::default()).unwrap();
        let limits = AdapterLimits {
            max_records: snapshot.records.len(),
            max_record_bytes: snapshot.records.values().map(Vec::len).max().unwrap(),
            max_total_bytes: snapshot
                .records
                .iter()
                .map(|(key, value)| key.key_len() + value.len())
                .sum(),
            max_key_bytes: snapshot
                .records
                .keys()
                .map(RecordKey::key_len)
                .max()
                .unwrap(),
            max_file_bytes: std::fs::metadata(&path).unwrap().len(),
        };
        assert_eq!(
            read_exported_copy(&path, limits).unwrap().records,
            snapshot.records
        );
    }

    #[test]
    fn read_and_write_caps_fail_without_publishing_or_source_changes() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        write_new(&fixture(), &source, AdapterLimits::default()).unwrap();
        let before = std::fs::read(&source).unwrap();
        for limits in [
            AdapterLimits {
                max_records: 0,
                ..AdapterLimits::default()
            },
            AdapterLimits {
                max_record_bytes: 1,
                ..AdapterLimits::default()
            },
            AdapterLimits {
                max_total_bytes: 1,
                ..AdapterLimits::default()
            },
            AdapterLimits {
                max_key_bytes: 0,
                ..AdapterLimits::default()
            },
            AdapterLimits {
                max_file_bytes: 1,
                ..AdapterLimits::default()
            },
        ] {
            assert!(read_exported_copy(&source, limits).is_err());
            let output = dir.path().join("must-not-exist");
            assert!(write_new(&fixture(), &output, limits).is_err());
            assert!(!output.exists());
            assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
            assert_eq!(std::fs::read(&source).unwrap(), before);
        }
    }

    #[test]
    fn rejects_future_version_and_invalid_id_without_repairing_source() {
        let dir = tempfile::tempdir().unwrap();
        for mode in 0..3 {
            let path = dir.path().join(format!("invalid-{mode}"));
            write_new(&fixture(), &path, AdapterLimits::default()).unwrap();
            let db = Database::open(&path).unwrap();
            let tx = db.begin_write().unwrap();
            match mode {
                0 => {
                    tx.open_table(META)
                        .unwrap()
                        .insert("version", 3u32.to_le_bytes().as_slice())
                        .unwrap();
                }
                1 => {
                    tx.open_table(ELEMENTS)
                        .unwrap()
                        .insert(1, element(9).as_slice())
                        .unwrap();
                }
                _ => {
                    tx.open_table(TYPES)
                        .unwrap()
                        .insert(1, element(1).as_slice())
                        .unwrap();
                }
            }
            tx.commit().unwrap();
            drop(db);
            let before = std::fs::read(&path).unwrap();
            let result = read_exported_copy(&path, AdapterLimits::default());
            if mode == 0 {
                assert!(matches!(result, Err(Error::UnsupportedVersion(3))));
            } else {
                assert!(result.is_err());
            }
            assert_eq!(std::fs::read(path).unwrap(), before);
        }
    }

    #[test]
    fn exact_schema_rejects_unknown_missing_multimap_and_wrong_typed_tables() {
        let dir = tempfile::tempdir().unwrap();
        for mode in 0..4 {
            let path = dir.path().join(format!("schema-{mode}"));
            write_new(&fixture(), &path, AdapterLimits::default()).unwrap();
            let db = Database::open(&path).unwrap();
            let tx = db.begin_write().unwrap();
            match mode {
                0 => {
                    tx.open_table(TableDefinition::<u64, &[u8]>::new("unknown"))
                        .unwrap();
                }
                1 => {
                    tx.delete_table(JOURNAL).unwrap();
                }
                2 => {
                    tx.open_multimap_table(redb::MultimapTableDefinition::<u64, u64>::new("extra"))
                        .unwrap();
                }
                _ => {
                    tx.delete_table(BLOBS).unwrap();
                    tx.open_table(TableDefinition::<u64, &[u8]>::new("blobs"))
                        .unwrap();
                }
            }
            tx.commit().unwrap();
            drop(db);
            let before = std::fs::read(&path).unwrap();
            assert!(read_exported_copy(&path, AdapterLimits::default()).is_err());
            assert_eq!(std::fs::read(path).unwrap(), before);
        }
    }

    #[test]
    fn invalid_snapshot_never_creates_any_output_or_staging_file() {
        let mut snapshot = fixture();
        snapshot.records.insert(RecordKey::Element(1), element(9));
        let dir = tempfile::tempdir().unwrap();
        assert!(
            write_new(
                &snapshot,
                dir.path().join("invalid"),
                AdapterLimits::default()
            )
            .is_err()
        );
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}
