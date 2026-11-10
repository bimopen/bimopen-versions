// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use crate::{
    adapter::RecordAddress,
    merge_commit::ModelRequest,
    repository::{DraftSpool, StagedChange, StagedValue},
};
use std::path::Path;

struct Incoming {
    address: RecordAddress,
    value: StagedValue,
}

/// Stage a complete generic projection on private scratch storage. The
/// caller checks adapter-specific invariants before committing the records.
pub struct StagedRecordSave {
    scope: OperationScope,
    spool: DraftSpool,
    incoming: BTreeMap<ElementId, Incoming>,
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
            incoming: BTreeMap::new(),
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
        if self.incoming.len() >= self.maximum_records {
            return Err(Error::Limit("staged adapter records"));
        }
        let id = codec::record_id(record.address, cx)?;
        if self.incoming.contains_key(&id) {
            return Err(invalid("duplicate or colliding staged record address"));
        }
        let address_bytes = add(record.address.namespace.len(), record.address.key.len())?;
        cx.reserve_staging(add(
            address_bytes,
            size_of::<Incoming>() + size_of::<ElementId>() + 64,
        )?)?;
        let encoded = codec::encode_record(record, cx)?;
        cx.charge_work(encoded.len())?;
        let value = self.spool.append(&encoded)?;
        self.incoming.insert(
            id,
            Incoming {
                address: RecordAddress {
                    namespace: record.address.namespace.into(),
                    key: record.address.key.into(),
                },
                value,
            },
        );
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
        let manifest = codec::encode_declaration(request.declaration, cx)?;
        let mut changes = self.additions(cx)?;
        changes.insert(
            codec::manifest_id(),
            StagedChange {
                expected: None,
                value: Some(self.spool.append(&manifest)?),
            },
        );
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
        self.spool.with_buffer(cx, |spool, buffer, cx| {
            snapshot.visit_encoded(cx, |id, record, bytes, cx| {
                cx.charge_work(bytes.len())?;
                let digest = crate::draft::blob_id(bytes);
                let value = candidate(&self.incoming, id, record.address)?;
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
        &self,
        cx: &mut OperationContext<'_>,
    ) -> Result<BTreeMap<ElementId, StagedChange>> {
        let count = add(self.incoming.len(), 1)?;
        cx.reserve_staging(
            count
                .checked_mul(CHANGE_BYTES)
                .ok_or(Error::Limit("staged adapter changes"))?,
        )?;
        cx.charge_work(count)?;
        Ok(self
            .incoming
            .iter()
            .map(|(&id, incoming)| {
                (
                    id,
                    StagedChange {
                        expected: None,
                        value: Some(incoming.value),
                    },
                )
            })
            .collect())
    }

    fn verify_replay(
        &mut self,
        repository: &Repository,
        revision: ContentId,
        declaration: &AdapterDeclaration,
        cx: &mut OperationContext<'_>,
    ) -> Result<()> {
        let actual = NativeRecordSnapshot::open(repository, revision, cx)?;
        if &actual.declaration != declaration || actual.summary.records != self.incoming.len() {
            return Err(Error::Integrity("staged replay projection mismatch".into()));
        }
        self.spool.with_buffer(cx, |spool, buffer, cx| {
            actual.visit_encoded(cx, |id, record, bytes, cx| {
                cx.charge_work(bytes.len())?;
                if let Some(value) = candidate(&self.incoming, id, record.address)?
                    && spool.matches(value, bytes, crate::draft::blob_id(bytes), buffer)?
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
fn candidate(
    incoming: &BTreeMap<ElementId, Incoming>,
    id: ElementId,
    address: RecordAddressRef<'_>,
) -> Result<Option<StagedValue>> {
    let Some(record) = incoming.get(&id) else {
        return Ok(None);
    };
    if record.address.as_ref() != address {
        return Err(invalid("staged adapter address collision"));
    }
    Ok(Some(record.value))
}
