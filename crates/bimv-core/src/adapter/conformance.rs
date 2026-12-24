// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Reusable, bounded fixture checks for declared adapter behavior.
//!
//! Callers supply independent record, identity and reference expectations. A
//! successful report covers only this fixture and the checks marked Passed;
//! it is not semantic validation, a publication capability or certification of
//! unexercised versions, native persistence, or third-party code. Literal
//! fixture/expectation storage and adapter-internal allocations belong to the
//! caller; this module charges its own retained observations and output.
use super::{
    AdapterDescriptor, ByteSink, ByteSource, DecompositionReport, EdgeRef, EdgeSink, FileAdapter,
    IdentityKind, IncrementalAdapter, ModelAdapter, OperationContext, OperationScope,
    OperationWork, ReconstructionKind, Record, RecordAddress, RecordAddressRef, RecordBatch,
    RecordChange, RecordRef, RecordSink, RecordSource, ReferenceCoverage, ReferenceTargetRef,
    ValidationOutcome, ValidationReport, ValidationScope,
};
use crate::{Error, Result};
use std::{cell::Cell, cmp::Ordering, mem::size_of};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkipReason {
    NotSupported,
    NotExercised,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckResult {
    Passed,
    Skipped(SkipReason),
}
/// Exact caller-supplied oracle for one record. Expectations must be sorted by
/// address, and references by source/target/relation/occurrence/path. Equal
/// occurrences remain separate entries; an empty value is a present record.
pub struct RecordExpectation<'a> {
    pub record: RecordRef<'a>,
    pub identity: IdentityKind,
    pub reference_coverage: ReferenceCoverage,
    pub references: &'a [EdgeRef<'a>],
}
pub struct Fixture<'a> {
    pub descriptor: &'a AdapterDescriptor,
    pub records: &'a [RecordExpectation<'a>],
}
/// Caller-supplied independent decoder of a reconstructed structured file.
///
/// It must interpret actual output bytes without reusing the adapter under
/// test or merely returning the expected rows. This trusted test dependency is
/// not a sandbox or proof of implementation independence. Its callbacks share
/// the original operation budget and are checked just like adapter callbacks.
pub trait RecordReconstructionOracle {
    fn decompose(
        &self,
        input: &mut dyn ByteSource,
        out: &mut dyn RecordSink,
        cx: &mut OperationContext<'_>,
    ) -> Result<DecompositionReport>;
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConformanceReport {
    pub records: usize,
    pub repeated_import: CheckResult,
    pub identities: CheckResult,
    pub references: CheckResult,
    pub record_recomposition: CheckResult,
    pub exact_file_recomposition: CheckResult,
    pub descriptions: CheckResult,
    pub candidate_validation: CheckResult,
    pub incremental_equivalence: CheckResult,
    pub field_merge_proposals: CheckResult,
    pub retained_history: CheckResult,
    /// Original caller context's cumulative counters, including earlier work.
    pub work: OperationWork,
}
/// Result of exercising an adapter's incremental candidate validator.
/// `outcome` is the adapter's diagnostic outcome verbatim. In particular,
/// `NotValidated` remains `NotValidated`; a matching fixture expectation is
/// not evidence that the candidate is valid.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IncrementalValidationReport {
    pub baseline_records: usize,
    pub batch_changes: usize,
    pub check: CheckResult,
    pub outcome: Option<ValidationOutcome>,
    pub work: OperationWork,
}
/// Result of exercising a whole-candidate validator. The actual diagnostic is
/// returned verbatim and the independent expected diagnostic is retained for
/// review; neither turns `NotValidated` into a validity claim.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CandidateValidationReport {
    pub candidate_records: usize,
    pub check: CheckResult,
    pub expected_outcome: Option<ValidationOutcome>,
    pub outcome: Option<ValidationOutcome>,
    pub work: OperationWork,
}
fn invalid(message: &'static str) -> Error {
    Error::Invalid(message.into())
}
fn add(a: usize, b: usize) -> Result<usize> {
    a.checked_add(b)
        .ok_or(Error::Limit("adapter conformance bytes"))
}
fn owned(bytes: &[u8]) -> Result<Vec<u8>> {
    let mut result = Vec::new();
    result
        .try_reserve_exact(bytes.len())
        .map_err(|_| Error::Limit("adapter conformance allocation"))?;
    result.extend_from_slice(bytes);
    Ok(result)
}
fn address_bytes(address: RecordAddressRef<'_>) -> Result<usize> {
    add(address.namespace.len(), address.key.len())
}
fn edge_bytes(edge: EdgeRef<'_>) -> Result<usize> {
    let target = match edge.target {
        ReferenceTargetRef::Record(a) => address_bytes(a)?,
        ReferenceTargetRef::External(a) | ReferenceTargetRef::Unresolved(a) => a.len(),
    };
    add(
        add(address_bytes(edge.source)?, target)?,
        add(add(edge.relation.len(), edge.path.len())?, size_of::<u64>())?,
    )
}
fn address_owned(address: RecordAddressRef<'_>) -> Result<RecordAddress> {
    Ok(RecordAddress {
        namespace: owned(address.namespace)?,
        key: owned(address.key)?,
    })
}
fn validation_outcome_bytes(outcome: &ValidationOutcome) -> Result<usize> {
    size_of::<ValidationOutcome>()
        .checked_add(match outcome {
            ValidationOutcome::Invalid { diagnostic } => diagnostic.len(),
            ValidationOutcome::Validated(_) => size_of::<ValidationReport>(),
            ValidationOutcome::NotValidated => 0,
        })
        .ok_or(Error::Limit("adapter validation outcome metadata"))
}
fn check_validation_report(
    outcome: &ValidationOutcome,
    descriptor: &AdapterDescriptor,
    batch: Option<&RecordBatch>,
) -> Result<()> {
    let ValidationOutcome::Validated(report) = outcome else {
        return Ok(());
    };
    let schema = report.reference_schema.zip(report.reference_schema_version);
    let declared_schema = descriptor
        .reference_schema
        .as_ref()
        .map(|schema| (schema.fingerprint, schema.version));
    if report.reference_schema.is_some() != report.reference_schema_version.is_some()
        || schema.is_some_and(|schema| Some(schema) != declared_schema)
        || (report.coverage == ReferenceCoverage::CompleteWithinSchema && schema.is_none())
    {
        return Err(invalid(
            "validation report reference schema differs from declaration",
        ));
    }
    if (report.coverage == ReferenceCoverage::CompleteWithinSchema
        && descriptor.references != ReferenceCoverage::CompleteWithinSchema)
        || (report.coverage == ReferenceCoverage::Partial
            && descriptor.references == ReferenceCoverage::NotInspected)
    {
        return Err(invalid(
            "validation coverage exceeds the declared capability",
        ));
    }
    if report.validator_version == 0 {
        return Err(invalid("validation report has no validator version"));
    }
    if matches!(report.scope, ValidationScope::Scoped { .. })
        && (!descriptor.incremental_validation
            || schema.is_none()
            || report.baseline.is_none()
            || report.coverage == ReferenceCoverage::NotInspected)
    {
        return Err(invalid(
            "scoped validation requires a baseline and declared schema coverage",
        ));
    }
    if batch.is_some_and(|batch| {
        report.baseline != Some(batch.base) || report.declaration != batch.declaration
    }) {
        return Err(invalid(
            "incremental validation report differs from the batch baseline or declaration",
        ));
    }
    Ok(())
}

fn compare_validation_outcome(
    actual: &ValidationOutcome,
    expected: &ValidationOutcome,
    cx: &mut OperationContext<'_>,
) -> Result<()> {
    let comparison_work = add(
        validation_outcome_bytes(actual)?,
        validation_outcome_bytes(expected)?,
    )?;
    cx.charge_metadata(comparison_work)?;
    cx.charge_work(comparison_work)?;
    if actual != expected {
        return Err(invalid(
            "adapter validation outcome differs from independent fixture",
        ));
    }
    Ok(())
}

fn scope(cx: &OperationContext<'_>, expected: &OperationScope) -> Result<()> {
    if !cx.same_scope(expected) {
        return Err(invalid(
            "adapter conformance callback changed accounting scope",
        ));
    }
    cx.check()
}
fn sort_work(length: usize, maximum: usize, cx: &mut OperationContext<'_>) -> Result<()> {
    let comparisons = if length < 2 {
        length
    } else {
        length
            .checked_mul((usize::BITS - (length - 1).leading_zeros()) as usize)
            .ok_or(Error::Limit("adapter conformance sorting work"))?
    };
    cx.charge_work(
        comparisons
            .checked_mul(maximum.max(1))
            .ok_or(Error::Limit("adapter conformance sorting work"))?,
    )
}
struct Records {
    scope: OperationScope,
    values: Vec<Record>,
    held: usize,
    failed: bool,
    source_failed: Cell<bool>,
}
impl Records {
    fn new(cx: &OperationContext<'_>) -> Self {
        Self {
            scope: cx.scope(),
            values: Vec::new(),
            held: 0,
            failed: false,
            source_failed: Cell::new(false),
        }
    }
    fn finish(&mut self, cx: &mut OperationContext<'_>) -> Result<()> {
        if self.failed {
            return Err(invalid("adapter ignored a failed record callback"));
        }
        let maximum = self.values.iter().try_fold(0, |n, r| {
            cx.charge_work(1)?;
            Ok::<_, Error>(n.max(address_bytes(r.address.as_ref())?))
        })?;
        sort_work(self.values.len(), add(maximum, maximum)?, cx)?;
        self.values
            .sort_unstable_by(|a, b| a.address.cmp(&b.address));
        for pair in self.values.windows(2) {
            cx.charge_work(add(
                add(
                    address_bytes(pair[0].address.as_ref())?,
                    address_bytes(pair[1].address.as_ref())?,
                )?,
                1,
            )?)?;
            if pair[0].address == pair[1].address {
                return Err(invalid("adapter emitted duplicate record addresses"));
            }
        }
        Ok(())
    }
    fn release(self, cx: &mut OperationContext<'_>) -> Result<()> {
        let held = self.held;
        let original_scope = cx.same_scope(&self.scope);
        drop(self);
        if !original_scope {
            return Err(invalid(
                "adapter replaced the accounting scope before cleanup",
            ));
        }
        cx.release_staging(held)
    }
}
impl RecordSink for Records {
    fn record(&mut self, record: RecordRef<'_>, cx: &mut OperationContext<'_>) -> Result<()> {
        let result = (|| {
            scope(cx, &self.scope)?;
            if self.failed {
                return Err(invalid("record callback previously failed"));
            }
            cx.charge_record(
                record.address.namespace.len(),
                record.address.key.len(),
                record.value.len(),
            )?;
            let bytes = add(
                add(record.address.namespace.len(), record.address.key.len())?,
                record.value.len(),
            )?;
            cx.charge_work(add(bytes, 1)?)?;
            let retained = add(size_of::<Record>(), bytes)?;
            let held = add(self.held, retained)?;
            cx.reserve_staging(retained)?;
            let copied = (|| {
                self.values
                    .try_reserve(1)
                    .map_err(|_| Error::Limit("adapter conformance records"))?;
                Ok(Record {
                    address: address_owned(record.address)?,
                    value: owned(record.value)?,
                })
            })();
            match copied {
                Ok(record) => {
                    self.values.push(record);
                    self.held = held;
                    Ok(())
                }
                Err(error) => {
                    cx.release_staging(retained)?;
                    Err(error)
                }
            }
        })();
        if result.is_err() {
            self.failed = true;
        }
        result
    }
}
impl RecordSource for Records {
    fn visit(&self, out: &mut dyn RecordSink, cx: &mut OperationContext<'_>) -> Result<()> {
        let result = (|| {
            scope(cx, &self.scope)?;
            if self.source_failed.get() {
                return Err(invalid("record source previously failed"));
            }
            for record in &self.values {
                cx.charge_work(1)?;
                out.record(record.as_ref(), cx)?;
                scope(cx, &self.scope)?;
            }
            Ok(())
        })();
        if result.is_err() {
            self.source_failed.set(true);
        }
        result
    }
    fn read(
        &self,
        address: RecordAddressRef<'_>,
        out: &mut dyn RecordSink,
        cx: &mut OperationContext<'_>,
    ) -> Result<bool> {
        let result = (|| {
            scope(cx, &self.scope)?;
            if self.source_failed.get() {
                return Err(invalid("record source previously failed"));
            }
            cx.check_address(address)?;
            // The fixture source is deliberately simple; every visited key is work.
            for record in &self.values {
                cx.charge_work(add(
                    add(record.address.namespace.len(), record.address.key.len())?,
                    1,
                )?)?;
                if record.address.as_ref() == address {
                    out.record(record.as_ref(), cx)?;
                    scope(cx, &self.scope)?;
                    return Ok(true);
                }
            }
            Ok(false)
        })();
        if result.is_err() {
            self.source_failed.set(true);
        }
        result
    }
}
struct Input<'a> {
    bytes: &'a [u8],
    offset: usize,
    scope: OperationScope,
    failed: bool,
}
impl ByteSource for Input<'_> {
    fn read(&mut self, out: &mut [u8], cx: &mut OperationContext<'_>) -> Result<usize> {
        let result = (|| {
            scope(cx, &self.scope)?;
            if self.failed {
                return Err(invalid("input callback previously failed"));
            }
            let length = out.len().min(self.bytes.len() - self.offset);
            cx.charge_input(length)?;
            cx.charge_work(add(length, 1)?)?;
            out[..length].copy_from_slice(&self.bytes[self.offset..self.offset + length]);
            self.offset += length;
            Ok(length)
        })();
        if result.is_err() {
            self.failed = true;
        }
        result
    }
}
struct Output {
    bytes: Vec<u8>,
    scope: OperationScope,
    held: usize,
    failed: bool,
}
impl Output {
    fn release(self, cx: &mut OperationContext<'_>) -> Result<()> {
        let held = self.held;
        let original_scope = cx.same_scope(&self.scope);
        drop(self);
        if !original_scope {
            return Err(invalid(
                "adapter replaced the accounting scope before cleanup",
            ));
        }
        cx.release_staging(held)
    }
}
impl ByteSink for Output {
    fn write(&mut self, bytes: &[u8], cx: &mut OperationContext<'_>) -> Result<()> {
        let result = (|| {
            scope(cx, &self.scope)?;
            if self.failed {
                return Err(invalid("output callback previously failed"));
            }
            cx.charge_output(bytes.len())?;
            cx.charge_work(add(bytes.len(), 1)?)?;
            let held = add(self.held, bytes.len())?;
            cx.reserve_staging(bytes.len())?;
            if self.bytes.try_reserve(bytes.len()).is_err() {
                cx.release_staging(bytes.len())?;
                return Err(Error::Limit("adapter conformance output allocation"));
            }
            self.bytes.extend_from_slice(bytes);
            self.held = held;
            Ok(())
        })();
        if result.is_err() {
            self.failed = true;
        }
        result
    }
}
#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Target {
    Record(RecordAddress),
    External(Vec<u8>),
    Unresolved(Vec<u8>),
}
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Edge {
    source: RecordAddress,
    target: Target,
    relation: Vec<u8>,
    occurrence: u64,
    path: Vec<u8>,
}
impl Edge {
    fn as_ref(&self) -> EdgeRef<'_> {
        EdgeRef {
            source: self.source.as_ref(),
            target: match &self.target {
                Target::Record(a) => ReferenceTargetRef::Record(a.as_ref()),
                Target::External(a) => ReferenceTargetRef::External(a),
                Target::Unresolved(a) => ReferenceTargetRef::Unresolved(a),
            },
            relation: &self.relation,
            occurrence: self.occurrence,
            path: &self.path,
        }
    }
}
fn target_cmp(a: ReferenceTargetRef<'_>, b: ReferenceTargetRef<'_>) -> Ordering {
    use ReferenceTargetRef::*;
    match (a, b) {
        (Record(a), Record(b)) => a.cmp(&b),
        (Record(_), _) => Ordering::Less,
        (_, Record(_)) => Ordering::Greater,
        (External(a), External(b)) | (Unresolved(a), Unresolved(b)) => a.cmp(b),
        (External(_), Unresolved(_)) => Ordering::Less,
        (Unresolved(_), External(_)) => Ordering::Greater,
    }
}
fn edge_cmp(a: EdgeRef<'_>, b: EdgeRef<'_>) -> Ordering {
    a.source
        .cmp(&b.source)
        .then_with(|| target_cmp(a.target, b.target))
        .then_with(|| a.relation.cmp(b.relation))
        .then_with(|| a.occurrence.cmp(&b.occurrence))
        .then_with(|| a.path.cmp(b.path))
}
struct Edges {
    source: RecordAddress,
    scope: OperationScope,
    values: Vec<Edge>,
    held: usize,
    failed: bool,
}
impl Edges {
    fn new(source: RecordAddressRef<'_>, cx: &mut OperationContext<'_>) -> Result<Self> {
        let held = add(source.namespace.len(), source.key.len())?;
        cx.reserve_staging(held)?;
        match address_owned(source) {
            Ok(source) => Ok(Self {
                source,
                scope: cx.scope(),
                values: Vec::new(),
                held,
                failed: false,
            }),
            Err(error) => {
                cx.release_staging(held)?;
                Err(error)
            }
        }
    }
    fn release(self, cx: &mut OperationContext<'_>) -> Result<()> {
        let held = self.held;
        let original_scope = cx.same_scope(&self.scope);
        drop(self);
        if !original_scope {
            return Err(invalid(
                "adapter replaced the accounting scope before cleanup",
            ));
        }
        cx.release_staging(held)
    }
}
impl EdgeSink for Edges {
    fn edge(&mut self, edge: EdgeRef<'_>, cx: &mut OperationContext<'_>) -> Result<()> {
        let result = (|| {
            scope(cx, &self.scope)?;
            if self.failed {
                return Err(invalid("edge callback previously failed"));
            }
            if edge.source != self.source.as_ref() {
                return Err(invalid("adapter reference has a different source"));
            }
            cx.check_address(edge.source)?;
            let target_len = match edge.target {
                ReferenceTargetRef::Record(a) => {
                    cx.check_address(a)?;
                    add(a.namespace.len(), a.key.len())?
                }
                ReferenceTargetRef::External(a) | ReferenceTargetRef::Unresolved(a) => a.len(),
            };
            let metadata = add(add(edge.relation.len(), edge.path.len())?, target_len)?;
            cx.charge_metadata(metadata)?;
            cx.charge_edges(1)?;
            let bytes = add(
                add(edge.source.namespace.len(), edge.source.key.len())?,
                metadata,
            )?;
            cx.charge_work(add(bytes, 1)?)?;
            let retained = add(size_of::<Edge>(), bytes)?;
            let held = add(self.held, retained)?;
            cx.reserve_staging(retained)?;
            let copied = (|| {
                self.values
                    .try_reserve(1)
                    .map_err(|_| Error::Limit("adapter conformance references"))?;
                Ok(Edge {
                    source: address_owned(edge.source)?,
                    target: match edge.target {
                        ReferenceTargetRef::Record(a) => Target::Record(address_owned(a)?),
                        ReferenceTargetRef::External(a) => Target::External(owned(a)?),
                        ReferenceTargetRef::Unresolved(a) => Target::Unresolved(owned(a)?),
                    },
                    relation: owned(edge.relation)?,
                    occurrence: edge.occurrence,
                    path: owned(edge.path)?,
                })
            })();
            match copied {
                Ok(edge) => {
                    self.values.push(edge);
                    self.held = held;
                    Ok(())
                }
                Err(error) => {
                    cx.release_staging(retained)?;
                    Err(error)
                }
            }
        })();
        if result.is_err() {
            self.failed = true;
        }
        result
    }
}
fn check_fixture(
    adapter: &(impl ModelAdapter + ?Sized),
    fixture: &Fixture<'_>,
    cx: &mut OperationContext<'_>,
) -> Result<()> {
    fixture.descriptor.validate(cx)?;
    adapter.descriptor().validate(cx)?;
    if adapter.descriptor() != fixture.descriptor {
        return Err(invalid("adapter descriptor differs from fixture oracle"));
    }
    if fixture.records.len() > cx.limits().max_records {
        return Err(Error::Limit("adapter conformance oracle records"));
    }
    // Bound the complete expected edge collection before examining its entries.
    // Oracle ownership stays with the caller; only traversal consumes work.
    let mut edges = 0;
    for record in fixture.records {
        cx.charge_work(1)?;
        edges = add(edges, record.references.len())?;
        if edges > cx.limits().max_edges {
            return Err(Error::Limit("adapter conformance oracle references"));
        }
    }
    for record in fixture.records {
        cx.charge_work(1)?;
        cx.check_record_lengths(
            record.record.address.namespace.len(),
            record.record.address.key.len(),
            record.record.value.len(),
        )?;
        // Representation-only metadata need not claim the model identity scheme.
        // Other identity schemes are distinct, not implicitly interchangeable.
        if record.identity != fixture.descriptor.identity
            && record.identity != IdentityKind::RepresentationOnly
        {
            return Err(invalid("fixture identity differs from declared scheme"));
        }
        for edge in record.references {
            cx.charge_work(add(
                add(edge_bytes(*edge)?, address_bytes(record.record.address)?)?,
                1,
            )?)?;
            if edge.source != record.record.address {
                return Err(invalid(
                    "reference fixture must be ordered and source-bound",
                ));
            }
        }
        for pair in record.references.windows(2) {
            cx.charge_work(add(add(edge_bytes(pair[0])?, edge_bytes(pair[1])?)?, 1)?)?;
            if edge_cmp(pair[0], pair[1]) == Ordering::Greater {
                return Err(invalid(
                    "reference fixture must be ordered and source-bound",
                ));
            }
        }
    }
    for pair in fixture.records.windows(2) {
        cx.charge_work(add(
            add(
                address_bytes(pair[0].record.address)?,
                address_bytes(pair[1].record.address)?,
            )?,
            1,
        )?)?;
        if pair[0].record.address >= pair[1].record.address {
            return Err(invalid(
                "record fixture must be strictly ordered and unique",
            ));
        }
    }
    Ok(())
}
fn check_records(
    actual: &Records,
    fixture: &Fixture<'_>,
    cx: &mut OperationContext<'_>,
) -> Result<()> {
    if actual.values.len() != fixture.records.len() {
        return Err(invalid("adapter conformance record count differs"));
    }
    for (actual, expected) in actual.values.iter().zip(fixture.records) {
        cx.charge_work(add(
            add(address_bytes(actual.address.as_ref())?, actual.value.len())?,
            add(
                add(
                    address_bytes(expected.record.address)?,
                    expected.record.value.len(),
                )?,
                1,
            )?,
        )?)?;
        if actual.as_ref() != expected.record {
            return Err(invalid(
                "adapter conformance record bytes or address differ",
            ));
        }
    }
    Ok(())
}
fn observations(
    adapter: &(impl ModelAdapter + ?Sized),
    actual: &Records,
    fixture: &Fixture<'_>,
    reverse: bool,
    cx: &mut OperationContext<'_>,
) -> Result<()> {
    for step in 0..actual.values.len() {
        let i = if reverse {
            actual.values.len() - 1 - step
        } else {
            step
        };
        let record = actual.values[i].as_ref();
        let expected = &fixture.records[i];
        let identity = adapter.identity(record, cx)?;
        scope(cx, &actual.scope)?;
        if identity.kind != expected.identity {
            return Err(invalid("adapter identity differs from fixture oracle"));
        }
        let mut edges = Edges::new(record.address, cx)?;
        let result = (|| {
            let coverage = adapter.references(record, &mut edges, cx)?;
            scope(cx, &actual.scope)?;
            if edges.failed {
                return Err(invalid("adapter ignored a failed edge callback"));
            }
            if coverage != expected.reference_coverage {
                return Err(invalid("adapter coverage differs from fixture oracle"));
            }
            if (coverage == ReferenceCoverage::NotInspected && !edges.values.is_empty())
                || (fixture.descriptor.references == ReferenceCoverage::NotInspected
                    && coverage != ReferenceCoverage::NotInspected)
                || (coverage == ReferenceCoverage::CompleteWithinSchema
                    && fixture.descriptor.references != ReferenceCoverage::CompleteWithinSchema)
            {
                return Err(invalid(
                    "adapter reference result contradicts declared capability",
                ));
            }
            let maximum = edges.values.iter().try_fold(0, |n, edge| {
                cx.charge_work(1)?;
                let e = edge.as_ref();
                let target = match e.target {
                    ReferenceTargetRef::Record(a) => add(a.namespace.len(), a.key.len())?,
                    ReferenceTargetRef::External(a) | ReferenceTargetRef::Unresolved(a) => a.len(),
                };
                Ok::<_, Error>(n.max(add(
                    add(add(e.source.namespace.len(), e.source.key.len())?, target)?,
                    add(e.relation.len(), e.path.len())?,
                )?))
            })?;
            sort_work(edges.values.len(), add(maximum, maximum)?, cx)?;
            edges.values.sort_unstable();
            if edges.values.len() != expected.references.len() {
                return Err(invalid(
                    "adapter reference occurrences differ from fixture oracle",
                ));
            }
            for (actual, expected) in edges.values.iter().zip(expected.references) {
                cx.charge_work(add(
                    add(edge_bytes(actual.as_ref())?, edge_bytes(*expected)?)?,
                    1,
                )?)?;
                if actual.as_ref() != *expected {
                    return Err(invalid(
                        "adapter reference occurrences differ from fixture oracle",
                    ));
                }
            }
            Ok(())
        })();
        let released = edges.release(cx);
        result?;
        released?;
    }
    Ok(())
}
fn report(
    descriptor: &AdapterDescriptor,
    records: usize,
    cx: &OperationContext<'_>,
) -> ConformanceReport {
    let optional = |supported| {
        CheckResult::Skipped(if supported {
            SkipReason::NotExercised
        } else {
            SkipReason::NotSupported
        })
    };
    ConformanceReport {
        records,
        repeated_import: CheckResult::Passed,
        identities: CheckResult::Passed,
        references: if descriptor.references == ReferenceCoverage::NotInspected {
            optional(false)
        } else {
            CheckResult::Passed
        },
        record_recomposition: optional(true),
        exact_file_recomposition: optional(
            descriptor.reconstruction == ReconstructionKind::ExactFileBytes,
        ),
        descriptions: optional(descriptor.descriptions),
        candidate_validation: optional(descriptor.candidate_validation),
        incremental_equivalence: optional(descriptor.incremental),
        field_merge_proposals: optional(descriptor.field_merge_proposals),
        retained_history: optional(true),
        work: cx.work(),
    }
}
/// Run two independent source enumerations, exact record/identity oracles and
/// reference observations in opposite record orders. File reconstruction and
/// native persistence are explicitly unexercised, never silently passed.
pub fn check_source_case(
    adapter: &(impl ModelAdapter + ?Sized),
    source: &dyn RecordSource,
    fixture: &Fixture<'_>,
    cx: &mut OperationContext<'_>,
) -> Result<ConformanceReport> {
    check_fixture(adapter, fixture, cx)?;
    let before = cx.work().staging_bytes;
    let mut first = Records::new(cx);
    let mut second = Records::new(cx);
    let result: Result<()> = (|| {
        source.visit(&mut first, cx)?;
        scope(cx, &first.scope)?;
        first.finish(cx)?;
        check_records(&first, fixture, cx)?;
        observations(adapter, &first, fixture, false, cx)?;
        source.visit(&mut second, cx)?;
        scope(cx, &second.scope)?;
        second.finish(cx)?;
        check_records(&second, fixture, cx)?;
        observations(adapter, &second, fixture, true, cx)?;
        Ok(())
    })();
    let a = first.release(cx);
    let b = second.release(cx);
    result?;
    a?;
    b?;
    if cx.work().staging_bytes != before {
        return Err(invalid("adapter left unbalanced staging reservations"));
    }
    cx.check()?;
    Ok(report(fixture.descriptor, fixture.records.len(), cx))
}

/// Exercise a declared whole-candidate validator against an exact independent
/// candidate fixture. Candidate enumeration, validation and observations use
/// the same bounded context. Unsupported declarations are skipped without
/// calling the validator; expected and actual outcomes are compared exactly.
pub fn check_candidate_validation_case(
    adapter: &(impl ModelAdapter + ?Sized),
    candidate: &dyn RecordSource,
    fixture: &Fixture<'_>,
    expected_outcome: &ValidationOutcome,
    cx: &mut OperationContext<'_>,
) -> Result<CandidateValidationReport> {
    check_source_case(adapter, candidate, fixture, cx)?;
    if !fixture.descriptor.candidate_validation {
        return Ok(CandidateValidationReport {
            candidate_records: fixture.records.len(),
            check: CheckResult::Skipped(SkipReason::NotSupported),
            expected_outcome: None,
            outcome: None,
            work: cx.work(),
        });
    }

    let expected_scope = cx.scope();
    let staging_before = cx.work().staging_bytes;
    let result = adapter.validate_candidate(candidate, cx);
    scope(cx, &expected_scope)?;
    if cx.work().staging_bytes != staging_before {
        return Err(invalid(
            "candidate validator left unbalanced staging reservations",
        ));
    }
    let outcome = result?;
    compare_validation_outcome(&outcome, expected_outcome, cx)?;
    check_validation_report(&outcome, fixture.descriptor, None)?;
    Ok(CandidateValidationReport {
        candidate_records: fixture.records.len(),
        check: CheckResult::Passed,
        expected_outcome: Some(expected_outcome.clone()),
        outcome: Some(outcome),
        work: cx.work(),
    })
}

/// Compare a declared incremental batch with two independent complete
/// record fixtures. Only exact changed addresses, payloads and projected
/// preimages are accepted. This read-only check does not exercise host
/// capture, native publication, transaction retries or semantic validation.
pub fn check_incremental_equivalence_case(
    adapter: &(impl ModelAdapter + ?Sized),
    baseline: &Fixture<'_>,
    candidate: &Fixture<'_>,
    batch: &RecordBatch,
    cx: &mut OperationContext<'_>,
) -> Result<CheckResult> {
    check_fixture(adapter, baseline, cx)?;
    check_fixture(adapter, candidate, cx)?;
    if !baseline.descriptor.incremental {
        return Ok(CheckResult::Skipped(SkipReason::NotSupported));
    }
    charge_batch(batch, false, cx)?;
    let count = batch.changes.len();
    let staged = count
        .checked_mul(size_of::<&RecordChange>())
        .ok_or(Error::Limit("adapter conformance batch index"))?;
    cx.reserve_staging(staged)?;
    let result = (|| {
        let mut ordered = Vec::new();
        ordered
            .try_reserve_exact(count)
            .map_err(|_| Error::Limit("adapter conformance batch index allocation"))?;
        let mut max_address = 0;
        for change in &batch.changes {
            max_address = max_address.max(address_bytes(change.address.as_ref())?);
            ordered.push(change);
        }
        sort_work(count, add(max_address, max_address)?, cx)?;
        ordered.sort_unstable_by(|a, b| a.address.as_ref().cmp(&b.address.as_ref()));
        for pair in ordered.windows(2) {
            cx.charge_work(add(1, add(max_address, max_address)?)?)?;
            if pair[0].address == pair[1].address {
                return Err(invalid("incremental batch addresses must be unique"));
            }
        }
        check_equivalent_changes(baseline, candidate, ordered.into_iter(), cx)
    })();
    cx.release_staging(staged)?;
    result
}

fn check_equivalent_changes<'a>(
    baseline: &Fixture<'_>,
    candidate: &Fixture<'_>,
    mut actual: impl Iterator<Item = &'a RecordChange>,
    cx: &mut OperationContext<'_>,
) -> Result<CheckResult> {
    let mut before = baseline.records.iter().map(|row| row.record).peekable();
    let mut after = candidate.records.iter().map(|row| row.record).peekable();
    loop {
        let (old, new) = match (before.peek(), after.peek()) {
            (Some(old), Some(new)) => {
                cx.charge_work(add(
                    address_bytes(old.address)?,
                    address_bytes(new.address)?,
                )?)?;
                match old.address.cmp(&new.address) {
                    Ordering::Less => (before.next(), None),
                    Ordering::Greater => (None, after.next()),
                    Ordering::Equal => (before.next(), after.next()),
                }
            }
            (Some(_), None) => (before.next(), None),
            (None, Some(_)) => (None, after.next()),
            (None, None) => break,
        };
        cx.check()?;
        if let (Some(old), Some(new)) = (old, new) {
            cx.charge_work(add(old.value.len(), new.value.len())?)?;
            if old.value == new.value {
                continue;
            }
        }
        let address = old.or(new).expect("one fixture row exists").address;
        let change = actual
            .next()
            .ok_or_else(|| invalid("incremental batch omitted a changed fixture record"))?;
        cx.charge_work(add(
            address_bytes(address)?,
            new.map_or(0, |row| row.value.len()),
        )?)?;
        if change.address.as_ref() != address || change.value.as_deref() != new.map(|row| row.value)
        {
            return Err(invalid(
                "incremental batch differs from the changed fixture record",
            ));
        }
        let expected = old
            .map(|record| -> Result<_> {
                let encoded = super::codec::encode_record(record, cx)?;
                cx.charge_work(add(4, encoded.len())?)?;
                Ok(crate::draft::blob_id(&encoded))
            })
            .transpose()?;
        if change.expected_blob != expected {
            return Err(invalid(
                "incremental batch preimage differs from the baseline fixture",
            ));
        }
    }
    if actual.next().is_some() {
        return Err(invalid("incremental batch contains an extra change"));
    }
    cx.check()?;
    Ok(CheckResult::Passed)
}

fn charge_batch(
    batch: &RecordBatch,
    require_order: bool,
    cx: &mut OperationContext<'_>,
) -> Result<()> {
    if batch.changes.len() > cx.remaining_records() {
        return Err(Error::Limit("adapter conformance batch changes"));
    }
    let metadata = batch
        .branch
        .len()
        .checked_add(batch.message.len())
        .and_then(|n| n.checked_add(96)) // project, base, declaration and transaction IDs
        .ok_or(Error::Limit("adapter conformance batch metadata"))?;
    cx.charge_metadata(metadata)?;
    cx.charge_work(1)?;
    let mut previous: Option<RecordAddressRef<'_>> = None;
    for change in &batch.changes {
        let address = change.address.as_ref();
        if require_order && previous.is_some_and(|prior| prior >= address) {
            return Err(invalid(
                "incremental batch fixture must be strictly ordered and unique",
            ));
        }
        previous = Some(address);
        let value_len = change.value.as_ref().map_or(0, Vec::len);
        cx.charge_record(address.namespace.len(), address.key.len(), value_len)?;
        if change.expected_blob.is_some() {
            cx.charge_metadata(32)?;
        }
        let bytes = address
            .namespace
            .len()
            .checked_add(address.key.len())
            .and_then(|n| n.checked_add(value_len))
            .and_then(|n| n.checked_add(32)) // address and payload reference work
            .and_then(|n| n.checked_add(1))
            .ok_or(Error::Limit("adapter conformance batch work"))?;
        cx.charge_work(bytes)?;
    }
    Ok(())
}

/// Exercise incremental validation with an independently checked baseline and
/// a caller-supplied batch. The expected outcome is an exact diagnostic
/// oracle; matching `NotValidated` never upgrades the adapter's result to
/// validated. Unsupported declarations are reported as skipped and do not
/// invoke the callback. Baseline traversal, batch accounting and validation
/// share the original bounded operation context.
pub fn check_incremental_validation_case(
    adapter: &(impl IncrementalAdapter + ?Sized),
    baseline: &dyn RecordSource,
    fixture: &Fixture<'_>,
    batch: &RecordBatch,
    expected_outcome: &ValidationOutcome,
    cx: &mut OperationContext<'_>,
) -> Result<IncrementalValidationReport> {
    let descriptor = fixture.descriptor;
    if !descriptor.incremental_validation {
        // Verify the exact baseline and descriptor even when the optional
        // capability is absent; the batch callback is intentionally untouched.
        check_source_case(adapter, baseline, fixture, cx)?;
        return Ok(IncrementalValidationReport {
            baseline_records: fixture.records.len(),
            batch_changes: batch.changes.len(),
            check: CheckResult::Skipped(SkipReason::NotSupported),
            outcome: None,
            work: cx.work(),
        });
    }

    check_source_case(adapter, baseline, fixture, cx)?;
    charge_batch(batch, true, cx)?;
    let expected_scope = cx.scope();
    let staging_before = cx.work().staging_bytes;
    let result = adapter.validate_batch(baseline, batch, cx);
    scope(cx, &expected_scope)?;
    if cx.work().staging_bytes != staging_before {
        return Err(invalid(
            "incremental validator left unbalanced staging reservations",
        ));
    }
    let outcome = result?;
    compare_validation_outcome(&outcome, expected_outcome, cx)?;
    check_validation_report(&outcome, descriptor, Some(batch))?;
    Ok(IncrementalValidationReport {
        baseline_records: fixture.records.len(),
        batch_changes: batch.changes.len(),
        check: CheckResult::Passed,
        outcome: Some(outcome),
        work: cx.work(),
    })
}
/// Run two imports and an adapter-only recompose/reimport diagnostic.
///
/// This checks the independent input record fixture, but a self-consistent
/// decoder cannot independently establish structured output correctness.
/// ExactRecords therefore leaves record_recomposition NotExercised. For
/// ExactFileBytes, complete original/output byte equality supplies independent
/// reconstruction evidence. Use check_file_case_with_oracle for a structured
/// reconstruction check against a separately supplied decoder.
pub fn check_file_case(
    adapter: &(impl FileAdapter + ?Sized),
    input: &[u8],
    fixture: &Fixture<'_>,
    cx: &mut OperationContext<'_>,
) -> Result<ConformanceReport> {
    check_file_case_inner(adapter, input, fixture, None, cx)
}
/// Check structured output with an independent decoder supplied by the caller.
/// Complete decoded addresses, values and counts must match the literal input
/// fixture. Both decoder passes and all retained output use one original cx.
pub fn check_file_case_with_oracle(
    adapter: &(impl FileAdapter + ?Sized),
    input: &[u8],
    fixture: &Fixture<'_>,
    oracle: &dyn RecordReconstructionOracle,
    cx: &mut OperationContext<'_>,
) -> Result<ConformanceReport> {
    check_file_case_inner(adapter, input, fixture, Some(oracle), cx)
}
fn check_file_case_inner(
    adapter: &(impl FileAdapter + ?Sized),
    input: &[u8],
    fixture: &Fixture<'_>,
    oracle: Option<&dyn RecordReconstructionOracle>,
    cx: &mut OperationContext<'_>,
) -> Result<ConformanceReport> {
    check_fixture(adapter, fixture, cx)?;
    let before = cx.work().staging_bytes;
    let mut first = Records::new(cx);
    let mut second = Records::new(cx);
    let mut third = Records::new(cx);
    let mut output = Output {
        bytes: Vec::new(),
        scope: cx.scope(),
        held: 0,
        failed: false,
    };
    let result: Result<()> = (|| {
        for (records, reverse) in [(&mut first, false), (&mut second, true)] {
            let mut source = Input {
                bytes: input,
                offset: 0,
                scope: cx.scope(),
                failed: false,
            };
            let declared = adapter.decompose(&mut source, records, cx)?;
            scope(cx, &records.scope)?;
            if source.failed {
                return Err(invalid("adapter ignored a failed input callback"));
            }
            records.finish(cx)?;
            if declared.records != records.values.len() {
                return Err(invalid(
                    "adapter import report count differs from emitted records",
                ));
            }
            check_records(records, fixture, cx)?;
            observations(adapter, records, fixture, reverse, cx)?;
        }
        let declared = adapter.recompose(&first, &mut output, cx)?;
        scope(cx, &first.scope)?;
        if first.source_failed.get() {
            return Err(invalid("adapter ignored a failed record source callback"));
        }
        if output.failed {
            return Err(invalid("adapter ignored a failed output callback"));
        }
        if declared.records != first.values.len() {
            return Err(invalid("adapter reconstruction report count differs"));
        }
        if fixture.descriptor.reconstruction == ReconstructionKind::ExactFileBytes
            && output.bytes != input
        {
            return Err(invalid("adapter exact-file reconstruction differs"));
        }
        let mut source = Input {
            bytes: &output.bytes,
            offset: 0,
            scope: cx.scope(),
            failed: false,
        };
        let declared = match oracle {
            Some(oracle) => oracle.decompose(&mut source, &mut third, cx)?,
            None => adapter.decompose(&mut source, &mut third, cx)?,
        };
        scope(cx, &third.scope)?;
        if source.failed {
            return Err(invalid(
                "adapter ignored a failed reconstruction input callback",
            ));
        }
        third.finish(cx)?;
        if declared.records != third.values.len() {
            return Err(invalid("adapter reimport report count differs"));
        }
        check_records(&third, fixture, cx)?;
        observations(adapter, &third, fixture, false, cx)?;
        Ok(())
    })();
    let a = first.release(cx);
    let b = second.release(cx);
    let c = third.release(cx);
    let d = output.release(cx);
    result?;
    a?;
    b?;
    c?;
    d?;
    if cx.work().staging_bytes != before {
        return Err(invalid("adapter left unbalanced staging reservations"));
    }
    cx.check()?;
    let mut result = report(fixture.descriptor, fixture.records.len(), cx);
    if oracle.is_some() || fixture.descriptor.reconstruction == ReconstructionKind::ExactFileBytes {
        result.record_recomposition = CheckResult::Passed;
    }
    if fixture.descriptor.reconstruction == ReconstructionKind::ExactFileBytes {
        result.exact_file_recomposition = CheckResult::Passed;
    }
    Ok(result)
}
