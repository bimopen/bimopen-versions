// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Canonical generic declaration and namespaced-record projection, profile 1.
//!
//! These codecs establish framing and exact address binding, never adapter
//! execution, semantic validity or publication authority. All variable lengths
//! are unsigned big-endian u64 values. Record decoding borrows the input. Owned
//! outputs are charged cumulatively as output/metadata; callers retaining them
//! must additionally account for their retention. Staging here covers the
//! allocation while constructing each returned value, not its later lifetime.
use super::{
    AdapterDeclaration, AdapterDescriptor, IdentityKind, OperationContext, ReconstructionKind,
    RecordAddressRef, RecordRef, ReferenceCoverage, ReferenceSchema,
};
use crate::{ContentId, ElementId, Error, ProjectId, Result};
use sha2::{Digest, Sha256};

const DECLARATION: &[u8; 4] = b"GBAD";
const RECORD: &[u8; 4] = b"GBAR";
const PROFILE: u16 = 1;
const RECORD_ID_DOMAIN: &[u8] = b"bimv/adapter-record-id/v1\0";
// First 16 bytes of SHA-256("bimv/adapter-manifest-id/v1\0").
const MANIFEST_ID: ElementId = ElementId::from_bytes([
    0xd0, 0x29, 0x75, 0x68, 0x7b, 0x87, 0xf3, 0x86, 0x2f, 0xbd, 0x17, 0x9b, 0xf8, 0xb3, 0x92, 0x04,
]);

fn invalid(message: &str) -> Error {
    Error::Invalid(message.into())
}
fn add(a: usize, b: usize) -> Result<usize> {
    a.checked_add(b).ok_or(Error::Limit("adapter codec bytes"))
}
fn field_len(bytes: &[u8]) -> Result<usize> {
    u64::try_from(bytes.len()).map_err(|_| Error::Limit("adapter encoded length"))?;
    add(8, bytes.len())
}
fn alloc(length: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(length)
        .map_err(|_| Error::Limit("adapter codec allocation"))?;
    Ok(bytes)
}
fn staged<T>(
    cx: &mut OperationContext<'_>,
    length: usize,
    make: impl FnOnce() -> Result<T>,
) -> Result<T> {
    cx.reserve_staging(length)?;
    let result = make();
    cx.release_staging(length)?;
    cx.check()?;
    result
}
fn put(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&(bytes.len() as u64).to_be_bytes());
    out.extend_from_slice(bytes);
}
fn projected_id(address: RecordAddressRef<'_>) -> ElementId {
    let mut hash = Sha256::new();
    hash.update(RECORD_ID_DOMAIN);
    hash.update((address.namespace.len() as u64).to_be_bytes());
    hash.update(address.namespace);
    hash.update((address.key.len() as u64).to_be_bytes());
    hash.update(address.key);
    let digest = hash.finalize();
    ElementId::from_bytes(digest[..16].try_into().expect("fixed SHA-256 prefix"))
}
fn checked_id(address: RecordAddressRef<'_>) -> Result<ElementId> {
    let id = projected_id(address);
    if id == manifest_id() {
        return Err(invalid(
            "adapter address collides with reserved declaration",
        ));
    }
    Ok(id)
}
/// Reserved core row for the declaration of a generic model root.
/// Existing non-generic projection formats retain their original reserved rows.
pub const fn manifest_id() -> ElementId {
    MANIFEST_ID
}
/// Deterministic profile-1 projection of the complete namespaced address.
/// A truncated ID alone is insufficient. Callers must decode existing rows and
/// compare the returned complete address with the requested address; two
/// different addresses sharing a projected ID must be refused, never replaced.
pub fn record_id(
    address: RecordAddressRef<'_>,
    cx: &mut OperationContext<'_>,
) -> Result<ElementId> {
    cx.check_address(address)?;
    cx.charge_work(add(16, add(address.namespace.len(), address.key.len())?)?)?;
    checked_id(address)
}
/// Encode exact address and payload bytes. An empty payload remains present;
/// deletion is a batch operation and has no record envelope.
pub fn encode_record(record: RecordRef<'_>, cx: &mut OperationContext<'_>) -> Result<Vec<u8>> {
    let length = record_encoded_length(record, cx)?;
    staged(cx, length, || encode_record_bytes(record, length))
}

/// Encode a record and keep its temporary staging reservation until the
/// consumer has finished using the temporary buffer. This is useful for
/// streaming paths that immediately spool the encoded bytes while also
/// retaining other staged structures.
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
pub(crate) fn with_encoded_record<T>(
    record: RecordRef<'_>,
    cx: &mut OperationContext<'_>,
    consume: impl FnOnce(&[u8], &mut OperationContext<'_>) -> Result<T>,
) -> Result<T> {
    let length = record_encoded_length(record, cx)?;
    cx.reserve_staging(length)?;
    let result = (|| {
        let bytes = encode_record_bytes(record, length)?;
        consume(&bytes, cx)
    })();
    let released = cx.release_staging(length);
    let output = result?;
    released?;
    cx.check()?;
    Ok(output)
}

/// Canonical record envelope size, including field lengths and address bytes.
/// This measures framing only and does not validate any record fields.
pub fn record_envelope_len(namespace: usize, key: usize, value: usize) -> Result<usize> {
    add(30, add(namespace, add(key, value)?)?)
}

fn record_encoded_length(record: RecordRef<'_>, cx: &mut OperationContext<'_>) -> Result<usize> {
    cx.charge_record(
        record.address.namespace.len(),
        record.address.key.len(),
        record.value.len(),
    )?;
    let length = record_envelope_len(
        record.address.namespace.len(),
        record.address.key.len(),
        record.value.len(),
    )?;
    cx.charge_output(length)?;
    cx.charge_work(add(
        length,
        add(record.address.namespace.len(), record.address.key.len())?,
    )?)?;
    checked_id(record.address)?;
    Ok(length)
}

fn encode_record_bytes(record: RecordRef<'_>, length: usize) -> Result<Vec<u8>> {
    let mut bytes = alloc(length)?;
    bytes.extend_from_slice(RECORD);
    bytes.extend_from_slice(&PROFILE.to_be_bytes());
    put(&mut bytes, record.address.namespace);
    put(&mut bytes, record.address.key);
    put(&mut bytes, record.value);
    Ok(bytes)
}
/// Decode without copying namespace, key or payload. Bounds and complete
/// framing are checked before any application interpretation; the supplied core
/// ID must match the complete stored address and cannot be the declaration row.
pub fn decode_record<'a>(
    id: ElementId,
    bytes: &'a [u8],
    cx: &mut OperationContext<'_>,
) -> Result<RecordRef<'a>> {
    if id == manifest_id() {
        return Err(invalid("reserved adapter declaration is not a record"));
    }
    let (projected, record) = decode_record_envelope(bytes, cx)?;
    if projected != id {
        return Err(invalid(
            "adapter record address does not match core identity",
        ));
    }
    Ok(record)
}

/// Decode an incoming record before it has a storage key. Use `decode_record`
/// when reading a stored record whose key also needs verification.
pub fn decode_record_envelope<'a>(
    bytes: &'a [u8],
    cx: &mut OperationContext<'_>,
) -> Result<(ElementId, RecordRef<'a>)> {
    cx.charge_input_work(bytes.len())?;
    let limits = cx.limits();
    let mut reader = Reader::new(bytes, RECORD)?;
    let namespace = reader.field(limits.max_namespace_bytes)?;
    let key = reader.field(limits.max_key_bytes)?;
    let value = reader.field(limits.max_value_bytes)?;
    reader.finish()?;
    let address = RecordAddressRef { namespace, key };
    // The framing reader has already checked each field's size.
    cx.charge_record_totals(1, namespace.len(), key.len(), value.len())?;
    cx.charge_work(add(namespace.len(), key.len())?)?;
    let projected = checked_id(address)?;
    cx.check()?;
    Ok((projected, RecordRef { address, value }))
}

fn declaration_len(declaration: &AdapterDeclaration) -> Result<usize> {
    let d = &declaration.descriptor;
    let mut length = 6 + 16 + 2 + 4 + 4 + 4 + 1 + 4 + 1 + 1 + 1 + 1;
    for field in [
        &declaration.lineage[..],
        d.adapter_id.as_bytes(),
        d.implementation_version.as_bytes(),
        d.identity_scheme.as_bytes(),
    ] {
        length = add(length, field_len(field)?)?;
    }
    if let Some(schema) = &d.reference_schema {
        length = add(
            length,
            add(
                4 + 32,
                add(
                    field_len(schema.name.as_bytes())?,
                    field_len(schema.scope.as_bytes())?,
                )?,
            )?,
        )?;
    }
    Ok(length)
}
/// Encode one project/lineage-bound declaration. This preserves core revision
/// encodings: the returned bytes belong at `manifest_id()` in the model tree.
pub fn encode_declaration(
    declaration: &AdapterDeclaration,
    cx: &mut OperationContext<'_>,
) -> Result<Vec<u8>> {
    declaration.validate(cx)?;
    let length = declaration_len(declaration)?;
    cx.charge_metadata(length)?;
    cx.charge_output(length)?;
    cx.charge_work(length)?;
    staged(cx, length, || {
        let d = &declaration.descriptor;
        let mut out = alloc(length)?;
        out.extend_from_slice(DECLARATION);
        out.extend_from_slice(&PROFILE.to_be_bytes());
        out.extend_from_slice(declaration.project.as_bytes());
        put(&mut out, &declaration.lineage);
        put(&mut out, d.adapter_id.as_bytes());
        put(&mut out, d.implementation_version.as_bytes());
        out.extend_from_slice(&d.contract_version.to_be_bytes());
        out.extend_from_slice(&d.projection_version.to_be_bytes());
        out.extend_from_slice(&d.payload_read_version.to_be_bytes());
        out.extend_from_slice(&d.payload_write_version.to_be_bytes());
        out.push(match d.identity {
            IdentityKind::PermanentBirth => 0,
            IdentityKind::LineageScopedReusable => 1,
            IdentityKind::RepresentationOnly => 2,
        });
        put(&mut out, d.identity_scheme.as_bytes());
        out.extend_from_slice(&d.identity_version.to_be_bytes());
        out.push(match d.reconstruction {
            ReconstructionKind::ExactRecords => 0,
            ReconstructionKind::ExactFileBytes => 1,
        });
        out.push(match d.references {
            ReferenceCoverage::NotInspected => 0,
            ReferenceCoverage::Partial => 1,
            ReferenceCoverage::CompleteWithinSchema => 2,
        });
        out.push(
            u8::from(d.descriptions)
                | (u8::from(d.incremental) << 1)
                | (u8::from(d.candidate_validation) << 2)
                | (u8::from(d.field_merge_proposals) << 3)
                | (u8::from(d.incremental_validation) << 4),
        );
        out.push(u8::from(d.reference_schema.is_some()));
        if let Some(schema) = &d.reference_schema {
            put(&mut out, schema.name.as_bytes());
            out.extend_from_slice(&schema.version.to_be_bytes());
            out.extend_from_slice(schema.fingerprint.as_bytes());
            put(&mut out, schema.scope.as_bytes());
        }
        debug_assert_eq!(out.len(), length);
        Ok(out)
    })
}
fn owned(bytes: &[u8]) -> Result<Vec<u8>> {
    let mut out = alloc(bytes.len())?;
    out.extend_from_slice(bytes);
    Ok(out)
}
fn text(bytes: &[u8]) -> Result<String> {
    // UTF-8 is validated during the complete borrowed preflight below.
    String::from_utf8(owned(bytes)?).map_err(|_| invalid("adapter metadata UTF-8"))
}
/// Strict bounded declaration decode. All framing, names, flags and lengths
/// are borrowed-preflighted before copying any caller-controlled field.
/// Recognizing a declaration does not register or execute its adapter.
pub fn decode_declaration(
    bytes: &[u8],
    cx: &mut OperationContext<'_>,
) -> Result<AdapterDeclaration> {
    cx.charge_input(bytes.len())?;
    cx.charge_metadata(bytes.len())?;
    cx.charge_work(bytes.len())?;
    let limits = cx.limits();
    let mut r = Reader::new(bytes, DECLARATION)?;
    let project = ProjectId::from_bytes(r.array()?);
    let lineage = r.field(limits.max_lineage_bytes)?;
    let adapter_id = r.name(limits.max_name_bytes)?;
    let implementation_version = r.name(limits.max_name_bytes)?;
    let contract_version = r.u16()?;
    if contract_version != 1 {
        return Err(invalid("unsupported adapter contract version"));
    }
    let projection_version = r.u32()?;
    let payload_read_version = r.u32()?;
    let payload_write_version = r.u32()?;
    let identity = match r.byte()? {
        0 => IdentityKind::PermanentBirth,
        1 => IdentityKind::LineageScopedReusable,
        2 => IdentityKind::RepresentationOnly,
        _ => return Err(invalid("unknown adapter identity tag")),
    };
    let identity_scheme = r.name(limits.max_name_bytes)?;
    let identity_version = r.u32()?;
    let reconstruction = match r.byte()? {
        0 => ReconstructionKind::ExactRecords,
        1 => ReconstructionKind::ExactFileBytes,
        _ => return Err(invalid("unknown adapter reconstruction tag")),
    };
    let references = match r.byte()? {
        0 => ReferenceCoverage::NotInspected,
        1 => ReferenceCoverage::Partial,
        2 => ReferenceCoverage::CompleteWithinSchema,
        _ => return Err(invalid("unknown adapter reference coverage")),
    };
    let flags = r.byte()?;
    if flags & !31 != 0 {
        return Err(invalid("unknown adapter capability bits"));
    }
    let schema = match r.byte()? {
        0 => None,
        1 => Some((
            r.name(limits.max_name_bytes)?,
            r.u32()?,
            ContentId::from_bytes(r.array()?),
            r.name(limits.max_name_bytes)?,
        )),
        _ => return Err(invalid("noncanonical adapter schema option")),
    };
    r.finish()?;
    if projection_version == 0
        || payload_read_version == 0
        || payload_write_version == 0
        || identity_version == 0
        || schema.as_ref().is_some_and(|s| s.1 == 0)
    {
        return Err(invalid("zero adapter version"));
    }
    if lineage.is_empty() && identity != IdentityKind::RepresentationOnly {
        return Err(invalid("adapter identity requires lineage"));
    }
    if references == ReferenceCoverage::CompleteWithinSchema && schema.is_none() {
        return Err(invalid("complete adapter references require schema"));
    }
    if flags & 16 != 0 && (flags & 2 == 0 || flags & 4 == 0 || schema.is_none()) {
        return Err(invalid(
            "incremental validation requires input, validation and schema capabilities",
        ));
    }
    // The complete encoded length safely dominates all retained dynamic fields.
    let declaration = staged(cx, bytes.len(), || {
        Ok(AdapterDeclaration {
            project,
            lineage: owned(lineage)?,
            descriptor: AdapterDescriptor {
                adapter_id: text(adapter_id)?,
                implementation_version: text(implementation_version)?,
                contract_version,
                projection_version,
                payload_read_version,
                payload_write_version,
                identity,
                identity_scheme: text(identity_scheme)?,
                identity_version,
                reconstruction,
                reference_schema: schema
                    .map(|s| -> Result<_> {
                        Ok(ReferenceSchema {
                            name: text(s.0)?,
                            version: s.1,
                            fingerprint: s.2,
                            scope: text(s.3)?,
                        })
                    })
                    .transpose()?,
                references,
                descriptions: flags & 1 != 0,
                incremental: flags & 2 != 0,
                candidate_validation: flags & 4 != 0,
                field_merge_proposals: flags & 8 != 0,
                incremental_validation: flags & 16 != 0,
            },
        })
    })?;
    declaration.validate(cx)?;
    Ok(declaration)
}

struct Reader<'a> {
    bytes: &'a [u8],
    position: usize,
}
impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8], magic: &[u8; 4]) -> Result<Self> {
        if bytes.get(..4) != Some(magic.as_slice())
            || bytes.get(4..6) != Some(PROFILE.to_be_bytes().as_slice())
        {
            return Err(invalid("unsupported adapter codec profile"));
        }
        Ok(Self { bytes, position: 6 })
    }
    fn take(&mut self, length: usize) -> Result<&'a [u8]> {
        let end = add(self.position, length)?;
        let value = self
            .bytes
            .get(self.position..end)
            .ok_or_else(|| invalid("truncated adapter envelope"))?;
        self.position = end;
        Ok(value)
    }
    fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        Ok(self.take(N)?.try_into().expect("checked fixed field"))
    }
    fn byte(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_be_bytes(self.array()?))
    }
    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_be_bytes(self.array()?))
    }
    fn field(&mut self, max: usize) -> Result<&'a [u8]> {
        let count = u64::from_be_bytes(self.array()?);
        if count > max as u64 {
            return Err(Error::Limit("adapter encoded field length"));
        }
        let count =
            usize::try_from(count).map_err(|_| Error::Limit("adapter encoded field length"))?;
        self.take(count)
    }
    fn name(&mut self, max: usize) -> Result<&'a [u8]> {
        let bytes = self.field(max)?;
        if bytes.is_empty() || bytes.contains(&0) || std::str::from_utf8(bytes).is_err() {
            return Err(invalid("adapter metadata name"));
        }
        Ok(bytes)
    }
    fn finish(self) -> Result<()> {
        if self.position != self.bytes.len() {
            return Err(invalid("trailing adapter envelope data"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapter::{Clock, NeverCancelled, OperationLimits};
    use std::time::Duration;

    struct ZeroClock;
    impl Clock for ZeroClock {
        fn now(&self) -> Duration {
            Duration::ZERO
        }
    }
    static CLOCK: ZeroClock = ZeroClock;
    static CANCEL: NeverCancelled = NeverCancelled;
    fn context(limits: OperationLimits) -> OperationContext<'static> {
        OperationContext::new(limits, &CLOCK, &CANCEL).unwrap()
    }
    fn declaration() -> AdapterDeclaration {
        AdapterDeclaration {
            project: ProjectId::from_bytes([1; 16]),
            lineage: vec![255],
            descriptor: AdapterDescriptor {
                adapter_id: "it.bimopen.versions.codec-test".into(),
                implementation_version: "1".into(),
                contract_version: 1,
                projection_version: 1,
                payload_read_version: 1,
                payload_write_version: 1,
                identity: IdentityKind::RepresentationOnly,
                identity_scheme: "opaque-v1".into(),
                identity_version: 1,
                reconstruction: ReconstructionKind::ExactRecords,
                reference_schema: None,
                references: ReferenceCoverage::NotInspected,
                descriptions: false,
                incremental: false,
                candidate_validation: false,
                field_merge_proposals: false,
                incremental_validation: false,
            },
        }
    }
    fn record() -> RecordRef<'static> {
        RecordRef {
            address: RecordAddressRef {
                namespace: &[255, 0],
                key: &[0, 127],
            },
            value: &[0, 255],
        }
    }
    const RECORD_VECTOR: &str =
        "4742415200010000000000000002ff000000000000000002007f000000000000000200ff";
    const DECLARATION_VECTOR: &str = "474241440001010101010101010101010101010101010000000000000001ff000000000000001e69742e62696d6f70656e2e76657273696f6e732e636f6465632d7465737400000000000000013100010000000100000001000000010200000000000000096f70617175652d76310000000100000000";
    #[test]
    fn independent_literal_vectors_bind_binary_addresses_and_declaration() {
        // Literal framing and SHA answers were independently constructed from
        // the documented fields, without calling either encoder.
        let mut cx = context(OperationLimits::default());
        let bytes = encode_record(record(), &mut cx).unwrap();
        assert_eq!(hex::encode(&bytes), RECORD_VECTOR);
        let id = record_id(record().address, &mut cx).unwrap();
        assert_eq!(id.to_string(), "3ac84067cc156ea71c9b3987c675fd9d");
        assert_eq!(
            manifest_id().to_string(),
            "d02975687b87f3862fbd179bf8b39204"
        );
        let manifest_digest = ContentId::hash(b"bimv/adapter-manifest-id/v1\0");
        assert_eq!(manifest_id().as_bytes(), &manifest_digest.as_bytes()[..16]);
        let borrowed = decode_record(id, &bytes, &mut cx).unwrap();
        assert_eq!(borrowed.address.namespace, &[255, 0]);
        assert_eq!(borrowed.address.key, &[0, 127]);
        assert_eq!(borrowed.value, &[0, 255]);
        assert!(std::ptr::eq(borrowed.value, &bytes[bytes.len() - 2..]));
        let encoded = encode_declaration(&declaration(), &mut cx).unwrap();
        assert_eq!(hex::encode(&encoded), DECLARATION_VECTOR);
        assert_eq!(
            ContentId::hash(&encoded).to_string(),
            "9554c864c5d2de6a2c9b74c266de660c191799b7ad1f734f63b65297d1201fef"
        );
        let decoded = decode_declaration(&encoded, &mut cx).unwrap();
        assert_eq!(encode_declaration(&decoded, &mut cx).unwrap(), encoded);
    }
    #[test]
    fn length_framing_and_full_address_are_part_of_identity_not_payload() {
        let mut cx = context(OperationLimits::default());
        let a = RecordAddressRef {
            namespace: b"a",
            key: b"bc",
        };
        let b = RecordAddressRef {
            namespace: b"ab",
            key: b"c",
        };
        let a_id = record_id(a, &mut cx).unwrap();
        let b_id = record_id(b, &mut cx).unwrap();
        assert_ne!(a_id, b_id);
        let empty = encode_record(
            RecordRef {
                address: a,
                value: b"",
            },
            &mut cx,
        )
        .unwrap();
        assert_eq!(decode_record(a_id, &empty, &mut cx).unwrap().value, b"");
        assert!(decode_record(b_id, &empty, &mut cx).is_err());
        assert!(decode_record(manifest_id(), &empty, &mut cx).is_err());
        let changed = encode_record(
            RecordRef {
                address: a,
                value: b"different\0",
            },
            &mut cx,
        )
        .unwrap();
        assert_eq!(
            decode_record(a_id, &changed, &mut cx).unwrap().value,
            b"different\0"
        );
    }
    #[test]
    fn declaration_all_optional_metadata_and_capability_tags_roundtrip() {
        for identity in [
            IdentityKind::PermanentBirth,
            IdentityKind::LineageScopedReusable,
            IdentityKind::RepresentationOnly,
        ] {
            let mut d = declaration();
            d.descriptor.identity = identity;
            d.descriptor.reconstruction = ReconstructionKind::ExactFileBytes;
            d.descriptor.reference_schema = Some(ReferenceSchema {
                name: "host.schema".into(),
                version: 3,
                fingerprint: ContentId::from_bytes([9; 32]),
                scope: "saved-records".into(),
            });
            d.descriptor.references = ReferenceCoverage::CompleteWithinSchema;
            d.descriptor.descriptions = true;
            d.descriptor.incremental = true;
            d.descriptor.candidate_validation = true;
            d.descriptor.field_merge_proposals = true;
            d.descriptor.incremental_validation = true;
            let mut cx = context(OperationLimits::default());
            let bytes = encode_declaration(&d, &mut cx).unwrap();
            let decoded = decode_declaration(&bytes, &mut cx).unwrap();
            assert_eq!(decoded.descriptor.identity, identity);
            assert_eq!(
                decoded.descriptor.reference_schema.unwrap().fingerprint,
                ContentId::from_bytes([9; 32])
            );
            let decoded = decode_declaration(&bytes, &mut cx).unwrap();
            assert_eq!(encode_declaration(&decoded, &mut cx).unwrap(), bytes);
        }
    }
    #[test]
    fn malformed_declarations_fail_borrowed_preflight_before_zero_staging() {
        let literal = hex::decode(DECLARATION_VECTOR).unwrap();
        // These are fixed positions in the independently written vector.
        for (offset, value) in [
            (5, 2),
            (79, 2),
            (92, 3),
            (114, 2),
            (115, 3),
            (116, 16), // Known capability, but its required schema/flags are absent.
            (116, 32),
            (117, 2),
            (39, 0),
        ] {
            let mut bytes = literal.clone();
            bytes[offset] = value;
            let mut cx = context(OperationLimits {
                max_staging_bytes: 0,
                ..Default::default()
            });
            assert!(
                matches!(decode_declaration(&bytes, &mut cx), Err(Error::Invalid(_))),
                "offset {offset}"
            );
        }
        let mut trailing = literal.clone();
        trailing.push(0);
        let mut cx = context(OperationLimits {
            max_staging_bytes: 0,
            ..Default::default()
        });
        assert!(matches!(
            decode_declaration(&trailing, &mut cx),
            Err(Error::Invalid(_))
        ));
        let mut huge = literal;
        huge[22..30].copy_from_slice(&u64::MAX.to_be_bytes());
        let mut cx = context(OperationLimits {
            max_staging_bytes: 0,
            ..Default::default()
        });
        assert!(matches!(
            decode_declaration(&huge, &mut cx),
            Err(Error::Limit("adapter encoded field length"))
        ));
    }
    #[test]
    fn record_unknown_profiles_truncation_trailing_and_hostile_lengths_refuse() {
        let literal = hex::decode(RECORD_VECTOR).unwrap();
        let mut cx = context(OperationLimits::default());
        let id = record_id(record().address, &mut cx).unwrap();
        for end in 0..literal.len() {
            assert!(decode_record(id, &literal[..end], &mut cx).is_err());
        }
        let mut future = literal.clone();
        future[5] = 2;
        assert!(decode_record(id, &future, &mut cx).is_err());
        let mut trailing = literal.clone();
        trailing.push(0);
        assert!(decode_record(id, &trailing, &mut cx).is_err());
        let mut hostile = literal;
        hostile[6..14].copy_from_slice(&u64::MAX.to_be_bytes());
        assert!(matches!(
            decode_record(id, &hostile, &mut cx),
            Err(Error::Limit("adapter encoded field length"))
        ));
    }
    #[test]
    fn exact_metadata_output_staging_and_record_limits_are_cumulative() {
        let length = hex::decode(DECLARATION_VECTOR).unwrap().len();
        let exact = OperationLimits {
            max_metadata_bytes: length,
            max_output_bytes: length,
            max_staging_bytes: length,
            ..Default::default()
        };
        assert!(encode_declaration(&declaration(), &mut context(exact)).is_ok());
        for below in [
            OperationLimits {
                max_metadata_bytes: length - 1,
                ..exact
            },
            OperationLimits {
                max_output_bytes: length - 1,
                ..exact
            },
            OperationLimits {
                max_staging_bytes: length - 1,
                ..exact
            },
        ] {
            assert!(encode_declaration(&declaration(), &mut context(below)).is_err());
        }
        let raw = hex::decode(DECLARATION_VECTOR).unwrap();
        let exact = OperationLimits {
            max_metadata_bytes: length,
            max_input_bytes: length,
            max_staging_bytes: length,
            ..Default::default()
        };
        assert!(decode_declaration(&raw, &mut context(exact)).is_ok());
        for below in [
            OperationLimits {
                max_metadata_bytes: length - 1,
                ..exact
            },
            OperationLimits {
                max_input_bytes: length - 1,
                ..exact
            },
            OperationLimits {
                max_staging_bytes: length - 1,
                ..exact
            },
        ] {
            assert!(decode_declaration(&raw, &mut context(below)).is_err());
        }
        let mut cx = context(OperationLimits {
            max_records: 1,
            max_namespace_bytes: 2,
            max_key_bytes: 2,
            max_value_bytes: 2,
            max_record_bytes: 6,
            ..Default::default()
        });
        let id = record_id(record().address, &mut cx).unwrap();
        let raw = hex::decode(RECORD_VECTOR).unwrap();
        assert!(decode_record(id, &raw, &mut cx).is_ok());
        assert!(matches!(
            decode_record(id, &raw, &mut cx),
            Err(Error::Limit(_))
        ));
        for below in [
            OperationLimits {
                max_namespace_bytes: 1,
                ..Default::default()
            },
            OperationLimits {
                max_key_bytes: 1,
                ..Default::default()
            },
            OperationLimits {
                max_value_bytes: 1,
                ..Default::default()
            },
            OperationLimits {
                max_record_bytes: 5,
                ..Default::default()
            },
        ] {
            assert!(encode_record(record(), &mut context(below)).is_err());
        }
    }
}
