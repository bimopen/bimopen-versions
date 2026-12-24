// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Exact opaque-file storage using fixed, ordinal-addressed chunks, profile 1.
//!
//! Chunk positions are representation identity, never model-object identity.
//! Reconstruction output is provisional until the complete digest succeeds;
//! callers must discard output on any error. This module has no writer access.
use super::{
    AdapterDescriptor, ByteSink, ByteSource, DecompositionReport, FileAdapter, IdentityKind,
    ModelAdapter, OperationContext, OperationScope, ReconstructionKind, ReconstructionReport,
    RecordAddressRef, RecordRef, RecordSink, RecordSource, ReferenceCoverage,
};
use crate::{ContentId, Error, Result};
use sha2::{Digest, Sha256};

pub const DEFAULT_CHUNK_BYTES: usize = 256 * 1024;
pub const MANIFEST_NAMESPACE: &[u8] = b"bimv.opaque.manifest";
pub const CHUNK_NAMESPACE: &[u8] = b"bimv.opaque.chunk";
pub const MANIFEST_BYTES: usize = 58;
const PROFILE: u16 = 1;
// Conservative logical metadata in addition to each retained variable buffer.
// Native runtime, allocator capacity and thread stacks are not bounded by it.
const BUFFER_METADATA: usize = 256;
const READ_BLOCK_BYTES: usize = 8192;

fn invalid(message: &'static str) -> Error {
    Error::Invalid(message.into())
}
fn add(a: usize, b: usize) -> Result<usize> {
    a.checked_add(b).ok_or(Error::Limit("opaque adapter bytes"))
}
fn usize_from(value: u64) -> Result<usize> {
    usize::try_from(value).map_err(|_| Error::Limit("opaque adapter length"))
}
fn count(total: u64, chunk: u32) -> u64 {
    total.div_ceil(u64::from(chunk))
}
fn scope(cx: &OperationContext<'_>, expected: &OperationScope) -> Result<()> {
    if !cx.same_scope(expected) {
        return Err(invalid("opaque adapter callback changed accounting scope"));
    }
    cx.check()
}
// Cleanup must not mutate a replacement context, but remains permitted after
// deadline/cancellation in the original accounting scope.
fn release_owned(
    cx: &mut OperationContext<'_>,
    expected: &OperationScope,
    bytes: usize,
) -> Result<()> {
    if !cx.same_scope(expected) {
        return Err(invalid("opaque adapter callback changed accounting scope"));
    }
    cx.release_staging(bytes)
}
fn address<'a>(namespace: &'a [u8], key: &'a [u8]) -> RecordAddressRef<'a> {
    RecordAddressRef { namespace, key }
}
fn observe_record(record: RecordRef<'_>, cx: &mut OperationContext<'_>) -> Result<()> {
    cx.charge_record(
        record.address.namespace.len(),
        record.address.key.len(),
        record.value.len(),
    )?;
    cx.charge_work(add(
        1,
        add(record.address.namespace.len(), record.address.key.len())?,
    )?)
}
fn emit(
    record: RecordRef<'_>,
    out: &mut dyn RecordSink,
    cx: &mut OperationContext<'_>,
    expected: &OperationScope,
) -> Result<()> {
    scope(cx, expected)?;
    observe_record(record, cx)?;
    out.record(record, cx)?;
    scope(cx, expected)
}

#[derive(Debug)]
pub struct OpaqueAdapter {
    chunk_size: u32,
    descriptor: AdapterDescriptor,
}
impl Default for OpaqueAdapter {
    fn default() -> Self {
        Self::new(DEFAULT_CHUNK_BYTES).expect("bounded nonzero default chunk size")
    }
}
impl OpaqueAdapter {
    pub fn new(chunk_size: usize) -> Result<Self> {
        let chunk_size =
            u32::try_from(chunk_size).map_err(|_| Error::Limit("opaque chunk size"))?;
        if chunk_size == 0 {
            return Err(invalid("opaque chunk size must be nonzero"));
        }
        Ok(Self {
            chunk_size,
            descriptor: AdapterDescriptor {
                adapter_id: "it.bimopen.versions.opaque".into(),
                implementation_version: "1".into(),
                contract_version: 1,
                projection_version: 1,
                payload_read_version: 1,
                payload_write_version: 1,
                identity: IdentityKind::RepresentationOnly,
                identity_scheme: "fixed-byte-chunk-position-v1".into(),
                identity_version: 1,
                reconstruction: ReconstructionKind::ExactFileBytes,
                reference_schema: None,
                references: ReferenceCoverage::NotInspected,
                descriptions: false,
                incremental: false,
                candidate_validation: false,
                incremental_validation: false,
                field_merge_proposals: false,
            },
        })
    }
    pub fn chunk_size(&self) -> u32 {
        self.chunk_size
    }
}
impl ModelAdapter for OpaqueAdapter {
    fn descriptor(&self) -> &AdapterDescriptor {
        &self.descriptor
    }
}
#[derive(Clone, Copy)]
struct Manifest {
    chunk_size: u32,
    length: u64,
    chunks: u64,
    digest: ContentId,
}
impl Manifest {
    fn encode(self) -> [u8; MANIFEST_BYTES] {
        let mut bytes = [0; MANIFEST_BYTES];
        bytes[..4].copy_from_slice(b"GBOF");
        bytes[4..6].copy_from_slice(&PROFILE.to_be_bytes());
        bytes[6..10].copy_from_slice(&self.chunk_size.to_be_bytes());
        bytes[10..18].copy_from_slice(&self.length.to_be_bytes());
        bytes[18..26].copy_from_slice(&self.chunks.to_be_bytes());
        bytes[26..].copy_from_slice(self.digest.as_bytes());
        bytes
    }
    fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() != MANIFEST_BYTES
            || &bytes[..4] != b"GBOF"
            || bytes[4..6] != PROFILE.to_be_bytes()
        {
            return Err(invalid("unsupported opaque file manifest"));
        }
        let chunk_size = u32::from_be_bytes(bytes[6..10].try_into().expect("fixed manifest field"));
        if chunk_size == 0 {
            return Err(invalid("zero opaque manifest chunk size"));
        }
        let length = u64::from_be_bytes(bytes[10..18].try_into().expect("fixed manifest field"));
        let chunks = u64::from_be_bytes(bytes[18..26].try_into().expect("fixed manifest field"));
        if chunks != count(length, chunk_size) {
            return Err(invalid(
                "opaque manifest chunk count differs from file length",
            ));
        }
        Ok(Self {
            chunk_size,
            length,
            chunks,
            digest: ContentId::from_bytes(bytes[26..].try_into().expect("fixed digest")),
        })
    }
    fn chunk_length(self, ordinal: u64) -> Result<usize> {
        if ordinal >= self.chunks {
            return Err(invalid("opaque chunk ordinal is outside the manifest"));
        }
        let remaining = self
            .length
            .checked_sub(
                ordinal
                    .checked_mul(u64::from(self.chunk_size))
                    .ok_or(Error::Limit("opaque chunk offset"))?,
            )
            .ok_or_else(|| invalid("opaque chunk offset exceeds length"))?;
        usize_from(remaining.min(u64::from(self.chunk_size)))
    }
}

impl FileAdapter for OpaqueAdapter {
    fn decompose(
        &self,
        input: &mut dyn ByteSource,
        out: &mut dyn RecordSink,
        cx: &mut OperationContext<'_>,
    ) -> Result<DecompositionReport> {
        cx.check()?;
        let operation_scope = cx.scope();
        cx.check_record_lengths(MANIFEST_NAMESPACE.len(), 0, MANIFEST_BYTES)?;
        // Configuration is admitted before input or allocation, even for an
        // empty file. A preferred chunk larger than the value cap is refused.
        cx.check_record_lengths(CHUNK_NAMESPACE.len(), 8, self.chunk_size as usize)?;
        let manifest_record = add(MANIFEST_NAMESPACE.len(), MANIFEST_BYTES)?;
        if cx.remaining_records() == 0 || cx.remaining_record_bytes() < manifest_record {
            return Err(Error::Limit("opaque mandatory manifest budget"));
        }
        // The fixed read block and logical metadata are charged even for empty
        // input. The heap chunk grows only as bytes actually arrive; allocation
        // overlap during growth is admitted before reallocating.
        let fixed = add(READ_BLOCK_BYTES, BUFFER_METADATA)?;
        cx.reserve_staging(fixed)?;
        let mut retained = 0usize;
        let result = (|| {
            cx.charge_work(READ_BLOCK_BYTES)?;
            let mut block = [0; READ_BLOCK_BYTES];
            let mut buffer = Vec::new();
            let mut length = 0u64;
            let mut ordinal = 0u64;
            let mut hash = Sha256::new();
            loop {
                cx.charge_work(1)?;
                let available = self.chunk_size as usize - buffer.len();
                let remaining_bytes = cx.remaining_record_bytes().saturating_sub(add(
                    manifest_record,
                    add(CHUNK_NAMESPACE.len() + 8, buffer.len())?,
                )?);
                // A one-byte EOF probe distinguishes an empty input from data
                // when only the mandatory manifest still fits. Such data is
                // refused before retaining it or emitting any chunk.
                let read_cap = available.min(READ_BLOCK_BYTES).min(remaining_bytes.max(1));
                let received = input.read(&mut block[..read_cap], cx)?;
                scope(cx, &operation_scope)?;
                if received > read_cap {
                    return Err(invalid("opaque byte source returned an oversized read"));
                }
                if received != 0 {
                    let next_len = add(buffer.len(), received)?;
                    cx.check_record_lengths(CHUNK_NAMESPACE.len(), 8, next_len)?;
                    if cx.remaining_records() < 2
                        || cx.remaining_record_bytes()
                            < add(manifest_record, add(CHUNK_NAMESPACE.len() + 8, next_len)?)?
                    {
                        return Err(Error::Limit("opaque chunk and manifest budget"));
                    }
                    cx.charge_work(
                        received
                            .checked_mul(2)
                            .ok_or(Error::Limit("opaque copy and hash work"))?,
                    )?;
                    if next_len > retained {
                        let admissible_data = cx
                            .remaining_record_bytes()
                            .checked_sub(add(manifest_record, CHUNK_NAMESPACE.len() + 8)?)
                            .ok_or(Error::Limit("opaque chunk and manifest budget"))?;
                        let geometric = retained
                            .checked_mul(2)
                            .unwrap_or(self.chunk_size as usize)
                            .max(next_len);
                        // Capacity is logical requested storage, not allocator
                        // RSS. Bound unused capacity by admitted chunk data and
                        // the remaining staging allowance while the old buffer
                        // remains charged. Taking the largest fitting growth
                        // avoids repeated exact-size reallocations near a cap.
                        let capacity = geometric
                            .min(self.chunk_size as usize)
                            .min(admissible_data)
                            .min(cx.remaining_staging_bytes());
                        if capacity < next_len {
                            return Err(Error::Limit("opaque chunk buffer growth"));
                        }
                        cx.charge_work(buffer.len())?;
                        cx.reserve_staging(capacity)?;
                        if buffer.try_reserve_exact(capacity - buffer.len()).is_err() {
                            cx.release_staging(capacity)?;
                            return Err(Error::Limit("opaque chunk buffer allocation"));
                        }
                        buffer.extend_from_slice(&block[..received]);
                        cx.release_staging(retained)?;
                        retained = capacity;
                    } else {
                        buffer.extend_from_slice(&block[..received]);
                    }
                    hash.update(&block[..received]);
                    length = length
                        .checked_add(
                            u64::try_from(received)
                                .map_err(|_| Error::Limit("opaque file length"))?,
                        )
                        .ok_or(Error::Limit("opaque file length"))?;
                }
                if buffer.len() == self.chunk_size as usize || (received == 0 && !buffer.is_empty())
                {
                    let key = ordinal.to_be_bytes();
                    emit(
                        RecordRef {
                            address: address(CHUNK_NAMESPACE, &key),
                            value: &buffer,
                        },
                        out,
                        cx,
                        &operation_scope,
                    )?;
                    ordinal = ordinal
                        .checked_add(1)
                        .ok_or(Error::Limit("opaque chunk count"))?;
                    buffer.clear();
                }
                if received == 0 {
                    break;
                }
            }
            let bytes = Manifest {
                chunk_size: self.chunk_size,
                length,
                chunks: ordinal,
                digest: ContentId::from_bytes(hash.finalize().into()),
            }
            .encode();
            emit(
                RecordRef {
                    address: address(MANIFEST_NAMESPACE, b""),
                    value: &bytes,
                },
                out,
                cx,
                &operation_scope,
            )?;
            Ok(DecompositionReport {
                records: usize_from(ordinal)?
                    .checked_add(1)
                    .ok_or(Error::Limit("opaque records"))?,
            })
        })();
        // The closure's chunk buffer is dropped before releasing its charge.
        let released = release_owned(cx, &operation_scope, add(fixed, retained)?);
        let report = result?;
        released?;
        Ok(report)
    }
    fn recompose(
        &self,
        records: &dyn RecordSource,
        out: &mut dyn ByteSink,
        cx: &mut OperationContext<'_>,
    ) -> Result<ReconstructionReport> {
        cx.check()?;
        let operation_scope = cx.scope();
        cx.reserve_staging(BUFFER_METADATA)?;
        let result = self.recompose_inner(records, out, cx, &operation_scope);
        let released = release_owned(cx, &operation_scope, BUFFER_METADATA);
        let report = result?;
        released?;
        Ok(report)
    }
}
impl OpaqueAdapter {
    fn recompose_inner(
        &self,
        records: &dyn RecordSource,
        out: &mut dyn ByteSink,
        cx: &mut OperationContext<'_>,
        operation_scope: &OperationScope,
    ) -> Result<ReconstructionReport> {
        let mut selected = ManifestRead {
            bytes: [0; MANIFEST_BYTES],
            seen: false,
            failed: false,
            scope: cx.scope(),
        };
        let found = records.read(address(MANIFEST_NAMESPACE, b""), &mut selected, cx)?;
        scope(cx, operation_scope)?;
        if selected.failed || !found || !selected.seen {
            return Err(invalid("missing or invalid opaque file manifest"));
        }
        let manifest = Manifest::decode(&selected.bytes)?;
        // Read compatibility is profile 1, independently of the preferred new
        // write chunk size of this adapter instance.
        let chunks = usize_from(manifest.chunks)?;
        let records_needed = chunks
            .checked_mul(2)
            .and_then(|n| n.checked_add(1))
            .ok_or(Error::Limit("opaque reconstruction records"))?;
        if records_needed > cx.remaining_records() {
            return Err(Error::Limit("opaque reconstruction records"));
        }
        if usize_from(manifest.length)? > cx.remaining_output_bytes() {
            return Err(Error::Limit("opaque reconstruction output"));
        }
        if manifest.chunks != 0 {
            cx.check_record_lengths(CHUNK_NAMESPACE.len(), 8, manifest.chunk_length(0)?)?;
        }
        let bitmap_bytes = chunks.div_ceil(8);
        cx.reserve_staging(bitmap_bytes)?;
        let result = (|| {
            cx.charge_work(bitmap_bytes)?;
            let mut seen = Vec::new();
            seen.try_reserve_exact(bitmap_bytes)
                .map_err(|_| Error::Limit("opaque inventory allocation"))?;
            seen.resize(bitmap_bytes, 0);
            let mut inventory = Inventory {
                manifest,
                manifest_bytes: &selected.bytes,
                seen: &mut seen,
                manifest_seen: false,
                chunks_seen: 0,
                failed: false,
                scope: cx.scope(),
            };
            records.visit(&mut inventory, cx)?;
            scope(cx, operation_scope)?;
            if inventory.failed
                || !inventory.manifest_seen
                || inventory.chunks_seen != manifest.chunks
            {
                return Err(invalid("opaque inventory is incomplete"));
            }
            let mut hash = Sha256::new();
            let mut length = 0u64;
            for ordinal in 0..manifest.chunks {
                cx.charge_work(1)?;
                let key = ordinal.to_be_bytes();
                let mut chunk = ChunkRead {
                    ordinal,
                    length: manifest.chunk_length(ordinal)?,
                    seen: false,
                    failed: false,
                    scope: cx.scope(),
                    out,
                    hash: &mut hash,
                    total: &mut length,
                };
                let found = records.read(address(CHUNK_NAMESPACE, &key), &mut chunk, cx)?;
                scope(cx, operation_scope)?;
                if chunk.failed || !found || !chunk.seen {
                    return Err(invalid("missing or invalid opaque chunk"));
                }
            }
            if length != manifest.length
                || ContentId::from_bytes(hash.finalize().into()) != manifest.digest
            {
                return Err(invalid("opaque reconstructed file digest differs"));
            }
            Ok(ReconstructionReport {
                records: chunks
                    .checked_add(1)
                    .ok_or(Error::Limit("opaque records"))?,
            })
        })();
        let released = release_owned(cx, operation_scope, bitmap_bytes);
        let report = result?;
        released?;
        Ok(report)
    }
}
struct ManifestRead {
    bytes: [u8; MANIFEST_BYTES],
    seen: bool,
    failed: bool,
    scope: OperationScope,
}
impl RecordSink for ManifestRead {
    fn record(&mut self, record: RecordRef<'_>, cx: &mut OperationContext<'_>) -> Result<()> {
        let result = (|| {
            scope(cx, &self.scope)?;
            if self.failed
                || self.seen
                || record.address != address(MANIFEST_NAMESPACE, b"")
                || record.value.len() != MANIFEST_BYTES
            {
                return Err(invalid("invalid opaque manifest point read"));
            }
            observe_record(record, cx)?;
            cx.charge_work(MANIFEST_BYTES)?;
            self.bytes.copy_from_slice(record.value);
            self.seen = true;
            Ok(())
        })();
        self.failed |= result.is_err();
        result
    }
}
struct Inventory<'a> {
    manifest: Manifest,
    manifest_bytes: &'a [u8; MANIFEST_BYTES],
    seen: &'a mut [u8],
    manifest_seen: bool,
    chunks_seen: u64,
    failed: bool,
    scope: OperationScope,
}
impl RecordSink for Inventory<'_> {
    fn record(&mut self, record: RecordRef<'_>, cx: &mut OperationContext<'_>) -> Result<()> {
        let result = (|| {
            scope(cx, &self.scope)?;
            if self.failed {
                return Err(invalid("opaque inventory callback previously failed"));
            }
            observe_record(record, cx)?;
            match record.address.namespace {
                MANIFEST_NAMESPACE => {
                    cx.charge_work(MANIFEST_BYTES)?;
                    if self.manifest_seen
                        || !record.address.key.is_empty()
                        || record.value != self.manifest_bytes
                    {
                        return Err(invalid("opaque inventory manifest changed or duplicated"));
                    }
                    self.manifest_seen = true;
                }
                CHUNK_NAMESPACE => {
                    let key: [u8; 8] = record
                        .address
                        .key
                        .try_into()
                        .map_err(|_| invalid("opaque chunk key must be a big-endian u64"))?;
                    let ordinal = u64::from_be_bytes(key);
                    if record.value.len() != self.manifest.chunk_length(ordinal)? {
                        return Err(invalid("opaque chunk length differs from manifest"));
                    }
                    let ordinal = usize_from(ordinal)?;
                    let mask = 1 << (ordinal % 8);
                    let byte = self
                        .seen
                        .get_mut(ordinal / 8)
                        .ok_or_else(|| invalid("opaque ordinal exceeds inventory"))?;
                    if *byte & mask != 0 {
                        return Err(invalid("duplicate opaque chunk ordinal"));
                    }
                    *byte |= mask;
                    self.chunks_seen = self
                        .chunks_seen
                        .checked_add(1)
                        .ok_or(Error::Limit("opaque inventory count"))?;
                }
                _ => return Err(invalid("unknown record in opaque file inventory")),
            }
            Ok(())
        })();
        self.failed |= result.is_err();
        result
    }
}
struct ChunkRead<'a> {
    ordinal: u64,
    length: usize,
    seen: bool,
    failed: bool,
    scope: OperationScope,
    out: &'a mut dyn ByteSink,
    hash: &'a mut Sha256,
    total: &'a mut u64,
}
impl RecordSink for ChunkRead<'_> {
    fn record(&mut self, record: RecordRef<'_>, cx: &mut OperationContext<'_>) -> Result<()> {
        let result = (|| {
            scope(cx, &self.scope)?;
            if self.failed
                || self.seen
                || record.address != address(CHUNK_NAMESPACE, &self.ordinal.to_be_bytes())
                || record.value.len() != self.length
            {
                return Err(invalid("invalid opaque chunk point read"));
            }
            observe_record(record, cx)?;
            cx.charge_work(record.value.len())?;
            if record.value.len() > cx.remaining_output_bytes() {
                return Err(Error::Limit("opaque output bytes"));
            }
            self.hash.update(record.value);
            *self.total = self
                .total
                .checked_add(record.value.len() as u64)
                .ok_or(Error::Limit("opaque output length"))?;
            self.seen = true;
            self.out.write(record.value, cx)?;
            scope(cx, &self.scope)
        })();
        self.failed |= result.is_err();
        result
    }
}
