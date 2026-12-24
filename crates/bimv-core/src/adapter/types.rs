// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Format-independent data. Public values are claims and inputs, never proof.
use super::OperationContext;
use crate::{ContentId, Error, ProjectId, Result, TransactionId};
use serde::{Deserialize, Serialize};

pub const CONTRACT_VERSION: u16 = 1;
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IdentityKind {
    PermanentBirth,
    LineageScopedReusable,
    RepresentationOnly,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReconstructionKind {
    ExactRecords,
    ExactFileBytes,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReferenceCoverage {
    NotInspected,
    Partial,
    CompleteWithinSchema,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReferenceSchema {
    pub name: String,
    pub version: u32,
    pub fingerprint: ContentId,
    pub scope: String,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdapterDescriptor {
    pub adapter_id: String,
    pub implementation_version: String,
    pub contract_version: u16,
    pub projection_version: u32,
    pub payload_read_version: u32,
    pub payload_write_version: u32,
    pub identity: IdentityKind,
    pub identity_scheme: String,
    pub identity_version: u32,
    pub reconstruction: ReconstructionKind,
    pub reference_schema: Option<ReferenceSchema>,
    pub references: ReferenceCoverage,
    pub descriptions: bool,
    pub incremental: bool,
    pub candidate_validation: bool,
    /// A separate capability from batch input or whole-candidate validation.
    pub incremental_validation: bool,
    pub field_merge_proposals: bool,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdapterDeclaration {
    pub project: ProjectId,
    pub lineage: Vec<u8>,
    pub descriptor: AdapterDescriptor,
}
fn name(value: &str, cx: &mut OperationContext<'_>) -> Result<()> {
    if value.len() > cx.limits().max_name_bytes {
        return Err(Error::Limit("adapter name bytes"));
    }
    cx.charge_work(
        value
            .len()
            .checked_add(1)
            .ok_or(Error::Limit("adapter name work"))?,
    )?;
    if value.is_empty() || value.as_bytes().contains(&0) {
        return Err(Error::Invalid(
            "adapter name is empty or contains NUL".into(),
        ));
    }
    Ok(())
}
impl AdapterDescriptor {
    /// Shape and per-field bounds only. This does not select a reader, execute
    /// an adapter, charge encoded IO twice, or certify any declared capability.
    pub fn validate(&self, cx: &mut OperationContext<'_>) -> Result<()> {
        cx.check()?;
        name(&self.adapter_id, cx)?;
        name(&self.implementation_version, cx)?;
        name(&self.identity_scheme, cx)?;
        if self.contract_version != CONTRACT_VERSION {
            return Err(Error::Invalid(
                "unsupported adapter contract version".into(),
            ));
        }
        if [
            self.projection_version,
            self.payload_read_version,
            self.payload_write_version,
            self.identity_version,
        ]
        .contains(&0)
        {
            return Err(Error::Invalid("adapter version cannot be zero".into()));
        }
        if let Some(schema) = &self.reference_schema {
            name(&schema.name, cx)?;
            name(&schema.scope, cx)?;
            if schema.version == 0 {
                return Err(Error::Invalid(
                    "reference schema version cannot be zero".into(),
                ));
            }
        }
        if self.references == ReferenceCoverage::CompleteWithinSchema
            && self.reference_schema.is_none()
        {
            return Err(Error::Invalid(
                "complete reference coverage requires a schema".into(),
            ));
        }
        if self.incremental_validation
            && (!self.incremental || !self.candidate_validation || self.reference_schema.is_none())
        {
            return Err(Error::Invalid(
                "incremental validation requires input, validator and schema capabilities".into(),
            ));
        }
        Ok(())
    }
}
impl AdapterDeclaration {
    pub fn validate(&self, cx: &mut OperationContext<'_>) -> Result<()> {
        self.descriptor.validate(cx)?;
        if self.lineage.len() > cx.limits().max_lineage_bytes {
            return Err(Error::Limit("adapter lineage bytes"));
        }
        if self.lineage.is_empty() && self.descriptor.identity != IdentityKind::RepresentationOnly {
            return Err(Error::Invalid(
                "adapter identity requires caller-established lineage".into(),
            ));
        }
        Ok(())
    }
}

/// Opaque bytewise address; empty namespace/key are valid and remain distinct
/// from absence. A host may impose stricter format-specific constraints.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RecordAddressRef<'a> {
    pub namespace: &'a [u8],
    pub key: &'a [u8],
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecordRef<'a> {
    pub address: RecordAddressRef<'a>,
    pub value: &'a [u8],
}
/// Exact changed raw record bytes. BLOB commitments identify projected core
/// envelopes, not raw payload hashes. Deliveries borrow one callback and remain
/// provisional until the complete comparison succeeds; they grant no authority.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecordDeltaRef<'a> {
    pub address: RecordAddressRef<'a>,
    pub before: Option<&'a [u8]>,
    pub after: Option<&'a [u8]>,
    pub before_blob: Option<ContentId>,
    pub after_blob: Option<ContentId>,
}
/// Proposed exact whole-record replacement/deletion, borrowing one callback.
/// expected_blob names the projected core preimage, not raw payload identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecordChangeRef<'a> {
    pub address: RecordAddressRef<'a>,
    pub expected_blob: Option<ContentId>,
    pub value: Option<&'a [u8]>,
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RecordAddress {
    pub namespace: Vec<u8>,
    pub key: Vec<u8>,
}
impl RecordAddress {
    pub fn as_ref(&self) -> RecordAddressRef<'_> {
        RecordAddressRef {
            namespace: &self.namespace,
            key: &self.key,
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    pub address: RecordAddress,
    pub value: Vec<u8>,
}
impl Record {
    pub fn as_ref(&self) -> RecordRef<'_> {
        RecordRef {
            address: self.address.as_ref(),
            value: &self.value,
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordChange {
    pub address: RecordAddress,
    /// Exact core BLOB preimage of the projected envelope, not raw value hash.
    pub expected_blob: Option<ContentId>,
    /// None deletes; Some(empty) stores a present empty value.
    pub value: Option<Vec<u8>>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordBatch {
    pub project: ProjectId,
    pub branch: String,
    pub base: ContentId,
    /// Hash of the canonical declaration, distinct from its core BLOB ID.
    pub declaration: ContentId,
    pub transaction: TransactionId,
    pub changes: Vec<RecordChange>,
    pub message: String,
}

/// Scheme, version and reuse limitations come from the exact descriptor and
/// lineage. This claim does not manufacture cross-document correspondence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IdentityClaim {
    pub kind: IdentityKind,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReferenceTargetRef<'a> {
    Record(RecordAddressRef<'a>),
    External(&'a [u8]),
    Unresolved(&'a [u8]),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EdgeRef<'a> {
    pub source: RecordAddressRef<'a>,
    pub target: ReferenceTargetRef<'a>,
    pub relation: &'a [u8],
    pub occurrence: u64,
    pub path: &'a [u8],
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DescriptionRef<'a> {
    pub address: RecordAddressRef<'a>,
    pub value_hash: ContentId,
    pub label: Option<&'a str>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValidationScope {
    WholeCandidate,
    Scoped {
        touched: ContentId,
        affected: ContentId,
        unvalidated_remainder: bool,
    },
}
/// Diagnostic bindings only. Native admission never accepts this as private
/// proof, and scoped success cannot imply whole-model semantic validity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ValidationReport {
    pub candidate: ContentId,
    pub baseline: Option<ContentId>,
    pub declaration: ContentId,
    pub validator: ContentId,
    pub validator_version: u32,
    pub reference_schema: Option<ContentId>,
    pub reference_schema_version: Option<u32>,
    pub coverage: ReferenceCoverage,
    pub scope: ValidationScope,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ValidationOutcome {
    NotValidated,
    Invalid { diagnostic: String },
    Validated(Box<ValidationReport>),
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DecompositionReport {
    pub records: usize,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReconstructionReport {
    pub records: usize,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordAlternativeRef<'a> {
    Absent(RecordAddressRef<'a>),
    Present(RecordRef<'a>),
}
impl<'a> RecordAlternativeRef<'a> {
    pub fn address(self) -> RecordAddressRef<'a> {
        match self {
            Self::Absent(address) => address,
            Self::Present(record) => record.address,
        }
    }
}
/// Reserved form only. No field-merge algorithm or implicit choice is supplied.
/// The proposal is always unvalidated, independently of later validation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FieldProposalRef<'a> {
    pub context: ContentId,
    pub declaration: ContentId,
    pub schema: Option<ContentId>,
    pub record: RecordRef<'a>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldMergeOutcome {
    NotSupported,
    ProposedNotValidated,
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
    fn descriptor() -> AdapterDescriptor {
        AdapterDescriptor {
            adapter_id: "it.bimopen.versions.test".into(),
            implementation_version: "1".into(),
            contract_version: 1,
            projection_version: 1,
            payload_read_version: 1,
            payload_write_version: 1,
            identity: IdentityKind::LineageScopedReusable,
            identity_scheme: "caller-local".into(),
            identity_version: 1,
            reconstruction: ReconstructionKind::ExactRecords,
            reference_schema: None,
            references: ReferenceCoverage::NotInspected,
            descriptions: false,
            incremental: false,
            candidate_validation: false,
            incremental_validation: false,
            field_merge_proposals: false,
        }
    }
    #[test]
    fn independent_versions_lineage_and_incremental_validation_requirements() {
        let mut cx =
            OperationContext::new(OperationLimits::default(), &ZeroClock, &NeverCancelled).unwrap();
        let mut declaration = AdapterDeclaration {
            project: ProjectId::from_bytes([7; 16]),
            lineage: vec![1],
            descriptor: descriptor(),
        };
        declaration.validate(&mut cx).unwrap();
        for axis in 0..5 {
            let mut d = declaration.descriptor.clone();
            match axis {
                0 => d.contract_version = 2,
                1 => d.projection_version = 0,
                2 => d.payload_read_version = 0,
                3 => d.payload_write_version = 0,
                _ => d.identity_version = 0,
            }
            assert!(d.validate(&mut cx).is_err());
        }
        declaration.lineage.clear();
        assert!(declaration.validate(&mut cx).is_err());
        declaration.descriptor.identity = IdentityKind::RepresentationOnly;
        declaration.validate(&mut cx).unwrap();
        let d = &mut declaration.descriptor;
        d.incremental_validation = true;
        assert!(d.validate(&mut cx).is_err());
        d.incremental = true;
        d.candidate_validation = true;
        assert!(d.validate(&mut cx).is_err());
        d.reference_schema = Some(ReferenceSchema {
            name: "test-schema".into(),
            version: 1,
            fingerprint: ContentId::hash(b"independent schema"),
            scope: "recognized-fields".into(),
        });
        d.validate(&mut cx).unwrap();
        d.references = ReferenceCoverage::CompleteWithinSchema;
        d.validate(&mut cx).unwrap();
        d.reference_schema = None;
        assert!(d.validate(&mut cx).is_err());
        // Metadata scanning is work, independently of codec IO or claims.
        assert!(cx.work().work > 0);
        assert_eq!(cx.work().input_bytes, 0);
        assert_eq!(cx.work().output_bytes, 0);
        assert_eq!(cx.work().staging_bytes, 0);
        let mut zero_work = OperationContext::new(
            OperationLimits {
                max_work: 0,
                ..OperationLimits::default()
            },
            &ZeroClock,
            &NeverCancelled,
        )
        .unwrap();
        let mut oversized = descriptor();
        oversized.adapter_id = "x".repeat(zero_work.limits().max_name_bytes);
        oversized.adapter_id.push('\0');
        assert!(matches!(
            oversized.validate(&mut zero_work),
            Err(Error::Limit("adapter name bytes"))
        ));
        assert_eq!(zero_work.work(), crate::adapter::OperationWork::default());
        assert!(matches!(
            descriptor().validate(&mut zero_work),
            Err(Error::Limit("adapter work"))
        ));
        assert_eq!(zero_work.work(), crate::adapter::OperationWork::default());
    }
    #[test]
    fn byte_addresses_and_absence_have_no_implicit_format_or_identity() {
        let address = RecordAddress {
            namespace: vec![0, 255],
            key: vec![],
        };
        let empty = Record {
            address: address.clone(),
            value: vec![],
        };
        assert_eq!(empty.as_ref().address.namespace, &[0, 255]);
        assert!(empty.as_ref().value.is_empty());
        let absent = RecordChange {
            address: address.clone(),
            expected_blob: None,
            value: None,
        };
        let present = RecordChange {
            address,
            expected_blob: None,
            value: Some(vec![]),
        };
        assert_ne!(absent, present);
        assert_eq!(
            RecordAlternativeRef::Absent(empty.as_ref().address).address(),
            empty.as_ref().address
        );
        assert_ne!(
            RecordAlternativeRef::Absent(empty.as_ref().address),
            RecordAlternativeRef::Present(empty.as_ref())
        );
    }
}
