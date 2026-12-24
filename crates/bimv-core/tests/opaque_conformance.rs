// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Public opaque adapter checks use independently framed file manifests and
//! literal chunks. Fixture/oracle input allocations are caller-owned.
use bimv_core::{
    Error, Result,
    adapter::{
        AdapterDescriptor, ByteSink, ByteSource, Cancellation, Clock, FileAdapter, IdentityKind,
        ModelAdapter, NeverCancelled, OperationContext, OperationLimits, OperationScope,
        OperationWork, ReconstructionKind, Record, RecordAddress, RecordAddressRef, RecordRef,
        RecordSink, RecordSource, ReferenceCoverage,
        conformance::{CheckResult, Fixture, RecordExpectation, SkipReason, check_file_case},
        opaque::{CHUNK_NAMESPACE, DEFAULT_CHUNK_BYTES, MANIFEST_NAMESPACE, OpaqueAdapter},
    },
};
use std::{cell::Cell, mem::size_of, time::Duration};

const INPUT: &[u8] = b"\0\xffA\0B\x80Z";
const BINARY_MANIFEST: &str = "47424f46000100000003000000000000000700000000000000030f7cbda40ebe71b5fbe51751d288b2afeebf0dbcb460544acff9c184522d2d82";
const EMPTY_MANIFEST: &str = "47424f4600010000000300000000000000000000000000000000e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
struct Still;
impl Clock for Still {
    fn now(&self) -> Duration {
        Duration::ZERO
    }
}
struct Cancel(Cell<bool>);
impl Cancellation for Cancel {
    fn is_cancelled(&self) -> bool {
        self.0.get()
    }
}
fn descriptor() -> AdapterDescriptor {
    AdapterDescriptor {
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
    }
}
fn record(namespace: &[u8], key: &[u8], value: &[u8]) -> Record {
    Record {
        address: RecordAddress {
            namespace: namespace.to_vec(),
            key: key.to_vec(),
        },
        value: value.to_vec(),
    }
}
fn literal_rows(empty: bool) -> Vec<Record> {
    let mut rows = if empty {
        Vec::new()
    } else {
        vec![
            record(b"bimv.opaque.chunk", &0u64.to_be_bytes(), b"\0\xffA"),
            record(b"bimv.opaque.chunk", &1u64.to_be_bytes(), b"\0B\x80"),
            record(b"bimv.opaque.chunk", &2u64.to_be_bytes(), b"Z"),
        ]
    };
    rows.push(record(
        b"bimv.opaque.manifest",
        b"",
        &hex::decode(if empty {
            EMPTY_MANIFEST
        } else {
            BINARY_MANIFEST
        })
        .unwrap(),
    ));
    rows
}
struct Bytes<'a> {
    bytes: &'a [u8],
    position: usize,
    calls: usize,
}
impl<'a> Bytes<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            position: 0,
            calls: 0,
        }
    }
}
impl ByteSource for Bytes<'_> {
    fn read(&mut self, buffer: &mut [u8], cx: &mut OperationContext<'_>) -> Result<usize> {
        self.calls += 1;
        // Intentionally short reads exercise partial and exactly full chunks.
        let count = buffer.len().min(2).min(self.bytes.len() - self.position);
        cx.charge_input(count)?;
        buffer[..count].copy_from_slice(&self.bytes[self.position..self.position + count]);
        self.position += count;
        Ok(count)
    }
}
struct Collected<'a> {
    records: Vec<Record>,
    held: usize,
    scope: OperationScope,
    cancel: Option<&'a Cancel>,
}
impl<'a> Collected<'a> {
    fn new(cx: &OperationContext<'_>, cancel: Option<&'a Cancel>) -> Self {
        Self {
            records: Vec::new(),
            held: 0,
            scope: cx.scope(),
            cancel,
        }
    }
    fn release(&mut self, cx: &mut OperationContext<'_>) {
        cx.release_staging(self.held).unwrap();
        self.held = 0;
    }
}
impl RecordSink for Collected<'_> {
    fn record(&mut self, r: RecordRef<'_>, cx: &mut OperationContext<'_>) -> Result<()> {
        if !cx.same_scope(&self.scope) {
            return Err(Error::Invalid("fixture collector foreign context".into()));
        }
        cx.charge_record(
            r.address.namespace.len(),
            r.address.key.len(),
            r.value.len(),
        )?;
        let bytes = r.address.namespace.len()
            + r.address.key.len()
            + r.value.len()
            + size_of::<Record>()
            + size_of::<RecordAddress>();
        cx.reserve_staging(bytes)?;
        self.held += bytes;
        self.records
            .push(record(r.address.namespace, r.address.key, r.value));
        if let Some(cancel) = self.cancel {
            cancel.0.set(true);
        }
        Ok(())
    }
}
struct Output<'a> {
    bytes: Vec<u8>,
    held: usize,
    calls: usize,
    cancel: Option<&'a Cancel>,
}
impl<'a> Output<'a> {
    fn new(cancel: Option<&'a Cancel>) -> Self {
        Self {
            bytes: Vec::new(),
            held: 0,
            calls: 0,
            cancel,
        }
    }
    fn release(&mut self, cx: &mut OperationContext<'_>) {
        cx.release_staging(self.held).unwrap();
        self.held = 0;
    }
}
impl ByteSink for Output<'_> {
    fn write(&mut self, bytes: &[u8], cx: &mut OperationContext<'_>) -> Result<()> {
        cx.charge_output(bytes.len())?;
        cx.reserve_staging(bytes.len())?;
        self.held += bytes.len();
        self.calls += 1;
        self.bytes.extend_from_slice(bytes);
        if let Some(cancel) = self.cancel {
            cancel.0.set(true);
        }
        Ok(())
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Fault {
    None,
    ManifestForeign,
    InventoryForeign,
    InventoryDuplicate,
    ChunkForeign,
    ChunkChanged,
    ChunkMissing,
}
struct Rows {
    rows: Vec<Record>,
    fault: Fault,
    swallowed: Cell<usize>,
}
impl Rows {
    fn new(rows: Vec<Record>) -> Self {
        Self {
            rows,
            fault: Fault::None,
            swallowed: Cell::new(0),
        }
    }
}
fn examine(r: RecordRef<'_>, cx: &mut OperationContext<'_>) -> Result<()> {
    cx.charge_input(r.address.namespace.len() + r.address.key.len() + r.value.len())?;
    cx.charge_work(r.address.namespace.len() + r.address.key.len() + 1)
}
impl RecordSource for Rows {
    fn visit(&self, out: &mut dyn RecordSink, cx: &mut OperationContext<'_>) -> Result<()> {
        for (index, r) in self.rows.iter().rev().enumerate() {
            examine(r.as_ref(), cx)?;
            if self.fault == Fault::InventoryForeign && index == 0 {
                let clock = Still;
                let cancel = NeverCancelled;
                let mut foreign = OperationContext::new(cx.limits(), &clock, &cancel)?;
                assert!(out.record(r.as_ref(), &mut foreign).is_err());
                self.swallowed.set(self.swallowed.get() + 1);
            } else if self.fault == Fault::InventoryForeign {
                let _ = out.record(r.as_ref(), cx);
            } else {
                out.record(r.as_ref(), cx)?;
            }
        }
        if self.fault == Fault::InventoryDuplicate {
            let chunk = self
                .rows
                .iter()
                .find(|r| r.address.namespace == CHUNK_NAMESPACE)
                .unwrap();
            assert!(out.record(chunk.as_ref(), cx).is_err());
            self.swallowed.set(self.swallowed.get() + 1);
        }
        Ok(())
    }
    fn read(
        &self,
        address: RecordAddressRef<'_>,
        out: &mut dyn RecordSink,
        cx: &mut OperationContext<'_>,
    ) -> Result<bool> {
        for r in &self.rows {
            cx.charge_work(r.address.namespace.len() + r.address.key.len() + 1)?;
            if r.address.as_ref() != address {
                continue;
            }
            examine(r.as_ref(), cx)?;
            let foreign = (self.fault == Fault::ManifestForeign
                && address.namespace == MANIFEST_NAMESPACE)
                || (self.fault == Fault::ChunkForeign && address.namespace == CHUNK_NAMESPACE);
            if foreign {
                let clock = Still;
                let cancel = NeverCancelled;
                let mut other = OperationContext::new(cx.limits(), &clock, &cancel)?;
                assert!(out.record(r.as_ref(), &mut other).is_err());
                self.swallowed.set(self.swallowed.get() + 1);
                let _ = out.record(r.as_ref(), cx);
                return Ok(true);
            }
            if self.fault == Fault::ChunkMissing && address.namespace == CHUNK_NAMESPACE {
                return Ok(false);
            }
            if self.fault == Fault::ChunkChanged && address.namespace == CHUNK_NAMESPACE {
                let mut changed = r.clone();
                changed.value[0] ^= 1;
                out.record(changed.as_ref(), cx)?;
            } else {
                out.record(r.as_ref(), cx)?;
            }
            return Ok(true);
        }
        Ok(false)
    }
}
fn run_case(
    data: &[u8],
    expected: &[Record],
    limits: OperationLimits,
) -> Result<bimv_core::adapter::conformance::ConformanceReport> {
    let adapter = OpaqueAdapter::new(3).unwrap();
    let declaration = descriptor();
    let records: Vec<_> = expected
        .iter()
        .map(|r| RecordExpectation {
            record: r.as_ref(),
            identity: IdentityKind::RepresentationOnly,
            reference_coverage: ReferenceCoverage::NotInspected,
            references: &[],
        })
        .collect();
    let clock = Still;
    let cancel = NeverCancelled;
    let mut cx = OperationContext::new(limits, &clock, &cancel)?;
    let result = check_file_case(
        &adapter,
        data,
        &Fixture {
            descriptor: &declaration,
            records: &records,
        },
        &mut cx,
    );
    assert_eq!(cx.work().staging_bytes, 0);
    result
}
fn reconstruct(
    adapter: &OpaqueAdapter,
    source: &dyn RecordSource,
    limits: OperationLimits,
) -> (
    Result<bimv_core::adapter::ReconstructionReport>,
    Vec<u8>,
    OperationWork,
) {
    let clock = Still;
    let cancel = NeverCancelled;
    let mut cx = OperationContext::new(limits, &clock, &cancel).unwrap();
    let mut out = Output::new(None);
    let result = adapter.recompose(source, &mut out, &mut cx);
    out.release(&mut cx);
    assert_eq!(cx.work().staging_bytes, 0);
    (result, out.bytes, cx.work())
}

#[test]
fn literal_empty_and_binary_manifests_have_exact_file_conformance_without_semantic_claims() {
    for (input, empty) in [(b"".as_slice(), true), (INPUT, false)] {
        let rows = literal_rows(empty);
        let report = run_case(input, &rows, OperationLimits::default()).unwrap();
        assert_eq!(report.records, rows.len());
        assert_eq!(report.exact_file_recomposition, CheckResult::Passed);
        assert_eq!(report.record_recomposition, CheckResult::Passed);
        assert_eq!(report.identities, CheckResult::Passed);
        for check in [
            report.references,
            report.candidate_validation,
            report.incremental_equivalence,
            report.field_merge_proposals,
        ] {
            assert_eq!(check, CheckResult::Skipped(SkipReason::NotSupported));
        }
        assert_eq!(
            report.retained_history,
            CheckResult::Skipped(SkipReason::NotExercised)
        );
        let adapter = OpaqueAdapter::new(19).unwrap();
        assert_eq!(adapter.descriptor(), &descriptor());
        assert_eq!(adapter.chunk_size(), 19);
        let (result, bytes, _) =
            reconstruct(&adapter, &Rows::new(rows), OperationLimits::default());
        assert_eq!(result.unwrap().records, if empty { 1 } else { 4 });
        assert_eq!(
            bytes, input,
            "read chunk size comes from historical manifest, not current preference"
        );
    }
}
#[test]
fn exact_and_one_below_shared_record_io_key_work_and_staging_limits_are_enforced() {
    let rows = literal_rows(false);
    let work = run_case(INPUT, &rows, OperationLimits::default())
        .unwrap()
        .work;
    // GBOF is a record payload. This FileAdapter exercise does not encode a
    // generic GBAD declaration, so its encoded-metadata axis is unexercised.
    assert_eq!(work.metadata_bytes, 0);
    assert!(work.peak_staging_bytes > 0);
    let exact = OperationLimits {
        max_namespace_bytes: 20,
        max_key_bytes: 8,
        max_value_bytes: 58,
        max_records: work.records,
        max_record_bytes: work.record_bytes,
        max_input_bytes: work.input_bytes,
        max_output_bytes: work.output_bytes,
        max_metadata_bytes: work.metadata_bytes,
        max_work: work.work,
        max_staging_bytes: work.peak_staging_bytes,
        max_edges: 0,
        ..Default::default()
    };
    run_case(INPUT, &rows, exact).unwrap();
    for below in [
        OperationLimits {
            max_namespace_bytes: 19,
            ..exact
        },
        OperationLimits {
            max_key_bytes: 7,
            ..exact
        },
        OperationLimits {
            max_value_bytes: 57,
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
            max_work: exact.max_work - 1,
            ..exact
        },
        OperationLimits {
            max_staging_bytes: exact.max_staging_bytes - 1,
            ..exact
        },
    ] {
        assert!(run_case(INPUT, &rows, below).is_err());
    }
}
#[test]
fn malformed_manifests_and_noncanonical_inventories_refuse_before_output() {
    for which in 0..11 {
        let mut rows = literal_rows(false);
        match which {
            0 => rows.last_mut().unwrap().value[5] = 2,
            1 => rows.last_mut().unwrap().value[6..10].fill(0),
            2 => rows.last_mut().unwrap().value[18..26].copy_from_slice(&2u64.to_be_bytes()),
            3 => {
                rows.last_mut().unwrap().value.pop();
            }
            4 => {
                rows.pop();
            }
            5 => rows.last_mut().unwrap().address.key.push(0),
            6 => {
                rows.remove(1);
            }
            7 => rows.push(rows[0].clone()),
            8 => rows[0].address.key = 9u64.to_be_bytes().to_vec(),
            9 => {
                rows[0].value.pop();
            }
            _ => rows.push(record(b"unknown", b"", b"")),
        }
        let (result, bytes, _) = reconstruct(
            &OpaqueAdapter::new(3).unwrap(),
            &Rows::new(rows),
            OperationLimits::default(),
        );
        assert!(result.is_err(), "case {which}");
        assert!(
            bytes.is_empty(),
            "inventory refusal must precede provisional output: {which}"
        );
    }
    let mut rows = literal_rows(false);
    let manifest = &mut rows.last_mut().unwrap().value;
    manifest[10..18].copy_from_slice(&u64::MAX.to_be_bytes());
    manifest[18..26].copy_from_slice(&(u64::MAX / 3).to_be_bytes());
    let (result, bytes, _) = reconstruct(
        &OpaqueAdapter::new(3).unwrap(),
        &Rows::new(rows),
        OperationLimits::default(),
    );
    assert!(matches!(result, Err(Error::Limit(_))));
    assert!(bytes.is_empty());
}
#[test]
fn changed_payload_or_digest_and_missing_exact_point_reads_never_return_success() {
    let adapter = OpaqueAdapter::new(3).unwrap();
    let mut digest = literal_rows(false);
    digest.last_mut().unwrap().value[57] ^= 1;
    let (result, bytes, _) = reconstruct(&adapter, &Rows::new(digest), OperationLimits::default());
    assert!(result.is_err());
    assert_eq!(
        bytes, INPUT,
        "correct output remains provisional when complete digest disagrees"
    );
    let mut source = Rows::new(literal_rows(false));
    source.fault = Fault::ChunkChanged;
    let (result, bytes, _) = reconstruct(&adapter, &source, OperationLimits::default());
    assert!(result.is_err());
    assert_ne!(bytes, INPUT);
    assert_eq!(bytes.len(), INPUT.len());
    source.fault = Fault::ChunkMissing;
    let (result, bytes, _) = reconstruct(&adapter, &source, OperationLimits::default());
    assert!(result.is_err());
    assert!(bytes.is_empty());
}
#[test]
fn ignored_foreign_or_duplicate_callback_errors_remain_sticky() {
    for fault in [
        Fault::ManifestForeign,
        Fault::InventoryForeign,
        Fault::InventoryDuplicate,
        Fault::ChunkForeign,
    ] {
        let mut source = Rows::new(literal_rows(false));
        source.fault = fault;
        let (result, bytes, _) = reconstruct(
            &OpaqueAdapter::new(3).unwrap(),
            &source,
            OperationLimits::default(),
        );
        assert!(
            source.swallowed.get() > 0,
            "a genuine callback refusal was swallowed"
        );
        assert!(result.is_err());
        assert!(bytes.is_empty());
    }
}
#[test]
fn impossible_configuration_and_manifest_budget_refuse_before_input_callback() {
    assert!(OpaqueAdapter::new(0).is_err());
    if let Some(too_large) = (u32::MAX as usize).checked_add(1) {
        assert!(OpaqueAdapter::new(too_large).is_err());
    }
    for limits in [
        OperationLimits {
            max_value_bytes: 64,
            ..Default::default()
        },
        OperationLimits {
            max_records: 0,
            ..Default::default()
        },
        OperationLimits {
            max_record_bytes: 77,
            ..Default::default()
        },
        OperationLimits {
            max_key_bytes: 7,
            ..Default::default()
        },
        OperationLimits {
            max_staging_bytes: 0,
            ..Default::default()
        },
    ] {
        let clock = Still;
        let cancel = NeverCancelled;
        let mut cx = OperationContext::new(limits, &clock, &cancel).unwrap();
        let mut bytes = Bytes::new(INPUT);
        let mut out = Collected::new(&cx, None);
        assert!(
            OpaqueAdapter::new(65)
                .unwrap()
                .decompose(&mut bytes, &mut out, &mut cx)
                .is_err()
        );
        assert_eq!(bytes.calls, 0);
        assert!(out.records.is_empty());
        out.release(&mut cx);
        assert_eq!(cx.work().staging_bytes, 0);
    }
    for input in [b"".as_slice(), b"x".as_slice()] {
        let clock = Still;
        let cancel = NeverCancelled;
        let mut cx = OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
        let mut bytes = Bytes::new(input);
        let mut out = Collected::new(&cx, None);
        let report = OpaqueAdapter::default()
            .decompose(&mut bytes, &mut out, &mut cx)
            .unwrap();
        assert_eq!(report.records, if input.is_empty() { 1 } else { 2 });
        assert_eq!(cx.work().input_bytes, input.len());
        assert!(
            cx.work().peak_staging_bytes < DEFAULT_CHUNK_BYTES,
            "empty/short source must not allocate a complete preferred chunk"
        );
        out.release(&mut cx);
        assert_eq!(cx.work().staging_bytes, 0);
    }
}
#[test]
fn cancellation_after_real_provisional_record_or_output_releases_owned_staging() {
    let clock = Still;
    let cancel = Cancel(Cell::new(false));
    let mut cx = OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
    let mut bytes = Bytes::new(INPUT);
    let mut out = Collected::new(&cx, Some(&cancel));
    assert!(
        OpaqueAdapter::new(3)
            .unwrap()
            .decompose(&mut bytes, &mut out, &mut cx)
            .is_err()
    );
    assert_eq!(out.records.len(), 1);
    assert_eq!(out.records[0].value, b"\0\xffA");
    out.release(&mut cx);
    assert_eq!(cx.work().staging_bytes, 0);
    cancel.0.set(false);
    let mut cx = OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
    let mut output = Output::new(Some(&cancel));
    assert!(
        OpaqueAdapter::new(3)
            .unwrap()
            .recompose(&Rows::new(literal_rows(false)), &mut output, &mut cx)
            .is_err()
    );
    assert_eq!(output.calls, 1);
    assert_eq!(output.bytes, b"\0\xffA");
    output.release(&mut cx);
    assert_eq!(cx.work().staging_bytes, 0);
}

#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
mod native {
    use super::*;
    use bimv_core::{
        ContentId, MaintenanceLimits, ProjectId, Repository, TransactionId,
        adapter::{
            AdapterDeclaration, RecordBatch, RecordChange,
            native::{ImportModel, NativeRecordSnapshot, commit_record_batch, import_new_model},
        },
    };
    fn tx(n: u8) -> TransactionId {
        TransactionId::from_bytes([n; 16])
    }
    fn archive(repo: &Repository) -> Vec<u8> {
        let mut bytes = Vec::new();
        repo.write_backup(&mut bytes, MaintenanceLimits::default())
            .unwrap();
        bytes
    }
    fn envelope(r: RecordRef<'_>) -> Vec<u8> {
        let mut bytes = b"GBAR\0\x01".to_vec();
        for field in [r.address.namespace, r.address.key, r.value] {
            bytes.extend_from_slice(&(field.len() as u64).to_be_bytes());
            bytes.extend_from_slice(field);
        }
        bytes
    }
    #[test]
    fn native_opaque_history_restores_exact_files_without_original_source_and_retries_without_rewind()
     {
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
        let original = directory.path().join("original.bin");
        std::fs::write(&original, INPUT).unwrap();
        let repository = Repository::create(&path, ProjectId::from_bytes([176; 16])).unwrap();
        let declaration = AdapterDeclaration {
            project: repository.project(),
            lineage: Vec::new(),
            descriptor: descriptor(),
        };
        let clock = Still;
        let cancel = NeverCancelled;
        let mut cx = OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
        let source_bytes = std::fs::read(&original).unwrap();
        let mut source = Bytes::new(&source_bytes);
        let mut saved = Collected::new(&cx, None);
        OpaqueAdapter::new(3)
            .unwrap()
            .decompose(&mut source, &mut saved, &mut cx)
            .unwrap();
        saved.release(&mut cx);
        saved.records.sort_by(|a, b| a.address.cmp(&b.address));
        assert_eq!(saved.records, literal_rows(false));
        let mut importing =
            OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
        let initial = import_new_model(
            &repository,
            &ImportModel {
                branch: "main",
                transaction: tx(231),
                declaration: &declaration,
                message: "Opaque initial file",
            },
            &Rows::new(saved.records),
            &mut importing,
        )
        .unwrap();
        let mut opening =
            OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
        let snapshot =
            NativeRecordSnapshot::open(&repository, initial.revision, &mut opening).unwrap();
        let (result, bytes, _) = reconstruct(
            &OpaqueAdapter::new(41).unwrap(),
            &snapshot,
            OperationLimits::default(),
        );
        result.unwrap();
        assert_eq!(bytes, std::fs::read(&original).unwrap());
        // Explicit whole-file replacement changes last chunk+manifest. Their
        // bytes are independently generated, with no automatic binary merge.
        let replacement = b"\0\xffA\0B\x80Y!";
        let mut expected = literal_rows(false);
        expected[2].value = b"Y!".to_vec();
        let manifest = &mut expected.last_mut().unwrap().value;
        manifest[10..18].copy_from_slice(&(replacement.len() as u64).to_be_bytes());
        manifest[26..].copy_from_slice(ContentId::hash(replacement).as_bytes());
        let previous = literal_rows(false);
        let changes = expected
            .iter()
            .zip(&previous)
            .filter(|(new, old)| new.value != old.value)
            .map(|(new, old)| RecordChange {
                address: new.address.clone(),
                expected_blob: Some(Repository::blob_id(&envelope(old.as_ref()))),
                value: Some(new.value.clone()),
            })
            .collect();
        let batch = RecordBatch {
            project: repository.project(),
            branch: "main".into(),
            base: initial.revision,
            declaration: snapshot.declaration_id(),
            transaction: tx(232),
            changes,
            message: "Explicit opaque file replacement".into(),
        };
        let mut committing =
            OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
        let final_receipt = commit_record_batch(&snapshot, &batch, &mut committing).unwrap();
        let mut latest_open =
            OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
        let latest =
            NativeRecordSnapshot::open(&repository, final_receipt.revision, &mut latest_open)
                .unwrap();
        let (result, bytes, _) = reconstruct(
            &OpaqueAdapter::new(2).unwrap(),
            &latest,
            OperationLimits::default(),
        );
        result.unwrap();
        assert_eq!(bytes, replacement);
        let before = archive(&repository);
        let witness = std::fs::read(path.join(".bimv-storage/witness.json")).unwrap();
        let mut retry = OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
        assert!(
            commit_record_batch(&snapshot, &batch, &mut retry)
                .unwrap()
                .replayed
        );
        assert_eq!(archive(&repository), before);
        assert_eq!(
            std::fs::read(path.join(".bimv-storage/witness.json")).unwrap(),
            witness
        );
        let backup_path = directory.path().join("history.backup");
        std::fs::write(&backup_path, &before).unwrap();
        drop(latest);
        drop(snapshot);
        drop(repository);
        std::fs::remove_file(&original).unwrap();
        std::fs::remove_dir_all(&path).unwrap();
        let (restored, _) = Repository::restore_backup(
            &backup_path,
            directory.path().join("restored"),
            None,
            MaintenanceLimits::default(),
        )
        .unwrap();
        assert!(!original.exists());
        assert_eq!(restored.head("main").unwrap(), Some(final_receipt.revision));
        for (revision, expected_bytes) in [
            (initial.revision, INPUT),
            (final_receipt.revision, replacement.as_slice()),
        ] {
            let mut cx =
                OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
            let state = NativeRecordSnapshot::open(&restored, revision, &mut cx).unwrap();
            let (result, bytes, _) = reconstruct(
                &OpaqueAdapter::new(7).unwrap(),
                &state,
                OperationLimits::default(),
            );
            result.unwrap();
            assert_eq!(bytes, expected_bytes);
            assert_eq!(
                state.declaration().descriptor.identity,
                IdentityKind::RepresentationOnly
            );
        }
        let mut cx = OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
        let old = NativeRecordSnapshot::open(&restored, initial.revision, &mut cx).unwrap();
        let before = archive(&restored);
        let mut retry = OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
        assert!(
            commit_record_batch(&old, &batch, &mut retry)
                .unwrap()
                .replayed
        );
        assert_eq!(restored.head("main").unwrap(), Some(final_receipt.revision));
        assert_eq!(archive(&restored), before);
        restored.verify(MaintenanceLimits::default()).unwrap();
    }
}
