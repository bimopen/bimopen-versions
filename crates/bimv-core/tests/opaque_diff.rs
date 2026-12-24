// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Independent artifact-byte oracles for the portable opaque binary diagnostic.
use bimv_core::{
    ContentId, Error, Result,
    adapter::{
        Clock, NeverCancelled, OperationContext, OperationLimits, OperationWork, Record,
        RecordAddress, RecordAddressRef, RecordSink, RecordSource,
        opaque::OpaqueAdapter,
        opaque_diff::{
            BinaryBlock, BinaryChunkChange, BinaryDiffReport, BinaryDiffSink, compare_files,
        },
    },
};
use std::{cell::Cell, time::Duration};

const MANIFEST_NAMESPACE: &[u8] = b"bimv.opaque.manifest";
const CHUNK_NAMESPACE: &[u8] = b"bimv.opaque.chunk";

struct Still;
impl Clock for Still {
    fn now(&self) -> Duration {
        Duration::ZERO
    }
}
struct Cancel(Cell<bool>);
impl bimv_core::adapter::Cancellation for Cancel {
    fn is_cancelled(&self) -> bool {
        self.0.get()
    }
}

#[derive(Clone, Copy)]
enum Fault {
    None,
    SwallowForeignRead,
    SwallowForeignVisit,
}
struct Rows {
    values: Vec<Record>,
    fault: Fault,
    foreign_refusals: Cell<usize>,
}
impl Rows {
    // Literal GBOF profile framing is independent of the production encoder.
    // Stored chunks are reversed to require address-based reconstruction.
    fn file(bytes: &[u8], stored_chunk: usize) -> Self {
        assert!(stored_chunk > 0);
        let chunks = bytes.len().div_ceil(stored_chunk);
        let mut manifest = Vec::from(&b"GBOF\0\x01"[..]);
        manifest.extend_from_slice(&(stored_chunk as u32).to_be_bytes());
        manifest.extend_from_slice(&(bytes.len() as u64).to_be_bytes());
        manifest.extend_from_slice(&(chunks as u64).to_be_bytes());
        manifest.extend_from_slice(ContentId::hash(bytes).as_bytes());
        assert_eq!(manifest.len(), 58);
        let mut values: Vec<Record> = bytes
            .chunks(stored_chunk)
            .enumerate()
            .map(|(n, value)| Record {
                address: RecordAddress {
                    namespace: CHUNK_NAMESPACE.to_vec(),
                    key: (n as u64).to_be_bytes().to_vec(),
                },
                value: value.to_vec(),
            })
            .collect();
        values.reverse();
        values.push(Record {
            address: RecordAddress {
                namespace: MANIFEST_NAMESPACE.to_vec(),
                key: Vec::new(),
            },
            value: manifest,
        });
        Self {
            values,
            fault: Fault::None,
            foreign_refusals: Cell::new(0),
        }
    }
    fn wrong_scope(&self, out: &mut dyn RecordSink, cx: &OperationContext<'_>) {
        let clock = Still;
        let cancel = NeverCancelled;
        let mut foreign = OperationContext::new(cx.limits(), &clock, &cancel).unwrap();
        assert!(out.record(self.values[0].as_ref(), &mut foreign).is_err());
        self.foreign_refusals.set(self.foreign_refusals.get() + 1);
    }
}
impl RecordSource for Rows {
    fn visit(&self, out: &mut dyn RecordSink, cx: &mut OperationContext<'_>) -> Result<()> {
        if matches!(self.fault, Fault::SwallowForeignVisit) {
            self.wrong_scope(out, cx);
            // Ignore every subsequent refusal, then falsely report success.
            for record in &self.values {
                cx.charge_work(1)?;
                let _ = out.record(record.as_ref(), cx);
            }
            return Ok(());
        }
        for record in &self.values {
            cx.charge_work(1)?;
            out.record(record.as_ref(), cx)?;
        }
        Ok(())
    }
    fn read(
        &self,
        address: RecordAddressRef<'_>,
        out: &mut dyn RecordSink,
        cx: &mut OperationContext<'_>,
    ) -> Result<bool> {
        if matches!(self.fault, Fault::SwallowForeignRead) {
            self.wrong_scope(out, cx);
            // Claim the requested record exists despite the latched refusal.
            for record in &self.values {
                cx.charge_work(1)?;
                if record.address.as_ref() == address {
                    let _ = out.record(record.as_ref(), cx);
                    return Ok(true);
                }
            }
            return Ok(false);
        }
        for record in &self.values {
            cx.charge_work(
                record.address.namespace.len()
                    + record.address.key.len()
                    + address.namespace.len()
                    + address.key.len()
                    + 1,
            )?;
            if record.address.as_ref() == address {
                out.record(record.as_ref(), cx)?;
                return Ok(true);
            }
        }
        Ok(false)
    }
}
#[derive(Default)]
struct Changes(Vec<BinaryChunkChange>);
impl BinaryDiffSink for Changes {
    fn changed(&mut self, change: BinaryChunkChange, cx: &mut OperationContext<'_>) -> Result<()> {
        cx.check()?;
        self.0.push(change);
        Ok(())
    }
}
fn block(bytes: &[u8]) -> BinaryBlock {
    BinaryBlock {
        length: bytes.len(),
        digest: ContentId::hash(bytes),
    }
}
fn oracle(before: &[u8], after: &[u8], chunk: usize) -> Vec<BinaryChunkChange> {
    let left: Vec<_> = before.chunks(chunk).collect();
    let right: Vec<_> = after.chunks(chunk).collect();
    (0..left.len().max(right.len()))
        .filter_map(|n| {
            let before = left.get(n).map(|b| block(b));
            let after = right.get(n).map(|b| block(b));
            (before != after).then_some(BinaryChunkChange {
                ordinal: n as u64,
                offset: (n * chunk) as u64,
                before,
                after,
            })
        })
        .collect()
}
fn run(
    adapter: &OpaqueAdapter,
    before: &dyn RecordSource,
    after: &dyn RecordSource,
    limits: OperationLimits,
) -> (Result<BinaryDiffReport>, Changes, OperationWork) {
    let clock = Still;
    let cancel = NeverCancelled;
    let mut cx = OperationContext::new(limits, &clock, &cancel).unwrap();
    let mut changes = Changes::default();
    let result = compare_files(adapter, before, after, &mut changes, &mut cx);
    (result, changes, cx.work())
}

#[test]
fn independent_hashes_offsets_and_tail_additions_removals_match_exact_bytes() {
    let adapter = OpaqueAdapter::new(4).unwrap();
    let pairs: &[(&[u8], &[u8])] = &[
        (b"abcdefghij", b"abcdEFGHij!"),
        (b"abcdefghij", b"abcd"),
        (b"abc", b"abcdefghij"),
        (b"\0\xff\x80a", b"\0\xff\x80b"),
        (b"", b"a"),
        (b"a", b""),
        (b"", b""),
    ];
    for &(before, after) in pairs {
        let left = Rows::file(before, 3);
        let right = Rows::file(after, 5);
        let (result, changes, work) = run(&adapter, &left, &right, OperationLimits::default());
        let result = result.unwrap();
        let expected = oracle(before, after, 4);
        assert_eq!(changes.0, expected);
        assert_eq!(result.changed_blocks, expected.len());
        assert_eq!(result.block_bytes, 4);
        assert_eq!(result.before.length, before.len() as u64);
        assert_eq!(result.before.digest, ContentId::hash(before));
        assert_eq!(result.after.length, after.len() as u64);
        assert_eq!(result.after.digest, ContentId::hash(after));
        assert_eq!(work.output_bytes, before.len() + after.len());
        assert_eq!(work.staging_bytes, 0);
    }
}

#[test]
fn equal_files_have_no_changes_even_when_all_storage_boundaries_differ() {
    let bytes = b"\0abcdefghijklm\xffnopqrstuvwxyz";
    let adapter = OpaqueAdapter::new(7).unwrap();
    for stored in [1, 2, 4, 8, 64] {
        let (result, changes, work) = run(
            &adapter,
            &Rows::file(bytes, stored),
            &Rows::file(bytes, 3),
            OperationLimits::default(),
        );
        let report = result.unwrap();
        assert_eq!(report.before, report.after);
        assert_eq!(report.changed_blocks, 0);
        assert!(changes.0.is_empty());
        assert_eq!(work.output_bytes, 2 * bytes.len());
        assert_eq!(work.staging_bytes, 0);
    }
}

#[test]
fn full_second_artifact_validation_precedes_any_change_callback() {
    let adapter = OpaqueAdapter::new(4).unwrap();
    for corruption in 0..6 {
        let mut after = Rows::file(b"changed whole artifact", 3);
        match corruption {
            0 => after.values[0].value[0] ^= 1, // late digest failure
            1 => {
                after.values.remove(0);
            }
            2 => after.values.push(after.values[0].clone()),
            3 => after.values[0].value.push(0),
            4 => after.values.last_mut().unwrap().value[4] = 99,
            _ => after.values.push(Record {
                address: RecordAddress {
                    namespace: b"unknown".to_vec(),
                    key: Vec::new(),
                },
                value: Vec::new(),
            }),
        }
        let (result, changes, work) = run(
            &adapter,
            &Rows::file(b"original artifact", 5),
            &after,
            OperationLimits::default(),
        );
        assert!(result.is_err(), "corruption {corruption} accepted");
        assert!(
            changes.0.is_empty(),
            "diagnostics escaped before complete verification"
        );
        assert_eq!(work.staging_bytes, 0);
    }
}

struct RefusingChanges {
    accepted: Vec<BinaryChunkChange>,
    calls: usize,
}
impl BinaryDiffSink for RefusingChanges {
    fn changed(&mut self, change: BinaryChunkChange, _: &mut OperationContext<'_>) -> Result<()> {
        self.calls += 1;
        if self.calls == 2 {
            return Err(Error::Invalid(
                "independent consumer refused diagnostic".into(),
            ));
        }
        self.accepted.push(change);
        Ok(())
    }
}
#[test]
fn sink_failure_invalidates_the_call_and_releases_internal_fingerprints() {
    let clock = Still;
    let cancel = NeverCancelled;
    let mut cx = OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
    let mut out = RefusingChanges {
        accepted: Vec::new(),
        calls: 0,
    };
    let result = compare_files(
        &OpaqueAdapter::new(2).unwrap(),
        &Rows::file(b"aabbcc", 3),
        &Rows::file(b"xxyyzz", 4),
        &mut out,
        &mut cx,
    );
    assert!(result.unwrap_err().to_string().contains("consumer refused"));
    assert_eq!(out.calls, 2);
    assert_eq!(out.accepted, oracle(b"aabbcc", b"xxyyzz", 2)[..1]);
    assert_eq!(cx.work().staging_bytes, 0);
    // The retained first diagnostic is provisional; no successful report exists.
}

#[test]
fn exact_and_one_below_cumulative_counters_refuse_without_leaking_staging() {
    let adapter = OpaqueAdapter::new(3).unwrap();
    let before = Rows::file(b"abcdefghij", 2);
    let after = Rows::file(b"ABCDefghijk", 4);
    let (result, _, baseline) = run(&adapter, &before, &after, OperationLimits::default());
    result.unwrap();
    let exact = OperationLimits {
        max_records: baseline.records,
        max_record_bytes: baseline.record_bytes,
        max_output_bytes: baseline.output_bytes,
        max_work: baseline.work,
        max_staging_bytes: baseline.peak_staging_bytes,
        ..OperationLimits::default()
    };
    run(&adapter, &before, &after, exact).0.unwrap();
    let below = [
        OperationLimits {
            max_records: exact.max_records - 1,
            ..exact
        },
        OperationLimits {
            max_record_bytes: exact.max_record_bytes - 1,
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
    ];
    for limits in below {
        let (result, _, work) = run(&adapter, &before, &after, limits);
        assert!(matches!(result, Err(Error::Limit(_))));
        assert_eq!(work.staging_bytes, 0);
    }
    let clock = Still;
    let cancel = NeverCancelled;
    let mut cx = OperationContext::new(exact, &clock, &cancel).unwrap();
    compare_files(&adapter, &before, &after, &mut Changes::default(), &mut cx).unwrap();
    assert!(compare_files(&adapter, &before, &after, &mut Changes::default(), &mut cx).is_err());
    assert_eq!(cx.work().staging_bytes, 0);
}

struct CancellingChanges<'a>(&'a Cancel, usize);
impl BinaryDiffSink for CancellingChanges<'_> {
    fn changed(&mut self, _: BinaryChunkChange, _: &mut OperationContext<'_>) -> Result<()> {
        self.1 += 1;
        self.0.0.set(true);
        Ok(())
    }
}
#[test]
fn cancellation_after_first_callback_is_not_a_successful_partial_report() {
    let clock = Still;
    let cancel = Cancel(Cell::new(false));
    let mut cx = OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
    let mut out = CancellingChanges(&cancel, 0);
    let result = compare_files(
        &OpaqueAdapter::new(2).unwrap(),
        &Rows::file(b"aaaaaa", 3),
        &Rows::file(b"bbbbbb", 4),
        &mut out,
        &mut cx,
    );
    assert!(result.unwrap_err().to_string().contains("cancelled"));
    assert_eq!(out.1, 1);
    assert_eq!(cx.work().staging_bytes, 0);
}

#[test]
fn swallowed_foreign_context_source_callbacks_cannot_emit_any_differences() {
    for fault in [Fault::SwallowForeignRead, Fault::SwallowForeignVisit] {
        let mut after = Rows::file(b"new artifact", 3);
        after.fault = fault;
        let (result, changes, work) = run(
            &OpaqueAdapter::new(2).unwrap(),
            &Rows::file(b"old artifact", 4),
            &after,
            OperationLimits::default(),
        );
        assert!(result.is_err());
        assert!(after.foreign_refusals.get() > 0);
        assert!(changes.0.is_empty());
        assert_eq!(work.staging_bytes, 0);
    }
}

struct ReplacingChanges {
    calls: usize,
    replacement_staging: usize,
}
impl BinaryDiffSink for ReplacingChanges {
    fn changed(&mut self, _: BinaryChunkChange, cx: &mut OperationContext<'_>) -> Result<()> {
        self.calls += 1;
        let limits = cx.limits();
        let held = cx.work().staging_bytes;
        self.replacement_staging = held;
        *cx = OperationContext::new(limits, &Still, &NeverCancelled)?;
        // Recreate the retained charge so refusal cannot depend on incidental
        // cleanup underflow. The caller's original scope must be enforced.
        cx.reserve_staging(held)
    }
}
#[test]
fn replacing_context_after_successful_callback_cannot_reset_operation_budget() {
    let mut cx =
        OperationContext::new(OperationLimits::default(), &Still, &NeverCancelled).unwrap();
    let mut out = ReplacingChanges {
        calls: 0,
        replacement_staging: 0,
    };
    let result = compare_files(
        &OpaqueAdapter::new(2).unwrap(),
        &Rows::file(b"aaaa", 3),
        &Rows::file(b"bbbb", 3),
        &mut out,
        &mut cx,
    );
    assert!(result.unwrap_err().to_string().contains("context"));
    assert_eq!(out.calls, 1);
    assert_eq!(cx.work().staging_bytes, out.replacement_staging);
}
