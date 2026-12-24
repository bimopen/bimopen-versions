// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Independent literal structured/opaque fixtures and deliberately broken
//! adapters exercise the public reusable suite, without any application codec.
use bimv_core::{
    ContentId, Error, ProjectId, Result, TransactionId,
    adapter::{
        AdapterDescriptor, ByteSink, ByteSource, Cancellation, Clock, DecompositionReport, EdgeRef,
        EdgeSink, FileAdapter, IdentityClaim, IdentityKind, IncrementalAdapter, ModelAdapter,
        NeverCancelled, OperationContext, OperationLimits, ReconstructionKind,
        ReconstructionReport, RecordAddress, RecordAddressRef, RecordBatch, RecordChange,
        RecordRef, RecordSink, RecordSource, ReferenceCoverage, ReferenceSchema,
        ReferenceTargetRef, ValidationOutcome, ValidationReport, ValidationScope,
        conformance::{
            CheckResult, Fixture, RecordExpectation, RecordReconstructionOracle, SkipReason,
            check_candidate_validation_case, check_file_case, check_file_case_with_oracle,
            check_incremental_equivalence_case, check_incremental_validation_case,
            check_source_case,
        },
    },
};
use std::{cell::Cell, time::Duration};

// Different physical framing/order, identical independent logical oracle.
const ORIGINAL: &[u8] = &[
    b'S', b'F', 1, 3, 1, 1, 3, b'e', 1, 0xa1, 2, 2, 1, 1, 0, b'e', 2, 2, 2, 3, 0xff, 0, 0, 0xff, 0,
    0x81, 0xff,
];
const PREVIOUS_ORDER: &[u8] = &[
    b'S', b'F', 2, 3, 2, 2, 3, 0xff, 0, 0, 0xff, 0, 0x81, 0xff, 1, 1, 0, b'e', 2, 1, 1, 3, b'e', 1,
    0xa1, 2, 2,
];
const A: RecordAddressRef<'static> = RecordAddressRef {
    namespace: b"e",
    key: &[1],
};
const B: RecordAddressRef<'static> = RecordAddressRef {
    namespace: b"e",
    key: &[2],
};
const LINKS: &[EdgeRef<'static>] = &[
    EdgeRef {
        source: A,
        target: ReferenceTargetRef::Record(B),
        relation: b"points_to",
        occurrence: 0,
        path: b"links[]",
    },
    EdgeRef {
        source: A,
        target: ReferenceTargetRef::Record(B),
        relation: b"points_to",
        occurrence: 1,
        path: b"links[]",
    },
];
const EXPECTED: &[RecordExpectation<'static>] = &[
    RecordExpectation {
        record: RecordRef {
            address: A,
            value: &[0xa1, 2, 2],
        },
        identity: IdentityKind::LineageScopedReusable,
        reference_coverage: ReferenceCoverage::Partial,
        references: LINKS,
    },
    RecordExpectation {
        record: RecordRef {
            address: B,
            value: &[],
        },
        identity: IdentityKind::LineageScopedReusable,
        reference_coverage: ReferenceCoverage::Partial,
        references: &[],
    },
    RecordExpectation {
        record: RecordRef {
            address: RecordAddressRef {
                namespace: &[0xff, 0],
                key: &[0, 0xff],
            },
            value: &[0, 0x81, 0xff],
        },
        identity: IdentityKind::LineageScopedReusable,
        reference_coverage: ReferenceCoverage::Partial,
        references: &[],
    },
];
struct Still;
impl Clock for Still {
    fn now(&self) -> Duration {
        Duration::ZERO
    }
}

struct IncrementalFixture {
    descriptor: AdapterDescriptor,
    outcome: ValidationOutcome,
    calls: Cell<usize>,
}
impl ModelAdapter for IncrementalFixture {
    fn descriptor(&self) -> &AdapterDescriptor {
        &self.descriptor
    }
    fn references(
        &self,
        record: RecordRef<'_>,
        out: &mut dyn EdgeSink,
        cx: &mut OperationContext<'_>,
    ) -> Result<ReferenceCoverage> {
        cx.check()?;
        if record.address == A && record.value.first() == Some(&0xa1) {
            for edge in LINKS {
                out.edge(*edge, cx)?;
            }
        }
        Ok(ReferenceCoverage::Partial)
    }
}
impl IncrementalAdapter for IncrementalFixture {
    fn validate_batch(
        &self,
        _base: &dyn RecordSource,
        _batch: &RecordBatch,
        cx: &mut OperationContext<'_>,
    ) -> Result<ValidationOutcome> {
        cx.check()?;
        self.calls.set(self.calls.get() + 1);
        Ok(self.outcome.clone())
    }
}
fn incremental_descriptor() -> AdapterDescriptor {
    let mut descriptor = descriptor();
    descriptor.incremental = true;
    descriptor.candidate_validation = true;
    descriptor.incremental_validation = true;
    descriptor
}
fn batch_fixture() -> RecordBatch {
    RecordBatch {
        project: ProjectId::from_bytes([1; 16]),
        branch: "main".into(),
        base: ContentId::from_bytes([2; 32]),
        declaration: ContentId::from_bytes([3; 32]),
        transaction: TransactionId::from_bytes([4; 16]),
        changes: vec![RecordChange {
            address: RecordAddress {
                namespace: b"e".to_vec(),
                key: vec![1],
            },
            expected_blob: Some(ContentId::from_bytes([5; 32])),
            value: Some(vec![0xa2]),
        }],
        message: "fixture batch".into(),
    }
}
struct CandidateFixture {
    descriptor: AdapterDescriptor,
    outcome: ValidationOutcome,
    calls: Cell<usize>,
    work_charge: usize,
    staging_reservation: usize,
}
impl ModelAdapter for CandidateFixture {
    fn descriptor(&self) -> &AdapterDescriptor {
        &self.descriptor
    }
    fn references(
        &self,
        record: RecordRef<'_>,
        out: &mut dyn EdgeSink,
        cx: &mut OperationContext<'_>,
    ) -> Result<ReferenceCoverage> {
        cx.check()?;
        if record.address == A && record.value.first() == Some(&0xa1) {
            for edge in LINKS {
                out.edge(*edge, cx)?;
            }
        }
        Ok(ReferenceCoverage::Partial)
    }
    fn validate_candidate(
        &self,
        _records: &dyn RecordSource,
        cx: &mut OperationContext<'_>,
    ) -> Result<ValidationOutcome> {
        self.calls.set(self.calls.get() + 1);
        cx.charge_work(self.work_charge)?;
        cx.reserve_staging(self.staging_reservation)?;
        Ok(self.outcome.clone())
    }
}
fn candidate_descriptor() -> AdapterDescriptor {
    let mut descriptor = descriptor();
    descriptor.candidate_validation = true;
    descriptor
}
struct CancelFlag(Cell<bool>);
impl Cancellation for CancelFlag {
    fn is_cancelled(&self) -> bool {
        self.0.get()
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Fault {
    None,
    DropUnknown,
    Duplicate,
    ChangeSecondImport,
    CorruptExport,
    ForeignContext,
    SwallowForeignContext,
    FalseCoverage,
    FalseIdentity,
    MissingOccurrence,
    UnstableOccurrence,
    FalseCount,
    CancelAfterFirst,
    ResourceRepresentation,
    SwallowRecomposeRead,
    SwallowRecomposeVisit,
    ConstantDecoderInvalidExport,
    FalseReconstructionCount,
    LeaveTrailingInput,
}
struct Structured<'a> {
    descriptor: AdapterDescriptor,
    fault: Fault,
    imports: Cell<usize>,
    reference_calls: Cell<usize>,
    source_errors_swallowed: Cell<usize>,
    cancellation: Option<&'a CancelFlag>,
}
fn descriptor() -> AdapterDescriptor {
    AdapterDescriptor {
        adapter_id: "test/structured".into(),
        implementation_version: "fixture/1".into(),
        contract_version: 1,
        projection_version: 1,
        payload_read_version: 2,
        payload_write_version: 2,
        identity: IdentityKind::LineageScopedReusable,
        identity_scheme: "local-bytes".into(),
        identity_version: 1,
        reconstruction: ReconstructionKind::ExactRecords,
        reference_schema: Some(ReferenceSchema {
            name: "fixture".into(),
            version: 1,
            fingerprint: ContentId::from_bytes([7; 32]),
            scope: "links".into(),
        }),
        references: ReferenceCoverage::Partial,
        descriptions: false,
        incremental: false,
        candidate_validation: false,
        incremental_validation: false,
        field_merge_proposals: false,
    }
}
impl Structured<'_> {
    fn new(fault: Fault) -> Self {
        Self {
            descriptor: descriptor(),
            fault,
            imports: Cell::new(0),
            reference_calls: Cell::new(0),
            source_errors_swallowed: Cell::new(0),
            cancellation: None,
        }
    }
}
impl ModelAdapter for Structured<'_> {
    fn descriptor(&self) -> &AdapterDescriptor {
        &self.descriptor
    }
    fn identity(
        &self,
        record: RecordRef<'_>,
        cx: &mut OperationContext<'_>,
    ) -> Result<IdentityClaim> {
        cx.check_address(record.address)?;
        cx.charge_work(1)?;
        Ok(IdentityClaim {
            kind: if self.fault == Fault::FalseIdentity {
                IdentityKind::PermanentBirth
            } else if self.fault == Fault::ResourceRepresentation
                && record.address.namespace == [0xff, 0]
            {
                IdentityKind::RepresentationOnly
            } else {
                self.descriptor.identity
            },
        })
    }
    fn references(
        &self,
        record: RecordRef<'_>,
        out: &mut dyn EdgeSink,
        cx: &mut OperationContext<'_>,
    ) -> Result<ReferenceCoverage> {
        cx.check()?;
        if record.address == A && record.value.first() == Some(&0xa1) {
            let call = self.reference_calls.get();
            self.reference_calls.set(call + 1);
            for (i, target) in record.value[1..].iter().enumerate() {
                if self.fault == Fault::MissingOccurrence && i == 1 {
                    continue;
                }
                let key = [*target];
                out.edge(
                    EdgeRef {
                        source: record.address,
                        target: ReferenceTargetRef::Record(RecordAddressRef {
                            namespace: b"e",
                            key: &key,
                        }),
                        relation: b"points_to",
                        occurrence: i as u64
                            + if self.fault == Fault::UnstableOccurrence && call > 0 {
                                100
                            } else {
                                0
                            },
                        path: b"links[]",
                    },
                    cx,
                )?;
            }
        }
        Ok(if self.fault == Fault::FalseCoverage {
            ReferenceCoverage::CompleteWithinSchema
        } else {
            ReferenceCoverage::Partial
        })
    }
}
fn exact(
    input: &mut dyn ByteSource,
    bytes: &mut [u8],
    cx: &mut OperationContext<'_>,
) -> Result<()> {
    let mut position = 0;
    while position < bytes.len() {
        let read = input.read(&mut bytes[position..], cx)?;
        if read == 0 || read > bytes.len() - position {
            return Err(Error::Invalid("fixture input truncated".into()));
        }
        position += read;
    }
    Ok(())
}
impl FileAdapter for Structured<'_> {
    fn decompose(
        &self,
        input: &mut dyn ByteSource,
        out: &mut dyn RecordSink,
        cx: &mut OperationContext<'_>,
    ) -> Result<DecompositionReport> {
        if self.fault == Fault::ConstantDecoderInvalidExport {
            let mut buffer = [0; 64];
            while input.read(&mut buffer, cx)? != 0 {}
            for expected in EXPECTED {
                out.record(expected.record, cx)?;
            }
            return Ok(DecompositionReport {
                records: EXPECTED.len(),
            });
        }
        let mut header = [0; 4];
        exact(input, &mut header, cx)?;
        if header[..2] != *b"SF" || !matches!(header[2], 1 | 2) {
            return Err(Error::Invalid("unsupported fixture version".into()));
        }
        if usize::from(header[3]) > cx.remaining_records() {
            return Err(Error::Limit("fixture records"));
        }
        let call = self.imports.get() + 1;
        self.imports.set(call);
        let mut emitted = 0;
        for position in 0..header[3] {
            let mut lengths = [0; 3];
            exact(input, &mut lengths, cx)?;
            let [ns, key, value] = lengths.map(usize::from);
            cx.check_record_lengths(ns, key, value)?;
            let (mut n, mut k, mut v) = ([0; 255], [0; 255], [0; 255]);
            exact(input, &mut n[..ns], cx)?;
            exact(input, &mut k[..key], cx)?;
            exact(input, &mut v[..value], cx)?;
            if self.fault == Fault::ChangeSecondImport && call == 2 && position == 0 && value > 0 {
                v[0] ^= 1;
            }
            let record = RecordRef {
                address: RecordAddressRef {
                    namespace: &n[..ns],
                    key: &k[..key],
                },
                value: &v[..value],
            };
            if self.fault == Fault::DropUnknown && record.address.namespace.first() == Some(&0xff) {
                continue;
            }
            if matches!(
                self.fault,
                Fault::ForeignContext | Fault::SwallowForeignContext
            ) {
                let clock = Still;
                let cancel = NeverCancelled;
                let mut foreign = OperationContext::new(cx.limits(), &clock, &cancel)?;
                let result = out.record(record, &mut foreign);
                if self.fault == Fault::ForeignContext {
                    result?;
                }
                // Deliberately ignore the callback error; the suite must not.
            } else {
                out.record(record, cx)?;
            }
            emitted += 1;
            if self.fault == Fault::Duplicate && position == 0 {
                out.record(record, cx)?;
                emitted += 1;
            }
            if self.fault == Fault::CancelAfterFirst && position == 0 {
                self.cancellation
                    .expect("test supplies cancellation")
                    .0
                    .set(true);
            }
        }
        if self.fault != Fault::LeaveTrailingInput {
            let mut trailing = [0];
            if input.read(&mut trailing, cx)? != 0 {
                return Err(Error::Invalid("trailing fixture bytes".into()));
            }
        }
        Ok(DecompositionReport {
            records: emitted + usize::from(self.fault == Fault::FalseCount),
        })
    }
    fn recompose(
        &self,
        records: &dyn RecordSource,
        out: &mut dyn ByteSink,
        cx: &mut OperationContext<'_>,
    ) -> Result<ReconstructionReport> {
        if self.fault == Fault::ConstantDecoderInvalidExport {
            out.write(b"not a structured container", cx)?;
            return Ok(ReconstructionReport {
                records: EXPECTED.len(),
            });
        }
        struct Count(usize);
        impl RecordSink for Count {
            fn record(&mut self, r: RecordRef<'_>, cx: &mut OperationContext<'_>) -> Result<()> {
                cx.charge_record(
                    r.address.namespace.len(),
                    r.address.key.len(),
                    r.value.len(),
                )?;
                self.0 += 1;
                Ok(())
            }
        }
        if matches!(
            self.fault,
            Fault::SwallowRecomposeRead | Fault::SwallowRecomposeVisit
        ) {
            let clock = Still;
            let cancel = NeverCancelled;
            let mut foreign = OperationContext::new(cx.limits(), &clock, &cancel)?;
            let mut count = Count(0);
            if self.fault == Fault::SwallowRecomposeRead {
                assert!(records.read(A, &mut count, &mut foreign).is_err());
            } else {
                assert!(records.visit(&mut count, &mut foreign).is_err());
            }
            // Return completely correct literal output despite the swallowed
            // source failure. The harness must retain that failure itself.
            out.write(PREVIOUS_ORDER, cx)?;
            self.source_errors_swallowed
                .set(self.source_errors_swallowed.get() + 1);
            return Ok(ReconstructionReport {
                records: EXPECTED.len(),
            });
        }
        struct Writer<'a> {
            out: &'a mut dyn ByteSink,
            corrupt: bool,
            count: usize,
        }
        impl RecordSink for Writer<'_> {
            fn record(&mut self, r: RecordRef<'_>, cx: &mut OperationContext<'_>) -> Result<()> {
                cx.charge_record(
                    r.address.namespace.len(),
                    r.address.key.len(),
                    r.value.len(),
                )?;
                let n = u8::try_from(r.address.namespace.len())
                    .map_err(|_| Error::Limit("fixture namespace"))?;
                let k =
                    u8::try_from(r.address.key.len()).map_err(|_| Error::Limit("fixture key"))?;
                let v = u8::try_from(r.value.len()).map_err(|_| Error::Limit("fixture value"))?;
                self.out.write(&[n, k, v], cx)?;
                self.out.write(r.address.namespace, cx)?;
                self.out.write(r.address.key, cx)?;
                if self.corrupt && self.count == 0 && v > 0 {
                    let mut bytes = [0; 255];
                    bytes[..r.value.len()].copy_from_slice(r.value);
                    bytes[0] ^= 1;
                    self.out.write(&bytes[..r.value.len()], cx)?;
                } else {
                    self.out.write(r.value, cx)?;
                }
                self.count += 1;
                Ok(())
            }
        }
        let mut count = Count(0);
        records.visit(&mut count, cx)?;
        let length = u8::try_from(count.0).map_err(|_| Error::Limit("fixture output records"))?;
        // New physical version/order is intentional: structured equality is records.
        out.write(&[b'S', b'F', 2, length], cx)?;
        let mut writer = Writer {
            out,
            corrupt: self.fault == Fault::CorruptExport,
            count: 0,
        };
        records.visit(&mut writer, cx)?;
        Ok(ReconstructionReport {
            records: writer.count + usize::from(self.fault == Fault::FalseReconstructionCount),
        })
    }
}
struct IndependentStructured;
impl RecordReconstructionOracle for IndependentStructured {
    fn decompose(
        &self,
        input: &mut dyn ByteSource,
        out: &mut dyn RecordSink,
        cx: &mut OperationContext<'_>,
    ) -> Result<DecompositionReport> {
        let mut bytes = [0u8; 1024];
        let mut used = 0;
        loop {
            if used == bytes.len() {
                return Err(Error::Limit("independent fixture output"));
            }
            let n = input.read(&mut bytes[used..], cx)?;
            if n > bytes.len() - used {
                return Err(Error::Invalid("independent fixture oversized read".into()));
            }
            if n == 0 {
                break;
            }
            used += n;
        }
        cx.charge_work(used)?;
        let bytes = &bytes[..used];
        if bytes.len() < 4 || &bytes[..2] != b"SF" || !matches!(bytes[2], 1 | 2) {
            return Err(Error::Invalid(
                "independent fixture container framing".into(),
            ));
        }
        let count = usize::from(bytes[3]);
        if count > cx.remaining_records() {
            return Err(Error::Limit("independent fixture rows"));
        }
        let mut cursor = 4usize;
        for _ in 0..count {
            let sizes = bytes
                .get(cursor..cursor + 3)
                .ok_or_else(|| Error::Invalid("independent fixture truncated sizes".into()))?;
            cursor += 3;
            let (n, k, v) = (
                usize::from(sizes[0]),
                usize::from(sizes[1]),
                usize::from(sizes[2]),
            );
            cx.check_record_lengths(n, k, v)?;
            let end = cursor + n + k + v;
            let row = bytes
                .get(cursor..end)
                .ok_or_else(|| Error::Invalid("independent fixture truncated row".into()))?;
            out.record(
                RecordRef {
                    address: RecordAddressRef {
                        namespace: &row[..n],
                        key: &row[n..n + k],
                    },
                    value: &row[n + k..],
                },
                cx,
            )?;
            cursor = end;
        }
        if cursor != bytes.len() {
            return Err(Error::Invalid("independent fixture trailing bytes".into()));
        }
        Ok(DecompositionReport { records: count })
    }
}
fn fixture(descriptor: &AdapterDescriptor) -> Fixture<'_> {
    Fixture {
        descriptor,
        records: EXPECTED,
    }
}
fn run(
    adapter: &Structured<'_>,
    input: &[u8],
    limits: OperationLimits,
) -> Result<bimv_core::adapter::conformance::ConformanceReport> {
    let clock = Still;
    let cancellation = NeverCancelled;
    let mut cx = OperationContext::new(limits, &clock, &cancellation)?;
    let expected = descriptor();
    let result = check_file_case_with_oracle(
        adapter,
        input,
        &fixture(&expected),
        &IndependentStructured,
        &mut cx,
    );
    assert_eq!(
        cx.work().staging_bytes,
        0,
        "suite retained staging after completion/refusal"
    );
    result
}
#[test]
fn structured_records_unknown_binary_and_empty_values_round_trip_without_container_equality() {
    assert_ne!(ORIGINAL[2], PREVIOUS_ORDER[2]);
    let report = run(
        &Structured::new(Fault::None),
        ORIGINAL,
        OperationLimits::default(),
    )
    .unwrap();
    assert_eq!(report.records, 3);
    assert_eq!(report.record_recomposition, CheckResult::Passed);
    assert_eq!(report.references, CheckResult::Passed);
    assert_eq!(
        report.exact_file_recomposition,
        CheckResult::Skipped(SkipReason::NotSupported)
    );
    assert_eq!(
        report.candidate_validation,
        CheckResult::Skipped(SkipReason::NotSupported)
    );
    assert_eq!(
        report.incremental_equivalence,
        CheckResult::Skipped(SkipReason::NotSupported)
    );
    assert_eq!(
        report.retained_history,
        CheckResult::Skipped(SkipReason::NotExercised)
    );
    assert!(report.work.records > EXPECTED.len());
    assert!(
        report.work.edges >= 6,
        "repeated identical targets remain occurrences"
    );
}
#[test]
fn previous_format_and_physical_record_orders_have_the_same_independent_oracle() {
    for source in [ORIGINAL, PREVIOUS_ORDER] {
        run(
            &Structured::new(Fault::None),
            source,
            OperationLimits::default(),
        )
        .unwrap();
    }
    let mut future = ORIGINAL.to_vec();
    future[2] = 3;
    let error = run(
        &Structured::new(Fault::None),
        &future,
        OperationLimits::default(),
    )
    .unwrap_err();
    assert!(error.to_string().contains("unsupported fixture version"));
}
#[test]
fn deliberately_broken_adapters_cannot_obtain_a_success_report() {
    for fault in [
        Fault::DropUnknown,
        Fault::Duplicate,
        Fault::ChangeSecondImport,
        Fault::CorruptExport,
        Fault::ForeignContext,
        Fault::SwallowForeignContext,
        Fault::FalseCoverage,
        Fault::FalseIdentity,
        Fault::MissingOccurrence,
        Fault::UnstableOccurrence,
        Fault::FalseCount,
    ] {
        assert!(
            run(
                &Structured::new(fault),
                ORIGINAL,
                OperationLimits::default()
            )
            .is_err()
        );
    }
}
#[test]
fn structural_record_success_cannot_be_relabelled_as_exact_original_file_success() {
    let mut adapter = Structured::new(Fault::None);
    adapter.descriptor.reconstruction = ReconstructionKind::ExactFileBytes;
    let expected = adapter.descriptor.clone();
    let clock = Still;
    let cancel = NeverCancelled;
    let mut cx = OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
    let error = check_file_case(&adapter, ORIGINAL, &fixture(&expected), &mut cx).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("exact-file reconstruction differs")
    );
    assert_eq!(cx.work().staging_bytes, 0);
}
struct LiteralSource<'a>(&'a [RecordExpectation<'a>]);
impl RecordSource for LiteralSource<'_> {
    fn visit(&self, out: &mut dyn RecordSink, cx: &mut OperationContext<'_>) -> Result<()> {
        for record in self.0.iter().rev() {
            cx.charge_work(1)?;
            out.record(record.record, cx)?;
        }
        Ok(())
    }
    fn read(
        &self,
        address: RecordAddressRef<'_>,
        out: &mut dyn RecordSink,
        cx: &mut OperationContext<'_>,
    ) -> Result<bool> {
        for record in self.0 {
            cx.charge_work(1)?;
            if record.record.address == address {
                out.record(record.record, cx)?;
                return Ok(true);
            }
        }
        Ok(false)
    }
}
#[test]
fn in_memory_records_need_no_file_codec_and_unexercised_capabilities_are_explicit() {
    let adapter = Structured::new(Fault::None);
    let expected = descriptor();
    let clock = Still;
    let cancel = NeverCancelled;
    let mut cx = OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
    let report = check_source_case(
        &adapter,
        &LiteralSource(EXPECTED),
        &fixture(&expected),
        &mut cx,
    )
    .unwrap();
    assert_eq!(report.repeated_import, CheckResult::Passed);
    assert_eq!(
        report.record_recomposition,
        CheckResult::Skipped(SkipReason::NotExercised)
    );
    assert_eq!(report.work.staging_bytes, 0);
}

fn candidate_validation_outcomes() -> [ValidationOutcome; 3] {
    [
        ValidationOutcome::NotValidated,
        ValidationOutcome::Invalid {
            diagnostic: "candidate rejected".into(),
        },
        ValidationOutcome::Validated(Box::new(ValidationReport {
            candidate: ContentId::from_bytes([8; 32]),
            baseline: Some(ContentId::from_bytes([9; 32])),
            declaration: ContentId::from_bytes([10; 32]),
            validator: ContentId::from_bytes([11; 32]),
            validator_version: 1,
            reference_schema: Some(ContentId::from_bytes([7; 32])),
            reference_schema_version: Some(1),
            coverage: ReferenceCoverage::Partial,
            scope: ValidationScope::WholeCandidate,
        })),
    ]
}

#[test]
fn candidate_validation_reports_actual_and_expected_outcomes_without_promotion() {
    let clock = Still;
    let cancel = NeverCancelled;
    for outcome in candidate_validation_outcomes() {
        let adapter = CandidateFixture {
            descriptor: candidate_descriptor(),
            outcome: outcome.clone(),
            calls: Cell::new(0),
            work_charge: 3,
            staging_reservation: 0,
        };
        let expected = adapter.descriptor.clone();
        let mut cx = OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
        let baseline_work = cx.work().work;
        let report = check_candidate_validation_case(
            &adapter,
            &LiteralSource(EXPECTED),
            &fixture(&expected),
            &outcome,
            &mut cx,
        )
        .unwrap();
        assert_eq!(report.check, CheckResult::Passed);
        assert_eq!(report.expected_outcome, Some(outcome.clone()));
        assert_eq!(report.outcome, Some(outcome));
        assert!(report.work.work >= baseline_work + 3);
        assert_eq!(adapter.calls.get(), 1);
        assert_eq!(cx.work().staging_bytes, 0);
    }
}

#[test]
fn candidate_validation_rejects_an_outcome_mismatch() {
    let adapter = CandidateFixture {
        descriptor: candidate_descriptor(),
        outcome: ValidationOutcome::Invalid {
            diagnostic: "actual rejection".into(),
        },
        calls: Cell::new(0),
        work_charge: 0,
        staging_reservation: 0,
    };
    let expected = adapter.descriptor.clone();
    let clock = Still;
    let cancel = NeverCancelled;
    let mut cx = OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
    let error = check_candidate_validation_case(
        &adapter,
        &LiteralSource(EXPECTED),
        &fixture(&expected),
        &ValidationOutcome::NotValidated,
        &mut cx,
    )
    .unwrap_err();
    assert!(error.to_string().contains("outcome differs"));
    assert_eq!(adapter.calls.get(), 1);
    assert_eq!(cx.work().staging_bytes, 0);
}

#[test]
fn undeclared_candidate_validation_is_skipped_without_a_callback() {
    let adapter = CandidateFixture {
        descriptor: descriptor(),
        outcome: ValidationOutcome::NotValidated,
        calls: Cell::new(0),
        work_charge: 0,
        staging_reservation: 0,
    };
    let expected = adapter.descriptor.clone();
    let clock = Still;
    let cancel = NeverCancelled;
    let mut cx = OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
    let report = check_candidate_validation_case(
        &adapter,
        &LiteralSource(EXPECTED),
        &fixture(&expected),
        &ValidationOutcome::NotValidated,
        &mut cx,
    )
    .unwrap();
    assert_eq!(report.check, CheckResult::Skipped(SkipReason::NotSupported));
    assert_eq!(report.expected_outcome, None);
    assert_eq!(report.outcome, None);
    assert_eq!(adapter.calls.get(), 0);
}

#[test]
fn candidate_validation_uses_shared_work_and_checks_staging_balance() {
    let clock = Still;
    let cancel = NeverCancelled;
    let adapter = CandidateFixture {
        descriptor: candidate_descriptor(),
        outcome: ValidationOutcome::NotValidated,
        calls: Cell::new(0),
        work_charge: usize::MAX,
        staging_reservation: 0,
    };
    let expected = adapter.descriptor.clone();
    let mut cx = OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
    let error = check_candidate_validation_case(
        &adapter,
        &LiteralSource(EXPECTED),
        &fixture(&expected),
        &ValidationOutcome::NotValidated,
        &mut cx,
    )
    .unwrap_err();
    assert!(error.to_string().contains("adapter work"));
    assert_eq!(adapter.calls.get(), 1);
    assert_eq!(cx.work().staging_bytes, 0);

    let staging_adapter = CandidateFixture {
        descriptor: candidate_descriptor(),
        outcome: ValidationOutcome::NotValidated,
        calls: Cell::new(0),
        work_charge: 0,
        staging_reservation: 1,
    };
    let staging_expected = staging_adapter.descriptor.clone();
    let mut staging_cx =
        OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
    let error = check_candidate_validation_case(
        &staging_adapter,
        &LiteralSource(EXPECTED),
        &fixture(&staging_expected),
        &ValidationOutcome::NotValidated,
        &mut staging_cx,
    )
    .unwrap_err();
    assert!(error.to_string().contains("unbalanced staging"));
    assert_eq!(staging_cx.work().staging_bytes, 1);
    staging_cx.release_staging(1).unwrap();
    assert_eq!(staging_cx.work().staging_bytes, 0);
}

#[test]
fn candidate_validation_outcome_copies_obey_the_shared_metadata_cap() {
    let diagnostic = "bounded diagnostic";
    let outcome = ValidationOutcome::Invalid {
        diagnostic: diagnostic.into(),
    };
    let adapter = CandidateFixture {
        descriptor: candidate_descriptor(),
        outcome: outcome.clone(),
        calls: Cell::new(0),
        work_charge: 0,
        staging_reservation: 0,
    };
    let expected = adapter.descriptor.clone();
    let clock = Still;
    let cancel = NeverCancelled;
    let mut baseline = OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
    check_source_case(
        &adapter,
        &LiteralSource(EXPECTED),
        &fixture(&expected),
        &mut baseline,
    )
    .unwrap();
    let retained = 2 * (std::mem::size_of::<ValidationOutcome>() + diagnostic.len());
    let limits = OperationLimits {
        max_metadata_bytes: baseline.work().metadata_bytes + retained - 1,
        ..OperationLimits::default()
    };
    let mut cx = OperationContext::new(limits, &clock, &cancel).unwrap();
    let error = check_candidate_validation_case(
        &adapter,
        &LiteralSource(EXPECTED),
        &fixture(&expected),
        &outcome,
        &mut cx,
    )
    .unwrap_err();
    assert!(error.to_string().contains("adapter metadata bytes"));
    assert_eq!(adapter.calls.get(), 1);
    assert_eq!(cx.work().metadata_bytes, baseline.work().metadata_bytes);
    let exact_metadata = OperationLimits {
        max_metadata_bytes: baseline.work().metadata_bytes + retained,
        ..OperationLimits::default()
    };
    let mut exact_metadata_cx = OperationContext::new(exact_metadata, &clock, &cancel).unwrap();
    let report = check_candidate_validation_case(
        &adapter,
        &LiteralSource(EXPECTED),
        &fixture(&expected),
        &outcome,
        &mut exact_metadata_cx,
    )
    .unwrap();
    assert_eq!(report.outcome, Some(outcome.clone()));
    assert_eq!(
        exact_metadata_cx.work().metadata_bytes,
        baseline.work().metadata_bytes + retained
    );

    let work_adapter = CandidateFixture {
        descriptor: candidate_descriptor(),
        outcome: outcome.clone(),
        calls: Cell::new(0),
        work_charge: 0,
        staging_reservation: 0,
    };
    let work_expected = work_adapter.descriptor.clone();
    let mut work_baseline =
        OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
    check_source_case(
        &work_adapter,
        &LiteralSource(EXPECTED),
        &fixture(&work_expected),
        &mut work_baseline,
    )
    .unwrap();
    let work_limits = OperationLimits {
        max_work: work_baseline.work().work + retained - 1,
        ..OperationLimits::default()
    };
    let mut work_cx = OperationContext::new(work_limits, &clock, &cancel).unwrap();
    let error = check_candidate_validation_case(
        &work_adapter,
        &LiteralSource(EXPECTED),
        &fixture(&work_expected),
        &outcome,
        &mut work_cx,
    )
    .unwrap_err();
    assert!(error.to_string().contains("adapter work"));
    assert_eq!(work_adapter.calls.get(), 1);
    assert_eq!(work_cx.work().work, work_baseline.work().work);
    let exact_work = OperationLimits {
        max_work: work_baseline.work().work + retained,
        ..OperationLimits::default()
    };
    let mut exact_work_cx = OperationContext::new(exact_work, &clock, &cancel).unwrap();
    let report = check_candidate_validation_case(
        &work_adapter,
        &LiteralSource(EXPECTED),
        &fixture(&work_expected),
        &outcome,
        &mut exact_work_cx,
    )
    .unwrap();
    assert_eq!(report.outcome, Some(outcome));
    assert_eq!(
        exact_work_cx.work().work,
        work_baseline.work().work + retained
    );
}

#[test]
fn incremental_equivalence_checks_exact_sparse_changes_and_preimages() {
    let descriptor = incremental_descriptor();
    let adapter = IncrementalFixture {
        descriptor: descriptor.clone(),
        outcome: ValidationOutcome::NotValidated,
        calls: Cell::new(0),
    };
    let added = RecordAddressRef {
        namespace: b"e",
        key: &[3],
    };
    let target = [
        RecordExpectation {
            record: RecordRef {
                address: A,
                value: &[0xa2],
            },
            references: &[],
            ..EXPECTED[0]
        },
        RecordExpectation {
            record: RecordRef {
                address: added,
                value: &[],
            },
            ..EXPECTED[1]
        },
        RecordExpectation { ..EXPECTED[2] },
    ];
    let baseline = fixture(&descriptor);
    let candidate = Fixture {
        descriptor: &descriptor,
        records: &target,
    };
    let new_context =
        || OperationContext::new(OperationLimits::default(), &Still, &NeverCancelled).unwrap();
    let preimage = |row| {
        let bytes = bimv_core::adapter::codec::encode_record(row, &mut new_context()).unwrap();
        bimv_core::draft::blob_id(&bytes)
    };
    let mut batch = batch_fixture();
    batch.changes[0].expected_blob = Some(preimage(EXPECTED[0].record));
    batch.changes.push(RecordChange {
        address: RecordAddress {
            namespace: b"e".to_vec(),
            key: vec![2],
        },
        expected_blob: Some(preimage(EXPECTED[1].record)),
        value: None,
    });
    batch.changes.push(RecordChange {
        address: RecordAddress {
            namespace: b"e".to_vec(),
            key: vec![3],
        },
        expected_blob: None,
        value: Some(Vec::new()),
    });
    let check = |batch| {
        check_incremental_equivalence_case(
            &adapter,
            &baseline,
            &candidate,
            batch,
            &mut new_context(),
        )
    };
    assert_eq!(check(&batch).unwrap(), CheckResult::Passed);
    let mut reversed = batch.clone();
    reversed.changes.reverse();
    let original_order = reversed.clone();
    assert_eq!(check(&reversed).unwrap(), CheckResult::Passed);
    assert_eq!(reversed, original_order);
    let mut stale = batch.clone();
    stale.changes[1].expected_blob = None;
    assert!(check(&stale).unwrap_err().to_string().contains("preimage"));
    let mut omitted = batch.clone();
    omitted.changes.pop();
    assert!(check(&omitted).unwrap_err().to_string().contains("omitted"));
    let mut invalid_empty = batch.clone();
    invalid_empty.changes[2].value = None;
    assert!(check(&invalid_empty).is_err());
    let mut duplicate = batch.clone();
    duplicate.changes.push(duplicate.changes[2].clone());
    assert!(
        check(&duplicate)
            .unwrap_err()
            .to_string()
            .contains("unique")
    );
    let mut extra = batch.clone();
    extra.changes.push(RecordChange {
        address: RecordAddress {
            namespace: vec![0xff, 0],
            key: vec![0, 0xff],
        },
        expected_blob: Some(preimage(EXPECTED[2].record)),
        value: Some(EXPECTED[2].record.value.to_vec()),
    });
    assert!(check(&extra).unwrap_err().to_string().contains("extra"));
    assert_eq!(adapter.calls.get(), 0);
}

#[test]
fn incremental_validation_preserves_not_validated_as_a_diagnostic_outcome() {
    let adapter = IncrementalFixture {
        descriptor: incremental_descriptor(),
        outcome: ValidationOutcome::NotValidated,
        calls: Cell::new(0),
    };
    let expected = adapter.descriptor.clone();
    let batch = batch_fixture();
    let clock = Still;
    let cancel = NeverCancelled;
    let mut cx = OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
    let report = check_incremental_validation_case(
        &adapter,
        &LiteralSource(EXPECTED),
        &fixture(&expected),
        &batch,
        &ValidationOutcome::NotValidated,
        &mut cx,
    )
    .unwrap();
    assert_eq!(report.check, CheckResult::Passed);
    assert_eq!(report.baseline_records, EXPECTED.len());
    assert_eq!(report.batch_changes, 1);
    assert_eq!(report.outcome, Some(ValidationOutcome::NotValidated));
    assert_eq!(adapter.calls.get(), 1);
    assert_eq!(cx.work().staging_bytes, 0);
}

#[test]
fn incremental_validation_matches_exact_invalid_diagnostic_and_rejects_mismatch() {
    let expected_outcome = ValidationOutcome::Invalid {
        diagnostic: "fixture rejection".into(),
    };
    let adapter = IncrementalFixture {
        descriptor: incremental_descriptor(),
        outcome: expected_outcome.clone(),
        calls: Cell::new(0),
    };
    let expected = adapter.descriptor.clone();
    let batch = batch_fixture();
    let clock = Still;
    let cancel = NeverCancelled;
    let mut cx = OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
    let report = check_incremental_validation_case(
        &adapter,
        &LiteralSource(EXPECTED),
        &fixture(&expected),
        &batch,
        &expected_outcome,
        &mut cx,
    )
    .unwrap();
    assert_eq!(report.outcome, Some(expected_outcome.clone()));

    let mismatch_adapter = IncrementalFixture {
        descriptor: incremental_descriptor(),
        outcome: ValidationOutcome::NotValidated,
        calls: Cell::new(0),
    };
    let mismatch_expected = mismatch_adapter.descriptor.clone();
    let mut mismatch_cx =
        OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
    let error = check_incremental_validation_case(
        &mismatch_adapter,
        &LiteralSource(EXPECTED),
        &fixture(&mismatch_expected),
        &batch,
        &expected_outcome,
        &mut mismatch_cx,
    )
    .unwrap_err();
    assert!(error.to_string().contains("outcome differs"));
    assert_eq!(mismatch_adapter.calls.get(), 1);
    assert_eq!(mismatch_cx.work().staging_bytes, 0);
}

#[test]
fn incremental_validation_respects_remaining_record_budget_before_callback() {
    let clock = Still;
    let cancel = NeverCancelled;
    let mut reached_batch_limit = false;
    for maximum in EXPECTED.len() * 2..40 {
        let adapter = IncrementalFixture {
            descriptor: incremental_descriptor(),
            outcome: ValidationOutcome::NotValidated,
            calls: Cell::new(0),
        };
        let expected = adapter.descriptor.clone();
        let limits = OperationLimits {
            max_records: maximum,
            ..OperationLimits::default()
        };
        let mut cx = OperationContext::new(limits, &clock, &cancel).unwrap();
        let error = check_incremental_validation_case(
            &adapter,
            &LiteralSource(EXPECTED),
            &fixture(&expected),
            &batch_fixture(),
            &ValidationOutcome::NotValidated,
            &mut cx,
        )
        .unwrap_err();
        if error.to_string().contains("batch changes") {
            assert_eq!(adapter.calls.get(), 0);
            assert_eq!(cx.work().staging_bytes, 0);
            reached_batch_limit = true;
            break;
        }
    }
    assert!(
        reached_batch_limit,
        "fixture should exhaust records in batch preflight"
    );
}

#[test]
fn undeclared_incremental_validation_is_explicitly_skipped() {
    let adapter = IncrementalFixture {
        descriptor: descriptor(),
        outcome: ValidationOutcome::NotValidated,
        calls: Cell::new(0),
    };
    let expected = adapter.descriptor.clone();
    let batch = batch_fixture();
    let clock = Still;
    let cancel = NeverCancelled;
    let mut cx = OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
    let report = check_incremental_validation_case(
        &adapter,
        &LiteralSource(EXPECTED),
        &fixture(&expected),
        &batch,
        &ValidationOutcome::NotValidated,
        &mut cx,
    )
    .unwrap();
    assert_eq!(report.check, CheckResult::Skipped(SkipReason::NotSupported));
    assert_eq!(report.outcome, None);
    assert_eq!(adapter.calls.get(), 0);
}
#[test]
fn duplicate_or_unsorted_independent_oracles_are_rejected_before_import() {
    let adapter = Structured::new(Fault::None);
    let clock = Still;
    let cancel = NeverCancelled;
    let expected = descriptor();
    let duplicated = [
        RecordExpectation {
            record: EXPECTED[0].record,
            identity: EXPECTED[0].identity,
            reference_coverage: ReferenceCoverage::Partial,
            references: LINKS,
        },
        RecordExpectation {
            record: EXPECTED[0].record,
            identity: EXPECTED[0].identity,
            reference_coverage: ReferenceCoverage::Partial,
            references: LINKS,
        },
    ];
    let mut cx = OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
    assert!(
        check_file_case(
            &adapter,
            ORIGINAL,
            &Fixture {
                descriptor: &expected,
                records: &duplicated
            },
            &mut cx
        )
        .is_err()
    );
    assert_eq!(adapter.imports.get(), 0);
    assert_eq!(cx.work().staging_bytes, 0);
}
#[test]
fn exact_and_one_below_shared_work_and_retention_limits_are_real_boundaries() {
    let work = run(
        &Structured::new(Fault::None),
        ORIGINAL,
        OperationLimits::default(),
    )
    .unwrap()
    .work;
    let exact = OperationLimits {
        max_name_bytes: 15,
        max_namespace_bytes: 2,
        max_key_bytes: 2,
        max_value_bytes: 3,
        max_records: work.records,
        max_record_bytes: work.record_bytes,
        max_input_bytes: work.input_bytes,
        max_output_bytes: work.output_bytes,
        max_metadata_bytes: work.metadata_bytes,
        max_edges: work.edges,
        max_work: work.work,
        max_staging_bytes: work.peak_staging_bytes,
        ..OperationLimits::default()
    };
    run(&Structured::new(Fault::None), ORIGINAL, exact).unwrap();
    let below = [
        OperationLimits {
            max_name_bytes: 14,
            ..exact
        },
        OperationLimits {
            max_namespace_bytes: 1,
            ..exact
        },
        OperationLimits {
            max_key_bytes: 1,
            ..exact
        },
        OperationLimits {
            max_value_bytes: 2,
            ..exact
        },
        OperationLimits {
            max_records: exact.max_records - 1,
            ..exact
        },
        OperationLimits {
            max_record_bytes: exact.max_record_bytes - 1,
            ..exact
        },
        OperationLimits {
            max_input_bytes: exact.max_input_bytes - 1,
            ..exact
        },
        OperationLimits {
            max_output_bytes: exact.max_output_bytes - 1,
            ..exact
        },
        OperationLimits {
            max_metadata_bytes: exact.max_metadata_bytes - 1,
            ..exact
        },
        OperationLimits {
            max_edges: exact.max_edges - 1,
            ..exact
        },
        OperationLimits {
            max_work: exact.max_work - 1,
            ..exact
        },
        OperationLimits {
            max_staging_bytes: exact.max_staging_bytes - 1,
            ..exact
        },
    ];
    for limits in below {
        assert!(run(&Structured::new(Fault::None), ORIGINAL, limits).is_err());
    }
}
#[test]
fn callback_cancellation_discards_provisional_output_and_releases_retention() {
    let cancellation = CancelFlag(Cell::new(false));
    let clock = Still;
    let mut adapter = Structured::new(Fault::CancelAfterFirst);
    adapter.cancellation = Some(&cancellation);
    let expected = descriptor();
    let mut cx = OperationContext::new(OperationLimits::default(), &clock, &cancellation).unwrap();
    let error = check_file_case(&adapter, ORIGINAL, &fixture(&expected), &mut cx).unwrap_err();
    assert!(error.to_string().contains("cancelled"));
    assert_eq!(cx.work().staging_bytes, 0);
    assert!(
        cx.work().records > 0,
        "a late cancellation actually followed accepted rows"
    );
}
#[test]
fn repeated_calls_share_the_original_budget_instead_of_starting_new_allowances() {
    let one = run(
        &Structured::new(Fault::None),
        ORIGINAL,
        OperationLimits::default(),
    )
    .unwrap()
    .work;
    let clock = Still;
    let cancel = NeverCancelled;
    let mut cx = OperationContext::new(
        OperationLimits {
            max_input_bytes: one.input_bytes,
            ..OperationLimits::default()
        },
        &clock,
        &cancel,
    )
    .unwrap();
    let adapter = Structured::new(Fault::None);
    let expected = descriptor();
    check_file_case_with_oracle(
        &adapter,
        ORIGINAL,
        &fixture(&expected),
        &IndependentStructured,
        &mut cx,
    )
    .unwrap();
    assert!(
        check_file_case_with_oracle(
            &adapter,
            ORIGINAL,
            &fixture(&expected),
            &IndependentStructured,
            &mut cx
        )
        .is_err()
    );
    assert_eq!(cx.work().input_bytes, one.input_bytes);
    assert_eq!(cx.work().staging_bytes, 0);
}
struct Opaque(AdapterDescriptor);
impl ModelAdapter for Opaque {
    fn descriptor(&self) -> &AdapterDescriptor {
        &self.0
    }
}
impl FileAdapter for Opaque {
    fn decompose(
        &self,
        input: &mut dyn ByteSource,
        out: &mut dyn RecordSink,
        cx: &mut OperationContext<'_>,
    ) -> Result<DecompositionReport> {
        let mut buffer = [0; 64];
        let mut used = 0;
        loop {
            if used == buffer.len() {
                return Err(Error::Limit("literal opaque fixture"));
            }
            let n = input.read(&mut buffer[used..], cx)?;
            if n == 0 {
                break;
            }
            used += n;
        }
        out.record(
            RecordRef {
                address: RecordAddressRef {
                    namespace: b"opaque",
                    key: &[],
                },
                value: &buffer[..used],
            },
            cx,
        )?;
        Ok(DecompositionReport { records: 1 })
    }
    fn recompose(
        &self,
        records: &dyn RecordSource,
        out: &mut dyn ByteSink,
        cx: &mut OperationContext<'_>,
    ) -> Result<ReconstructionReport> {
        struct Copy<'a>(&'a mut dyn ByteSink, usize);
        impl RecordSink for Copy<'_> {
            fn record(
                &mut self,
                record: RecordRef<'_>,
                cx: &mut OperationContext<'_>,
            ) -> Result<()> {
                self.0.write(record.value, cx)?;
                self.1 += 1;
                Ok(())
            }
        }
        let mut copy = Copy(out, 0);
        records.visit(&mut copy, cx)?;
        Ok(ReconstructionReport { records: copy.1 })
    }
}
#[test]
fn only_declared_opaque_capability_requires_exact_file_bytes_including_empty() {
    let mut declared = descriptor();
    declared.adapter_id = "test/opaque".into();
    declared.identity = IdentityKind::RepresentationOnly;
    declared.reconstruction = ReconstructionKind::ExactFileBytes;
    declared.references = ReferenceCoverage::NotInspected;
    declared.reference_schema = None;
    let adapter = Opaque(declared.clone());
    for input in [b"\0\xffopaque\x81".as_slice(), b"".as_slice()] {
        let records = [RecordExpectation {
            record: RecordRef {
                address: RecordAddressRef {
                    namespace: b"opaque",
                    key: &[],
                },
                value: input,
            },
            identity: IdentityKind::RepresentationOnly,
            reference_coverage: ReferenceCoverage::NotInspected,
            references: &[],
        }];
        let clock = Still;
        let cancel = NeverCancelled;
        let mut cx = OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
        let report = check_file_case(
            &adapter,
            input,
            &Fixture {
                descriptor: &declared,
                records: &records,
            },
            &mut cx,
        )
        .unwrap();
        assert_eq!(report.exact_file_recomposition, CheckResult::Passed);
        assert_eq!(
            report.references,
            CheckResult::Skipped(SkipReason::NotSupported)
        );
        assert_eq!(cx.work().staging_bytes, 0);
    }
}

#[test]
fn representation_only_resources_do_not_inherit_stronger_model_identity_claims() {
    let adapter = Structured::new(Fault::ResourceRepresentation);
    let expected = descriptor();
    let records: Vec<_> = EXPECTED
        .iter()
        .map(|r| RecordExpectation {
            record: r.record,
            identity: if r.record.address.namespace == [0xff, 0] {
                IdentityKind::RepresentationOnly
            } else {
                r.identity
            },
            reference_coverage: r.reference_coverage,
            references: r.references,
        })
        .collect();
    let oracle = Fixture {
        descriptor: &expected,
        records: &records,
    };
    let clock = Still;
    let cancel = NeverCancelled;
    let mut cx = OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
    let report = check_file_case(&adapter, ORIGINAL, &oracle, &mut cx).unwrap();
    assert_eq!(report.identities, CheckResult::Passed);
    assert_eq!(report.records, 3);
    assert_eq!(cx.work().staging_bytes, 0);
    let dishonest = Structured::new(Fault::FalseIdentity);
    let mut cx = OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
    assert!(check_file_case(&dishonest, ORIGINAL, &oracle, &mut cx).is_err());
    assert!(
        dishonest.imports.get() > 0,
        "actual stronger claims were checked, not just declaration shape"
    );
    assert_eq!(cx.work().staging_bytes, 0);
}
#[test]
fn recomposition_cannot_swallow_foreign_source_context_even_with_exact_literal_output() {
    for fault in [Fault::SwallowRecomposeRead, Fault::SwallowRecomposeVisit] {
        let adapter = Structured::new(fault);
        let expected = descriptor();
        let clock = Still;
        let cancel = NeverCancelled;
        let mut cx = OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
        let result = check_file_case(&adapter, ORIGINAL, &fixture(&expected), &mut cx);
        assert_eq!(
            adapter.source_errors_swallowed.get(),
            1,
            "the codec actually returned correct output after swallowing the source refusal"
        );
        assert!(result.is_err());
        assert_eq!(cx.work().staging_bytes, 0);
    }
}

#[test]
fn self_consistent_constant_decoder_is_not_independent_reconstruction_evidence() {
    let adapter = Structured::new(Fault::ConstantDecoderInvalidExport);
    let expected = descriptor();
    let clock = Still;
    let cancel = NeverCancelled;
    let mut cx = OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
    let report = check_file_case(&adapter, ORIGINAL, &fixture(&expected), &mut cx).unwrap();
    assert_eq!(
        report.record_recomposition,
        CheckResult::Skipped(SkipReason::NotExercised)
    );
    assert_eq!(cx.work().staging_bytes, 0);
    let mut cx = OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
    let error = check_file_case_with_oracle(
        &adapter,
        ORIGINAL,
        &fixture(&expected),
        &IndependentStructured,
        &mut cx,
    )
    .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("independent fixture container framing")
    );
    assert_eq!(cx.work().staging_bytes, 0);
}

#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
mod native {
    use super::*;
    use bimv_core::{
        Change, CommitRequest, ElementId, MaintenanceLimits, ProjectId, Repository, TransactionId,
        adapter::{
            AdapterDeclaration, Record, RecordAddress, RecordBatch, RecordChange, codec,
            native::{
                FileImportOptions, ImportModel, NativeRecordSnapshot, export_file_model,
                import_file_model, import_new_model, prepare_record_batch, stream_revision_records,
            },
        },
    };
    use sha2::{Digest, Sha256};

    fn transaction(n: u8) -> TransactionId {
        TransactionId::from_bytes([n; 16])
    }
    fn projected(record: RecordRef<'_>) -> (ElementId, Vec<u8>) {
        // Independent literal GBAR framing and projection, not codec encode_record.
        let mut hash = Sha256::new();
        hash.update(b"bimv/adapter-record-id/v1\0");
        for field in [record.address.namespace, record.address.key] {
            hash.update((field.len() as u64).to_be_bytes());
            hash.update(field);
        }
        let digest = hash.finalize();
        let id = ElementId::from_bytes(digest[..16].try_into().unwrap());
        let mut value = b"GBAR\0\x01".to_vec();
        for field in [record.address.namespace, record.address.key, record.value] {
            value.extend_from_slice(&(field.len() as u64).to_be_bytes());
            value.extend_from_slice(field);
        }
        (id, value)
    }
    fn actual_root(repository: &Repository, revision: ContentId) -> ContentId {
        repository
            .bounded_revision_envelope(revision)
            .unwrap()
            .root()
            .expect("the independent model oracle is nonempty")
    }
    fn backup(repo: &Repository) -> Vec<u8> {
        let mut bytes = Vec::new();
        repo.write_backup(&mut bytes, MaintenanceLimits::default())
            .unwrap();
        bytes
    }
    struct FullRows(Vec<Record>);
    impl RecordSink for FullRows {
        fn record(&mut self, record: RecordRef<'_>, cx: &mut OperationContext<'_>) -> Result<()> {
            cx.charge_record(
                record.address.namespace.len(),
                record.address.key.len(),
                record.value.len(),
            )?;
            self.0.push(Record {
                address: RecordAddress {
                    namespace: record.address.namespace.to_vec(),
                    key: record.address.key.to_vec(),
                },
                value: record.value.to_vec(),
            });
            Ok(())
        }
    }
    fn rows(repo: &Repository, revision: ContentId) -> Vec<Record> {
        let clock = Still;
        let cancel = NeverCancelled;
        let mut cx = OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
        let snapshot = NativeRecordSnapshot::open(repo, revision, &mut cx).unwrap();
        let mut rows = FullRows(Vec::new());
        snapshot.visit(&mut rows, &mut cx).unwrap();
        rows.0.sort_by(|a, b| a.address.cmp(&b.address));
        assert_eq!(snapshot.summary().records, rows.0.len());
        rows.0
    }
    fn record(address: RecordAddressRef<'_>, value: &[u8]) -> Record {
        Record {
            address: RecordAddress {
                namespace: address.namespace.to_vec(),
                key: address.key.to_vec(),
            },
            value: value.to_vec(),
        }
    }
    fn change(
        address: RecordAddressRef<'_>,
        old: Option<&[u8]>,
        new: Option<&[u8]>,
    ) -> RecordChange {
        RecordChange {
            address: RecordAddress {
                namespace: address.namespace.to_vec(),
                key: address.key.to_vec(),
            },
            expected_blob: old
                .map(|value| Repository::blob_id(&projected(RecordRef { address, value }).1)),
            value: new.map(<[u8]>::to_vec),
        }
    }
    fn manual_batch(batch: &RecordBatch) -> CommitRequest {
        CommitRequest {
            branch: batch.branch.clone(),
            transaction: batch.transaction,
            expected_head: Some(batch.base),
            message: batch.message.clone(),
            changes: batch
                .changes
                .iter()
                .map(|change| {
                    let (id, _) = projected(RecordRef {
                        address: change.address.as_ref(),
                        value: &[],
                    });
                    Change {
                        element: id,
                        expected: change.expected_blob,
                        value: change.value.as_ref().map(|value| {
                            projected(RecordRef {
                                address: change.address.as_ref(),
                                value,
                            })
                            .1
                        }),
                    }
                })
                .collect(),
        }
    }
    #[test]
    fn actual_incremental_native_roots_match_complete_projection_and_restore_without_original() {
        let builder = tempfile::Builder::new();
        #[cfg(unix)]
        let mut builder = builder;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(std::fs::Permissions::from_mode(0o700));
        }
        let directory = builder.tempdir().unwrap();
        let source_path = directory.path().join("source");
        let reference_path = directory.path().join("reference");
        let repository =
            Repository::create(&source_path, ProjectId::from_bytes([173; 16])).unwrap();
        let reference = Repository::create(&reference_path, repository.project()).unwrap();
        let declaration = AdapterDeclaration {
            project: repository.project(),
            lineage: b"independent-fixture".to_vec(),
            descriptor: descriptor(),
        };
        let clock = Still;
        let cancel = NeverCancelled;
        let initial = {
            let mut cx =
                OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
            import_new_model(
                &repository,
                &ImportModel {
                    branch: "main",
                    transaction: transaction(201),
                    declaration: &declaration,
                    message: "Conformance initial",
                },
                &LiteralSource(EXPECTED),
                &mut cx,
            )
            .unwrap()
        };
        let manifest = {
            let mut cx =
                OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
            codec::encode_declaration(&declaration, &mut cx).unwrap()
        };
        let mut initial_changes: Vec<_> = EXPECTED
            .iter()
            .map(|r| {
                let (element, value) = projected(r.record);
                Change {
                    element,
                    expected: None,
                    value: Some(value),
                }
            })
            .collect();
        initial_changes.push(Change {
            element: codec::manifest_id(),
            expected: None,
            value: Some(manifest),
        });
        let initial_reference = reference
            .commit(&CommitRequest {
                branch: "main".into(),
                transaction: transaction(201),
                expected_head: None,
                changes: initial_changes,
                message: "Conformance initial".into(),
            })
            .unwrap();
        assert_eq!(
            (initial.revision, actual_root(&repository, initial.revision)),
            (
                initial_reference.revision,
                actual_root(&reference, initial_reference.revision)
            )
        );
        assert_eq!(backup(&repository), backup(&reference));
        let baseline = {
            let mut cx =
                OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
            NativeRecordSnapshot::open(&repository, initial.revision, &mut cx).unwrap()
        };
        {
            let mut cx =
                OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
            check_source_case(
                &Structured::new(Fault::None),
                &baseline,
                &fixture(&declaration.descriptor),
                &mut cx,
            )
            .unwrap();
        }
        let added = RecordAddressRef {
            namespace: &[],
            key: &[0],
        };
        let batch = RecordBatch {
            project: repository.project(),
            branch: "main".into(),
            base: initial.revision,
            declaration: baseline.declaration_id(),
            transaction: transaction(202),
            changes: vec![
                change(A, Some(&[0xa1, 2, 2]), Some(&[0xa1, 2])),
                change(B, Some(&[]), None),
                change(added, None, Some(&[])),
            ],
            message: "Conformance modify delete and present empty".into(),
        };
        let prepared = {
            let mut cx =
                OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
            prepare_record_batch(&baseline, &batch, &mut cx).unwrap()
        };
        let committed = repository.commit(&prepared).unwrap();
        let rebuilt = reference.commit(&manual_batch(&batch)).unwrap();
        assert_eq!(
            (
                committed.revision,
                actual_root(&repository, committed.revision)
            ),
            (rebuilt.revision, actual_root(&reference, rebuilt.revision))
        );
        let expected_after = vec![
            record(added, &[]),
            record(A, &[0xa1, 2]),
            record(EXPECTED[2].record.address, EXPECTED[2].record.value),
        ];
        assert_eq!(rows(&repository, committed.revision), expected_after);
        assert_eq!(rows(&reference, rebuilt.revision), expected_after);
        assert_eq!(backup(&repository), backup(&reference));
        let later_baseline = {
            let mut cx =
                OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
            NativeRecordSnapshot::open(&repository, committed.revision, &mut cx).unwrap()
        };
        let later = RecordBatch {
            project: repository.project(),
            branch: "main".into(),
            base: committed.revision,
            declaration: later_baseline.declaration_id(),
            transaction: transaction(203),
            changes: vec![change(added, Some(&[]), Some(&[0, 255]))],
            message: "Conformance later value".into(),
        };
        let later_request = {
            let mut cx =
                OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
            prepare_record_batch(&later_baseline, &later, &mut cx).unwrap()
        };
        let last = repository.commit(&later_request).unwrap();
        let last_reference = reference.commit(&manual_batch(&later)).unwrap();
        assert_eq!(
            (last.revision, actual_root(&repository, last.revision)),
            (
                last_reference.revision,
                actual_root(&reference, last_reference.revision)
            )
        );
        let original_backup = backup(&repository);
        let replayed = repository.commit(&prepared).unwrap();
        assert!(replayed.replayed);
        assert_eq!(replayed.revision, committed.revision);
        assert_eq!(repository.head("main").unwrap(), Some(last.revision));
        let mut wrong = prepared.clone();
        wrong.message.push('!');
        assert!(matches!(
            repository.commit(&wrong),
            Err(Error::TransactionReused)
        ));
        assert_eq!(backup(&repository), original_backup);
        assert_eq!(
            baseline.revision(),
            initial.revision,
            "immutable source observation never becomes a cursor"
        );
        let archive_path = directory.path().join("complete.gbbackup");
        let exported = repository
            .export_backup(&archive_path, MaintenanceLimits::default())
            .unwrap();
        let mut final_rows = expected_after;
        final_rows[0].value = vec![0, 255];
        assert_eq!(rows(&repository, last.revision), final_rows);
        repository.verify(MaintenanceLimits::default()).unwrap();
        drop(later_baseline);
        drop(baseline);
        drop(repository);
        drop(reference);
        std::fs::remove_dir_all(&source_path).unwrap();
        std::fs::remove_dir_all(&reference_path).unwrap();
        let (restored, _) = Repository::restore_backup(
            &archive_path,
            directory.path().join("restored"),
            Some(exported.snapshot),
            MaintenanceLimits::default(),
        )
        .unwrap();
        assert_eq!(restored.head("main").unwrap(), Some(last.revision));
        assert_eq!(rows(&restored, last.revision), final_rows);
        assert_eq!(
            rows(&restored, initial.revision),
            EXPECTED
                .iter()
                .map(|r| record(r.record.address, r.record.value))
                .collect::<Vec<_>>()
        );
        assert!(restored.commit(&prepared).unwrap().replayed);
        assert_eq!(restored.head("main").unwrap(), Some(last.revision));
        restored.verify(MaintenanceLimits::default()).unwrap();
    }

    struct NativeFixture {
        repository: Repository,
        path: std::path::PathBuf,
        revision: ContentId,
        // Close the repository before removing its directory on every platform.
        _directory: tempfile::TempDir,
    }
    fn empty_repository() -> (
        tempfile::TempDir,
        std::path::PathBuf,
        Repository,
        AdapterDeclaration,
    ) {
        let builder = tempfile::Builder::new();
        #[cfg(unix)]
        let mut builder = builder;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(std::fs::Permissions::from_mode(0o700));
        }
        let directory = builder.tempdir().unwrap();
        let path = directory.path().join("source");
        let repository = Repository::create(&path, ProjectId::from_bytes([174; 16])).unwrap();
        let declaration = AdapterDeclaration {
            project: repository.project(),
            lineage: b"native-negative-fixture".to_vec(),
            descriptor: descriptor(),
        };
        (directory, path, repository, declaration)
    }
    fn initial_import(
        repository: &Repository,
        declaration: &AdapterDeclaration,
        tx: u8,
        source: &dyn RecordSource,
        cx: &mut OperationContext<'_>,
    ) -> Result<bimv_core::Receipt> {
        import_new_model(
            repository,
            &ImportModel {
                branch: "main",
                transaction: transaction(tx),
                declaration,
                message: "Native conformance guarded import",
            },
            source,
            cx,
        )
    }

    struct FileBytes<'a> {
        bytes: &'a [u8],
        offset: usize,
    }
    impl ByteSource for FileBytes<'_> {
        fn read(&mut self, buffer: &mut [u8], cx: &mut OperationContext<'_>) -> Result<usize> {
            let count = buffer
                .len()
                .min(3)
                .min(self.bytes.len().saturating_sub(self.offset));
            cx.charge_input(count)?;
            buffer[..count].copy_from_slice(&self.bytes[self.offset..self.offset + count]);
            self.offset += count;
            Ok(count)
        }
    }
    #[derive(Default)]
    struct FileOutput(Vec<u8>);
    impl ByteSink for FileOutput {
        fn write(&mut self, bytes: &[u8], cx: &mut OperationContext<'_>) -> Result<()> {
            cx.charge_output(bytes.len())?;
            cx.reserve_staging(bytes.len())?;
            self.0.extend_from_slice(bytes);
            Ok(())
        }
    }

    #[test]
    fn generic_file_import_stages_complete_projection_before_publication() {
        let (directory, _path, repository, declaration) = empty_repository();
        let adapter = Structured::new(Fault::None);
        let mut input = FileBytes {
            bytes: ORIGINAL,
            offset: 0,
        };
        let clock = Still;
        let cancel = NeverCancelled;
        let mut cx = OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
        let (receipt, report) = import_file_model(
            &repository,
            &adapter,
            &mut input,
            FileImportOptions {
                scratch_directory: directory.path(),
                max_spool_bytes: 1 << 20,
                max_records: 100,
            },
            &ImportModel {
                branch: "main",
                transaction: transaction(249),
                declaration: &declaration,
                message: "Import structured file",
            },
            &mut cx,
        )
        .unwrap();
        assert_eq!(report.records, EXPECTED.len());
        assert_eq!(repository.head("main").unwrap(), Some(receipt.revision));
        let mut reopening =
            OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
        let snapshot =
            NativeRecordSnapshot::open(&repository, receipt.revision, &mut reopening).unwrap();
        assert_eq!(snapshot.summary().records, EXPECTED.len());
        let mut expected = EXPECTED
            .iter()
            .map(|fixture| record(fixture.record.address, fixture.record.value))
            .collect::<Vec<_>>();
        expected.sort_by(|a, b| a.address.cmp(&b.address));
        assert_eq!(rows(&repository, receipt.revision), expected);

        let stream_limits = OperationLimits {
            max_records: 2 * EXPECTED.len(),
            max_key_bytes: EXPECTED
                .iter()
                .map(|row| row.record.address.key.len())
                .max()
                .unwrap(),
            max_value_bytes: EXPECTED
                .iter()
                .map(|row| row.record.value.len())
                .max()
                .unwrap(),
            ..OperationLimits::default()
        };
        let mut streaming = OperationContext::new(stream_limits, &clock, &cancel).unwrap();
        let mut collected = FullRows(Vec::new());
        stream_revision_records(
            &repository,
            receipt.revision,
            adapter.descriptor(),
            &mut collected,
            &mut streaming,
        )
        .unwrap();
        collected.0.sort_by(|a, b| a.address.cmp(&b.address));
        assert_eq!(collected.0, expected);
        // The decoder and collecting sink each charge one record per row.
        assert_eq!(streaming.work().records, 2 * EXPECTED.len());

        let mut output = FileOutput::default();
        let mut exporting =
            OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
        let reconstruction =
            export_file_model(&snapshot, &adapter, &mut output, &mut exporting).unwrap();
        assert_eq!(reconstruction.records, EXPECTED.len());
        assert!(!output.0.is_empty());

        let false_count_adapter = Structured::new(Fault::FalseReconstructionCount);
        let mut provisional_output = FileOutput::default();
        let mut provisional_context =
            OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
        let result = export_file_model(
            &snapshot,
            &false_count_adapter,
            &mut provisional_output,
            &mut provisional_context,
        );
        assert!(matches!(result, Err(Error::Invalid(_))));
        assert!(
            !provisional_output.0.is_empty(),
            "caller must discard provisional bytes after a report mismatch"
        );
    }

    #[test]
    fn generic_file_export_rejects_adapter_descriptor_mismatch_before_output() {
        let (directory, _path, repository, declaration) = empty_repository();
        let adapter = Structured::new(Fault::None);
        let mut input = FileBytes {
            bytes: ORIGINAL,
            offset: 0,
        };
        let clock = Still;
        let cancel = NeverCancelled;
        let mut importing =
            OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
        let (receipt, _) = import_file_model(
            &repository,
            &adapter,
            &mut input,
            FileImportOptions {
                scratch_directory: directory.path(),
                max_spool_bytes: 1 << 20,
                max_records: 100,
            },
            &ImportModel {
                branch: "main",
                transaction: transaction(253),
                declaration: &declaration,
                message: "Import before mismatched export",
            },
            &mut importing,
        )
        .unwrap();
        let mut opening =
            OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
        let snapshot =
            NativeRecordSnapshot::open(&repository, receipt.revision, &mut opening).unwrap();
        let mut mismatched = Structured::new(Fault::None);
        mismatched.descriptor.implementation_version = "different/2".into();
        let mut output = FileOutput::default();
        let mut exporting =
            OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
        let result = export_file_model(&snapshot, &mismatched, &mut output, &mut exporting);
        assert!(matches!(result, Err(Error::Invalid(_))));
        assert!(output.0.is_empty());

        let mut streaming =
            OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
        let mut collected = FullRows(Vec::new());
        let result = stream_revision_records(
            &repository,
            receipt.revision,
            mismatched.descriptor(),
            &mut collected,
            &mut streaming,
        );
        assert!(matches!(result, Err(Error::Invalid(_))));
        assert!(collected.0.is_empty());
    }

    #[test]
    fn generic_file_import_refuses_false_decomposition_count_without_publishing() {
        let (directory, _path, repository, declaration) = empty_repository();
        let adapter = Structured::new(Fault::FalseCount);
        let mut input = FileBytes {
            bytes: ORIGINAL,
            offset: 0,
        };
        let clock = Still;
        let cancel = NeverCancelled;
        let mut cx = OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
        let result = import_file_model(
            &repository,
            &adapter,
            &mut input,
            FileImportOptions {
                scratch_directory: directory.path(),
                max_spool_bytes: 1 << 20,
                max_records: 100,
            },
            &ImportModel {
                branch: "main",
                transaction: transaction(250),
                declaration: &declaration,
                message: "Reject false file report",
            },
            &mut cx,
        );
        assert!(matches!(result, Err(Error::Invalid(_))));
        assert_eq!(repository.head("main").unwrap(), None);
        assert_eq!(cx.work().staging_bytes, 0);
    }

    #[test]
    fn generic_file_import_refuses_unconsumed_file_bytes() {
        let (directory, _path, repository, declaration) = empty_repository();
        let adapter = Structured::new(Fault::LeaveTrailingInput);
        let mut bytes = ORIGINAL.to_vec();
        bytes.push(0xee);
        let mut input = FileBytes {
            bytes: &bytes,
            offset: 0,
        };
        let clock = Still;
        let cancel = NeverCancelled;
        let mut cx = OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
        let result = import_file_model(
            &repository,
            &adapter,
            &mut input,
            FileImportOptions {
                scratch_directory: directory.path(),
                max_spool_bytes: 1 << 20,
                max_records: 100,
            },
            &ImportModel {
                branch: "main",
                transaction: transaction(254),
                declaration: &declaration,
                message: "Reject unconsumed source bytes",
            },
            &mut cx,
        );
        assert!(matches!(result, Err(Error::Invalid(_))));
        assert_eq!(repository.head("main").unwrap(), None);
        assert_eq!(cx.work().staging_bytes, 0);
    }

    #[test]
    fn generic_file_import_requires_the_declared_adapter_descriptor() {
        let (directory, _path, repository, mut declaration) = empty_repository();
        declaration.descriptor.implementation_version = "different/2".into();
        let adapter = Structured::new(Fault::None);
        let mut input = FileBytes {
            bytes: ORIGINAL,
            offset: 0,
        };
        let clock = Still;
        let cancel = NeverCancelled;
        let mut cx = OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
        let result = import_file_model(
            &repository,
            &adapter,
            &mut input,
            FileImportOptions {
                scratch_directory: directory.path(),
                max_spool_bytes: 1 << 20,
                max_records: 100,
            },
            &ImportModel {
                branch: "main",
                transaction: transaction(252),
                declaration: &declaration,
                message: "Reject descriptor mismatch",
            },
            &mut cx,
        );
        assert!(matches!(result, Err(Error::Invalid(_))));
        assert_eq!(input.offset, 0);
        assert_eq!(repository.head("main").unwrap(), None);
        assert_eq!(cx.work().staging_bytes, 0);
    }

    #[test]
    fn generic_file_import_releases_partial_staging_after_adapter_refusal() {
        let (directory, _path, repository, declaration) = empty_repository();
        let adapter = Structured::new(Fault::None);
        let mut input = FileBytes {
            bytes: ORIGINAL,
            offset: 0,
        };
        let clock = Still;
        let cancel = NeverCancelled;
        let mut cx = OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
        let result = import_file_model(
            &repository,
            &adapter,
            &mut input,
            FileImportOptions {
                scratch_directory: directory.path(),
                max_spool_bytes: 1 << 20,
                max_records: 1,
            },
            &ImportModel {
                branch: "main",
                transaction: transaction(251),
                declaration: &declaration,
                message: "Refuse incomplete file import",
            },
            &mut cx,
        );
        assert!(matches!(result, Err(Error::Limit(_))));
        assert_eq!(repository.head("main").unwrap(), None);
        assert_eq!(cx.work().staging_bytes, 0);
    }

    fn initialized() -> NativeFixture {
        let (directory, path, repository, declaration) = empty_repository();
        let clock = Still;
        let cancel = NeverCancelled;
        let mut cx = OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
        let revision = initial_import(
            &repository,
            &declaration,
            211,
            &LiteralSource(EXPECTED),
            &mut cx,
        )
        .unwrap()
        .revision;
        NativeFixture {
            _directory: directory,
            path,
            repository,
            revision,
        }
    }
    #[derive(Debug, PartialEq, Eq)]
    struct RetainedState {
        archive: Vec<u8>,
        database: Vec<u8>,
        witness: Vec<u8>,
        head: Option<ContentId>,
    }
    fn retained(repository: &Repository, path: &std::path::Path) -> RetainedState {
        RetainedState {
            archive: backup(repository),
            database: std::fs::read(path.join("repository.redb")).unwrap(),
            witness: std::fs::read(path.join(".bimv-storage/witness.json")).unwrap(),
            head: repository.head("main").unwrap(),
        }
    }
    fn update(snapshot: &NativeRecordSnapshot<'_>, tx: u8) -> RecordBatch {
        RecordBatch {
            project: snapshot.declaration().project,
            branch: "main".into(),
            base: snapshot.revision(),
            declaration: snapshot.declaration_id(),
            transaction: transaction(tx),
            message: "Bounded generic record update".into(),
            changes: vec![change(A, Some(EXPECTED[0].record.value), Some(&[9]))],
        }
    }
    #[test]
    fn native_captured_field_caps_cannot_be_widened_with_a_fresh_context() {
        use bimv_core::adapter::native::commit_record_batch;
        for which in 0..5 {
            let f = initialized();
            let clock = Still;
            let cancel = NeverCancelled;
            let mut opening = OperationContext::new(
                OperationLimits {
                    max_namespace_bytes: 2,
                    max_key_bytes: 2,
                    max_value_bytes: 3,
                    ..Default::default()
                },
                &clock,
                &cancel,
            )
            .unwrap();
            let snapshot =
                NativeRecordSnapshot::open(&f.repository, f.revision, &mut opening).unwrap();
            let mut batch = update(&snapshot, 212);
            batch.changes = match which {
                0 => vec![change(
                    A,
                    Some(EXPECTED[0].record.value),
                    Some(&[1, 2, 3, 4]),
                )],
                1 => vec![change(
                    RecordAddressRef {
                        namespace: b"e",
                        key: b"new",
                    },
                    None,
                    Some(&[]),
                )],
                2 => vec![change(
                    RecordAddressRef {
                        namespace: b"new",
                        key: b"k",
                    },
                    None,
                    Some(&[]),
                )],
                3 => vec![change(
                    RecordAddressRef {
                        namespace: b"e",
                        key: b"new",
                    },
                    None,
                    None,
                )],
                _ => vec![change(
                    RecordAddressRef {
                        namespace: b"new",
                        key: b"k",
                    },
                    None,
                    None,
                )],
            };
            let before = retained(&f.repository, &f.path);
            let mut broad =
                OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
            assert!(matches!(
                commit_record_batch(&snapshot, &batch, &mut broad),
                Err(Error::Limit(_))
            ));
            assert_eq!(retained(&f.repository, &f.path), before);
            assert_eq!(
                rows(&f.repository, f.revision),
                EXPECTED
                    .iter()
                    .map(|r| record(r.record.address, r.record.value))
                    .collect::<Vec<_>>()
            );
            // The refused operation did not consume its Tx. The same private
            // baseline accepts a changed input which actually fits its caps.
            let valid = update(&snapshot, 212);
            let mut cx =
                OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
            let receipt = commit_record_batch(&snapshot, &valid, &mut cx).unwrap();
            assert!(!receipt.replayed);
            assert_eq!(rows(&f.repository, receipt.revision)[0].value, vec![9]);
        }
    }
    struct IgnoringSource {
        foreign: bool,
        attempts: Cell<usize>,
    }
    impl RecordSource for IgnoringSource {
        fn visit(&self, out: &mut dyn RecordSink, cx: &mut OperationContext<'_>) -> Result<()> {
            out.record(EXPECTED[0].record, cx)?;
            self.attempts.set(1);
            if self.foreign {
                let clock = Still;
                let cancel = NeverCancelled;
                let mut other = OperationContext::new(cx.limits(), &clock, &cancel)?;
                assert!(out.record(EXPECTED[1].record, &mut other).is_err());
            } else {
                assert!(out.record(EXPECTED[0].record, cx).is_err());
            }
            self.attempts.set(2);
            // The provider deliberately swallows both refusals. A success
            // return from this source must not publish its accepted prefix.
            assert!(out.record(EXPECTED[2].record, cx).is_err());
            self.attempts.set(3);
            Ok(())
        }
        fn read(
            &self,
            _: RecordAddressRef<'_>,
            _: &mut dyn RecordSink,
            _: &mut OperationContext<'_>,
        ) -> Result<bool> {
            Err(Error::Invalid("unused adversarial source read".into()))
        }
    }
    #[test]
    fn native_import_never_publishes_prefix_after_swallowed_duplicate_or_foreign_context_error() {
        for foreign in [false, true] {
            let (_directory, path, repository, declaration) = empty_repository();
            let source = IgnoringSource {
                foreign,
                attempts: Cell::new(0),
            };
            let clock = Still;
            let cancel = NeverCancelled;
            let before = retained(&repository, &path);
            let mut cx =
                OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
            assert!(initial_import(&repository, &declaration, 213, &source, &mut cx).is_err());
            assert_eq!(source.attempts.get(), 3);
            assert_eq!(retained(&repository, &path), before);
            let mut retry =
                OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
            let receipt = initial_import(
                &repository,
                &declaration,
                213,
                &LiteralSource(EXPECTED),
                &mut retry,
            )
            .unwrap();
            assert!(!receipt.replayed);
            assert_eq!(
                rows(&repository, receipt.revision),
                EXPECTED
                    .iter()
                    .map(|r| record(r.record.address, r.record.value))
                    .collect::<Vec<_>>()
            );
        }
    }
    struct CancelAfterRows<'a>(&'a CancelFlag);
    impl RecordSource for CancelAfterRows<'_> {
        fn visit(&self, out: &mut dyn RecordSink, cx: &mut OperationContext<'_>) -> Result<()> {
            LiteralSource(EXPECTED).visit(out, cx)?;
            self.0.0.set(true);
            Ok(())
        }
        fn read(
            &self,
            _: RecordAddressRef<'_>,
            _: &mut dyn RecordSink,
            _: &mut OperationContext<'_>,
        ) -> Result<bool> {
            Err(Error::Invalid("unused cancellation source read".into()))
        }
    }
    #[test]
    fn native_import_staging_boundary_and_late_cancellation_preserve_storage_and_transaction() {
        let (_measure_dir, _measure_path, measure, declaration) = empty_repository();
        let clock = Still;
        let never = NeverCancelled;
        let mut measured =
            OperationContext::new(OperationLimits::default(), &clock, &never).unwrap();
        initial_import(
            &measure,
            &declaration,
            214,
            &LiteralSource(EXPECTED),
            &mut measured,
        )
        .unwrap();
        let peak = measured.work().peak_staging_bytes;
        assert!(peak > 0);
        for cap in [0, peak - 1, peak] {
            let (_directory, path, repository, declaration) = empty_repository();
            let before = retained(&repository, &path);
            let mut cx = OperationContext::new(
                OperationLimits {
                    max_staging_bytes: cap,
                    ..Default::default()
                },
                &clock,
                &never,
            )
            .unwrap();
            let result = initial_import(
                &repository,
                &declaration,
                214,
                &LiteralSource(EXPECTED),
                &mut cx,
            );
            if cap == peak {
                assert!(!result.unwrap().replayed);
            } else {
                assert!(matches!(result, Err(Error::Limit(_))));
                assert_eq!(retained(&repository, &path), before);
                let mut retry =
                    OperationContext::new(OperationLimits::default(), &clock, &never).unwrap();
                assert!(
                    !initial_import(
                        &repository,
                        &declaration,
                        214,
                        &LiteralSource(EXPECTED),
                        &mut retry
                    )
                    .unwrap()
                    .replayed
                );
            }
        }
        let (_directory, path, repository, declaration) = empty_repository();
        let cancel = CancelFlag(Cell::new(false));
        let before = retained(&repository, &path);
        let mut cx = OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
        let error = initial_import(
            &repository,
            &declaration,
            215,
            &CancelAfterRows(&cancel),
            &mut cx,
        )
        .unwrap_err();
        assert!(error.to_string().contains("cancelled"));
        assert_eq!(
            cx.work().records,
            EXPECTED.len(),
            "all rows were staged before cancellation"
        );
        assert_eq!(retained(&repository, &path), before);
        let mut retry = OperationContext::new(OperationLimits::default(), &clock, &never).unwrap();
        assert!(
            !initial_import(
                &repository,
                &declaration,
                215,
                &LiteralSource(EXPECTED),
                &mut retry
            )
            .unwrap()
            .replayed
        );
    }
    #[test]
    fn native_batch_context_preimage_and_branch_guards_refuse_without_consuming_transaction() {
        use bimv_core::adapter::native::commit_record_batch;
        for which in 0..4 {
            let f = initialized();
            let clock = Still;
            let cancel = NeverCancelled;
            let mut cx =
                OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
            let snapshot = NativeRecordSnapshot::open(&f.repository, f.revision, &mut cx).unwrap();
            let mut batch = update(&snapshot, 216);
            match which {
                0 => batch.project = ProjectId::from_bytes([175; 16]),
                1 => batch.declaration = ContentId::hash(b"foreign declaration"),
                2 => {
                    batch.changes[0].expected_blob =
                        Some(ContentId::hash(b"raw value is not a projected BLOB"))
                }
                _ => {
                    let mut winner = update(&snapshot, 217);
                    winner.changes[0].value = Some(vec![8]);
                    let mut winning =
                        OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
                    commit_record_batch(&snapshot, &winner, &mut winning).unwrap();
                }
            }
            let before = retained(&f.repository, &f.path);
            let mut attempt =
                OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
            let error = commit_record_batch(&snapshot, &batch, &mut attempt).unwrap_err();
            if which == 2 {
                assert!(matches!(error, Error::Precondition(_)));
            }
            if which == 3 {
                assert!(matches!(error, Error::HeadChanged));
            }
            assert_eq!(retained(&f.repository, &f.path), before);
            let current = f.repository.head("main").unwrap().unwrap();
            let mut reopen =
                OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
            let fresh = NativeRecordSnapshot::open(&f.repository, current, &mut reopen).unwrap();
            let mut valid = update(&fresh, 216);
            if which == 3 {
                valid.changes = vec![change(A, Some(&[8]), Some(&[9]))];
            }
            let mut retry =
                OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
            let receipt = commit_record_batch(&fresh, &valid, &mut retry).unwrap();
            assert!(!receipt.replayed);
            assert_eq!(rows(&f.repository, receipt.revision)[0].value, vec![9]);
        }
    }
    #[test]
    fn native_batch_write_retires_full_format_expectation_and_fresh_open_can_reuse_refused_transaction()
     {
        use bimv_core::adapter::native::commit_record_batch;
        let f = initialized();
        let clock = Still;
        let cancel = NeverCancelled;
        let mut cx = OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
        let old = NativeRecordSnapshot::open(&f.repository, f.revision, &mut cx).unwrap();
        let request = update(&old, 218);
        f.repository
            .upgrade_merge_dag(MaintenanceLimits::default())
            .unwrap();
        let before = retained(&f.repository, &f.path);
        let mut stale = OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
        assert!(commit_record_batch(&old, &request, &mut stale).is_err());
        assert_eq!(retained(&f.repository, &f.path), before);
        let mut opening =
            OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
        let fresh = NativeRecordSnapshot::open(&f.repository, f.revision, &mut opening).unwrap();
        let mut retry = OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
        let receipt = commit_record_batch(&fresh, &update(&fresh, 218), &mut retry).unwrap();
        assert!(!receipt.replayed);
        assert_eq!(rows(&f.repository, receipt.revision)[0].value, vec![9]);
    }

    static REPLACEMENT_CLOCK: Still = Still;
    static REPLACEMENT_CANCEL: NeverCancelled = NeverCancelled;
    fn replace_context(cx: &mut OperationContext<'_>) -> Result<usize> {
        let before = cx.work();
        let mut replacement =
            OperationContext::new(cx.limits(), &REPLACEMENT_CLOCK, &REPLACEMENT_CANCEL)?;
        replacement.charge_input(before.input_bytes)?;
        replacement.charge_output(before.output_bytes)?;
        replacement.charge_metadata(before.metadata_bytes)?;
        if before.records != 0 {
            replacement.charge_record(
                before.namespace_bytes,
                before.key_bytes,
                before.value_bytes,
            )?;
            for _ in 1..before.records {
                replacement.charge_record(0, 0, 0)?;
            }
        }
        replacement.charge_edges(before.edges)?;
        replacement.charge_work(before.work)?;
        replacement.reserve_staging(before.peak_staging_bytes)?;
        replacement.release_staging(before.peak_staging_bytes - before.staging_bytes)?;
        assert_eq!(
            replacement.work(),
            before,
            "the attack mimics all counters, not the private scope"
        );
        *cx = replacement;
        Ok(before.staging_bytes)
    }
    struct ReplacingImport(Cell<usize>);
    impl RecordSource for ReplacingImport {
        fn visit(&self, out: &mut dyn RecordSink, cx: &mut OperationContext<'_>) -> Result<()> {
            LiteralSource(EXPECTED).visit(out, cx)?;
            replace_context(cx)?;
            self.0.set(1);
            Ok(())
        }
        fn read(
            &self,
            _: RecordAddressRef<'_>,
            _: &mut dyn RecordSink,
            _: &mut OperationContext<'_>,
        ) -> Result<bool> {
            Err(Error::Invalid("unused replacement source read".into()))
        }
    }
    #[test]
    fn native_import_refuses_whole_context_replacement_even_with_identical_budget_counters() {
        let (_directory, path, repository, declaration) = empty_repository();
        let clock = Still;
        let cancel = NeverCancelled;
        let source = ReplacingImport(Cell::new(0));
        let before = retained(&repository, &path);
        let mut cx = OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
        let original_scope = cx.scope();
        assert!(initial_import(&repository, &declaration, 219, &source, &mut cx).is_err());
        assert_eq!(source.0.get(), 1);
        assert!(!cx.same_scope(&original_scope));
        assert_eq!(retained(&repository, &path), before);
        let mut retry = OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
        assert!(
            !initial_import(
                &repository,
                &declaration,
                219,
                &LiteralSource(EXPECTED),
                &mut retry
            )
            .unwrap()
            .replayed
        );
    }
    struct ReplacingSink {
        calls: usize,
        retained: usize,
    }
    impl RecordSink for ReplacingSink {
        fn record(&mut self, _: RecordRef<'_>, cx: &mut OperationContext<'_>) -> Result<()> {
            self.retained = replace_context(cx)?;
            self.calls += 1;
            Ok(())
        }
    }
    #[test]
    fn native_snapshot_visit_and_read_refuse_sink_context_replacement_without_changing_storage() {
        let f = initialized();
        let clock = Still;
        let cancel = NeverCancelled;
        let mut opening =
            OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
        let snapshot = NativeRecordSnapshot::open(&f.repository, f.revision, &mut opening).unwrap();
        for point_read in [false, true] {
            let before = retained(&f.repository, &f.path);
            let mut cx =
                OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
            let scope = cx.scope();
            let mut sink = ReplacingSink {
                calls: 0,
                retained: 0,
            };
            if point_read {
                assert!(snapshot.read(A, &mut sink, &mut cx).is_err());
            } else {
                assert!(snapshot.visit(&mut sink, &mut cx).is_err());
            }
            assert_eq!(sink.calls, 1);
            assert!(!cx.same_scope(&scope));
            assert_eq!(
                cx.work().staging_bytes,
                sink.retained,
                "cleanup must not release another scope's matching reservation"
            );
            assert_eq!(retained(&f.repository, &f.path), before);
        }
    }
}

#[test]
fn candidate_validation_rejects_mismatched_host_schema_even_when_the_oracle_agrees() {
    let [_, _, ValidationOutcome::Validated(report)] = candidate_validation_outcomes() else {
        panic!("expected validated fixture")
    };
    let good = *report;
    for (report, diagnostic) in [
        (
            ValidationReport {
                reference_schema_version: Some(2),
                ..good
            },
            "reference schema",
        ),
        (
            ValidationReport {
                reference_schema: Some(ContentId::from_bytes([99; 32])),
                ..good
            },
            "reference schema",
        ),
        (
            ValidationReport {
                reference_schema_version: None,
                ..good
            },
            "reference schema",
        ),
        (
            ValidationReport {
                coverage: ReferenceCoverage::CompleteWithinSchema,
                ..good
            },
            "coverage exceeds",
        ),
        (
            ValidationReport {
                scope: ValidationScope::Scoped {
                    touched: good.candidate,
                    affected: good.candidate,
                    unvalidated_remainder: true,
                },
                ..good
            },
            "scoped validation",
        ),
    ] {
        let outcome = ValidationOutcome::Validated(Box::new(report));
        let adapter = CandidateFixture {
            descriptor: candidate_descriptor(),
            outcome: outcome.clone(),
            calls: Cell::new(0),
            work_charge: 0,
            staging_reservation: 0,
        };
        let mut cx =
            OperationContext::new(OperationLimits::default(), &Still, &NeverCancelled).unwrap();
        let error = check_candidate_validation_case(
            &adapter,
            &LiteralSource(EXPECTED),
            &fixture(&adapter.descriptor),
            &outcome,
            &mut cx,
        )
        .unwrap_err();
        assert!(error.to_string().contains(diagnostic), "{error}");
    }
}

#[test]
fn scoped_incremental_validation_binds_the_batch_and_preserves_partial_coverage() {
    let batch = batch_fixture();
    let [_, _, ValidationOutcome::Validated(report)] = candidate_validation_outcomes() else {
        panic!("expected validated fixture")
    };
    let valid = ValidationReport {
        baseline: Some(batch.base),
        declaration: batch.declaration,
        scope: ValidationScope::Scoped {
            touched: ContentId::from_bytes([12; 32]),
            affected: ContentId::from_bytes([13; 32]),
            unvalidated_remainder: true,
        },
        ..*report
    };
    for (report, expected_error) in [
        (valid, None),
        (
            ValidationReport {
                baseline: Some(valid.candidate),
                ..valid
            },
            Some("batch baseline"),
        ),
        (
            ValidationReport {
                declaration: valid.candidate,
                ..valid
            },
            Some("batch baseline"),
        ),
    ] {
        let outcome = ValidationOutcome::Validated(Box::new(report));
        let adapter = IncrementalFixture {
            descriptor: incremental_descriptor(),
            outcome: outcome.clone(),
            calls: Cell::new(0),
        };
        let mut cx =
            OperationContext::new(OperationLimits::default(), &Still, &NeverCancelled).unwrap();
        let result = check_incremental_validation_case(
            &adapter,
            &LiteralSource(EXPECTED),
            &fixture(&adapter.descriptor),
            &batch,
            &outcome,
            &mut cx,
        );
        if let Some(expected_error) = expected_error {
            assert!(result.unwrap_err().to_string().contains(expected_error));
        } else {
            assert_eq!(result.unwrap().outcome, Some(outcome));
        }
    }
}
