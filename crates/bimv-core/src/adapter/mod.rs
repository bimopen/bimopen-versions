// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Portable, format-independent adapter contract, version 1.
//!
//! Adapters are trusted host code, not sandboxed plugins. Descriptors and
//! diagnostic outcomes never authorize publication. Core-owned preparation,
//! exact guards and durability remain separate from this record interface.
pub mod codec;
pub mod conformance;
mod context;
pub mod merge;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
pub mod native;
pub mod opaque;
pub mod opaque_diff;
pub mod projection;
pub mod scene;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
pub mod session;
mod types;
use crate::{ContentId, Result};
pub use context::*;
pub use types::*;

/// Receivers check lengths and reserve retention before copying borrowed data.
/// Sources charge traversal, reads and decoding under the supplied original
/// context. Repeated visits consume cumulative work; no callback may reset it.
pub trait RecordSink {
    fn record(&mut self, record: RecordRef<'_>, cx: &mut OperationContext<'_>) -> Result<()>;
}
pub trait RecordSource {
    /// Visits every distinct address exactly once; order is not prescribed.
    fn visit(&self, out: &mut dyn RecordSink, cx: &mut OperationContext<'_>) -> Result<()>;
    /// Delivers the exact matching record once, or nothing on absence.
    fn read(
        &self,
        address: RecordAddressRef<'_>,
        out: &mut dyn RecordSink,
        cx: &mut OperationContext<'_>,
    ) -> Result<bool>;
}
pub trait ByteSource {
    /// Returns at most buffer.len() bytes, zero only at EOF. The provider charges
    /// actual input bytes before exposing them, using the supplied context.
    fn read(&mut self, buffer: &mut [u8], cx: &mut OperationContext<'_>) -> Result<usize>;
}
pub trait ByteSink {
    /// The provider charges output bytes before writing/retaining them.
    fn write(&mut self, bytes: &[u8], cx: &mut OperationContext<'_>) -> Result<()>;
}
pub trait EdgeSink {
    fn edge(&mut self, edge: EdgeRef<'_>, cx: &mut OperationContext<'_>) -> Result<()>;
}
pub trait DescriptionSink {
    fn description(
        &mut self,
        description: DescriptionRef<'_>,
        cx: &mut OperationContext<'_>,
    ) -> Result<()>;
}
pub trait ProposalSink {
    fn proposal(
        &mut self,
        proposal: FieldProposalRef<'_>,
        cx: &mut OperationContext<'_>,
    ) -> Result<()>;
}
pub trait ModelAdapter {
    fn descriptor(&self) -> &AdapterDescriptor;
    fn identity(
        &self,
        record: RecordRef<'_>,
        cx: &mut OperationContext<'_>,
    ) -> Result<IdentityClaim> {
        cx.check_address(record.address)?;
        cx.charge_work(1)?;
        Ok(IdentityClaim {
            kind: self.descriptor().identity,
        })
    }
    fn references(
        &self,
        _record: RecordRef<'_>,
        _out: &mut dyn EdgeSink,
        cx: &mut OperationContext<'_>,
    ) -> Result<ReferenceCoverage> {
        cx.check()?;
        Ok(ReferenceCoverage::NotInspected)
    }
    fn describe(
        &self,
        record: RecordRef<'_>,
        out: &mut dyn DescriptionSink,
        cx: &mut OperationContext<'_>,
    ) -> Result<()> {
        let scope = cx.scope();
        cx.check_record_lengths(
            record.address.namespace.len(),
            record.address.key.len(),
            record.value.len(),
        )?;
        cx.charge_work(
            record
                .value
                .len()
                .checked_add(1)
                .ok_or(crate::Error::Limit("adapter description work"))?,
        )?;
        let value_hash = ContentId::hash(record.value);
        cx.check()?;
        out.description(
            DescriptionRef {
                address: record.address,
                value_hash,
                label: None,
            },
            cx,
        )?;
        if !cx.same_scope(&scope) {
            return Err(crate::Error::Invalid(
                "adapter description callback replaced its context".into(),
            ));
        }
        cx.check()
    }
    fn validate_candidate(
        &self,
        _records: &dyn RecordSource,
        cx: &mut OperationContext<'_>,
    ) -> Result<ValidationOutcome> {
        cx.check()?;
        Ok(ValidationOutcome::NotValidated)
    }
}
pub trait FileAdapter: ModelAdapter {
    fn decompose(
        &self,
        input: &mut dyn ByteSource,
        out: &mut dyn RecordSink,
        cx: &mut OperationContext<'_>,
    ) -> Result<DecompositionReport>;
    fn recompose(
        &self,
        records: &dyn RecordSource,
        out: &mut dyn ByteSink,
        cx: &mut OperationContext<'_>,
    ) -> Result<ReconstructionReport>;
}
pub trait IncrementalAdapter: ModelAdapter {
    fn validate_batch(
        &self,
        _base: &dyn RecordSource,
        _batch: &RecordBatch,
        cx: &mut OperationContext<'_>,
    ) -> Result<ValidationOutcome> {
        cx.check()?;
        Ok(ValidationOutcome::NotValidated)
    }
}
/// Reserved optional shape only. Implementing a future proposer cannot turn a
/// heuristic proposal into validation, explicit user choice or publication.
pub trait FieldMergeProposer: ModelAdapter {
    fn propose_fields(
        &self,
        _base: RecordAlternativeRef<'_>,
        _ours: RecordAlternativeRef<'_>,
        _theirs: RecordAlternativeRef<'_>,
        _out: &mut dyn ProposalSink,
        cx: &mut OperationContext<'_>,
    ) -> Result<FieldMergeOutcome> {
        cx.check()?;
        Ok(FieldMergeOutcome::NotSupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Error;
    use std::time::Duration;
    struct ZeroClock;
    impl Clock for ZeroClock {
        fn now(&self) -> Duration {
            Duration::ZERO
        }
    }
    struct Adapter(AdapterDescriptor);
    impl ModelAdapter for Adapter {
        fn descriptor(&self) -> &AdapterDescriptor {
            &self.0
        }
    }
    #[derive(Default)]
    struct Description {
        calls: usize,
        value_hash: Option<ContentId>,
    }
    impl DescriptionSink for Description {
        fn description(
            &mut self,
            description: DescriptionRef<'_>,
            cx: &mut OperationContext<'_>,
        ) -> Result<()> {
            cx.check()?;
            assert_eq!(
                description.address,
                RecordAddressRef {
                    namespace: b"records",
                    key: b"empty"
                }
            );
            assert_eq!(description.label, None);
            self.calls += 1;
            self.value_hash = Some(description.value_hash);
            Ok(())
        }
    }
    struct ReplacingDescription;
    impl DescriptionSink for ReplacingDescription {
        fn description(
            &mut self,
            _: DescriptionRef<'_>,
            cx: &mut OperationContext<'_>,
        ) -> Result<()> {
            *cx = OperationContext::new(cx.limits(), &ZeroClock, &NeverCancelled)?;
            Ok(())
        }
    }
    #[test]
    fn empty_default_description_charges_work_before_output() {
        let adapter = Adapter(AdapterDescriptor {
            adapter_id: "it.bimopen.versions.default-description-test".into(),
            implementation_version: "1".into(),
            contract_version: 1,
            projection_version: 1,
            payload_read_version: 1,
            payload_write_version: 1,
            identity: IdentityKind::RepresentationOnly,
            identity_scheme: "raw-address".into(),
            identity_version: 1,
            reconstruction: ReconstructionKind::ExactRecords,
            reference_schema: None,
            references: ReferenceCoverage::NotInspected,
            descriptions: false,
            incremental: false,
            candidate_validation: false,
            incremental_validation: false,
            field_merge_proposals: false,
        });
        let record = RecordRef {
            address: RecordAddressRef {
                namespace: b"records",
                key: b"empty",
            },
            value: b"",
        };
        let mut description = Description::default();
        let mut refused = OperationContext::new(
            OperationLimits {
                max_work: 0,
                ..OperationLimits::default()
            },
            &ZeroClock,
            &NeverCancelled,
        )
        .unwrap();
        assert!(matches!(
            adapter.describe(record, &mut description, &mut refused),
            Err(Error::Limit(_))
        ));
        assert_eq!(description.calls, 0);
        assert_eq!(refused.work().work, 0);
        let mut exact = OperationContext::new(
            OperationLimits {
                max_work: 1,
                ..OperationLimits::default()
            },
            &ZeroClock,
            &NeverCancelled,
        )
        .unwrap();
        adapter
            .describe(record, &mut description, &mut exact)
            .unwrap();
        assert_eq!(exact.work().work, 1);
        assert_eq!(description.calls, 1);
        assert_eq!(
            description.value_hash.unwrap().to_string(),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert!(matches!(
            adapter.describe(record, &mut description, &mut exact),
            Err(Error::Limit(_))
        ));
        assert_eq!(description.calls, 1);
        let mut replaced =
            OperationContext::new(OperationLimits::default(), &ZeroClock, &NeverCancelled).unwrap();
        assert!(
            adapter
                .describe(record, &mut ReplacingDescription, &mut replaced)
                .unwrap_err()
                .to_string()
                .contains("replaced its context")
        );
    }
}
