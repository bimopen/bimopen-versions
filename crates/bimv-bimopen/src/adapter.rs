// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Portable contract view of exact legacy native records, projection 1.
//!
//! Namespace is the one-byte legacy `RecordKey` tag and key is its unchanged
//! payload. Concatenating them reproduces the existing key encoding. This view
//! never rewrites legacy manifests, envelopes, record IDs or revision bytes.
//! A borrowed snapshot is unvalidated input: native framing, saved-state and
//! model validation remain separate operations. No file codec is supplied.
#[cfg(all(feature = "native", not(target_family = "wasm")))]
pub mod native;

use crate::{NativeSnapshot, RecordKey};
use bimv_core::{
    Error, Result,
    adapter::{
        AdapterDescriptor, IdentityClaim, IdentityKind, ModelAdapter, OperationContext,
        OperationScope, ReconstructionKind, RecordAddressRef, RecordRef, RecordSink, RecordSource,
        ReferenceCoverage,
    },
};

/// Legacy numeric IDs can be reused within caller-established document lineage.
/// Metadata, binary resources and working journal addresses carry only
/// representation identity. No GUID, reference schema or lineage is inferred.
#[derive(Debug)]
pub struct BimopenAdapter {
    descriptor: AdapterDescriptor,
}
impl Default for BimopenAdapter {
    fn default() -> Self {
        Self::new()
    }
}
impl BimopenAdapter {
    pub fn new() -> Self {
        Self {
            descriptor: AdapterDescriptor {
                adapter_id: "it.bimopen.versions.bimopen".into(),
                implementation_version: "1".into(),
                contract_version: 1,
                projection_version: 1,
                payload_read_version: 2,
                payload_write_version: 2,
                identity: IdentityKind::LineageScopedReusable,
                identity_scheme: "local-u64-v1".into(),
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
impl ModelAdapter for BimopenAdapter {
    fn descriptor(&self) -> &AdapterDescriptor {
        &self.descriptor
    }
    fn identity(
        &self,
        record: RecordRef<'_>,
        cx: &mut OperationContext<'_>,
    ) -> Result<IdentityClaim> {
        with_decoded(record.address, cx, |key, _cx| {
            Ok(IdentityClaim {
                kind: match key {
                    RecordKey::Element(_)
                    | RecordKey::Type(_)
                    | RecordKey::View(_)
                    | RecordKey::Family(_) => IdentityKind::LineageScopedReusable,
                    RecordKey::Meta(_) | RecordKey::Blob(_) | RecordKey::Journal(_) => {
                        IdentityKind::RepresentationOnly
                    }
                },
            })
        })
    }
    // The existing recognized-reference catalog has its own parser and graph
    // budgets. It is not silently presented as shared-context schema coverage.
    // Defaults remain NotInspected and NotValidated until that bridge exists.
}
fn invalid(message: &'static str) -> Error {
    Error::Invalid(message.into())
}
fn add(a: usize, b: usize) -> Result<usize> {
    a.checked_add(b)
        .ok_or(Error::Limit("native adapter bridge bytes"))
}
fn scope(cx: &OperationContext<'_>, expected: &OperationScope) -> Result<()> {
    if !cx.same_scope(expected) {
        return Err(invalid("native adapter callback replaced its context"));
    }
    cx.check()
}
fn release(cx: &mut OperationContext<'_>, expected: &OperationScope, bytes: usize) -> Result<()> {
    if !cx.same_scope(expected) {
        return Err(invalid("native adapter callback replaced its context"));
    }
    // Original-scope cleanup is permitted after cancellation or deadline.
    cx.release_staging(bytes)
}
fn scratch(encoded_len: usize) -> Result<usize> {
    encoded_len
        .checked_mul(4)
        .and_then(|n| n.checked_add(128))
        .ok_or(Error::Limit("native adapter key staging"))
}
fn key_work(encoded_len: usize, cx: &mut OperationContext<'_>) -> Result<()> {
    cx.charge_work(
        encoded_len
            .checked_mul(4)
            .and_then(|n| n.checked_add(1))
            .ok_or(Error::Limit("native adapter key work"))?,
    )
}
fn owned(bytes: &[u8]) -> Result<Vec<u8>> {
    let mut value = Vec::new();
    value
        .try_reserve_exact(bytes.len())
        .map_err(|_| Error::Limit("native adapter key allocation"))?;
    value.extend_from_slice(bytes);
    Ok(value)
}

/// Emit the exact raw value and split legacy key through the shared contract.
/// Key encoding scratch is bounded before allocation; no payload is copied.
/// The sink must account for any data it retains. On error all output from its
/// surrounding visit remains provisional, including earlier valid records.
pub fn emit_record(
    key: &RecordKey,
    raw: &[u8],
    out: &mut dyn RecordSink,
    cx: &mut OperationContext<'_>,
) -> Result<()> {
    let expected = cx.scope();
    let payload_len = key.key_len();
    cx.charge_record(1, payload_len, raw.len())?;
    let encoded_len = add(payload_len, 1)?;
    key_work(encoded_len, cx)?;
    let held = scratch(encoded_len)?;
    cx.reserve_staging(held)?;
    let result = (|| {
        // This is the existing encoder, including the exact tag inventory.
        let bytes = key.encode();
        if bytes.len() != encoded_len {
            return Err(invalid("native key encoded length differs"));
        }
        out.record(
            RecordRef {
                address: RecordAddressRef {
                    namespace: &bytes[..1],
                    key: &bytes[1..],
                },
                value: raw,
            },
            cx,
        )?;
        scope(cx, &expected)
    })();
    let released = release(cx, &expected, held);
    result?;
    released
}
fn with_decoded<T>(
    address: RecordAddressRef<'_>,
    cx: &mut OperationContext<'_>,
    use_key: impl FnOnce(RecordKey, &mut OperationContext<'_>) -> Result<T>,
) -> Result<T> {
    cx.check_address(address)?;
    if address.namespace.len() != 1 {
        return Err(invalid("native address namespace must be one legacy tag"));
    }
    let encoded_len = add(address.key.len(), 1)?;
    key_work(encoded_len, cx)?;
    let held = scratch(encoded_len)?;
    let expected = cx.scope();
    cx.reserve_staging(held)?;
    let result: Result<T> = (|| {
        let mut encoded = owned(address.namespace)?;
        encoded
            .try_reserve_exact(address.key.len())
            .map_err(|_| Error::Limit("native adapter key allocation"))?;
        encoded.extend_from_slice(address.key);
        let key = RecordKey::decode(&encoded).map_err(|error| match error {
            crate::Error::Core(error) => error,
            crate::Error::Limit(message) => Error::Limit(message),
            _ => invalid("invalid legacy native record address"),
        })?;
        let result = use_key(key, cx)?;
        scope(cx, &expected)?;
        Ok(result)
    })();
    let released = release(cx, &expected, held);
    let value = result?;
    released?;
    Ok(value)
}
/// Decode the exact legacy namespace/key using its existing decoder. The
/// returned owned key is caller-owned; callers retaining it must reserve that
/// retention separately. This establishes address shape, not native validity.
pub fn decode_address(
    address: RecordAddressRef<'_>,
    cx: &mut OperationContext<'_>,
) -> Result<RecordKey> {
    with_decoded(address, cx, |key, _cx| Ok(key))
}

/// A borrowed, raw-only contract view. Construction performs no allocation,
/// parsing, native validation, file access or storage mutation. Record methods
/// apply the caller's cumulative bounds; they do not mint baseline evidence.
pub struct SnapshotRecordSource<'a> {
    snapshot: &'a NativeSnapshot,
}
impl<'a> SnapshotRecordSource<'a> {
    pub fn new(snapshot: &'a NativeSnapshot) -> Self {
        Self { snapshot }
    }
}
impl RecordSource for SnapshotRecordSource<'_> {
    fn visit(&self, out: &mut dyn RecordSink, cx: &mut OperationContext<'_>) -> Result<()> {
        let expected = cx.scope();
        for (key, raw) in &self.snapshot.records {
            cx.charge_work(1)?;
            emit_record(key, raw, out, cx)?;
            scope(cx, &expected)?;
        }
        scope(cx, &expected)
    }
    fn read(
        &self,
        address: RecordAddressRef<'_>,
        out: &mut dyn RecordSink,
        cx: &mut OperationContext<'_>,
    ) -> Result<bool> {
        with_decoded(address, cx, |key, cx| {
            // Logical lookup work bounds address comparisons along a balanced
            // map search; it is not a wall-clock or allocator/RSS certificate.
            let levels = (usize::BITS - self.snapshot.records.len().leading_zeros()) as usize + 1;
            cx.charge_work(
                add(key.key_len(), 1)?
                    .checked_mul(levels)
                    .and_then(|n| n.checked_mul(16))
                    .ok_or(Error::Limit("native adapter lookup work"))?,
            )?;
            if let Some(raw) = self.snapshot.records.get(&key) {
                emit_record(&key, raw, out, cx)?;
                Ok(true)
            } else {
                cx.check()?;
                Ok(false)
            }
        })
    }
}
