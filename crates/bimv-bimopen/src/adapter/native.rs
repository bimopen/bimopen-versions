// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Read-only generic-record view of retained legacy projection-1 roots.
//!
//! Exact old projection framing, project, hashes and addresses are checked.
//! Payloads remain opaque: no MessagePack, saved-state, reference or semantic
//! validation is performed. No new manifest or revision is written. Each visit
//! repeats a pinned traversal; opening is not a reusable model-writer proof.
use super::{decode_address, release, scope};
use crate::{AdapterLimits, repository, validation::RecordValidation};
use bimv_core::record_read::RecordReadEvent;
use bimv_core::{
    ContentId, ElementId, Error, LocalDraftCapabilities, RecordReadLimits, Repository, Result,
    adapter::{OperationContext, RecordAddressRef, RecordRef, RecordSink, RecordSource},
};

fn invalid(message: &'static str) -> Error {
    Error::Invalid(message.into())
}
fn add(a: usize, b: usize) -> Result<usize> {
    a.checked_add(b)
        .ok_or(Error::Limit("legacy adapter projection bytes"))
}
fn converted(error: crate::Error) -> Error {
    match error {
        crate::Error::Core(error) => error,
        crate::Error::Limit(message) => Error::Limit(message),
        _ => invalid("invalid legacy native projection"),
    }
}
fn key_scratch(encoded: usize) -> Result<usize> {
    encoded
        .checked_mul(8)
        .and_then(|n| n.checked_add(256))
        .ok_or(Error::Limit("legacy adapter key staging"))
}
fn work_left(cx: &OperationContext<'_>) -> usize {
    cx.limits().max_work - cx.work().work
}
fn read_limits(limits: AdapterLimits, cx: &OperationContext<'_>) -> Result<RecordReadLimits> {
    let mut native = repository::read_limits(limits).map_err(converted)?;
    native.max_records = native.max_records.min(add(cx.remaining_records(), 1)?);
    // Aggregate provider bytes also bound native hashing before callbacks. The
    // shared context additionally charges decoding/key work per delivered row.
    native.max_total_bytes = native
        .max_total_bytes
        .min(cx.remaining_input_bytes())
        .min(work_left(cx) / 2);
    let payload = limits.max_record_bytes.min(cx.limits().max_value_bytes);
    let key = limits.max_key_bytes.min(cx.limits().max_key_bytes);
    native.max_value_bytes = native
        .max_value_bytes
        .min(add(10, add(key, payload)?)?.max(256))
        .min(native.max_total_bytes);
    Ok(native)
}
#[derive(Default)]
struct NativeTotals {
    records: usize,
    bytes: usize,
}
impl NativeTotals {
    fn observe(&mut self, key: usize, raw: usize, limits: AdapterLimits) -> Result<()> {
        if key > limits.max_key_bytes || raw > limits.max_record_bytes {
            return Err(Error::Limit("legacy native row bytes"));
        }
        let records = add(self.records, 1)?;
        let bytes = add(self.bytes, add(key, raw)?)?;
        if records > limits.max_records || bytes > limits.max_total_bytes {
            return Err(Error::Limit("legacy native aggregate bounds"));
        }
        self.records = records;
        self.bytes = bytes;
        Ok(())
    }
}
/// A physical-handle-bound, read-only view. Historical revisions are allowed;
/// no branch freshness, authorship, clean state or application validity follows.
pub struct LegacyRecordSource<'repo> {
    repository: &'repo Repository,
    revision: ContentId,
    limits: AdapterLimits,
    capabilities: LocalDraftCapabilities,
}
impl<'repo> LegacyRecordSource<'repo> {
    pub fn open(
        repository: &'repo Repository,
        revision: ContentId,
        limits: AdapterLimits,
        cx: &mut OperationContext<'_>,
    ) -> Result<Self> {
        cx.check()?;
        repository.check_storage_health()?;
        let capabilities = repository.local_draft_capabilities()?;
        let source = Self {
            repository,
            revision,
            limits,
            capabilities,
        };
        source.scan(None, cx)?;
        source.ready(cx)?;
        Ok(source)
    }
    pub fn revision(&self) -> ContentId {
        self.revision
    }
    fn ready(&self, cx: &OperationContext<'_>) -> Result<()> {
        cx.check()?;
        self.repository.check_storage_health()?;
        self.repository
            .check_local_draft_capabilities(self.capabilities)
    }
    fn row<'a>(
        &self,
        id: ElementId,
        bytes: &'a [u8],
        totals: &mut NativeTotals,
        prehashed: bool,
        cx: &mut OperationContext<'_>,
    ) -> Result<Option<RecordRef<'a>>> {
        if !prehashed {
            cx.charge_input(bytes.len())?;
        }
        let raw_key = if id == repository::manifest_id() {
            None
        } else {
            // Borrow only the existing framing lengths for preallocation
            // admission. The authoritative legacy decoder checks all bytes,
            // canonical key shape, full projected ID and project below.
            if bytes.get(..5) != Some(b"gbbr\x01".as_slice()) || bytes.len() < 9 {
                return Err(invalid("foreign legacy record framing"));
            }
            let length =
                u32::from_be_bytes(bytes[5..9].try_into().expect("checked key length")) as usize;
            let end = add(9, length)?;
            let key = bytes
                .get(9..end)
                .ok_or_else(|| invalid("truncated legacy record key"))?;
            let payload = key
                .len()
                .checked_sub(1)
                .ok_or_else(|| invalid("empty legacy record key"))?;
            cx.check_record_lengths(1, payload, bytes.len() - end)?;
            if cx.remaining_records() == 0
                || add(key.len(), bytes.len() - end)? > cx.remaining_record_bytes()
            {
                return Err(Error::Limit("legacy adapter record allowance"));
            }
            totals.observe(payload, bytes.len() - end, self.limits)?;
            Some(key)
        };
        let encoded_len = raw_key.map_or(0, <[u8]>::len);
        let key_work = encoded_len
            .checked_mul(16)
            .and_then(|n| n.checked_add(256))
            .ok_or(Error::Limit("legacy adapter key work"))?;
        let byte_work = if prehashed {
            bytes.len()
        } else {
            bytes
                .len()
                .checked_mul(2)
                .ok_or(Error::Limit("legacy adapter projection work"))?
        };
        cx.charge_work(add(byte_work, key_work)?)?;
        let held = key_scratch(encoded_len)?;
        let expected = cx.scope();
        cx.reserve_staging(held)?;
        let result: Result<Option<RecordRef<'a>>> = (|| {
            let validation = RecordValidation::new(self.limits);
            let decoded = repository::decoded_record(
                id,
                bytes,
                self.repository.project(),
                self.limits,
                &validation,
            )
            .map_err(converted)?;
            match (decoded, raw_key) {
                (None, None) => Ok(None),
                (Some((key, value)), Some(encoded)) => {
                    if key.key_len() + 1 != encoded.len() {
                        return Err(invalid("legacy canonical key length changed"));
                    }
                    cx.charge_record(1, encoded.len() - 1, value.len())?;
                    Ok(Some(RecordRef {
                        address: RecordAddressRef {
                            namespace: &encoded[..1],
                            key: &encoded[1..],
                        },
                        value,
                    }))
                }
                _ => Err(invalid("legacy manifest and record framing disagree")),
            }
        })();
        let released = release(cx, &expected, held);
        let record = result?;
        released?;
        Ok(record)
    }
    fn scan(
        &self,
        mut out: Option<&mut dyn RecordSink>,
        cx: &mut OperationContext<'_>,
    ) -> Result<()> {
        self.ready(cx)?;
        cx.charge_work(1)?;
        let expected = cx.scope();
        let mut manifest = false;
        let mut totals = NativeTotals::default();
        self.repository.visit_records_preflight(
            self.revision,
            read_limits(self.limits, cx)?,
            |event| {
                match event {
                    RecordReadEvent::BeforeStructureHash { max_encoded_bytes } => {
                        cx.charge_work(add(max_encoded_bytes, 1)?)?;
                    }
                    RecordReadEvent::BeforeHash { value_bytes, .. } => {
                        cx.charge_input(value_bytes)?;
                        // The native SHA includes the four-byte BLOB header.
                        cx.charge_work(add(value_bytes, 4)?)?;
                    }
                    RecordReadEvent::Verified { element, value } => {
                        if let Some(record) = self.row(element, value, &mut totals, true, cx)? {
                            if let Some(out) = out.as_mut() {
                                out.record(record, cx)?;
                                scope(cx, &expected)?;
                            }
                        } else if std::mem::replace(&mut manifest, true) {
                            return Err(invalid("duplicate legacy native manifest"));
                        }
                    }
                }
                Ok(())
            },
        )?;
        if !manifest {
            return Err(invalid("missing legacy native manifest"));
        }
        scope(cx, &expected)?;
        self.ready(cx)
    }
}
impl RecordSource for LegacyRecordSource<'_> {
    fn visit(&self, out: &mut dyn RecordSink, cx: &mut OperationContext<'_>) -> Result<()> {
        self.scan(Some(out), cx)
    }
    fn read(
        &self,
        address: RecordAddressRef<'_>,
        out: &mut dyn RecordSink,
        cx: &mut OperationContext<'_>,
    ) -> Result<bool> {
        self.ready(cx)?;
        let expected = cx.scope();
        let query_held = key_scratch(add(address.key.len(), 1)?)?;
        cx.check_address(address)?;
        if address.key.len() > self.limits.max_key_bytes {
            return Err(Error::Limit("legacy native lookup key bytes"));
        }
        cx.reserve_staging(query_held)?;
        let result: Result<bool> = (|| {
            let key = decode_address(address, cx)?;
            cx.charge_work(
                add(key.key_len(), 1)?
                    .checked_mul(4)
                    .and_then(|n| n.checked_add(128))
                    .ok_or(Error::Limit("legacy lookup key work"))?,
            )?;
            let encoded = key.encode();
            let id = repository::record_id(&encoded);
            if id == repository::manifest_id() {
                return Err(invalid("legacy address collides with manifest"));
            }
            // Structural paths are bounded by the native tree depth before the
            // provider performs any BLOB hashing or payload allocation.
            cx.charge_work(
                (bimv_core::tree::MAX_DEPTH + 2) * 118
                    + bimv_core::revision::MAX_MERGE_REVISION_BYTES,
            )?;
            let payload_cap = self
                .limits
                .max_record_bytes
                .min(cx.limits().max_value_bytes);
            let frame_cap = add(9, add(encoded.len(), payload_cap)?)?;
            let overhead = encoded
                .len()
                .checked_mul(16)
                .and_then(|n| n.checked_add(256))
                .ok_or(Error::Limit("legacy lookup key work"))?;
            let cap = frame_cap
                .min(add(10, self.limits.max_total_bytes)?)
                .min(add(9, cx.remaining_record_bytes())?)
                .min(cx.remaining_input_bytes())
                .min(work_left(cx).saturating_sub(overhead) / 2)
                .min(cx.remaining_staging_bytes());
            let cap = if self.limits.max_records == 0 || cx.remaining_records() == 0 {
                0
            } else {
                cap
            };
            // Admit the complete possible copied value BEFORE the provider
            // allocates. Shrink to actual live bytes immediately on return.
            cx.reserve_staging(cap)?;
            let fetched = self.repository.value_bounded(self.revision, id, cap);
            let bytes = match fetched {
                Ok(Some(bytes)) => {
                    cx.release_staging(cap - bytes.len())?;
                    bytes
                }
                Ok(None) => {
                    cx.release_staging(cap)?;
                    self.ready(cx)?;
                    return Ok(false);
                }
                Err(error) => {
                    cx.release_staging(cap)?;
                    return Err(error);
                }
            };
            let held = bytes.len();
            let result = (|| {
                let record = self
                    .row(id, &bytes, &mut NativeTotals::default(), false, cx)?
                    .ok_or_else(|| invalid("legacy manifest is not an addressed record"))?;
                if record.address != address {
                    return Err(invalid("legacy projected full-address collision"));
                }
                out.record(record, cx)?;
                scope(cx, &expected)?;
                self.ready(cx)?;
                Ok(true)
            })();
            drop(bytes);
            let released = release(cx, &expected, held);
            let found = result?;
            released?;
            Ok(found)
        })();
        let released = release(cx, &expected, query_held);
        let found = result?;
        released?;
        Ok(found)
    }
}
