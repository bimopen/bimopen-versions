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
    Database, ReadOnlyTable, ReadTransaction, ReadableDatabase, ReadableTable, TableDefinition,
};
use std::{collections::BTreeMap, path::Path};

const INDEX: TableDefinition<&[u8], &[u8]> = TableDefinition::new("staged_records");
const INDEX_HEADER: usize = 1 + 4 + 4 + 8 + 8 + 32;
const INDEX_BATCH: usize = 4096;

struct Incoming {
    address: RecordAddress,
    value: StagedValue,
}

/// Private ordered index whose rows point into the private payload spool.
/// The database is dropped before its owner-only directory is removed.
struct DiskIndex {
    database: Database,
    _directory: tempfile::TempDir,
    count: usize,
    pending: BTreeMap<ElementId, Incoming>,
    pending_bytes: usize,
}

/// A single snapshot for repeated point lookups while comparing a staged
/// projection with an existing model. Keeping one read transaction avoids
/// opening a new redb snapshot for every record in a large scan.
struct DiskIndexReader {
    _transaction: ReadTransaction,
    table: ReadOnlyTable<&'static [u8], &'static [u8]>,
}

impl DiskIndexReader {
    fn get(&self, id: ElementId) -> Result<Option<Incoming>> {
        match self.table.get(id.as_bytes().as_slice())? {
            Some(value) => DiskIndex::decode(value.value()).map(Some),
            None => Ok(None),
        }
    }
}

impl DiskIndex {
    fn new(parent: &Path) -> Result<Self> {
        let directory = private_temp::directory("gitb-record-index-", Some(parent))?;
        let database = Database::create(directory.path().join("records.redb"))?;
        Ok(Self {
            database,
            _directory: directory,
            count: 0,
            pending: BTreeMap::new(),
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

    fn reader(&self) -> Result<DiskIndexReader> {
        let transaction = self.database.begin_read()?;
        let table = transaction.open_table(INDEX)?;
        Ok(DiskIndexReader {
            _transaction: transaction,
            table,
        })
    }

    fn insert(
        &mut self,
        id: ElementId,
        incoming: Incoming,
        cx: &mut OperationContext<'_>,
    ) -> Result<()> {
        if self.pending.contains_key(&id) {
            return Err(invalid("duplicate or colliding staged record address"));
        }
        let address_bytes = add(incoming.address.namespace.len(), incoming.address.key.len())?;
        // The shared staging cap includes both the persistent logical index
        // size and the bounded in-memory batch used to write it.
        let logical = add(INDEX_HEADER, address_bytes)?;
        cx.reserve_staging(logical)?;
        let pending = add(
            address_bytes,
            size_of::<Incoming>() + size_of::<ElementId>() + 64,
        )?;
        cx.reserve_staging(pending)?;
        self.pending_bytes = self
            .pending_bytes
            .checked_add(pending)
            .ok_or(Error::Limit("staged record index bytes"))?;
        self.pending.insert(id, incoming);
        self.count = self
            .count
            .checked_add(1)
            .ok_or(Error::Limit("staged adapter records"))?;
        if self.pending.len() >= INDEX_BATCH {
            self.flush(cx)?;
        }
        Ok(())
    }

    fn flush(&mut self, cx: &mut OperationContext<'_>) -> Result<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let write = self.database.begin_write()?;
        {
            let mut table = write.open_table(INDEX)?;
            for (&id, incoming) in &self.pending {
                cx.check()?;
                let key = id.as_bytes();
                if let Some(existing) = table.get(key.as_slice())? {
                    let existing = Self::decode(existing.value())?;
                    let same = existing.address.namespace == incoming.address.namespace
                        && existing.address.key == incoming.address.key;
                    return Err(invalid(if same {
                        "duplicate staged record address"
                    } else {
                        "colliding staged record addresses"
                    }));
                }
                let encoded_len = add(
                    INDEX_HEADER,
                    add(incoming.address.namespace.len(), incoming.address.key.len())?,
                )?;
                cx.reserve_staging(encoded_len)?;
                let inserted: Result<()> = (|| {
                    let value = Self::encode(incoming)?;
                    table.insert(key.as_slice(), value.as_slice())?;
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

    fn visit(&self, visitor: &mut dyn FnMut(ElementId, Incoming) -> Result<()>) -> Result<()> {
        let read = self.database.begin_read()?;
        let table = read.open_table(INDEX)?;
        for row in table.iter()? {
            let (key, value) = row?;
            let key: [u8; 16] = key
                .value()
                .try_into()
                .map_err(|_| Error::Integrity("invalid staged record index key".into()))?;
            visitor(ElementId::from_bytes(key), Self::decode(value.value())?)?;
        }
        Ok(())
    }

    fn finish(&mut self, cx: &mut OperationContext<'_>) -> Result<()> {
        self.flush(cx)?;
        cx.check()
    }
}

impl StagedChanges for DiskIndex {
    fn len(&self) -> usize {
        self.count
    }

    fn visit(&self, visitor: &mut dyn FnMut(ElementId, StagedChange) -> Result<()>) -> Result<()> {
        DiskIndex::visit(self, &mut |id, incoming| {
            visitor(
                id,
                StagedChange {
                    expected: None,
                    value: Some(incoming.value),
                },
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

    fn visit(&self, visitor: &mut dyn FnMut(ElementId, StagedChange) -> Result<()>) -> Result<()> {
        let manifest_id = codec::manifest_id();
        let mut emitted = false;
        self.index.visit(&mut |id, incoming| {
            if id == manifest_id {
                return Err(invalid("adapter record collides with reserved manifest"));
            }
            if !emitted && manifest_id < id {
                visitor(manifest_id, self.manifest)?;
                emitted = true;
            }
            visitor(
                id,
                StagedChange {
                    expected: None,
                    value: Some(incoming.value),
                },
            )
        })?;
        if !emitted {
            visitor(manifest_id, self.manifest)?;
        }
        Ok(())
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

    fn stage(&mut self, record: RecordRef<'_>, cx: &mut OperationContext<'_>) -> Result<()> {
        self.ready(cx)?;
        if self.index.len() >= self.maximum_records {
            return Err(Error::Limit("staged adapter records"));
        }
        let id = codec::record_id(record.address, cx)?;
        let encoded = codec::encode_record(record, cx)?;
        cx.charge_work(encoded.len())?;
        let value = self.spool.append(&encoded)?;
        self.index.insert(
            id,
            Incoming {
                address: RecordAddress {
                    namespace: record.address.namespace.into(),
                    key: record.address.key.into(),
                },
                value,
            },
            cx,
        )?;
        Ok(())
    }

    /// Save a projection as the first revision of an empty local draft branch.
    pub fn import(
        mut self,
        repository: &Repository,
        request: &ImportModel<'_>,
        cx: &mut OperationContext<'_>,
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
            self.verify_replay(repository, receipt.revision, request.declaration, cx)?;
        }
        Ok(receipt)
    }

    /// Save only changed records against an exact, checked predecessor.
    pub fn replace(
        mut self,
        snapshot: &NativeRecordSnapshot<'_>,
        branch: &str,
        transaction: TransactionId,
        message: &str,
        cx: &mut OperationContext<'_>,
    ) -> Result<Option<Receipt>> {
        self.ready(cx)?;
        snapshot.ready(cx)?;
        let mut changes = self.additions(cx)?;
        let index_reader = self.index.reader()?;
        self.spool.with_buffer(cx, |spool, buffer, cx| {
            snapshot.visit_encoded(cx, |id, record, bytes, cx| {
                cx.charge_work(bytes.len())?;
                let digest = crate::draft::blob_id(bytes);
                let value = index_reader.get(id)?.and_then(|incoming| {
                    (incoming.address.as_ref() == record.address).then_some(incoming.value)
                });
                if let Some(value) = value {
                    if spool.matches(value, bytes, digest, buffer)? {
                        changes.remove(&id);
                        return Ok(());
                    }
                } else {
                    cx.reserve_staging(CHANGE_BYTES)?;
                }
                changes.insert(
                    id,
                    StagedChange {
                        expected: Some(digest),
                        value,
                    },
                );
                Ok(())
            })
        })?;
        if changes.is_empty() {
            return Ok(None);
        }
        let repository = snapshot.repository;
        let receipt = repository.commit_staged_draft(
            ModelRequest {
                branch,
                transaction,
                expected_head: Some(snapshot.revision),
                changes: &[],
                message,
            },
            snapshot.capabilities,
            &mut self.spool,
            &changes,
            cx,
        )?;
        if receipt.replayed {
            self.verify_replay(repository, receipt.revision, &snapshot.declaration, cx)?;
        }
        Ok(Some(receipt))
    }

    fn additions(
        &mut self,
        cx: &mut OperationContext<'_>,
    ) -> Result<BTreeMap<ElementId, StagedChange>> {
        self.index.finish(cx)?;
        let count = add(self.index.len(), 1)?;
        cx.reserve_staging(
            count
                .checked_mul(CHANGE_BYTES)
                .ok_or(Error::Limit("staged adapter changes"))?,
        )?;
        cx.charge_work(count)?;
        let mut changes = BTreeMap::new();
        self.index.visit(&mut |id, incoming| {
            cx.check()?;
            cx.charge_work(1)?;
            changes.insert(
                id,
                StagedChange {
                    expected: None,
                    value: Some(incoming.value),
                },
            );
            Ok(())
        })?;
        Ok(changes)
    }

    fn verify_replay(
        &mut self,
        repository: &Repository,
        revision: ContentId,
        declaration: &AdapterDeclaration,
        cx: &mut OperationContext<'_>,
    ) -> Result<()> {
        let actual = NativeRecordSnapshot::open(repository, revision, cx)?;
        if &actual.declaration != declaration || actual.summary.records != self.index.len() {
            return Err(Error::Integrity("staged replay projection mismatch".into()));
        }
        let index_reader = self.index.reader()?;
        self.spool.with_buffer(cx, |spool, buffer, cx| {
            actual.visit_encoded(cx, |id, record, bytes, cx| {
                cx.charge_work(bytes.len())?;
                if let Some(incoming) = index_reader.get(id)?
                    && incoming.address.as_ref() == record.address
                    && spool.matches(incoming.value, bytes, crate::draft::blob_id(bytes), buffer)?
                {
                    return Ok(());
                }
                Err(Error::Integrity("staged replay record mismatch".into()))
            })
        })
    }
}

impl RecordSink for StagedRecordSave {
    fn record(&mut self, record: RecordRef<'_>, cx: &mut OperationContext<'_>) -> Result<()> {
        let result = self.stage(record, cx);
        self.failed |= result.is_err();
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

    #[test]
    fn disk_index_scans_ordered_rows_across_batch_flushes() {
        let directory = tempfile::tempdir().unwrap();
        let mut index = DiskIndex::new(directory.path()).unwrap();
        let mut cx = context(OperationLimits::default());
        for n in 0..INDEX_BATCH + 2 {
            index
                .insert(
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
            .visit(&mut |id, _| {
                assert!(previous.is_none_or(|last| last < id));
                previous = Some(id);
                count += 1;
                Ok(())
            })
            .unwrap();
        assert_eq!(count, INDEX_BATCH + 2);
    }

    #[test]
    fn disk_index_rejects_duplicate_from_an_earlier_flushed_batch() {
        let directory = tempfile::tempdir().unwrap();
        let mut index = DiskIndex::new(directory.path()).unwrap();
        let mut cx = context(OperationLimits::default());
        for n in 0..INDEX_BATCH {
            index
                .insert(
                    ElementId::from_bytes((n as u128).to_be_bytes()),
                    incoming((n as u64).to_be_bytes().to_vec()),
                    &mut cx,
                )
                .unwrap();
        }
        index
            .insert(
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
            index
                .insert(
                    ElementId::from_bytes((n as u128).to_be_bytes()),
                    incoming((n as u64).to_be_bytes().to_vec()),
                    &mut cx,
                )
                .unwrap();
        }
        index
            .insert(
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
        let directory = tempfile::tempdir().unwrap();
        let mut index = DiskIndex::new(directory.path()).unwrap();
        let limits = OperationLimits {
            max_staging_bytes: 1,
            ..OperationLimits::default()
        };
        let mut cx = context(limits);
        assert!(
            index
                .insert(
                    ElementId::from_bytes(0u128.to_be_bytes()),
                    incoming(vec![0]),
                    &mut cx,
                )
                .is_err()
        );
    }
}
