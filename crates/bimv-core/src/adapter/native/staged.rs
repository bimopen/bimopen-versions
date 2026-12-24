// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use crate::{
    adapter::RecordAddress,
    merge_commit::ModelRequest,
    private_temp,
    repository::{DraftSpool, StagedChange, StagedChanges, StagedValue},
};
use redb::{
    Database, Durability, ReadOnlyTable, ReadTransaction, ReadableDatabase, ReadableTable,
    ReadableTableMetadata, TableDefinition,
};
use std::{collections::BTreeMap, path::Path};

const INDEX: TableDefinition<&[u8], &[u8]> = TableDefinition::new("staged_records");
const CHANGES: TableDefinition<&[u8], &[u8]> = TableDefinition::new("staged_changes");
const INDEX_HEADER: usize = 1 + 4 + 4 + 8 + 8 + 32;
const CHANGE_HEADER: usize = 1 + 1 + 32 + 8 + 8 + 32;
const INDEX_KEY_BYTES: usize = size_of::<ElementId>();
const CHANGE_KEY_BYTES: usize = size_of::<ElementId>();
const INDEX_BATCH: usize = 4096;

struct Incoming {
    address: RecordAddress,
    value: StagedValue,
}

// A deferred entry holds a commitment, not an address in the payload spool.
const DEFERRED_OFFSET: u64 = u64::MAX;

struct SourceRead<'a, F, T> {
    address: RecordAddressRef<'a>,
    scope: OperationScope,
    consume: Option<F>,
    value: Option<T>,
    refused: bool,
}

impl<F, T> RecordSink for SourceRead<'_, F, T>
where
    F: FnOnce(RecordRef<'_>, &mut OperationContext<'_>) -> Result<T>,
{
    fn record(&mut self, record: RecordRef<'_>, cx: &mut OperationContext<'_>) -> Result<()> {
        let result = (|| {
            check_scope(cx, &self.scope)?;
            if record.address != self.address {
                return Err(invalid("indexed source returned another record"));
            }
            let consume = self
                .consume
                .take()
                .ok_or_else(|| invalid("indexed source returned multiple records"))?;
            self.value = Some(consume(record, cx)?);
            Ok(())
        })();
        self.refused |= result.is_err();
        result
    }
}

fn read_indexed<T>(
    source: &dyn RecordSource,
    address: RecordAddressRef<'_>,
    cx: &mut OperationContext<'_>,
    consume: impl FnOnce(RecordRef<'_>, &mut OperationContext<'_>) -> Result<T>,
) -> Result<T> {
    let mut sink = SourceRead {
        address,
        scope: cx.scope(),
        consume: Some(consume),
        value: None,
        refused: false,
    };
    let result = source.read(address, &mut sink, cx);
    check_scope(cx, &sink.scope)?;
    if !result? || sink.refused {
        return Err(invalid(
            "indexed source did not return one consistent record",
        ));
    }
    sink.value
        .ok_or_else(|| invalid("indexed source did not deliver the record"))
}

impl Incoming {
    fn materialize(
        &self,
        source: Option<&dyn RecordSource>,
        spool: &mut DraftSpool,
        cx: &mut OperationContext<'_>,
    ) -> Result<StagedValue> {
        match (self.value.offset, source) {
            (DEFERRED_OFFSET, Some(source)) => {
                read_indexed(source, self.address.as_ref(), cx, |record, cx| {
                    codec::with_encoded_record(record, cx, |bytes, cx| {
                        cx.charge_work(bytes.len())?;
                        if bytes.len() != self.value.len {
                            return Err(Error::Integrity("indexed record length changed".into()));
                        }
                        let value = spool.append(bytes)?;
                        if value.digest != self.value.digest {
                            return Err(Error::Integrity("indexed record content changed".into()));
                        }
                        Ok(value)
                    })
                })
            }
            (DEFERRED_OFFSET, None) | (_, Some(_)) => Err(Error::Integrity(
                "staged record payload mode mismatch".into(),
            )),
            (_, None) => Ok(self.value),
        }
    }

    fn matches(
        &self,
        source: Option<&dyn RecordSource>,
        spool: &mut DraftSpool,
        buffer: &mut [u8],
        prior: (RecordRef<'_>, &[u8], ContentId),
        cx: &mut OperationContext<'_>,
    ) -> Result<bool> {
        let (record, bytes, blob) = prior;
        if self.value.len != bytes.len() || self.value.digest != blob {
            return Ok(false);
        }
        match (self.value.offset, source) {
            (DEFERRED_OFFSET, Some(source)) => {
                read_indexed(source, self.address.as_ref(), cx, |current, cx| {
                    cx.charge_work(current.value.len())?;
                    if current.value != record.value {
                        return Err(Error::Integrity(
                            "indexed record differs from verified bytes".into(),
                        ));
                    }
                    Ok(true)
                })
            }
            (DEFERRED_OFFSET, None) | (_, Some(_)) => Err(Error::Integrity(
                "staged record payload mode mismatch".into(),
            )),
            (_, None) => spool.matches(self.value, bytes, blob, buffer),
        }
    }
}

/// Private ordered index whose rows point into the private payload spool.
/// The database is dropped before its owner-only directory is removed.
struct DiskIndex {
    database: Database,
    _directory: tempfile::TempDir,
    count: usize,
    pending: BTreeMap<ElementId, Incoming>,
    logical_bytes: usize,
    pending_bytes: usize,
}

/// A single snapshot for repeated point lookups while comparing a staged
/// projection with an existing model. Keeping one read transaction avoids
/// opening a new redb snapshot for every record in a large scan.
struct DiskIndexReader {
    _transaction: ReadTransaction,
    table: ReadOnlyTable<&'static [u8], &'static [u8]>,
}

impl DiskIndex {
    fn new(parent: &Path) -> Result<Self> {
        let directory = private_temp::directory("bimv-record-index-", Some(parent))?;
        let database = Database::create(directory.path().join("records.redb"))?;
        {
            let mut write = database.begin_write()?;
            write.set_durability(Durability::None)?;
            {
                let _table = write.open_table(INDEX)?;
            }
            write.commit()?;
        }
        Ok(Self {
            database,
            _directory: directory,
            count: 0,
            pending: BTreeMap::new(),
            logical_bytes: 0,
            pending_bytes: 0,
        })
    }

    fn encode(incoming: &Incoming) -> Result<Vec<u8>> {
        let namespace_len = u32::try_from(incoming.address.namespace.len())
            .map_err(|_| Error::Limit("staged record namespace bytes"))?;
        let key_len = u32::try_from(incoming.address.key.len())
            .map_err(|_| Error::Limit("staged record key bytes"))?;
        let value_len = u64::try_from(incoming.value.len)
            .map_err(|_| Error::Limit("staged record value bytes"))?;
        let mut bytes =
            Vec::with_capacity(INDEX_HEADER + namespace_len as usize + key_len as usize);
        bytes.push(1);
        bytes.extend_from_slice(&namespace_len.to_be_bytes());
        bytes.extend_from_slice(&key_len.to_be_bytes());
        bytes.extend_from_slice(&incoming.value.offset.to_be_bytes());
        bytes.extend_from_slice(&value_len.to_be_bytes());
        bytes.extend_from_slice(incoming.value.digest.as_bytes());
        bytes.extend_from_slice(&incoming.address.namespace);
        bytes.extend_from_slice(&incoming.address.key);
        Ok(bytes)
    }

    fn decode(bytes: &[u8]) -> Result<Incoming> {
        if bytes.len() < INDEX_HEADER || bytes[0] != 1 {
            return Err(Error::Integrity("invalid staged record index row".into()));
        }
        let namespace_len =
            u32::from_be_bytes(bytes[1..5].try_into().expect("fixed slice")) as usize;
        let key_len = u32::from_be_bytes(bytes[5..9].try_into().expect("fixed slice")) as usize;
        let value_len = usize::try_from(u64::from_be_bytes(
            bytes[17..25].try_into().expect("fixed slice"),
        ))
        .map_err(|_| Error::Integrity("staged value length exceeds this platform".into()))?;
        let end = INDEX_HEADER
            .checked_add(namespace_len)
            .and_then(|n| n.checked_add(key_len))
            .ok_or(Error::Integrity("staged index row length overflow".into()))?;
        if end != bytes.len() {
            return Err(Error::Integrity(
                "invalid staged record index address".into(),
            ));
        }
        Ok(Incoming {
            value: StagedValue {
                offset: u64::from_be_bytes(bytes[9..17].try_into().expect("fixed slice")),
                len: value_len,
                digest: ContentId::from_bytes(bytes[25..57].try_into().expect("fixed slice")),
            },
            address: RecordAddress {
                namespace: bytes[INDEX_HEADER..INDEX_HEADER + namespace_len].into(),
                key: bytes[INDEX_HEADER + namespace_len..].into(),
            },
        })
    }

    fn decode_row(key: &[u8], value: &[u8]) -> Result<(ElementId, Incoming)> {
        let key: [u8; 16] = key
            .try_into()
            .map_err(|_| Error::Integrity("invalid staged record index key".into()))?;
        Ok((ElementId::from_bytes(key), Self::decode(value)?))
    }

    fn decode_row_charged(
        key: &[u8],
        value: &[u8],
        cx: &mut OperationContext<'_>,
        outstanding: &mut usize,
    ) -> Result<(ElementId, Incoming, usize)> {
        let address_bytes = value
            .len()
            .checked_sub(INDEX_HEADER)
            .ok_or(Error::Integrity("invalid staged record index row".into()))?;
        let charge = add(address_bytes, size_of::<Incoming>())?;
        cx.reserve_staging(charge)?;
        let next_outstanding = match outstanding.checked_add(charge) {
            Some(value) => value,
            None => {
                cx.release_staging(charge)?;
                return Err(Error::Limit("staged record index bytes"));
            }
        };
        match Self::decode_row(key, value) {
            Ok((id, incoming)) => {
                *outstanding = next_outstanding;
                Ok((id, incoming, charge))
            }
            Err(error) => {
                cx.release_staging(charge)?;
                Err(error)
            }
        }
    }

    fn release_decoded_row(
        charge: usize,
        cx: &mut OperationContext<'_>,
        outstanding: &mut usize,
    ) -> Result<()> {
        cx.release_staging(charge)?;
        *outstanding = outstanding
            .checked_sub(charge)
            .ok_or(Error::Invalid("staged row reservation underflow".into()))?;
        Ok(())
    }

    fn reader(&self) -> Result<DiskIndexReader> {
        let transaction = self.database.begin_read()?;
        let table = transaction.open_table(INDEX)?;
        let expected =
            u64::try_from(self.count).map_err(|_| Error::Limit("staged adapter records"))?;
        if table.len()? != expected {
            return Err(Error::Integrity(
                "staged record index row count mismatch".into(),
            ));
        }
        Ok(DiskIndexReader {
            _transaction: transaction,
            table,
        })
    }

    fn insert(
        &mut self,
        id: ElementId,
        address: RecordAddressRef<'_>,
        value: StagedValue,
        cx: &mut OperationContext<'_>,
    ) -> Result<()> {
        if self.pending.contains_key(&id) {
            return Err(invalid("duplicate or colliding staged record address"));
        }
        let address_bytes = add(address.namespace.len(), address.key.len())?;
        // The shared staging cap includes both the persistent logical index
        // size and the bounded in-memory batch used to write it.
        // Include both the encoded value and redb's 128-bit table key.
        let logical = add(add(INDEX_HEADER, address_bytes)?, INDEX_KEY_BYTES)?;
        let next_logical_bytes = self
            .logical_bytes
            .checked_add(logical)
            .ok_or(Error::Limit("staged record index bytes"))?;
        let pending = add(
            address_bytes,
            size_of::<Incoming>() + size_of::<ElementId>() + 64,
        )?;
        let next_pending_bytes = self
            .pending_bytes
            .checked_add(pending)
            .ok_or(Error::Limit("staged record index bytes"))?;
        let next_count = self
            .count
            .checked_add(1)
            .ok_or(Error::Limit("staged adapter records"))?;
        // Admit the row and its pending in-memory representation together so
        // a cap refusal cannot leave a partial reservation in the operation.
        cx.reserve_staging(add(logical, pending)?)?;
        // Copy caller-owned address bytes only after both their eventual index
        // row and in-memory batch representation have passed the shared cap.
        let incoming = Incoming {
            address: RecordAddress {
                namespace: address.namespace.into(),
                key: address.key.into(),
            },
            value,
        };
        self.logical_bytes = next_logical_bytes;
        self.pending_bytes = next_pending_bytes;
        self.pending.insert(id, incoming);
        self.count = next_count;
        if self.pending.len() >= INDEX_BATCH {
            self.flush(cx)?;
        }
        Ok(())
    }

    fn staging_reserved(&self) -> Result<usize> {
        add(self.logical_bytes, self.pending_bytes)
    }

    fn flush(&mut self, cx: &mut OperationContext<'_>) -> Result<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let mut write = self.database.begin_write()?;
        // This scratch database is private to the in-flight operation and is
        // discarded on exit; transaction visibility is needed, crash
        // durability is not.
        write.set_durability(Durability::None)?;
        {
            let mut table = write.open_table(INDEX)?;
            for (&id, incoming) in &self.pending {
                cx.check()?;
                let key = id.as_bytes();
                let encoded_len = add(
                    add(
                        INDEX_HEADER,
                        add(incoming.address.namespace.len(), incoming.address.key.len())?,
                    )?,
                    INDEX_KEY_BYTES,
                )?;
                cx.reserve_staging(encoded_len)?;
                let inserted: Result<()> = (|| {
                    let value = Self::encode(incoming)?;
                    if let Some(existing) = table.insert(key.as_slice(), value.as_slice())? {
                        let existing = Self::decode(existing.value())?;
                        let same = existing.address.namespace == incoming.address.namespace
                            && existing.address.key == incoming.address.key;
                        return Err(invalid(if same {
                            "duplicate staged record address"
                        } else {
                            "colliding staged record addresses"
                        }));
                    }
                    Ok(())
                })();
                let released = cx.release_staging(encoded_len);
                inserted?;
                released?;
            }
        }
        write.commit()?;
        let released = std::mem::take(&mut self.pending_bytes);
        self.pending.clear();
        cx.release_staging(released)?;
        Ok(())
    }

    fn visit(
        &self,
        cx: &mut OperationContext<'_>,
        visitor: &mut dyn FnMut(ElementId, &Incoming, &mut OperationContext<'_>) -> Result<()>,
    ) -> Result<()> {
        let index = self.reader()?;
        for row in index.table.iter()? {
            cx.check()?;
            let (key, value) = row?;
            let bytes = value
                .value()
                .len()
                .checked_sub(INDEX_HEADER)
                .ok_or(Error::Integrity("invalid staged record index row".into()))?;
            let retained = add(bytes, size_of::<Incoming>())?;
            cx.reserve_staging(retained)?;
            let incoming_result = Self::decode_row(key.value(), value.value());
            let result = incoming_result.and_then(|(id, incoming)| visitor(id, &incoming, cx));
            let released = cx.release_staging(retained);
            result?;
            released?;
        }
        Ok(())
    }

    fn finish(&mut self, cx: &mut OperationContext<'_>) -> Result<()> {
        self.flush(cx)?;
        drop(self.reader()?);
        cx.check()
    }
}

/// Disk-backed sparse delta produced when replacing a complete model
/// projection. Only changed/deleted records occupy this second index.
struct DiskChanges {
    database: Database,
    _directory: tempfile::TempDir,
    count: usize,
    pending: BTreeMap<ElementId, StagedChange>,
    logical_bytes: usize,
    pending_bytes: usize,
}

impl DiskChanges {
    fn new(parent: &Path) -> Result<Self> {
        let directory = private_temp::directory("bimv-change-index-", Some(parent))?;
        let database = Database::create(directory.path().join("changes.redb"))?;
        {
            let mut write = database.begin_write()?;
            write.set_durability(Durability::None)?;
            {
                let _table = write.open_table(CHANGES)?;
            }
            write.commit()?;
        }
        Ok(Self {
            database,
            _directory: directory,
            count: 0,
            pending: BTreeMap::new(),
            logical_bytes: 0,
            pending_bytes: 0,
        })
    }

    fn encode(change: StagedChange) -> Result<Vec<u8>> {
        if change.expected.is_none() && change.value.is_none() {
            return Err(invalid("staged change cannot be an absent-to-absent no-op"));
        }
        let mut bytes = Vec::with_capacity(CHANGE_HEADER);
        bytes.push(1);
        let flags = u8::from(change.expected.is_some()) | (u8::from(change.value.is_some()) << 1);
        bytes.push(flags);
        bytes.extend_from_slice(
            change
                .expected
                .map_or([0; 32], |id| *id.as_bytes())
                .as_slice(),
        );
        if let Some(value) = change.value {
            let len =
                u64::try_from(value.len).map_err(|_| Error::Limit("staged change value bytes"))?;
            bytes.extend_from_slice(&value.offset.to_be_bytes());
            bytes.extend_from_slice(&len.to_be_bytes());
            bytes.extend_from_slice(value.digest.as_bytes());
        } else {
            bytes.extend_from_slice(&[0; 48]);
        }
        Ok(bytes)
    }

    fn decode(bytes: &[u8]) -> Result<StagedChange> {
        if bytes.len() != CHANGE_HEADER || bytes[0] != 1 || bytes[1] & !3 != 0 || bytes[1] == 0 {
            return Err(Error::Integrity("invalid staged change index row".into()));
        }
        let expected_bytes: [u8; 32] = bytes[2..34].try_into().expect("fixed slice");
        let expected = if bytes[1] & 1 != 0 {
            Some(ContentId::from_bytes(expected_bytes))
        } else {
            if expected_bytes != [0; 32] {
                return Err(Error::Integrity("invalid staged change preimage".into()));
            }
            None
        };
        let value_bytes = &bytes[34..];
        let value = if bytes[1] & 2 != 0 {
            Some(StagedValue {
                offset: u64::from_be_bytes(value_bytes[..8].try_into().expect("fixed slice")),
                len: usize::try_from(u64::from_be_bytes(
                    value_bytes[8..16].try_into().expect("fixed slice"),
                ))
                .map_err(|_| Error::Integrity("staged change length exceeds platform".into()))?,
                digest: ContentId::from_bytes(value_bytes[16..48].try_into().expect("fixed slice")),
            })
        } else {
            if value_bytes != [0; 48] {
                return Err(Error::Integrity("invalid staged change value".into()));
            }
            None
        };
        Ok(StagedChange { expected, value })
    }

    fn insert(
        &mut self,
        id: ElementId,
        change: StagedChange,
        cx: &mut OperationContext<'_>,
    ) -> Result<()> {
        if self.pending.contains_key(&id) {
            return Err(invalid("duplicate staged change identity"));
        }
        let logical = add(CHANGE_HEADER, CHANGE_KEY_BYTES)?;
        let next_logical_bytes = self
            .logical_bytes
            .checked_add(logical)
            .ok_or(Error::Limit("staged change index bytes"))?;
        let pending_bytes = size_of::<StagedChange>() + size_of::<ElementId>() + 64;
        let next_pending_bytes = self
            .pending_bytes
            .checked_add(pending_bytes)
            .ok_or(Error::Limit("staged change index bytes"))?;
        let next_count = self
            .count
            .checked_add(1)
            .ok_or(Error::Limit("staged adapter changes"))?;
        cx.reserve_staging(add(logical, pending_bytes)?)?;
        self.logical_bytes = next_logical_bytes;
        self.pending_bytes = next_pending_bytes;
        self.pending.insert(id, change);
        self.count = next_count;
        if self.pending.len() >= INDEX_BATCH {
            self.flush(cx)?;
        }
        Ok(())
    }

    fn flush(&mut self, cx: &mut OperationContext<'_>) -> Result<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let mut write = self.database.begin_write()?;
        write.set_durability(Durability::None)?;
        {
            let mut table = write.open_table(CHANGES)?;
            for (&id, &change) in &self.pending {
                cx.check()?;
                let key = id.as_bytes();
                cx.reserve_staging(CHANGE_HEADER + CHANGE_KEY_BYTES)?;
                let encoded: Result<()> = (|| {
                    let value = Self::encode(change)?;
                    if table.insert(key.as_slice(), value.as_slice())?.is_some() {
                        return Err(invalid("duplicate staged change identity"));
                    }
                    Ok(())
                })();
                let released = cx.release_staging(CHANGE_HEADER + CHANGE_KEY_BYTES);
                encoded?;
                released?;
            }
        }
        write.commit()?;
        let released = std::mem::take(&mut self.pending_bytes);
        self.pending.clear();
        cx.release_staging(released)?;
        Ok(())
    }

    fn finish(&mut self, cx: &mut OperationContext<'_>) -> Result<()> {
        self.flush(cx)?;
        self.verify_count()?;
        cx.check()
    }

    fn staging_reserved(&self) -> Result<usize> {
        add(self.logical_bytes, self.pending_bytes)
    }

    fn verify_count(&self) -> Result<()> {
        let read = self.database.begin_read()?;
        let table = read.open_table(CHANGES)?;
        let expected =
            u64::try_from(self.count).map_err(|_| Error::Limit("staged adapter changes"))?;
        if table.len()? != expected {
            return Err(Error::Integrity(
                "staged change index row count mismatch".into(),
            ));
        }
        Ok(())
    }
}

impl StagedChanges for DiskChanges {
    fn len(&self) -> usize {
        self.count
    }

    fn visit(
        &self,
        cx: &mut OperationContext<'_>,
        visitor: &mut dyn FnMut(ElementId, StagedChange, &mut OperationContext<'_>) -> Result<()>,
    ) -> Result<()> {
        let read = self.database.begin_read()?;
        let table = read.open_table(CHANGES)?;
        let expected =
            u64::try_from(self.count).map_err(|_| Error::Limit("staged adapter changes"))?;
        if table.len()? != expected {
            return Err(Error::Integrity(
                "staged change index row count mismatch".into(),
            ));
        }
        for row in table.iter()? {
            cx.check()?;
            let (key, value) = row?;
            let key: [u8; 16] = key
                .value()
                .try_into()
                .map_err(|_| Error::Integrity("invalid staged change index key".into()))?;
            visitor(ElementId::from_bytes(key), Self::decode(value.value())?, cx)?;
        }
        Ok(())
    }
}

impl StagedChanges for DiskIndex {
    fn len(&self) -> usize {
        self.count
    }

    fn visit(
        &self,
        cx: &mut OperationContext<'_>,
        visitor: &mut dyn FnMut(ElementId, StagedChange, &mut OperationContext<'_>) -> Result<()>,
    ) -> Result<()> {
        DiskIndex::visit(self, cx, &mut |id, incoming, cx| {
            visitor(
                id,
                StagedChange {
                    expected: None,
                    value: Some(incoming.value),
                },
                cx,
            )
        })
    }
}

/// Merge the adapter manifest into the ordered record stream without building
/// a second map. The manifest is a reserved record ID and may not shadow an
/// adapter-provided record.
struct ImportChanges<'a> {
    index: &'a DiskIndex,
    manifest: StagedChange,
}

impl StagedChanges for ImportChanges<'_> {
    fn len(&self) -> usize {
        self.index.len() + 1
    }

    fn visit(
        &self,
        cx: &mut OperationContext<'_>,
        visitor: &mut dyn FnMut(ElementId, StagedChange, &mut OperationContext<'_>) -> Result<()>,
    ) -> Result<()> {
        let manifest_id = codec::manifest_id();
        let mut emitted = false;
        self.index.visit(cx, &mut |id, incoming, cx| {
            if id == manifest_id {
                return Err(invalid("adapter record collides with reserved manifest"));
            }
            if !emitted && manifest_id < id {
                visitor(manifest_id, self.manifest, cx)?;
                emitted = true;
            }
            visitor(
                id,
                StagedChange {
                    expected: None,
                    value: Some(incoming.value),
                },
                cx,
            )
        })?;
        if !emitted {
            visitor(manifest_id, self.manifest, cx)?;
        }
        Ok(())
    }
}

/// A revision declaration checked for staged replacement. The records are
/// verified during replacement, before any changes can be published.
pub struct ReplacementBase<'repo> {
    repository: &'repo Repository,
    revision: ContentId,
    declaration: AdapterDeclaration,
    declaration_id: ContentId,
    capabilities: LocalDraftCapabilities,
}

impl<'repo> ReplacementBase<'repo> {
    pub fn open(
        repository: &'repo Repository,
        revision: ContentId,
        expected: &AdapterDescriptor,
        cx: &mut OperationContext<'_>,
    ) -> Result<Self> {
        cx.check()?;
        repository.check_storage_health()?;
        let capabilities = repository.local_draft_capabilities()?;
        let (declaration_id, declaration) = read_revision_declaration(repository, revision, cx)?
            .ok_or_else(|| invalid("missing generic adapter declaration"))?;
        if &declaration.descriptor != expected {
            return Err(invalid(
                "replacement predecessor has a different adapter descriptor",
            ));
        }
        let base = Self {
            repository,
            revision,
            declaration,
            declaration_id,
            capabilities,
        };
        base.ready(cx)?;
        Ok(base)
    }

    fn from_snapshot(snapshot: &NativeRecordSnapshot<'repo>) -> Self {
        Self {
            repository: snapshot.repository,
            revision: snapshot.revision,
            declaration: snapshot.declaration.clone(),
            declaration_id: snapshot.declaration_id,
            capabilities: snapshot.capabilities,
        }
    }

    fn ready(&self, cx: &OperationContext<'_>) -> Result<()> {
        cx.check()?;
        self.repository.check_storage_health()?;
        self.repository
            .check_local_draft_capabilities(self.capabilities)
    }
}

/// Stage a complete generic projection on private scratch storage. The
/// caller checks adapter-specific invariants before committing the records.
pub struct StagedRecordSave {
    scope: OperationScope,
    spool: DraftSpool,
    index: DiskIndex,
    maximum_records: usize,
    failed: bool,
}

impl StagedRecordSave {
    pub fn new(
        scratch_directory: &Path,
        max_disk_bytes: usize,
        max_records: usize,
        cx: &OperationContext<'_>,
    ) -> Result<Self> {
        cx.check()?;
        Ok(Self {
            scope: cx.scope(),
            spool: DraftSpool::new(scratch_directory, max_disk_bytes)?,
            index: DiskIndex::new(scratch_directory)?,
            maximum_records: max_records.min(cx.remaining_records()),
            failed: false,
        })
    }

    fn ready(&self, cx: &OperationContext<'_>) -> Result<()> {
        check_scope(cx, &self.scope)?;
        if self.failed {
            return Err(invalid("adapter source ignored a staged record refusal"));
        }
        Ok(())
    }

    fn stage(
        &mut self,
        record: RecordRef<'_>,
        deferred: bool,
        cx: &mut OperationContext<'_>,
    ) -> Result<()> {
        self.ready(cx)?;
        if self.index.len() >= self.maximum_records {
            return Err(Error::Limit("staged adapter records"));
        }
        let id = codec::record_id(record.address, cx)?;
        codec::with_encoded_record(record, cx, |encoded, cx| {
            cx.charge_work(encoded.len())?;
            let value = if deferred {
                StagedValue {
                    offset: DEFERRED_OFFSET,
                    len: encoded.len(),
                    digest: crate::draft::blob_id(encoded),
                }
            } else {
                self.spool.append(encoded)?
            };
            self.index.insert(id, record.address, value, cx)?;
            Ok(())
        })
    }

    /// Discard this in-progress projection and release its exact retained
    /// index and batch staging charges. The operation context must be the one
    /// used to stage the records.
    pub fn discard(self, cx: &mut OperationContext<'_>) -> Result<()> {
        check_scope(cx, &self.scope)?;
        let staging = self.index.staging_reserved()?;
        drop(self);
        cx.release_staging(staging)
    }

    /// Save a projection as the first revision of an empty local draft branch.
    pub fn import(
        mut self,
        repository: &Repository,
        request: &ImportModel<'_>,
        cx: &mut OperationContext<'_>,
    ) -> Result<Receipt> {
        let mut import_staging = 0;
        let result = self.import_inner(repository, request, cx, &mut import_staging);
        let index_staging = self.index.staging_reserved();
        drop(self);
        let cleanup = index_staging
            .and_then(|bytes| add(bytes, import_staging))
            .and_then(|bytes| cx.release_staging(bytes));
        match result {
            Ok(receipt) => {
                // Do not turn an acknowledged durable commit into an apparent
                // failure if internal accounting cleanup itself is damaged.
                let _ = cleanup;
                Ok(receipt)
            }
            Err(error) => {
                let _ = cleanup;
                Err(error)
            }
        }
    }

    fn import_inner(
        &mut self,
        repository: &Repository,
        request: &ImportModel<'_>,
        cx: &mut OperationContext<'_>,
        import_staging: &mut usize,
    ) -> Result<Receipt> {
        self.ready(cx)?;
        repository.check_storage_health()?;
        let capabilities = repository.local_draft_capabilities()?;
        if request.declaration.project != repository.project() {
            return Err(invalid("adapter declaration belongs to another project"));
        }
        self.index.finish(cx)?;
        let manifest = codec::encode_declaration(request.declaration, cx)?;
        let manifest = self.spool.append(&manifest)?;
        cx.reserve_staging(CHANGE_BYTES)?;
        *import_staging = CHANGE_BYTES;
        let changes = ImportChanges {
            index: &self.index,
            manifest: StagedChange {
                expected: None,
                value: Some(manifest),
            },
        };
        let receipt = repository.commit_staged_draft(
            ModelRequest {
                branch: request.branch,
                transaction: request.transaction,
                expected_head: None,
                changes: &[],
                message: request.message,
            },
            capabilities,
            &mut self.spool,
            &changes,
            cx,
        )?;
        if receipt.replayed {
            self.verify_replay(repository, receipt.revision, request.declaration, None, cx)?;
        }
        Ok(receipt)
    }

    /// Save only changed records against an exact, checked predecessor.
    pub fn replace(
        self,
        snapshot: &NativeRecordSnapshot<'_>,
        branch: &str,
        transaction: TransactionId,
        message: &str,
        cx: &mut OperationContext<'_>,
    ) -> Result<Option<Receipt>> {
        self.replace_revision(
            &ReplacementBase::from_snapshot(snapshot),
            branch,
            transaction,
            message,
            cx,
        )
    }

    /// Replace a checked projection from a repeatable, random-access source.
    /// A complete visit indexes addresses and commitments; only new and changed
    /// values are written to the payload spool. Point reads must agree with the
    /// indexed commitments and compare equal byte-for-byte to retained values
    /// before treating an address as unchanged.
    pub fn replace_from_source(
        self,
        snapshot: &NativeRecordSnapshot<'_>,
        branch: &str,
        transaction: TransactionId,
        message: &str,
        source: &dyn RecordSource,
        cx: &mut OperationContext<'_>,
    ) -> Result<Option<Receipt>> {
        self.replace_revision_from_source(
            &ReplacementBase::from_snapshot(snapshot),
            branch,
            transaction,
            message,
            source,
            cx,
        )
    }

    /// Verify the predecessor while comparing the staged projection.
    pub fn replace_revision(
        self,
        base: &ReplacementBase<'_>,
        branch: &str,
        transaction: TransactionId,
        message: &str,
        cx: &mut OperationContext<'_>,
    ) -> Result<Option<Receipt>> {
        self.replace_staged(base, branch, transaction, message, None, cx)
    }

    /// Verify the predecessor while comparing an indexed replacement source.
    pub fn replace_revision_from_source(
        mut self,
        base: &ReplacementBase<'_>,
        branch: &str,
        transaction: TransactionId,
        message: &str,
        source: &dyn RecordSource,
        cx: &mut OperationContext<'_>,
    ) -> Result<Option<Receipt>> {
        let staged = (|| {
            self.ready(cx)?;
            if self.index.len() != 0 {
                return Err(invalid(
                    "indexed replacement requires an empty staging area",
                ));
            }
            source.visit(&mut SourceIndex(&mut self), cx)?;
            self.ready(cx)
        })();
        if let Err(error) = staged {
            let _ = self.discard(cx);
            return Err(error);
        }
        self.replace_staged(base, branch, transaction, message, Some(source), cx)
    }

    fn replace_staged(
        mut self,
        base: &ReplacementBase<'_>,
        branch: &str,
        transaction: TransactionId,
        message: &str,
        source: Option<&dyn RecordSource>,
        cx: &mut OperationContext<'_>,
    ) -> Result<Option<Receipt>> {
        let request = ModelRequest {
            branch,
            transaction,
            expected_head: Some(base.revision),
            changes: &[],
            message,
        };
        let mut outstanding_rows = 0;
        let result = self.replace_inner(base, request, source, cx, &mut outstanding_rows);
        let index_staging = self.index.staging_reserved();
        drop(self);
        let row_cleanup = cx.release_staging(outstanding_rows);
        let index_cleanup = index_staging.and_then(|bytes| cx.release_staging(bytes));
        let cleanup = row_cleanup.and(index_cleanup);
        match result {
            Ok(Some(receipt)) => {
                let _ = cleanup;
                Ok(Some(receipt))
            }
            Ok(None) => {
                cleanup?;
                Ok(None)
            }
            Err(error) => {
                let _ = cleanup;
                Err(error)
            }
        }
    }

    fn replace_inner(
        &mut self,
        base: &ReplacementBase<'_>,
        request: ModelRequest<'_>,
        source: Option<&dyn RecordSource>,
        cx: &mut OperationContext<'_>,
        outstanding_rows: &mut usize,
    ) -> Result<Option<Receipt>> {
        self.ready(cx)?;
        base.ready(cx)?;
        self.index.finish(cx)?;
        let mut changes = DiskChanges::new(self.index._directory.path())?;
        let result = (|| -> Result<Option<Receipt>> {
            let index_reader = self.index.reader()?;
            let mut rows = index_reader.table.iter()?;
            let mut next_index = |cx: &mut OperationContext<'_>,
                                  outstanding: &mut usize|
             -> Result<Option<_>> {
                let Some(row) = rows.next() else {
                    return Ok(None);
                };
                let (key, value) = row?;
                DiskIndex::decode_row_charged(key.value(), value.value(), cx, outstanding).map(Some)
            };
            let mut staged_row = next_index(cx, outstanding_rows)?;
            self.spool.with_buffer(cx, |spool, buffer, cx| {
                visit_declared_records(
                    base.repository,
                    base.revision,
                    base.declaration_id,
                    cx,
                    |id, digest, record, bytes, cx| {
                        cx.charge_work(bytes.len())?;
                        while staged_row
                            .as_ref()
                            .is_some_and(|(staged_id, _, _)| *staged_id < id)
                        {
                            cx.check()?;
                            let (staged_id, incoming, charge) =
                                staged_row.take().expect("row was checked");
                            let value = incoming.materialize(source, spool, cx)?;
                            changes.insert(
                                staged_id,
                                StagedChange {
                                    expected: None,
                                    value: Some(value),
                                },
                                cx,
                            )?;
                            DiskIndex::release_decoded_row(charge, cx, outstanding_rows)?;
                            staged_row = next_index(cx, outstanding_rows)?;
                        }
                        let incoming = if staged_row
                            .as_ref()
                            .is_some_and(|(staged_id, _, _)| *staged_id == id)
                        {
                            let (_, incoming, charge) = staged_row.take().expect("row was checked");
                            if incoming.address.as_ref() != record.address {
                                return Err(invalid("staged adapter address collision"));
                            }
                            Some((incoming, charge))
                        } else {
                            None
                        };
                        if let Some((incoming, charge)) = incoming {
                            if incoming.matches(
                                source,
                                spool,
                                buffer,
                                (record, bytes, digest),
                                cx,
                            )? {
                                DiskIndex::release_decoded_row(charge, cx, outstanding_rows)?;
                                staged_row = next_index(cx, outstanding_rows)?;
                                return Ok(());
                            }
                            let value = incoming.materialize(source, spool, cx)?;
                            changes.insert(
                                id,
                                StagedChange {
                                    expected: Some(digest),
                                    value: Some(value),
                                },
                                cx,
                            )?;
                            DiskIndex::release_decoded_row(charge, cx, outstanding_rows)?;
                            staged_row = next_index(cx, outstanding_rows)?;
                        } else {
                            changes.insert(
                                id,
                                StagedChange {
                                    expected: Some(digest),
                                    value: None,
                                },
                                cx,
                            )?;
                        }
                        Ok(())
                    },
                )
            })?;
            base.ready(cx)?;
            while let Some((id, incoming, charge)) = staged_row.take() {
                cx.check()?;
                let value = incoming.materialize(source, &mut self.spool, cx)?;
                changes.insert(
                    id,
                    StagedChange {
                        expected: None,
                        value: Some(value),
                    },
                    cx,
                )?;
                DiskIndex::release_decoded_row(charge, cx, outstanding_rows)?;
                staged_row = next_index(cx, outstanding_rows)?;
            }
            changes.finish(cx)?;
            if changes.len() == 0 {
                return Ok(None);
            }
            let repository = base.repository;
            let receipt = repository.commit_staged_draft(
                request,
                base.capabilities,
                &mut self.spool,
                &changes,
                cx,
            )?;
            if receipt.replayed {
                self.verify_replay(repository, receipt.revision, &base.declaration, source, cx)?;
            }
            Ok(Some(receipt))
        })();
        let changes_staging = changes.staging_reserved();
        drop(changes);
        let cleanup = changes_staging.and_then(|bytes| cx.release_staging(bytes));
        match result {
            Ok(Some(receipt)) => {
                let _ = cleanup;
                Ok(Some(receipt))
            }
            Ok(None) => {
                cleanup?;
                Ok(None)
            }
            Err(error) => {
                let _ = cleanup;
                Err(error)
            }
        }
    }

    fn verify_replay(
        &mut self,
        repository: &Repository,
        revision: ContentId,
        declaration: &AdapterDeclaration,
        source: Option<&dyn RecordSource>,
        cx: &mut OperationContext<'_>,
    ) -> Result<()> {
        let mut outstanding_rows = 0;
        let result = self.verify_replay_inner(
            repository,
            revision,
            declaration,
            source,
            cx,
            &mut outstanding_rows,
        );
        let cleanup = cx.release_staging(outstanding_rows);
        match result {
            Ok(()) => cleanup,
            Err(error) => {
                let _ = cleanup;
                Err(error)
            }
        }
    }

    fn verify_replay_inner(
        &mut self,
        repository: &Repository,
        revision: ContentId,
        declaration: &AdapterDeclaration,
        source: Option<&dyn RecordSource>,
        cx: &mut OperationContext<'_>,
        outstanding_rows: &mut usize,
    ) -> Result<()> {
        repository.check_storage_health()?;
        let capabilities = repository.local_draft_capabilities()?;
        let (declaration_id, actual) = read_revision_declaration(repository, revision, cx)?
            .ok_or_else(|| invalid("missing generic adapter declaration"))?;
        if &actual != declaration {
            return Err(Error::Integrity("staged replay projection mismatch".into()));
        }
        let index_reader = self.index.reader()?;
        let mut rows = index_reader.table.iter()?;
        let mut next_index =
            |cx: &mut OperationContext<'_>, outstanding: &mut usize| -> Result<Option<_>> {
                let Some(row) = rows.next() else {
                    return Ok(None);
                };
                let (key, value) = row?;
                DiskIndex::decode_row_charged(key.value(), value.value(), cx, outstanding).map(Some)
            };
        let mut staged_row = next_index(cx, outstanding_rows)?;
        self.spool
            .with_buffer(cx, |spool, buffer, cx| {
                visit_declared_records(
                    repository,
                    revision,
                    declaration_id,
                    cx,
                    |id, blob, record, bytes, cx| {
                        cx.charge_work(bytes.len())?;
                        let Some((staged_id, incoming, charge)) = staged_row.take() else {
                            return Err(Error::Integrity("staged replay record missing".into()));
                        };
                        let matches = staged_id == id
                            && incoming.address.as_ref() == record.address
                            && incoming.matches(
                                source,
                                spool,
                                buffer,
                                (record, bytes, blob),
                                cx,
                            )?;
                        DiskIndex::release_decoded_row(charge, cx, outstanding_rows)?;
                        if !matches {
                            return Err(Error::Integrity("staged replay record mismatch".into()));
                        }
                        staged_row = next_index(cx, outstanding_rows)?;
                        Ok(())
                    },
                )
            })
            .and_then(|()| {
                if staged_row.is_some() {
                    return Err(Error::Integrity("staged replay has extra records".into()));
                }
                repository.check_local_draft_capabilities(capabilities)?;
                repository.check_storage_health()?;
                cx.check()
            })
    }
}

impl RecordSink for StagedRecordSave {
    fn record(&mut self, record: RecordRef<'_>, cx: &mut OperationContext<'_>) -> Result<()> {
        let result = self.stage(record, false, cx);
        self.failed |= result.is_err();
        result
    }
}

struct SourceIndex<'a>(&'a mut StagedRecordSave);

impl RecordSink for SourceIndex<'_> {
    fn record(&mut self, record: RecordRef<'_>, cx: &mut OperationContext<'_>) -> Result<()> {
        let result = self.0.stage(record, true, cx);
        self.0.failed |= result.is_err();
        result
    }
}

const CHANGE_BYTES: usize = size_of::<StagedChange>() + size_of::<ElementId>() + 64;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapter::{Clock, NeverCancelled, OperationLimits};
    use std::time::Duration;

    struct Still;
    impl Clock for Still {
        fn now(&self) -> Duration {
            Duration::ZERO
        }
    }

    fn context(limits: OperationLimits) -> OperationContext<'static> {
        // The clock and cancellation token are static zero-sized values.
        static CLOCK: Still = Still;
        static CANCELLATION: NeverCancelled = NeverCancelled;
        OperationContext::new(limits, &CLOCK, &CANCELLATION).unwrap()
    }

    fn incoming(key: Vec<u8>) -> Incoming {
        Incoming {
            address: RecordAddress {
                namespace: b"test".to_vec(),
                key,
            },
            value: StagedValue {
                offset: 0,
                len: 0,
                digest: ContentId::hash(b""),
            },
        }
    }

    fn insert_test_row(
        index: &mut DiskIndex,
        id: ElementId,
        incoming: Incoming,
        cx: &mut OperationContext<'_>,
    ) -> Result<()> {
        index.insert(id, incoming.address.as_ref(), incoming.value, cx)
    }

    #[test]
    fn indexed_replacement_spools_only_changed_records_and_refuses_source_drift() {
        use crate::adapter::{ModelAdapter, opaque::OpaqueAdapter};

        struct Source<'a> {
            large: &'a [u8],
            drift_at: Option<&'a [u8]>,
        }
        impl RecordSource for Source<'_> {
            fn visit(&self, out: &mut dyn RecordSink, cx: &mut OperationContext<'_>) -> Result<()> {
                for (key, value) in [(b"large".as_slice(), self.large), (b"small", b"new")] {
                    out.record(
                        RecordRef {
                            address: RecordAddressRef {
                                namespace: b"test",
                                key,
                            },
                            value,
                        },
                        cx,
                    )?;
                }
                Ok(())
            }
            fn read(
                &self,
                address: RecordAddressRef<'_>,
                out: &mut dyn RecordSink,
                cx: &mut OperationContext<'_>,
            ) -> Result<bool> {
                let value = match address.key {
                    key if Some(key) == self.drift_at => b"bad".as_slice(),
                    b"large" => self.large,
                    b"small" => b"new",
                    _ => return Ok(false),
                };
                out.record(RecordRef { address, value }, cx)?;
                Ok(true)
            }
        }
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("repository");
        let project = crate::ProjectId::from_bytes([32; 16]);
        let repository = Repository::create(&root, project).unwrap();
        let declaration = AdapterDeclaration {
            project,
            lineage: Vec::new(),
            descriptor: OpaqueAdapter::default().descriptor().clone(),
        };
        let mut cx = context(OperationLimits::default());
        let large = [37; 4096];
        let mut initial = StagedRecordSave::new(&root, 8192, 2, &cx).unwrap();
        for (key, value) in [(b"large".as_slice(), large.as_slice()), (b"small", b"old")] {
            initial
                .record(
                    RecordRef {
                        address: RecordAddressRef {
                            namespace: b"test",
                            key,
                        },
                        value,
                    },
                    &mut cx,
                )
                .unwrap();
        }
        let first = initial
            .import(
                &repository,
                &ImportModel {
                    branch: "main",
                    transaction: TransactionId::from_bytes([1; 16]),
                    declaration: &declaration,
                    message: "Base",
                },
                &mut cx,
            )
            .unwrap();
        let snapshot = NativeRecordSnapshot::open(&repository, first.revision, &mut cx).unwrap();
        let transaction = TransactionId::from_bytes([2; 16]);
        for key in [b"small".as_slice(), b"large"] {
            let source = Source {
                large: &large,
                drift_at: Some(key),
            };
            let result = StagedRecordSave::new(&root, 128, 2, &cx)
                .unwrap()
                .replace_from_source(&snapshot, "main", transaction, "Replace", &source, &mut cx);
            assert!(matches!(result, Err(Error::Integrity(_))));
            assert_eq!(repository.head("main").unwrap(), Some(first.revision));
        }
        let source = Source {
            large: &large,
            drift_at: None,
        };
        let save = |cx: &mut OperationContext<'_>| {
            StagedRecordSave::new(&root, 128, 2, cx)
                .unwrap()
                .replace_from_source(&snapshot, "main", transaction, "Replace", &source, cx)
                .unwrap()
                .unwrap()
        };
        let receipt = save(&mut cx);
        assert!(!receipt.replayed);
        let retry = save(&mut cx);
        assert!(retry.replayed);
        assert_eq!(retry.revision, receipt.revision);

        let mut replay = StagedRecordSave::new(&root, 128, 2, &cx).unwrap();
        source
            .visit(&mut SourceIndex(&mut replay), &mut cx)
            .unwrap();
        replay.index.finish(&mut cx).unwrap();
        let before_replay = cx.work().records;
        replay
            .verify_replay(
                &repository,
                receipt.revision,
                &declaration,
                Some(&source),
                &mut cx,
            )
            .unwrap();
        // One verification visit per retained record. The declaration is
        // charged separately.
        assert_eq!(cx.work().records - before_replay, 2);
        replay.discard(&mut cx).unwrap();
    }

    #[test]
    fn disk_index_scans_ordered_rows_across_batch_flushes() {
        let directory = tempfile::tempdir().unwrap();
        let mut index = DiskIndex::new(directory.path()).unwrap();
        let mut cx = context(OperationLimits::default());
        for n in 0..INDEX_BATCH + 2 {
            insert_test_row(
                &mut index,
                ElementId::from_bytes((n as u128).to_be_bytes()),
                incoming((n as u64).to_be_bytes().to_vec()),
                &mut cx,
            )
            .unwrap();
        }
        index.finish(&mut cx).unwrap();
        let mut count = 0;
        let mut previous = None;
        index
            .visit(&mut cx, &mut |id, _, _| {
                assert!(previous.is_none_or(|last| last < id));
                previous = Some(id);
                count += 1;
                Ok(())
            })
            .unwrap();
        assert_eq!(count, INDEX_BATCH + 2);
    }

    #[test]
    fn disk_index_visit_charges_decoded_address_before_allocation() {
        let directory = tempfile::tempdir().unwrap();
        let mut index = DiskIndex::new(directory.path()).unwrap();
        let mut build = context(OperationLimits::default());
        let address_bytes = b"test".len() + 1;
        insert_test_row(
            &mut index,
            ElementId::from_bytes(0u128.to_be_bytes()),
            incoming(vec![0]),
            &mut build,
        )
        .unwrap();
        index.finish(&mut build).unwrap();

        let persistent = INDEX_HEADER + address_bytes + INDEX_KEY_BYTES;
        let transient = address_bytes + size_of::<Incoming>();
        let required = persistent + transient;
        for cap in [required - 1, required] {
            let mut cx = context(OperationLimits {
                max_staging_bytes: cap,
                ..OperationLimits::default()
            });
            cx.reserve_staging(persistent).unwrap();
            let mut callbacks = 0;
            let result = index.visit(&mut cx, &mut |_, _, _| {
                callbacks += 1;
                Ok(())
            });
            if cap == required {
                result.unwrap();
                assert_eq!(callbacks, 1);
                assert_eq!(cx.work().staging_bytes, persistent);
                assert_eq!(cx.work().peak_staging_bytes, required);
            } else {
                assert!(matches!(result, Err(Error::Limit("adapter staging bytes"))));
                assert_eq!(callbacks, 0, "refusal must precede address allocation/use");
                assert_eq!(cx.work().staging_bytes, persistent);
                assert_eq!(cx.work().peak_staging_bytes, persistent);
            }
        }

        let mut cx = context(OperationLimits {
            max_staging_bytes: required,
            ..OperationLimits::default()
        });
        cx.reserve_staging(persistent).unwrap();
        let result = index.visit(&mut cx, &mut |_, _, _| {
            Err(Error::Invalid("visitor refusal".into()))
        });
        assert!(matches!(result, Err(Error::Invalid(message)) if message == "visitor refusal"));
        assert_eq!(cx.work().staging_bytes, persistent);
    }

    #[test]
    fn direct_index_row_decode_obeys_shared_staging_and_releases_on_error() {
        let value = DiskIndex::encode(&incoming(vec![0])).unwrap();
        let key = ElementId::from_bytes(0u128.to_be_bytes());
        let charge = b"test".len() + 1 + size_of::<Incoming>();

        for cap in [charge - 1, charge] {
            let mut cx = context(OperationLimits {
                max_staging_bytes: cap,
                ..OperationLimits::default()
            });
            let mut outstanding = 0;
            let result =
                DiskIndex::decode_row_charged(key.as_bytes(), &value, &mut cx, &mut outstanding);
            if cap == charge {
                let (_, decoded, retained) = result.unwrap();
                assert_eq!(decoded.address.namespace, b"test");
                assert_eq!(retained, charge);
                assert_eq!(outstanding, charge);
                DiskIndex::release_decoded_row(retained, &mut cx, &mut outstanding).unwrap();
                assert_eq!(cx.work().staging_bytes, 0);
                assert_eq!(outstanding, 0);
            } else {
                assert!(matches!(result, Err(Error::Limit("adapter staging bytes"))));
                assert_eq!(cx.work().staging_bytes, 0);
                assert_eq!(cx.work().peak_staging_bytes, 0);
                assert_eq!(outstanding, 0);
            }
        }

        let mut cx = context(OperationLimits {
            max_staging_bytes: charge,
            ..OperationLimits::default()
        });
        let mut outstanding = 0;
        assert!(matches!(
            DiskIndex::decode_row_charged(b"bad", &value, &mut cx, &mut outstanding),
            Err(Error::Integrity(_))
        ));
        assert_eq!(cx.work().staging_bytes, 0);
        assert_eq!(outstanding, 0);
    }

    #[test]
    fn discard_releases_only_this_save_staging_reservation() {
        let directory = tempfile::tempdir().unwrap();
        let mut cx = context(OperationLimits::default());
        cx.reserve_staging(17).unwrap();
        let mut save = StagedRecordSave::new(directory.path(), 1024, 1, &cx).unwrap();
        save.record(
            RecordRef {
                address: RecordAddressRef {
                    namespace: b"test",
                    key: b"key",
                },
                value: b"value",
            },
            &mut cx,
        )
        .unwrap();
        assert!(cx.work().staging_bytes > 17);
        save.discard(&mut cx).unwrap();
        assert_eq!(cx.work().staging_bytes, 17);
    }

    #[test]
    fn disk_index_rejects_duplicate_from_an_earlier_flushed_batch() {
        let directory = tempfile::tempdir().unwrap();
        let mut index = DiskIndex::new(directory.path()).unwrap();
        let mut cx = context(OperationLimits::default());
        for n in 0..INDEX_BATCH {
            insert_test_row(
                &mut index,
                ElementId::from_bytes((n as u128).to_be_bytes()),
                incoming((n as u64).to_be_bytes().to_vec()),
                &mut cx,
            )
            .unwrap();
        }
        insert_test_row(
            &mut index,
            ElementId::from_bytes(0u128.to_be_bytes()),
            incoming(0u64.to_be_bytes().to_vec()),
            &mut cx,
        )
        .unwrap();
        assert!(index.finish(&mut cx).is_err());
    }

    #[test]
    fn disk_index_rejects_colliding_id_from_an_earlier_flushed_batch() {
        let directory = tempfile::tempdir().unwrap();
        let mut index = DiskIndex::new(directory.path()).unwrap();
        let mut cx = context(OperationLimits::default());
        for n in 0..INDEX_BATCH {
            insert_test_row(
                &mut index,
                ElementId::from_bytes((n as u128).to_be_bytes()),
                incoming((n as u64).to_be_bytes().to_vec()),
                &mut cx,
            )
            .unwrap();
        }
        insert_test_row(
            &mut index,
            ElementId::from_bytes(0u128.to_be_bytes()),
            incoming(b"different-address".to_vec()),
            &mut cx,
        )
        .unwrap();
        assert!(matches!(
            index.finish(&mut cx),
            Err(Error::Invalid(message)) if message.contains("colliding")
        ));
    }

    #[test]
    fn disk_index_rows_share_the_operation_staging_limit() {
        let address_bytes = b"test".len() + 1;
        let logical = INDEX_HEADER + address_bytes + INDEX_KEY_BYTES;
        let pending = address_bytes + size_of::<Incoming>() + size_of::<ElementId>() + 64;
        let required = logical + pending;
        for cap in [required - 1, required] {
            let directory = tempfile::tempdir().unwrap();
            let mut index = DiskIndex::new(directory.path()).unwrap();
            let mut cx = context(OperationLimits {
                max_staging_bytes: cap,
                ..OperationLimits::default()
            });
            let result = insert_test_row(
                &mut index,
                ElementId::from_bytes(0u128.to_be_bytes()),
                incoming(vec![0]),
                &mut cx,
            );
            if cap == required {
                result.unwrap();
                assert_eq!(cx.work().staging_bytes, required);
                assert_eq!(cx.work().peak_staging_bytes, required);
            } else {
                assert!(matches!(result, Err(Error::Limit(_))));
                assert_eq!(cx.work().staging_bytes, 0);
            }
        }
    }

    #[test]
    fn disk_change_rows_share_the_operation_staging_limit_atomically() {
        let logical = CHANGE_HEADER + CHANGE_KEY_BYTES;
        let pending = size_of::<StagedChange>() + size_of::<ElementId>() + 64;
        let required = logical + pending;
        for cap in [required - 1, required] {
            let directory = tempfile::tempdir().unwrap();
            let mut changes = DiskChanges::new(directory.path()).unwrap();
            let mut cx = context(OperationLimits {
                max_staging_bytes: cap,
                ..OperationLimits::default()
            });
            let result = changes.insert(
                ElementId::from_bytes(0u128.to_be_bytes()),
                StagedChange {
                    expected: None,
                    value: Some(StagedValue {
                        offset: 0,
                        len: 0,
                        digest: ContentId::hash(b""),
                    }),
                },
                &mut cx,
            );
            if cap == required {
                result.unwrap();
                assert_eq!(cx.work().staging_bytes, required);
                assert_eq!(cx.work().peak_staging_bytes, required);
            } else {
                assert!(matches!(result, Err(Error::Limit(_))));
                assert_eq!(cx.work().staging_bytes, 0);
            }
        }
    }

    #[test]
    fn staged_record_buffer_remains_charged_until_index_admission() {
        let namespace = b"test";
        let key = b"k";
        let payload = b"v";
        let record = RecordRef {
            address: RecordAddressRef { namespace, key },
            value: payload,
        };
        let encoded_bytes = 6 + 8 + namespace.len() + 8 + key.len() + 8 + payload.len();
        let address_bytes = namespace.len() + key.len();
        let persistent = INDEX_HEADER + address_bytes + INDEX_KEY_BYTES;
        let pending = address_bytes + size_of::<Incoming>() + size_of::<ElementId>() + 64;
        let retained = persistent + pending;
        let required = encoded_bytes + retained;

        for cap in [required - 1, required] {
            let directory = tempfile::tempdir().unwrap();
            let mut cx = context(OperationLimits {
                max_staging_bytes: cap,
                ..OperationLimits::default()
            });
            let mut save = StagedRecordSave::new(directory.path(), 1024, 1, &cx).unwrap();
            let result = save.record(record, &mut cx);
            if cap == required {
                result.unwrap();
                assert_eq!(cx.work().staging_bytes, retained);
                assert_eq!(cx.work().peak_staging_bytes, required);
            } else {
                assert!(matches!(result, Err(Error::Limit("adapter staging bytes"))));
                assert!(save.failed);
                assert_eq!(cx.work().staging_bytes, 0);
                assert_eq!(cx.work().peak_staging_bytes, encoded_bytes);
            }
        }
    }

    #[test]
    fn disk_index_flush_accounts_for_the_persisted_table_key() {
        let address_bytes = b"test".len() + 1;
        let logical = INDEX_HEADER + address_bytes + INDEX_KEY_BYTES;
        let pending = address_bytes + size_of::<Incoming>() + size_of::<ElementId>() + 64;
        let required = logical + pending;
        for cap in [required + logical - 1, required + logical] {
            let directory = tempfile::tempdir().unwrap();
            let mut index = DiskIndex::new(directory.path()).unwrap();
            let mut cx = context(OperationLimits {
                max_staging_bytes: cap,
                ..OperationLimits::default()
            });
            insert_test_row(
                &mut index,
                ElementId::from_bytes(0u128.to_be_bytes()),
                incoming(vec![0]),
                &mut cx,
            )
            .unwrap();
            let result = index.finish(&mut cx);
            if cap == required + logical {
                result.unwrap();
                assert_eq!(cx.work().staging_bytes, logical);
                assert_eq!(cx.work().peak_staging_bytes, required + logical);
            } else {
                assert!(matches!(result, Err(Error::Limit(_))));
                assert_eq!(cx.work().staging_bytes, required);
                assert_eq!(cx.work().peak_staging_bytes, required);
            }
        }
    }

    #[test]
    fn disk_change_flush_accounts_for_the_persisted_table_key() {
        let logical = CHANGE_HEADER + CHANGE_KEY_BYTES;
        let pending = size_of::<StagedChange>() + size_of::<ElementId>() + 64;
        let required = logical + pending;
        for cap in [required + logical - 1, required + logical] {
            let directory = tempfile::tempdir().unwrap();
            let mut changes = DiskChanges::new(directory.path()).unwrap();
            let mut cx = context(OperationLimits {
                max_staging_bytes: cap,
                ..OperationLimits::default()
            });
            changes
                .insert(
                    ElementId::from_bytes(0u128.to_be_bytes()),
                    StagedChange {
                        expected: None,
                        value: Some(StagedValue {
                            offset: 0,
                            len: 0,
                            digest: ContentId::hash(b""),
                        }),
                    },
                    &mut cx,
                )
                .unwrap();
            let result = changes.finish(&mut cx);
            if cap == required + logical {
                result.unwrap();
                assert_eq!(cx.work().staging_bytes, logical);
                assert_eq!(cx.work().peak_staging_bytes, required + logical);
            } else {
                assert!(matches!(result, Err(Error::Limit(_))));
                assert_eq!(cx.work().staging_bytes, required);
                assert_eq!(cx.work().peak_staging_bytes, required);
            }
        }
    }

    #[test]
    fn disk_indexes_reject_persisted_row_count_mismatches() {
        let directory = tempfile::tempdir().unwrap();
        let mut cx = context(OperationLimits::default());

        let mut records = DiskIndex::new(directory.path()).unwrap();
        records.count = 1;
        assert!(matches!(
            records.finish(&mut cx),
            Err(Error::Integrity(message)) if message.contains("row count")
        ));

        let mut changes = DiskChanges::new(directory.path()).unwrap();
        changes.count = 1;
        assert!(matches!(
            changes.finish(&mut cx),
            Err(Error::Integrity(message)) if message.contains("row count")
        ));
    }
}
