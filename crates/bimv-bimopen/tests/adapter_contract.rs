// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Independent raw-record expectations for the portable adapter boundary.
//! These checks do not certify native payloads, complete references or semantics.
use bimv_bimopen::{
    NativeSnapshot, RecordKey,
    adapter::{BimopenAdapter, SnapshotRecordSource, decode_address},
};
use bimv_core::{
    Error, Result,
    adapter::{
        AdapterDescriptor, Cancellation, Clock, IdentityKind, ModelAdapter, NeverCancelled,
        OperationContext, OperationLimits, OperationScope, ReconstructionKind, Record,
        RecordAddress, RecordAddressRef, RecordRef, RecordSink, RecordSource, ReferenceCoverage,
        ValidationOutcome,
        conformance::{CheckResult, Fixture, RecordExpectation, SkipReason, check_source_case},
    },
};
use std::{cell::Cell, collections::BTreeSet, mem::size_of, time::Duration};

const E1: &[u8] = &[1, 0x81, 0xa2, b'i', b'd', 1];
const HIGH: &[u8] = &[
    1, 0x81, 0xa2, b'i', b'd', 0xcf, 255, 255, 255, 255, 255, 255, 255, 255,
];
const V17: &[u8] = &[1, 0x81, 0xa2, b'i', b'd', 17];
const J9: &[u8] = &[1, 0x81, 0xa2, b'i', b'd', 9];
const EXPECTED: &[RecordRef<'static>] = &[
    RecordRef {
        address: RecordAddressRef {
            namespace: &[0],
            key: b"format",
        },
        value: b"bimopen",
    },
    RecordRef {
        address: RecordAddressRef {
            namespace: &[0],
            key: b"header",
        },
        value: &[0x80],
    },
    RecordRef {
        address: RecordAddressRef {
            namespace: &[0],
            key: b"journal_header",
        },
        value: &[0x80],
    },
    RecordRef {
        address: RecordAddressRef {
            namespace: &[0],
            key: b"opaque/\xce\xba",
        },
        value: &[0, 0xc1, 255],
    },
    RecordRef {
        address: RecordAddressRef {
            namespace: &[0],
            key: b"present-empty",
        },
        value: &[],
    },
    RecordRef {
        address: RecordAddressRef {
            namespace: &[0],
            key: b"version",
        },
        value: &[2, 0, 0, 0],
    },
    RecordRef {
        address: RecordAddressRef {
            namespace: &[1],
            key: &[0, 0, 0, 0, 0, 0, 0, 1],
        },
        value: E1,
    },
    RecordRef {
        address: RecordAddressRef {
            namespace: &[2],
            key: &[255; 8],
        },
        value: HIGH,
    },
    RecordRef {
        address: RecordAddressRef {
            namespace: &[3],
            key: &[0, 0, 0, 0, 0, 0, 0, 17],
        },
        value: V17,
    },
    RecordRef {
        address: RecordAddressRef {
            namespace: &[4],
            key: &[],
        },
        value: &[],
    },
    RecordRef {
        address: RecordAddressRef {
            namespace: &[4],
            key: &[0, 255],
        },
        value: &[0, 0xc1, 255],
    },
    RecordRef {
        address: RecordAddressRef {
            namespace: &[5],
            key: &[0, 0, 0, 0, 0, 0, 0, 78],
        },
        value: &[255, 0xc1],
    },
    RecordRef {
        address: RecordAddressRef {
            namespace: &[6],
            key: &[0, 0, 0, 0, 0, 0, 0, 1],
        },
        value: &[],
    },
    RecordRef {
        address: RecordAddressRef {
            namespace: &[6],
            key: &[0, 0, 0, 0, 0, 0, 0, 9],
        },
        value: J9,
    },
];
fn snapshot() -> NativeSnapshot {
    let entries = [
        (RecordKey::Meta("format".into()), b"bimopen".to_vec()),
        (RecordKey::Meta("header".into()), vec![0x80]),
        (RecordKey::Meta("journal_header".into()), vec![0x80]),
        (RecordKey::Meta("opaque/κ".into()), vec![0, 0xc1, 255]),
        (RecordKey::Meta("present-empty".into()), vec![]),
        (RecordKey::Meta("version".into()), vec![2, 0, 0, 0]),
        (RecordKey::Element(1), E1.to_vec()),
        (RecordKey::Type(u64::MAX), HIGH.to_vec()),
        (RecordKey::View(17), V17.to_vec()),
        (RecordKey::Blob(vec![]), vec![]),
        (RecordKey::Blob(vec![0, 255]), vec![0, 0xc1, 255]),
        (RecordKey::Family(78), vec![255, 0xc1]),
        (RecordKey::Journal(1), vec![]),
        (RecordKey::Journal(9), J9.to_vec()),
    ];
    NativeSnapshot {
        records: entries.into_iter().collect(),
    }
}
fn descriptor() -> AdapterDescriptor {
    AdapterDescriptor {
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
    }
}
fn expectations() -> Vec<RecordExpectation<'static>> {
    EXPECTED
        .iter()
        .map(|r| RecordExpectation {
            record: *r,
            identity: if matches!(r.address.namespace, [1] | [2] | [3] | [5]) {
                IdentityKind::LineageScopedReusable
            } else {
                IdentityKind::RepresentationOnly
            },
            reference_coverage: ReferenceCoverage::NotInspected,
            references: &[],
        })
        .collect()
}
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
struct Capture {
    rows: Vec<Record>,
    held: usize,
    scope: OperationScope,
}
impl Capture {
    fn new(cx: &OperationContext<'_>) -> Self {
        Self {
            rows: Vec::new(),
            held: 0,
            scope: cx.scope(),
        }
    }
    fn release(&mut self, cx: &mut OperationContext<'_>) {
        assert!(cx.same_scope(&self.scope));
        cx.release_staging(self.held).unwrap();
        self.held = 0;
    }
}
impl RecordSink for Capture {
    fn record(&mut self, r: RecordRef<'_>, cx: &mut OperationContext<'_>) -> Result<()> {
        if !cx.same_scope(&self.scope) {
            return Err(Error::Invalid("test collector foreign context".into()));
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
        self.rows.push(Record {
            address: RecordAddress {
                namespace: r.address.namespace.to_vec(),
                key: r.address.key.to_vec(),
            },
            value: r.value.to_vec(),
        });
        Ok(())
    }
}
fn owned_expected() -> Vec<Record> {
    EXPECTED
        .iter()
        .map(|r| Record {
            address: RecordAddress {
                namespace: r.address.namespace.to_vec(),
                key: r.address.key.to_vec(),
            },
            value: r.value.to_vec(),
        })
        .collect()
}
fn conformance(
    source: &dyn RecordSource,
    limits: OperationLimits,
) -> Result<bimv_core::adapter::conformance::ConformanceReport> {
    let expected = descriptor();
    let records = expectations();
    let clock = Still;
    let cancel = NeverCancelled;
    let mut cx = OperationContext::new(limits, &clock, &cancel)?;
    let result = check_source_case(
        &BimopenAdapter::default(),
        source,
        &Fixture {
            descriptor: &expected,
            records: &records,
        },
        &mut cx,
    );
    assert_eq!(cx.work().staging_bytes, 0);
    result
}
#[test]
fn literal_namespaces_high_numeric_keys_unknown_resources_and_empty_records_conform() {
    let raw = snapshot();
    let before = raw.clone();
    let source = SnapshotRecordSource::new(&raw);
    let report = conformance(&source, OperationLimits::default()).unwrap();
    assert_eq!(report.records, 14);
    assert_eq!(report.repeated_import, CheckResult::Passed);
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
        report.record_recomposition,
        CheckResult::Skipped(SkipReason::NotExercised)
    );
    assert_eq!(
        report.exact_file_recomposition,
        CheckResult::Skipped(SkipReason::NotSupported)
    );
    assert_eq!(
        report.retained_history,
        CheckResult::Skipped(SkipReason::NotExercised)
    );
    assert_eq!(BimopenAdapter::default().descriptor(), &descriptor());
    let clock = Still;
    let cancel = NeverCancelled;
    let mut cx = OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
    let mut capture = Capture::new(&cx);
    source.visit(&mut capture, &mut cx).unwrap();
    assert_eq!(capture.rows, owned_expected());
    let addresses: BTreeSet<_> = capture.rows.iter().map(|r| &r.address).collect();
    assert_eq!(
        addresses.len(),
        14,
        "equal raw values and equal local numbers in different namespaces stay separate"
    );
    capture.release(&mut cx);
    assert_eq!(cx.work().staging_bytes, 0);
    assert_eq!(raw, before);
}
#[test]
fn exact_point_reads_and_portable_address_decode_preserve_every_original_key() {
    let raw = snapshot();
    let source = SnapshotRecordSource::new(&raw);
    let clock = Still;
    let cancel = NeverCancelled;
    let native_keys = [
        RecordKey::Meta("format".into()),
        RecordKey::Meta("header".into()),
        RecordKey::Meta("journal_header".into()),
        RecordKey::Meta("opaque/κ".into()),
        RecordKey::Meta("present-empty".into()),
        RecordKey::Meta("version".into()),
        RecordKey::Element(1),
        RecordKey::Type(u64::MAX),
        RecordKey::View(17),
        RecordKey::Blob(vec![]),
        RecordKey::Blob(vec![0, 255]),
        RecordKey::Family(78),
        RecordKey::Journal(1),
        RecordKey::Journal(9),
    ];
    for (expected, key) in EXPECTED.iter().zip(native_keys) {
        let mut cx = OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
        assert_eq!(decode_address(expected.address, &mut cx).unwrap(), key);
        let mut capture = Capture::new(&cx);
        assert!(
            source
                .read(expected.address, &mut capture, &mut cx)
                .unwrap()
        );
        assert_eq!(capture.rows.len(), 1);
        assert_eq!(capture.rows[0].as_ref(), *expected);
        capture.release(&mut cx);
        assert_eq!(cx.work().staging_bytes, 0);
    }
    let mut cx = OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
    let mut capture = Capture::new(&cx);
    assert!(
        !source
            .read(
                RecordAddressRef {
                    namespace: &[4],
                    key: b"missing"
                },
                &mut capture,
                &mut cx
            )
            .unwrap()
    );
    assert!(capture.rows.is_empty());
    capture.release(&mut cx);
    assert_eq!(cx.work().staging_bytes, 0);
}
#[test]
fn raw_contract_view_does_not_fabricate_native_or_reference_validation() {
    let mut raw = snapshot();
    raw.records.insert(RecordKey::Element(1), vec![0xc1, 255]);
    assert!(
        raw.validate(bimv_bimopen::AdapterLimits::default())
            .is_err()
    );
    let source = SnapshotRecordSource::new(&raw);
    let clock = Still;
    let cancel = NeverCancelled;
    let mut cx = OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
    let adapter = BimopenAdapter::default();
    assert_eq!(
        adapter.validate_candidate(&source, &mut cx).unwrap(),
        ValidationOutcome::NotValidated
    );
    let mut capture = Capture::new(&cx);
    assert!(
        source
            .read(EXPECTED[6].address, &mut capture, &mut cx)
            .unwrap()
    );
    assert_eq!(capture.rows[0].value, [0xc1, 255]);
    capture.release(&mut cx);
    assert_eq!(cx.work().staging_bytes, 0);
}
#[test]
fn malformed_addresses_are_refused_without_lossy_normalization_or_callbacks() {
    let raw = snapshot();
    let source = SnapshotRecordSource::new(&raw);
    let clock = Still;
    let cancel = NeverCancelled;
    for address in [
        RecordAddressRef {
            namespace: &[],
            key: &[],
        },
        RecordAddressRef {
            namespace: &[1, 2],
            key: &[0; 8],
        },
        RecordAddressRef {
            namespace: &[7],
            key: &[0; 8],
        },
        RecordAddressRef {
            namespace: &[1],
            key: &[0; 7],
        },
        RecordAddressRef {
            namespace: &[0],
            key: &[255],
        },
    ] {
        let mut cx = OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
        let mut capture = Capture::new(&cx);
        assert!(source.read(address, &mut capture, &mut cx).is_err());
        assert!(capture.rows.is_empty());
        capture.release(&mut cx);
        assert_eq!(cx.work().staging_bytes, 0);
    }
}
#[test]
fn shared_exact_and_one_below_limits_bound_the_actual_portable_record_view() {
    let raw = snapshot();
    let source = SnapshotRecordSource::new(&raw);
    let one = conformance(&source, OperationLimits::default())
        .unwrap()
        .work;
    let exact = OperationLimits {
        max_namespace_bytes: 1,
        max_key_bytes: 14,
        max_value_bytes: 14,
        max_records: one.records,
        max_record_bytes: one.record_bytes,
        max_work: one.work,
        max_staging_bytes: one.peak_staging_bytes,
        max_input_bytes: one.input_bytes,
        max_output_bytes: one.output_bytes,
        max_metadata_bytes: one.metadata_bytes,
        max_edges: 0,
        ..Default::default()
    };
    conformance(&source, exact).unwrap();
    for below in [
        OperationLimits {
            max_namespace_bytes: 0,
            ..exact
        },
        OperationLimits {
            max_key_bytes: 13,
            ..exact
        },
        OperationLimits {
            max_value_bytes: 13,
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
            max_work: exact.max_work - 1,
            ..exact
        },
        OperationLimits {
            max_staging_bytes: exact.max_staging_bytes - 1,
            ..exact
        },
    ] {
        assert!(conformance(&source, below).is_err());
    }
    // There is no file/declaration IO in this borrowed, raw-only view.
    assert_eq!(
        (one.input_bytes, one.output_bytes, one.metadata_bytes),
        (0, 0, 0)
    );
    let expected = descriptor();
    let records = expectations();
    let clock = Still;
    let cancel = NeverCancelled;
    let mut cx = OperationContext::new(exact, &clock, &cancel).unwrap();
    check_source_case(
        &BimopenAdapter::default(),
        &source,
        &Fixture {
            descriptor: &expected,
            records: &records,
        },
        &mut cx,
    )
    .unwrap();
    assert!(
        check_source_case(
            &BimopenAdapter::default(),
            &source,
            &Fixture {
                descriptor: &expected,
                records: &records
            },
            &mut cx
        )
        .is_err()
    );
    assert_eq!(cx.work().staging_bytes, 0);
}
struct Cancelling<'a> {
    capture: Capture,
    cancel: &'a Cancel,
}
impl RecordSink for Cancelling<'_> {
    fn record(&mut self, r: RecordRef<'_>, cx: &mut OperationContext<'_>) -> Result<()> {
        self.capture.record(r, cx)?;
        self.cancel.0.set(true);
        Ok(())
    }
}
struct Refuse(usize);
impl RecordSink for Refuse {
    fn record(&mut self, _: RecordRef<'_>, _: &mut OperationContext<'_>) -> Result<()> {
        self.0 += 1;
        Err(Error::Invalid("independent receiver refused".into()))
    }
}
#[test]
fn cancellation_and_receiver_failure_invalidate_provisional_prefix_without_mutating_input() {
    let raw = snapshot();
    let before = raw.clone();
    let source = SnapshotRecordSource::new(&raw);
    let clock = Still;
    let cancel = Cancel(Cell::new(false));
    let mut cx = OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
    let mut out = Cancelling {
        capture: Capture::new(&cx),
        cancel: &cancel,
    };
    assert!(source.visit(&mut out, &mut cx).is_err());
    assert_eq!(out.capture.rows.len(), 1);
    out.capture.release(&mut cx);
    assert_eq!(cx.work().staging_bytes, 0);
    let never = NeverCancelled;
    let mut cx = OperationContext::new(OperationLimits::default(), &clock, &never).unwrap();
    let mut out = Refuse(0);
    assert!(source.visit(&mut out, &mut cx).is_err());
    assert_eq!(out.0, 1);
    assert_eq!(cx.work().staging_bytes, 0);
    assert_eq!(raw, before);
}
static REPLACEMENT_CLOCK: Still = Still;
static REPLACEMENT_CANCEL: NeverCancelled = NeverCancelled;
struct Replace(usize);
impl RecordSink for Replace {
    fn record(&mut self, _: RecordRef<'_>, cx: &mut OperationContext<'_>) -> Result<()> {
        let mut fresh =
            OperationContext::new(cx.limits(), &REPLACEMENT_CLOCK, &REPLACEMENT_CANCEL)?;
        fresh.reserve_staging(513)?;
        *cx = fresh;
        self.0 += 1;
        Ok(())
    }
}
#[test]
fn whole_context_replacement_after_callback_cannot_reset_visit_or_point_read_budget() {
    let raw = snapshot();
    let source = SnapshotRecordSource::new(&raw);
    let clock = Still;
    let cancel = NeverCancelled;
    for point in [false, true] {
        let mut cx = OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
        let scope = cx.scope();
        let mut sink = Replace(0);
        if point {
            assert!(
                source
                    .read(EXPECTED[6].address, &mut sink, &mut cx)
                    .is_err()
            );
        } else {
            assert!(source.visit(&mut sink, &mut cx).is_err());
        }
        assert_eq!(sink.0, 1);
        assert!(!cx.same_scope(&scope));
        assert_eq!(cx.work().staging_bytes, 513);
    }
}

#[cfg(all(feature = "native", not(target_family = "wasm")))]
mod legacy {
    use super::*;
    use bimv_bimopen::{AdapterLimits, adapter::native::LegacyRecordSource};
    use bimv_core::{
        ContentId, ElementId, MaintenanceLimits, ProjectId, RecordReadLimits, Repository,
        TransactionId,
    };
    use serde_json::Value;
    const BACKUP: &[u8] = include_bytes!("fixtures/legacy_projection1/retained.backup");
    const EXPECTED_JSON: &str = include_str!("fixtures/legacy_projection1/corpus.json");
    const CHECKSUMS: &str = include_str!("fixtures/legacy_projection1/checksums.json");
    fn archive(repo: &Repository) -> Vec<u8> {
        let mut bytes = Vec::new();
        repo.write_backup(&mut bytes, MaintenanceLimits::default())
            .unwrap();
        bytes
    }
    fn bytes(value: &Value) -> Vec<u8> {
        value
            .as_array()
            .unwrap()
            .iter()
            .map(|n| u8::try_from(n.as_u64().unwrap()).unwrap())
            .collect()
    }
    #[test]
    fn frozen_projection_one_records_revisions_and_archive_are_read_without_reprojection() {
        let expected: Value = serde_json::from_str(EXPECTED_JSON).unwrap();
        let checksums: Value = serde_json::from_str(CHECKSUMS).unwrap();
        assert_eq!(
            ContentId::hash(BACKUP).to_string(),
            "761e61e3022f58520ac66d57a98b262750b38d9b8026c5dc9e5af13821283bf4"
        );
        assert_eq!(
            ContentId::hash(EXPECTED_JSON.as_bytes()).to_string(),
            "cb53493c967d61237e362c0736740dbc97e39fa7d28d35bd9b02132054aa3702"
        );
        assert_eq!(
            checksums["sha256"]["retained.backup"],
            expected["backup_sha256"]
        );
        let builder = tempfile::Builder::new();
        #[cfg(unix)]
        let mut builder = builder;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(std::fs::Permissions::from_mode(0o700));
        }
        let directory = builder.tempdir().unwrap();
        let input = directory.path().join("historical.backup");
        std::fs::write(&input, BACKUP).unwrap();
        let path = directory.path().join("restored");
        let (repo, _) = Repository::restore_backup(
            &input,
            &path,
            Some(
                expected["backup_snapshot"]
                    .as_str()
                    .unwrap()
                    .parse()
                    .unwrap(),
            ),
            MaintenanceLimits::default(),
        )
        .unwrap();
        std::fs::remove_file(&input).unwrap();
        assert_eq!(archive(&repo), BACKUP);
        let before_db = std::fs::read(path.join("repository.redb")).unwrap();
        let before_witness = std::fs::read(path.join(".bimv-storage/witness.json")).unwrap();
        let before_head = repo.head("main").unwrap();
        let manifest: ElementId = expected["manifest_key"].as_str().unwrap().parse().unwrap();
        let clock = Still;
        let cancel = NeverCancelled;
        for state in ["saved", "recovered"] {
            let revision: ContentId = expected[state]["revision"]
                .as_str()
                .unwrap()
                .parse()
                .unwrap();
            let facts = &expected[format!("{state}_revision")];
            let decoded = repo.bounded_revision_envelope(revision).unwrap();
            assert_eq!(
                decoded.project(),
                expected["project"]
                    .as_str()
                    .unwrap()
                    .parse::<ProjectId>()
                    .unwrap()
            );
            assert_eq!(
                decoded.root().unwrap(),
                facts["root"]
                    .as_str()
                    .unwrap()
                    .parse::<ContentId>()
                    .unwrap()
            );
            assert_eq!(
                decoded.request(),
                facts["request"]
                    .as_str()
                    .unwrap()
                    .parse::<ContentId>()
                    .unwrap()
            );
            assert_eq!(
                decoded.transaction(),
                facts["transaction"]
                    .as_str()
                    .unwrap()
                    .parse::<TransactionId>()
                    .unwrap()
            );
            assert_eq!(decoded.message(), facts["message"].as_str().unwrap());
            let mut expected_rows = Vec::new();
            let mut old_ids = BTreeSet::new();
            old_ids.insert(manifest);
            for row in expected[state]["records"].as_array().unwrap() {
                let id: ElementId = row["projected_key"].as_str().unwrap().parse().unwrap();
                old_ids.insert(id);
                let envelope = repo.value_bounded(revision, id, 4096).unwrap().unwrap();
                assert_eq!(
                    Repository::blob_id(&envelope).to_string(),
                    row["core_blob"].as_str().unwrap()
                );
                assert_eq!(&envelope[..5], b"gbbr\x01");
                let n = u32::from_be_bytes(envelope[5..9].try_into().unwrap()) as usize;
                let key = bytes(&row["native_key_bytes"]);
                assert_eq!(&envelope[9..9 + n], key);
                expected_rows.push(Record {
                    address: RecordAddress {
                        namespace: vec![key[0]],
                        key: key[1..].to_vec(),
                    },
                    value: envelope[9 + n..].to_vec(),
                });
            }
            expected_rows.sort_by(|a, b| a.address.cmp(&b.address));
            let manifest_value = repo
                .value_bounded(revision, manifest, 256)
                .unwrap()
                .unwrap();
            assert_eq!(
                Repository::blob_id(&manifest_value).to_string(),
                expected["manifest_blob"].as_str().unwrap()
            );
            assert!(
                repo.value_bounded(revision, bimv_core::adapter::codec::manifest_id(), 256)
                    .unwrap()
                    .is_none()
            );
            let mut actual_ids = BTreeSet::new();
            repo.visit_records(
                revision,
                RecordReadLimits {
                    max_records: old_ids.len(),
                    max_value_bytes: 4096,
                    max_total_bytes: 64 * 1024,
                },
                |id, _| {
                    actual_ids.insert(id);
                    Ok(())
                },
            )
            .unwrap();
            assert_eq!(
                actual_ids, old_ids,
                "only original model rows and original manifest exist"
            );
            let mut opening =
                OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
            let source =
                LegacyRecordSource::open(&repo, revision, AdapterLimits::default(), &mut opening)
                    .unwrap();
            assert_eq!(source.revision(), revision);
            let mut visiting =
                OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
            let mut out = Capture::new(&visiting);
            source.visit(&mut out, &mut visiting).unwrap();
            out.rows.sort_by(|a, b| a.address.cmp(&b.address));
            assert_eq!(out.rows, expected_rows);
            out.release(&mut visiting);
            assert_eq!(visiting.work().staging_bytes, 0);
            for row in &expected_rows {
                let mut cx =
                    OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
                let mut out = Capture::new(&cx);
                assert!(
                    source
                        .read(row.address.as_ref(), &mut out, &mut cx)
                        .unwrap()
                );
                assert_eq!(out.rows.as_slice(), std::slice::from_ref(row));
                out.release(&mut cx);
            }
        }
        assert_eq!(repo.head("main").unwrap(), before_head);
        assert_eq!(archive(&repo), BACKUP);
        assert_eq!(
            std::fs::read(path.join("repository.redb")).unwrap(),
            before_db
        );
        assert_eq!(
            std::fs::read(path.join(".bimv-storage/witness.json")).unwrap(),
            before_witness
        );
    }

    struct Frozen {
        repo: Repository,
        path: std::path::PathBuf,
        expected: Value,
        _directory: tempfile::TempDir,
    }
    impl Frozen {
        fn new() -> Self {
            let expected: Value = serde_json::from_str(EXPECTED_JSON).unwrap();
            let builder = tempfile::Builder::new();
            #[cfg(unix)]
            let mut builder = builder;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                builder.permissions(std::fs::Permissions::from_mode(0o700));
            }
            let directory = builder.tempdir().unwrap();
            let input = directory.path().join("history.backup");
            std::fs::write(&input, BACKUP).unwrap();
            let path = directory.path().join("repo");
            let (repo, _) =
                Repository::restore_backup(&input, &path, None, MaintenanceLimits::default())
                    .unwrap();
            std::fs::remove_file(input).unwrap();
            Self {
                repo,
                path,
                expected,
                _directory: directory,
            }
        }
        fn revision(&self, state: &str) -> ContentId {
            self.expected[state]["revision"]
                .as_str()
                .unwrap()
                .parse()
                .unwrap()
        }
        fn rows(&self, state: &str) -> Vec<Record> {
            self.expected[state]["records"]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| {
                    let id: ElementId = row["projected_key"].as_str().unwrap().parse().unwrap();
                    let envelope = self
                        .repo
                        .value_bounded(self.revision(state), id, 4096)
                        .unwrap()
                        .unwrap();
                    assert_eq!(
                        Repository::blob_id(&envelope).to_string(),
                        row["core_blob"].as_str().unwrap()
                    );
                    let key = bytes(&row["native_key_bytes"]);
                    assert_eq!(&envelope[..5], b"gbbr\x01");
                    assert_eq!(
                        u32::from_be_bytes(envelope[5..9].try_into().unwrap()) as usize,
                        key.len()
                    );
                    assert_eq!(&envelope[9..9 + key.len()], key);
                    Record {
                        address: RecordAddress {
                            namespace: vec![key[0]],
                            key: key[1..].to_vec(),
                        },
                        value: envelope[9 + key.len()..].to_vec(),
                    }
                })
                .collect()
        }
    }
    #[derive(Debug, PartialEq, Eq)]
    struct State {
        backup: Vec<u8>,
        database: Vec<u8>,
        witness: Vec<u8>,
        head: Option<ContentId>,
    }
    fn state(f: &Frozen) -> State {
        State {
            backup: archive(&f.repo),
            database: std::fs::read(f.path.join("repository.redb")).unwrap(),
            witness: std::fs::read(f.path.join(".bimv-storage/witness.json")).unwrap(),
            head: f.repo.head("main").unwrap(),
        }
    }
    struct Count(usize);
    impl RecordSink for Count {
        fn record(&mut self, _: RecordRef<'_>, cx: &mut OperationContext<'_>) -> Result<()> {
            cx.check()?;
            self.0 += 1;
            Ok(())
        }
    }
    #[test]
    fn legacy_native_and_shared_operation_limits_are_exact_read_only_boundaries() {
        let f = Frozen::new();
        let clock = Still;
        let cancel = NeverCancelled;
        for selected in ["saved", "recovered"] {
            let revision = f.revision(selected);
            let rows = f.rows(selected);
            let key = rows.iter().map(|r| r.address.key.len()).max().unwrap();
            let value = rows.iter().map(|r| r.value.len()).max().unwrap();
            let raw_bytes: usize = rows
                .iter()
                .map(|r| r.address.key.len() + r.value.len())
                .sum();
            let native = AdapterLimits {
                max_records: rows.len(),
                max_key_bytes: key,
                max_record_bytes: value,
                max_total_bytes: raw_bytes,
                ..Default::default()
            };
            let mut measured =
                OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
            let source =
                LegacyRecordSource::open(&f.repo, revision, native, &mut measured).unwrap();
            assert_eq!(source.revision(), revision);
            let work = measured.work();
            assert_eq!(work.records, rows.len());
            assert_eq!(
                work.record_bytes,
                raw_bytes + rows.len(),
                "generic accounting includes each one-byte namespace"
            );
            assert_eq!(work.staging_bytes, 0);
            let exact = OperationLimits {
                max_namespace_bytes: 1,
                max_key_bytes: key,
                max_value_bytes: value,
                max_records: work.records,
                max_record_bytes: work.record_bytes,
                max_input_bytes: work.input_bytes,
                max_work: work.work,
                max_staging_bytes: work.peak_staging_bytes,
                ..Default::default()
            };
            let before = state(&f);
            let mut admitted = OperationContext::new(exact, &clock, &cancel).unwrap();
            assert!(LegacyRecordSource::open(&f.repo, revision, native, &mut admitted).is_ok());
            assert_eq!(state(&f), before);
            for below in [
                AdapterLimits {
                    max_records: native.max_records - 1,
                    ..native
                },
                AdapterLimits {
                    max_key_bytes: key - 1,
                    ..native
                },
                AdapterLimits {
                    max_record_bytes: value - 1,
                    ..native
                },
                AdapterLimits {
                    max_total_bytes: raw_bytes - 1,
                    ..native
                },
            ] {
                let mut cx =
                    OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
                assert!(LegacyRecordSource::open(&f.repo, revision, below, &mut cx).is_err());
                assert_eq!(cx.work().staging_bytes, 0);
                assert_eq!(state(&f), before);
            }
            for below in [
                OperationLimits {
                    max_namespace_bytes: 0,
                    ..exact
                },
                OperationLimits {
                    max_key_bytes: key - 1,
                    ..exact
                },
                OperationLimits {
                    max_value_bytes: value - 1,
                    ..exact
                },
                OperationLimits {
                    max_records: work.records - 1,
                    ..exact
                },
                OperationLimits {
                    max_record_bytes: work.record_bytes - 1,
                    ..exact
                },
                OperationLimits {
                    max_input_bytes: work.input_bytes - 1,
                    ..exact
                },
                OperationLimits {
                    max_work: work.work - 1,
                    ..exact
                },
                OperationLimits {
                    max_staging_bytes: work.peak_staging_bytes - 1,
                    ..exact
                },
            ] {
                let mut cx = OperationContext::new(below, &clock, &cancel).unwrap();
                assert!(LegacyRecordSource::open(&f.repo, revision, native, &mut cx).is_err());
                assert_eq!(cx.work().staging_bytes, 0);
                assert_eq!(state(&f), before);
            }
        }
    }
    #[test]
    fn legacy_point_absence_is_distinct_from_present_record_with_zero_allowance() {
        let f = Frozen::new();
        let clock = Still;
        let cancel = NeverCancelled;
        let revision = f.revision("recovered");
        let mut opening =
            OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
        let source =
            LegacyRecordSource::open(&f.repo, revision, AdapterLimits::default(), &mut opening)
                .unwrap();
        let rows = f.rows("recovered");
        let present = rows.iter().max_by_key(|r| r.value.len()).unwrap();
        let missing = RecordAddressRef {
            namespace: &[4],
            key: b"not-present",
        };
        let before = state(&f);
        for zero in [
            OperationLimits {
                max_records: 0,
                ..Default::default()
            },
            OperationLimits {
                max_value_bytes: 0,
                ..Default::default()
            },
        ] {
            let mut cx = OperationContext::new(zero, &clock, &cancel).unwrap();
            let mut count = Count(0);
            assert!(!source.read(missing, &mut count, &mut cx).unwrap());
            assert_eq!(count.0, 0);
            assert_eq!(cx.work().staging_bytes, 0);
            let mut cx = OperationContext::new(zero, &clock, &cancel).unwrap();
            assert!(matches!(
                source.read(present.address.as_ref(), &mut count, &mut cx),
                Err(Error::Limit(_))
            ));
            assert_eq!(count.0, 0);
            assert_eq!(cx.work().staging_bytes, 0);
            assert_eq!(state(&f), before);
        }
        // This budget is deliberately sufficient for actual tiny fixture rows.
        // The reader reserves its currently admitted maximum before fetching;
        // one below an observed peak could simply shrink that admission.
        let enough = OperationLimits {
            max_value_bytes: present.value.len(),
            max_staging_bytes: 64 * 1024,
            ..Default::default()
        };
        let mut cx = OperationContext::new(enough, &clock, &cancel).unwrap();
        let mut out = Capture::new(&cx);
        assert!(
            source
                .read(present.address.as_ref(), &mut out, &mut cx)
                .unwrap()
        );
        assert_eq!(out.rows.as_slice(), std::slice::from_ref(present));
        out.release(&mut cx);
        for impossible in [
            OperationLimits {
                max_value_bytes: present.value.len() - 1,
                ..enough
            },
            OperationLimits {
                max_staging_bytes: 0,
                ..enough
            },
        ] {
            let mut cx = OperationContext::new(impossible, &clock, &cancel).unwrap();
            let mut count = Count(0);
            assert!(
                source
                    .read(present.address.as_ref(), &mut count, &mut cx)
                    .is_err()
            );
            assert_eq!(count.0, 0);
            assert_eq!(cx.work().staging_bytes, 0);
            assert_eq!(state(&f), before);
        }
        let mut cx = OperationContext::new(
            OperationLimits {
                max_records: 0,
                ..Default::default()
            },
            &clock,
            &cancel,
        )
        .unwrap();
        let mut count = Count(0);
        assert!(source.visit(&mut count, &mut cx).is_err());
        assert_eq!(count.0, 0);
        assert_eq!(cx.work().staging_bytes, 0);
        assert_eq!(state(&f), before);
    }
    struct MimicReplace {
        calls: usize,
        foreign_staging: usize,
    }
    impl RecordSink for MimicReplace {
        fn record(&mut self, _: RecordRef<'_>, cx: &mut OperationContext<'_>) -> Result<()> {
            let old = cx.work();
            let mut fresh =
                OperationContext::new(cx.limits(), &REPLACEMENT_CLOCK, &REPLACEMENT_CANCEL)?;
            fresh.charge_input(old.input_bytes)?;
            fresh.charge_output(old.output_bytes)?;
            fresh.charge_metadata(old.metadata_bytes)?;
            if old.records != 0 {
                fresh.charge_record(old.namespace_bytes, old.key_bytes, old.value_bytes)?;
                for _ in 1..old.records {
                    fresh.charge_record(0, 0, 0)?;
                }
            }
            fresh.charge_edges(old.edges)?;
            fresh.charge_work(old.work)?;
            fresh.reserve_staging(old.peak_staging_bytes + 513)?;
            fresh.release_staging(old.peak_staging_bytes - old.staging_bytes)?;
            self.foreign_staging = old.staging_bytes + 513;
            self.calls += 1;
            *cx = fresh;
            Ok(())
        }
    }
    #[test]
    fn legacy_reader_cancellation_and_context_replacement_refuse_without_storage_mutation() {
        let f = Frozen::new();
        let clock = Still;
        let never = NeverCancelled;
        let revision = f.revision("recovered");
        let expected_rows = f.rows("recovered");
        let mut opening =
            OperationContext::new(OperationLimits::default(), &clock, &never).unwrap();
        let source =
            LegacyRecordSource::open(&f.repo, revision, AdapterLimits::default(), &mut opening)
                .unwrap();
        let before = state(&f);
        for point in [false, true] {
            let cancel = Cancel(Cell::new(false));
            let mut cx =
                OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
            let mut sink = Cancelling {
                capture: Capture::new(&cx),
                cancel: &cancel,
            };
            if point {
                assert!(
                    source
                        .read(expected_rows[0].address.as_ref(), &mut sink, &mut cx)
                        .is_err()
                );
            } else {
                assert!(source.visit(&mut sink, &mut cx).is_err());
            }
            assert_eq!(sink.capture.rows.len(), 1);
            assert!(expected_rows.contains(&sink.capture.rows[0]));
            sink.capture.release(&mut cx);
            assert_eq!(cx.work().staging_bytes, 0);
            assert_eq!(state(&f), before);
            let mut cx = OperationContext::new(OperationLimits::default(), &clock, &never).unwrap();
            let old_scope = cx.scope();
            let mut sink = MimicReplace {
                calls: 0,
                foreign_staging: 0,
            };
            if point {
                assert!(
                    source
                        .read(expected_rows[0].address.as_ref(), &mut sink, &mut cx)
                        .is_err()
                );
            } else {
                assert!(source.visit(&mut sink, &mut cx).is_err());
            }
            assert_eq!(sink.calls, 1);
            assert!(!cx.same_scope(&old_scope));
            assert_eq!(
                cx.work().staging_bytes,
                sink.foreign_staging,
                "cleanup cannot debit the foreign scope, whose matching reservation prevents incidental underflow"
            );
            assert_eq!(state(&f), before);
        }
    }
    #[test]
    fn legacy_reader_full_format_drift_refuses_until_explicit_fresh_open() {
        let f = Frozen::new();
        let clock = Still;
        let cancel = NeverCancelled;
        let revision = f.revision("saved");
        let rows = f.rows("saved");
        let mut opening =
            OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
        let old =
            LegacyRecordSource::open(&f.repo, revision, AdapterLimits::default(), &mut opening)
                .unwrap();
        f.repo
            .upgrade_merge_dag(MaintenanceLimits::default())
            .unwrap();
        let before = state(&f);
        for point in [false, true] {
            let mut cx =
                OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
            let mut count = Count(0);
            if point {
                assert!(
                    old.read(rows[0].address.as_ref(), &mut count, &mut cx)
                        .is_err()
                );
            } else {
                assert!(old.visit(&mut count, &mut cx).is_err());
            }
            assert_eq!(count.0, 0);
            assert_eq!(cx.work().staging_bytes, 0);
            assert_eq!(state(&f), before);
        }
        let mut opening =
            OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
        let fresh =
            LegacyRecordSource::open(&f.repo, revision, AdapterLimits::default(), &mut opening)
                .unwrap();
        let mut cx = OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
        let mut out = Capture::new(&cx);
        fresh.visit(&mut out, &mut cx).unwrap();
        out.rows.sort_by(|a, b| a.address.cmp(&b.address));
        let mut rows = rows;
        rows.sort_by(|a, b| a.address.cmp(&b.address));
        assert_eq!(out.rows, rows);
        out.release(&mut cx);
        assert_eq!(fresh.revision(), revision);
        assert_eq!(state(&f), before);
        assert_eq!(
            f.repo
                .bounded_revision_envelope(revision)
                .unwrap()
                .root()
                .unwrap()
                .to_string(),
            f.expected["saved_revision"]["root"].as_str().unwrap()
        );
    }

    #[test]
    fn raw_bimopen_records_advance_through_the_generic_session_without_rewriting_legacy_history() {
        use bimv_core::adapter::{
            AdapterDeclaration, RecordBatch, RecordChange, codec,
            native::{ImportModel, RecordEditSession, import_new_model},
            session::SessionPendingLimits,
        };
        let frozen = Frozen::new();
        let legacy_head = frozen.repo.head("main").unwrap();
        let legacy_revision = frozen.revision("saved");
        let legacy_rows = frozen
            .repo
            .records(legacy_revision, RecordReadLimits::default())
            .unwrap();
        let raw = snapshot();
        let original = raw.clone();
        let clock = Still;
        let cancel = NeverCancelled;
        let declaration = AdapterDeclaration {
            project: frozen.repo.project(),
            lineage: b"explicit-contract-proof".to_vec(),
            descriptor: BimopenAdapter::new().descriptor().clone(),
        };
        // This is an explicit new test branch/root, never an implicit legacy
        // migration, changed default writer or GUID/schema fabrication.
        frozen.repo.create_branch("contract-proof", None).unwrap();
        let mut cx = OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
        let imported = import_new_model(
            &frozen.repo,
            &ImportModel {
                branch: "contract-proof",
                transaction: TransactionId::from_bytes([161; 16]),
                declaration: &declaration,
                message: "Explicit raw contract proof",
            },
            &SnapshotRecordSource::new(&raw),
            &mut cx,
        )
        .unwrap();
        let mut cx = OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
        let mut session = RecordEditSession::open(
            &frozen.repo,
            "contract-proof".into(),
            imported.revision,
            SessionPendingLimits::default(),
            &mut cx,
        )
        .unwrap();
        let mut expected = owned_expected();
        let mut first = None;
        for (ordinal, row_index) in [4usize, 3].into_iter().enumerate() {
            let row = EXPECTED[row_index];
            let mut cx =
                OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
            let envelope = codec::encode_record(row, &mut cx).unwrap();
            let input = RecordBatch {
                project: frozen.repo.project(),
                branch: "contract-proof".into(),
                base: session.revision(),
                declaration: session.declaration_id(),
                transaction: TransactionId::from_bytes([162 + ordinal as u8; 16]),
                message: "Raw record advancement".into(),
                changes: vec![RecordChange {
                    address: RecordAddress {
                        namespace: row.address.namespace.to_vec(),
                        key: row.address.key.to_vec(),
                    },
                    expected_blob: Some(Repository::blob_id(&envelope)),
                    value: Some(vec![255, ordinal as u8, 0]),
                }],
            };
            let mut cx =
                OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
            let prepared = session.prepare(&input, &mut cx).unwrap();
            assert_eq!(cx.work().staging_bytes, 0);
            let saved = session.commit(&prepared).unwrap();
            assert!(!saved.receipt.replayed);
            assert!(!saved.semantically_validated);
            expected[row_index].value = vec![255, ordinal as u8, 0];
            if ordinal == 0 {
                first = Some(prepared);
            }
        }
        let before_retry = archive(&frozen.repo);
        let current = session.revision();
        let retry = session.commit(first.as_ref().unwrap()).unwrap();
        assert!(retry.receipt.replayed);
        assert_eq!(session.revision(), current);
        assert_eq!(archive(&frozen.repo), before_retry);
        let mut cx = OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
        let mut capture = Capture::new(&cx);
        session.snapshot().visit(&mut capture, &mut cx).unwrap();
        capture.rows.sort_by(|a, b| a.address.cmp(&b.address));
        expected.sort_by(|a, b| a.address.cmp(&b.address));
        assert_eq!(capture.rows, expected);
        capture.release(&mut cx);
        assert_eq!(frozen.repo.head("main").unwrap(), legacy_head);
        assert_eq!(
            frozen
                .repo
                .records(legacy_revision, RecordReadLimits::default())
                .unwrap(),
            legacy_rows
        );
        assert_eq!(raw, original);
        assert_eq!(session.declaration(), &declaration);
    }
}
