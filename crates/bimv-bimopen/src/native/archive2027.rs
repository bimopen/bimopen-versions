// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Record-exact archival projection of BIMopen's 2027 table layout.

use super::{Budget, CACHE_BYTES, storage, write_staged};
use crate::{AdapterLimits, Error, Result};
use bimv_core::{
    ContentId, Error as CoreError, Repository, Result as CoreResult,
    adapter::{
        AdapterDescriptor, IdentityKind, ModelAdapter, OperationContext, ReconstructionKind,
        RecordAddressRef, RecordRef, RecordSink, RecordSource, ReferenceCoverage,
        native::{NativeRecordSnapshot, stream_revision_records},
        projection::ProjectionReader,
    },
};
use redb::{
    Database, DatabaseError, ReadOnlyDatabase, ReadOnlyTable, ReadTransaction, ReadableDatabase,
    ReadableTable, Table, TableDefinition, WriteTransaction,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Read,
    path::Path,
};

mod diff;
pub use diff::{
    ArchiveDiffOptions, ArchiveDiffReport, Counts as ArchiveChangeCounts, Key as ArchiveKey,
    Kind as ArchiveChangeKind, Row as ArchiveDiffRow, TableChange as ArchiveTableChange, diff,
};

pub(super) const VERSION: u32 = 2027;
const INVENTORY: &[u8] = b"bimv.table-inventory";
const TEXT: [&str; 2] = ["meta", "references"];
const NUMERIC: [&str; 10] = [
    "elements",
    "types",
    "views",
    "extras",
    "geometry",
    "index",
    "components",
    "geometry_cache",
    "journal",
    "view_lists_v2",
];
const BLOBS: &str = "blobs";
const REQUIRED: [&str; 4] = ["meta", "elements", "types", "views"];

fn tables() -> impl Iterator<Item = &'static str> {
    TEXT.into_iter().chain(NUMERIC).chain([BLOBS])
}
fn bit(name: &str) -> Option<u16> {
    tables()
        .position(|table| table == name)
        .map(|index| 1 << index)
}
fn valid_inventory(mask: u16) -> bool {
    mask < 1 << tables().count()
        && REQUIRED
            .into_iter()
            .all(|name| mask & bit(name).expect("required native table") != 0)
}
const SLOT_INVENTORY_V1: &[u8] = b"\0\x01";
const MAX_SLOT_TABLES: usize = 256;
const MAX_SLOT_NAME: usize = 64;

fn slot_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_SLOT_NAME
        && name.as_bytes() != INVENTORY
        && bit(name).is_none()
}

#[derive(Default)]
struct Inventory {
    mask: u16,
    slots: BTreeSet<String>,
}
impl Inventory {
    fn encode(&self) -> Vec<u8> {
        let mut bytes = self.mask.to_be_bytes().to_vec();
        if !self.slots.is_empty() {
            bytes.extend_from_slice(SLOT_INVENTORY_V1);
        }
        for name in &self.slots {
            bytes.push(name.len() as u8);
            bytes.extend_from_slice(name.as_bytes());
        }
        bytes
    }

    fn names(&self) -> impl Iterator<Item = &str> {
        tables()
            .enumerate()
            .filter_map(|(index, name)| (self.mask & (1 << index) != 0).then_some(name))
            .chain(self.slots.iter().map(String::as_str))
    }

    fn contains(&self, name: &str) -> bool {
        bit(name).map_or_else(|| self.slots.contains(name), |bit| self.mask & bit != 0)
    }
}
fn decode_inventory(key: &[u8], bytes: &[u8]) -> Result<Inventory> {
    let (mask, mut names) = bytes
        .split_first_chunk::<2>()
        .ok_or(Error::Invalid("native archive inventory encoding"))?;
    let mask = u16::from_be_bytes(*mask);
    if !key.is_empty() || !valid_inventory(mask) {
        return Err(Error::Invalid("native archive inventory"));
    }
    if !names.is_empty() {
        names = names
            .strip_prefix(SLOT_INVENTORY_V1)
            .filter(|tail| !tail.is_empty())
            .ok_or(Error::Invalid("native archive slot inventory version"))?;
    }
    let mut slots = BTreeSet::new();
    while let Some((&length, tail)) = names.split_first() {
        let (raw, remaining) = tail
            .split_at_checked(usize::from(length))
            .ok_or(Error::Invalid("native archive slot inventory encoding"))?;
        let name =
            std::str::from_utf8(raw).map_err(|_| Error::Invalid("native archive slot name"))?;
        if !slot_name(name)
            || slots
                .last()
                .is_some_and(|last: &String| last.as_str() >= name)
        {
            return Err(Error::Invalid(
                "native archive slot inventory order or name",
            ));
        }
        if slots.len() == MAX_SLOT_TABLES {
            return Err(Error::Limit("native archive slot tables"));
        }
        slots.insert(name.to_owned());
        names = remaining;
    }
    Ok(Inventory { mask, slots })
}
fn text(name: &str) -> TableDefinition<'_, &'static str, &'static [u8]> {
    TableDefinition::new(name)
}
fn numeric(name: &str) -> TableDefinition<'_, u64, &'static [u8]> {
    TableDefinition::new(name)
}
fn blobs() -> TableDefinition<'static, &'static [u8], &'static [u8]> {
    TableDefinition::new(BLOBS)
}

pub struct ArchiveAdapter {
    descriptor: AdapterDescriptor,
}
impl Default for ArchiveAdapter {
    fn default() -> Self {
        Self {
            descriptor: AdapterDescriptor {
                adapter_id: "org.bimopen.archive".into(),
                implementation_version: "1".into(),
                contract_version: 1,
                projection_version: 1,
                payload_read_version: VERSION,
                payload_write_version: VERSION,
                identity: IdentityKind::RepresentationOnly,
                identity_scheme: "native-table-address-v1".into(),
                identity_version: 1,
                reconstruction: ReconstructionKind::ExactRecords,
                reference_schema: None,
                references: ReferenceCoverage::NotInspected,
                descriptions: false,
                incremental: false,
                candidate_validation: false,
                incremental_validation: false,
                field_merge_proposals: false,
            },
        }
    }
}
impl ModelAdapter for ArchiveAdapter {
    fn descriptor(&self) -> &AdapterDescriptor {
        &self.descriptor
    }
}

pub(super) fn check_meta(table: &impl ReadableTable<&'static str, &'static [u8]>) -> Result<()> {
    if table
        .get("format")
        .map_err(storage)?
        .is_none_or(|row| row.value() != b"bimopen")
    {
        return Err(Error::Invalid("native format marker"));
    }
    let version = table
        .get("format_version")
        .map_err(storage)?
        .ok_or(Error::Invalid("missing native format version"))?;
    let version = u32::from_le_bytes(
        version
            .value()
            .try_into()
            .map_err(|_| Error::Invalid("native format version encoding"))?,
    );
    if version != VERSION {
        return Err(Error::UnsupportedVersion(version));
    }
    if table
        .get("header")
        .map_err(storage)?
        .is_none_or(|row| row.value().is_empty())
    {
        return Err(Error::Invalid("missing native header"));
    }
    Ok(())
}

fn core(error: Error) -> CoreError {
    match error {
        Error::Core(error) => error,
        Error::Limit(limit) => CoreError::Limit(limit),
        error => CoreError::Invalid(error.to_string()),
    }
}
fn emit(
    namespace: &[u8],
    key: &[u8],
    value: &[u8],
    sink: &mut dyn RecordSink,
    cx: &mut OperationContext<'_>,
) -> CoreResult<()> {
    cx.charge_record(namespace.len(), key.len(), value.len())?;
    cx.charge_input(value.len())?;
    cx.charge_work(1)?;
    sink.record(
        RecordRef {
            address: RecordAddressRef { namespace, key },
            value,
        },
        cx,
    )
}

/// Pinned read of a quiescent native 2027 export. Values remain opaque frames.
pub struct ArchiveSource {
    text_tables: BTreeMap<&'static str, ReadOnlyTable<&'static str, &'static [u8]>>,
    numeric_tables: BTreeMap<String, ReadOnlyTable<u64, &'static [u8]>>,
    blob_table: Option<ReadOnlyTable<&'static [u8], &'static [u8]>>,
    _read: ReadTransaction,
    inventory: Vec<u8>,
    limits: AdapterLimits,
    _database: ReadOnlyDatabase,
}
fn archive_open_error(error: DatabaseError) -> Error {
    match error {
        DatabaseError::RepairAborted => Error::NativeArchiveNeedsRecovery,
        other => storage(other),
    }
}

impl ArchiveSource {
    pub fn open(path: impl AsRef<Path>, limits: AdapterLimits) -> Result<Self> {
        let path = path.as_ref();
        let metadata = std::fs::symlink_metadata(path)?;
        if !metadata.is_file() {
            return Err(Error::Invalid(
                "native archive source must be a regular file",
            ));
        }
        if metadata.len() > limits.max_file_bytes {
            return Err(Error::Limit("native database file bytes"));
        }
        let mut builder = Database::builder();
        builder.set_cache_size(CACHE_BYTES);
        let database = builder.open_read_only(path).map_err(archive_open_error)?;
        let read = database.begin_read().map_err(storage)?;
        check_meta(&read.open_table(text("meta")).map_err(storage)?)?;
        if read
            .list_multimap_tables()
            .map_err(storage)?
            .next()
            .is_some()
        {
            return Err(Error::Invalid("native archive contains multimap tables"));
        }
        let mut inventory = Inventory::default();
        let mut numeric_tables = BTreeMap::new();
        for table in read.list_tables().map_err(storage)? {
            use redb::TableHandle;
            let name = table.name();
            if let Some(bit) = bit(name) {
                inventory.mask |= bit;
                if NUMERIC.contains(&name) {
                    numeric_tables.insert(
                        name.to_owned(),
                        read.open_table(numeric(name)).map_err(storage)?,
                    );
                }
            } else {
                if !slot_name(name) {
                    return Err(Error::UnsupportedArchiveTable(name.to_owned()));
                }
                if inventory.slots.len() == MAX_SLOT_TABLES {
                    return Err(Error::Limit("native archive slot tables"));
                }
                let slot = read
                    .open_table(numeric(name))
                    .map_err(|error| match error {
                        redb::TableError::TableTypeMismatch { .. } => {
                            Error::UnsupportedArchiveTable(name.to_owned())
                        }
                        other => storage(other),
                    })?;
                let count = redb::ReadableTableMetadata::len(&slot).map_err(storage)?;
                if count > 1 || (count == 1 && slot.get(0).map_err(storage)?.is_none()) {
                    return Err(Error::UnsupportedArchiveTable(name.to_owned()));
                }
                inventory.slots.insert(name.to_owned());
                numeric_tables.insert(name.to_owned(), slot);
            }
        }
        if !valid_inventory(inventory.mask) {
            return Err(Error::Invalid("missing required native 2027 table"));
        }
        let present = |name| bit(name).is_some_and(|bit| inventory.mask & bit != 0);
        let text_tables = TEXT
            .into_iter()
            .filter(|name| present(name))
            .map(|name| Ok((name, read.open_table(text(name))?)))
            .collect::<CoreResult<_>>()?;
        let blob_table = present(BLOBS)
            .then(|| read.open_table(blobs()))
            .transpose()
            .map_err(storage)?;
        Ok(Self {
            text_tables,
            numeric_tables,
            blob_table,
            _read: read,
            inventory: inventory.encode(),
            limits,
            _database: database,
        })
    }
}
impl RecordSource for ArchiveSource {
    fn visit(&self, sink: &mut dyn RecordSink, cx: &mut OperationContext<'_>) -> CoreResult<()> {
        let mut budget = Budget::default();
        let mut row = |name: &str, key: &[u8], value: &[u8]| {
            budget
                .add(key.len(), value.len(), self.limits)
                .map_err(core)?;
            emit(name.as_bytes(), key, value, sink, cx)
        };
        for (&name, table) in &self.text_tables {
            for entry in table.iter()? {
                let (key, value) = entry?;
                row(name, key.value().as_bytes(), value.value())?;
            }
        }
        for (name, table) in &self.numeric_tables {
            for entry in table.iter()? {
                let (key, value) = entry?;
                row(name, &key.value().to_be_bytes(), value.value())?;
            }
        }
        if let Some(table) = &self.blob_table {
            for entry in table.iter()? {
                let (key, value) = entry?;
                row(BLOBS, key.value(), value.value())?;
            }
        }
        emit(INVENTORY, b"", &self.inventory, sink, cx)
    }

    fn read(
        &self,
        address: RecordAddressRef<'_>,
        sink: &mut dyn RecordSink,
        cx: &mut OperationContext<'_>,
    ) -> CoreResult<bool> {
        cx.check_address(address)?;
        cx.charge_work(1)?;
        if address.namespace == INVENTORY && address.key.is_empty() {
            emit(INVENTORY, b"", &self.inventory, sink, cx)?;
            return Ok(true);
        }
        let Ok(name) = std::str::from_utf8(address.namespace) else {
            return Ok(false);
        };
        let value = if let Some(table) = self.text_tables.get(name) {
            let Ok(key) = std::str::from_utf8(address.key) else {
                return Ok(false);
            };
            table.get(key)?
        } else if let Some(table) = self.numeric_tables.get(name) {
            let Ok(key) = address.key.try_into() else {
                return Ok(false);
            };
            table.get(u64::from_be_bytes(key))?
        } else if name == BLOBS
            && let Some(table) = &self.blob_table
        {
            table.get(address.key)?
        } else {
            return Ok(false);
        };
        if let Some(value) = value {
            let value = value.value();
            Budget::default()
                .add(address.key.len(), value.len(), self.limits)
                .map_err(core)?;
            emit(address.namespace, address.key, value, sink, cx)?;
            return Ok(true);
        }
        Ok(false)
    }
}

struct Output<'a> {
    text: BTreeMap<&'static str, Table<'a, &'static str, &'static [u8]>>,
    numeric: BTreeMap<&'static str, Table<'a, u64, &'static [u8]>>,
    blobs: Table<'a, &'static [u8], &'static [u8]>,
    tx: &'a WriteTransaction,
    inventory: Option<Inventory>,
    populated: u16,
    populated_slots: BTreeSet<String>,
    limits: AdapterLimits,
    budget: Budget,
}
impl<'a> Output<'a> {
    fn new(tx: &'a WriteTransaction, limits: AdapterLimits) -> Result<Self> {
        let mut text_tables = BTreeMap::new();
        for name in TEXT {
            text_tables.insert(name, tx.open_table(text(name)).map_err(storage)?);
        }
        let mut numeric_tables = BTreeMap::new();
        for name in NUMERIC {
            numeric_tables.insert(name, tx.open_table(numeric(name)).map_err(storage)?);
        }
        Ok(Self {
            text: text_tables,
            numeric: numeric_tables,
            blobs: tx.open_table(blobs()).map_err(storage)?,
            tx,
            inventory: None,
            populated: 0,
            populated_slots: BTreeSet::new(),
            limits,
            budget: Budget::default(),
        })
    }

    fn insert(&mut self, address: RecordAddressRef<'_>, value: &[u8]) -> Result<()> {
        if address.namespace == INVENTORY {
            let mask = decode_inventory(address.key, value)?;
            if self.inventory.replace(mask).is_some() {
                return Err(Error::Invalid("native archive inventory"));
            }
            return Ok(());
        }
        self.budget
            .add(address.key.len(), value.len(), self.limits)?;
        let name = std::str::from_utf8(address.namespace)
            .map_err(|_| Error::Invalid("native archive table name"))?;
        if let Some(bit) = bit(name) {
            self.populated |= bit;
        } else {
            if !slot_name(name) || address.key != 0u64.to_be_bytes() {
                return Err(Error::Invalid("native archive slot row"));
            }
            if self.populated_slots.len() == MAX_SLOT_TABLES {
                return Err(Error::Limit("native archive slot tables"));
            }
            if !self.populated_slots.insert(name.to_owned()) {
                return Err(Error::Invalid("duplicate native archive row"));
            }
            self.tx
                .open_table(numeric(name))
                .map_err(storage)?
                .insert(0, value)
                .map_err(storage)?;
            return Ok(());
        }
        let duplicate = if let Some(table) = self.text.get_mut(name) {
            let key = std::str::from_utf8(address.key)
                .map_err(|_| Error::Invalid("native archive text key"))?;
            table.insert(key, value).map_err(storage)?.is_some()
        } else if let Some(table) = self.numeric.get_mut(name) {
            let key = u64::from_be_bytes(
                address
                    .key
                    .try_into()
                    .map_err(|_| Error::Invalid("native archive numeric key"))?,
            );
            table.insert(key, value).map_err(storage)?.is_some()
        } else {
            self.blobs
                .insert(address.key, value)
                .map_err(storage)?
                .is_some()
        };
        if duplicate {
            return Err(Error::Invalid("duplicate native archive row"));
        }
        Ok(())
    }

    fn finish(self, tx: &WriteTransaction) -> Result<usize> {
        let inventory = self
            .inventory
            .as_ref()
            .ok_or(Error::Invalid("missing native archive inventory"))?;
        let mask = inventory.mask;
        if self.populated & !mask != 0 || !self.populated_slots.is_subset(&inventory.slots) {
            return Err(Error::Invalid("native archive row outside inventory"));
        }
        check_meta(&self.text["meta"])?;
        for name in inventory.slots.difference(&self.populated_slots) {
            tx.open_table(numeric(name)).map_err(storage)?;
        }
        let records = self.budget.rows;
        drop(self);
        let absent = |name| mask & bit(name).expect("known native table") == 0;
        for name in TEXT.into_iter().filter(|name| absent(name)) {
            tx.delete_table(text(name)).map_err(storage)?;
        }
        for name in NUMERIC.into_iter().filter(|name| absent(name)) {
            tx.delete_table(numeric(name)).map_err(storage)?;
        }
        if absent(BLOBS) {
            tx.delete_table(blobs()).map_err(storage)?;
        }
        Ok(records)
    }
}
impl RecordSink for Output<'_> {
    fn record(&mut self, row: RecordRef<'_>, cx: &mut OperationContext<'_>) -> CoreResult<()> {
        cx.charge_output(row.value.len())?;
        cx.charge_work(1)?;
        self.insert(row.address, row.value).map_err(core)
    }
}

/// Verify the contract projection and reconstruct a new native 2027 archive.
/// Linked file paths are retained as bytes. Their targets are never opened.
pub fn export(
    repo: &Repository,
    revision: ContentId,
    path: impl AsRef<Path>,
    limits: AdapterLimits,
    cx: &mut OperationContext<'_>,
) -> Result<usize> {
    let snapshot = NativeRecordSnapshot::open(repo, revision, cx)?;
    if &snapshot.declaration().descriptor != ArchiveAdapter::default().descriptor() {
        return Err(Error::Invalid("revision is not a native 2027 archive"));
    }
    export_records(path.as_ref(), limits, |output| {
        snapshot.visit(output, cx).map_err(Error::from)
    })
}

/// Reconstruct the verified archive in one full scan of the immutable revision.
/// The complete native output is staged and verified before publication.
pub fn export_single_pass(
    repo: &Repository,
    revision: ContentId,
    path: impl AsRef<Path>,
    limits: AdapterLimits,
    cx: &mut OperationContext<'_>,
) -> Result<usize> {
    let adapter = ArchiveAdapter::default();
    export_records(path.as_ref(), limits, |output| {
        stream_revision_records(repo, revision, adapter.descriptor(), output, cx)
            .map_err(Error::from)
    })
}

/// Reconstruct a native archive from a detached record projection. Native
/// output is published only if the projection reader verifies the whole stream.
pub fn materialize_projection(
    projection: ProjectionReader<impl Read>,
    path: impl AsRef<Path>,
    limits: AdapterLimits,
    cx: &mut OperationContext<'_>,
) -> Result<usize> {
    if &projection.declaration().descriptor != ArchiveAdapter::default().descriptor() {
        return Err(Error::Invalid("projection is not a native 2027 archive"));
    }
    export_records(path.as_ref(), limits, |output| {
        projection.visit(output, cx).map_err(Error::from)?;
        Ok(())
    })
}

fn export_records(
    path: &Path,
    limits: AdapterLimits,
    visit: impl FnOnce(&mut Output<'_>) -> Result<()>,
) -> Result<usize> {
    write_staged(path, limits, |tx| {
        let mut output = Output::new(tx, limits)?;
        visit(&mut output)?;
        output.finish(tx)
    })
}

#[cfg(test)]
mod archive_open_tests {
    use super::*;

    #[test]
    fn read_only_repair_refusal_has_a_distinct_diagnostic() {
        assert!(matches!(
            archive_open_error(DatabaseError::RepairAborted),
            Error::NativeArchiveNeedsRecovery
        ));
        assert!(matches!(
            archive_open_error(DatabaseError::DatabaseAlreadyOpen),
            Error::Storage(_)
        ));
    }
}
