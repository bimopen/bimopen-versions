// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Redacted, bounded local observations between two verified native snapshots.
use clap::Args;
use gitb_core::{
    ContentId, Error, MaintenanceLimits, PinnedReplicaInventoryDifference, ProjectId,
    ReplicaInventoryDifferenceLimits, ReplicaInventoryDifferenceRow,
    ReplicaInventoryDifferenceWork, ReplicaInventoryKey, ReplicaInventoryLimits,
    ReplicaInventoryRow, Repository,
};
use serde::Serialize;
use serde_json::Value;
use std::{
    error::Error as StdError,
    fmt,
    io::{self, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
#[derive(Args)]
pub(crate) struct DifferenceArgs {
    source: PathBuf,
    target: PathBuf,
    #[command(flatten)]
    maintenance: crate::MaintenanceArgs,
    #[arg(long, default_value_t = 12_500_000)]
    source_max_rows: u64,
    #[arg(long, default_value_t = 12_500_000)]
    target_max_rows: u64,
    #[arg(long,default_value_t=1_u64<<30)]
    source_max_descriptor_bytes: u64,
    #[arg(long,default_value_t=1_u64<<30)]
    target_max_descriptor_bytes: u64,
    #[arg(long, default_value_t = 50_000_000)]
    source_max_work_rows: u64,
    #[arg(long, default_value_t = 50_000_000)]
    target_max_work_rows: u64,
    #[arg(long,default_value_t=32_u64<<30)]
    source_max_work_bytes: u64,
    #[arg(long,default_value_t=32_u64<<30)]
    target_max_work_bytes: u64,
    #[arg(long, default_value_t = 600)]
    source_max_seconds: u64,
    #[arg(long, default_value_t = 600)]
    target_max_seconds: u64,
    #[arg(long, default_value_t = 100_000_000)]
    pair_max_work_rows: u64,
    #[arg(long,default_value_t=64_u64<<30)]
    pair_max_work_bytes: u64,
    #[arg(long, default_value_t = 600)]
    pair_max_seconds: u64,
    #[arg(long, default_value_t = 8192)]
    page_scan_rows: u64,
    #[arg(long,default_value_t=128_u64<<20)]
    page_scan_bytes: u64,
    #[arg(long, default_value_t = 128)]
    page_rows: usize,
    #[arg(long,default_value_t=256_usize<<10)]
    page_bytes: usize,
    #[arg(long, default_value_t = 1000)]
    max_output_rows: usize,
    #[arg(long,default_value_t=1_usize<<20)]
    max_output_bytes: usize,
    #[arg(long, default_value_t = 10_000)]
    max_pages: u64,
}
#[derive(Debug)]
struct StageError {
    stage: &'static str,
    cause: Box<dyn StdError>,
}
impl fmt::Display for StageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.stage)
    }
}
impl StdError for StageError {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        Some(self.cause.as_ref())
    }
}
fn protected(error: impl StdError + 'static, stage: &'static str) -> Box<dyn StdError> {
    Box::new(StageError {
        stage,
        cause: Box::new(error),
    })
}
fn remaining_budget(maximum: Duration, elapsed: Duration) -> gitb_core::Result<Duration> {
    maximum
        .checked_sub(elapsed)
        .filter(|duration| !duration.is_zero())
        .ok_or(Error::Limit("comparison overall duration"))
}
fn maintenance_budget(
    mut limits: MaintenanceLimits,
    elapsed: Duration,
    remaining: Duration,
) -> gitb_core::Result<MaintenanceLimits> {
    limits.max_duration = remaining_budget(limits.max_duration, elapsed)?.min(remaining);
    // An exhausted typed clock is passed through as zero: legacy inventories
    // have no event audit, while event-bearing verification must refuse it.
    limits.rebase_audit.max_duration = limits
        .rebase_audit
        .max_duration
        .saturating_sub(elapsed)
        .min(remaining);
    Ok(limits)
}
#[derive(Clone, Serialize)]
struct Descriptor {
    value_bytes: u64,
    value_commitment: ContentId,
}
#[derive(Clone, Serialize)]
struct RedactedRow {
    kind: &'static str,
    key_kind: &'static str,
    key_commitment: ContentId,
    #[serde(skip_serializing_if = "Option::is_none")]
    source: Option<Descriptor>,
    #[serde(skip_serializing_if = "Option::is_none")]
    target: Option<Descriptor>,
}
#[derive(Default, Serialize)]
struct Counts {
    source_only: u64,
    target_only: u64,
    different: u64,
}
#[derive(Serialize)]
struct Output {
    profile: &'static str,
    rows: Vec<RedactedRow>,
    counts: Counts,
    complete: bool,
    truncated: bool,
    stop_reason: &'static str,
    pages: u64,
    work: Work,
    verified_user_identity: bool,
    metadata_observations_only: bool,
    merge_authority: bool,
    target_only_deletion: bool,
    durable_resume: bool,
}
#[derive(Default, Serialize)]
struct Work {
    rows: u64,
    value_bytes: u64,
}
impl Output {
    fn new() -> Self {
        Self {
            profile: "paired-replica-inventory-difference-v1",
            rows: Vec::new(),
            counts: Counts::default(),
            complete: false,
            truncated: true,
            stop_reason: "comparison_limit",
            pages: 0,
            work: Work::default(),
            verified_user_identity: false,
            metadata_observations_only: true,
            merge_authority: false,
            target_only_deletion: false,
            durable_resume: false,
        }
    }
    fn recount(&mut self) {
        self.counts = Counts::default();
        for row in &self.rows {
            match row.kind {
                "source_only" => self.counts.source_only += 1,
                "target_only" => self.counts.target_only += 1,
                _ => self.counts.different += 1,
            }
        }
    }
    fn set_work(&mut self, work: ReplicaInventoryDifferenceWork) {
        self.work = Work {
            rows: work.rows,
            value_bytes: work.value_bytes,
        };
    }
}
struct Counter {
    bytes: usize,
}
impl Write for Counter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.bytes = self
            .bytes
            .checked_add(bytes.len())
            .ok_or_else(|| io::Error::other("response byte count overflow"))?;
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
fn success_bytes(output: &Output) -> super::Result<usize> {
    #[derive(Serialize)]
    struct Envelope<'a> {
        api_version: u8,
        ok: bool,
        result: &'a Output,
    }
    let mut counter = Counter { bytes: 0 };
    serde_json::to_writer(
        &mut counter,
        &Envelope {
            api_version: 1,
            ok: true,
            result: output,
        },
    )?;
    counter
        .bytes
        .checked_add(1)
        .ok_or_else(|| "response byte count overflow".into())
}
// Reserve a conservative fixed footer once. Exact per-row serialization then
// makes admission linear in returned bytes, without collecting whole history.
fn reserved_success_bytes() -> super::Result<usize> {
    let mut output = Output::new();
    output.counts = Counts {
        source_only: u64::MAX,
        target_only: u64::MAX,
        different: u64::MAX,
    };
    output.pages = u64::MAX;
    output.work = Work {
        rows: u64::MAX,
        value_bytes: u64::MAX,
    };
    output.stop_reason = "global_time_limit";
    success_bytes(&output)
}
fn row_bytes(row: &RedactedRow) -> super::Result<usize> {
    let mut counter = Counter { bytes: 0 };
    serde_json::to_writer(&mut counter, row)?;
    Ok(counter.bytes)
}
fn key_identity(project: ProjectId, key: &ReplicaInventoryKey) -> (&'static str, ContentId) {
    let (kind, tag, bytes): (&str, u8, &[u8]) = match key {
        ReplicaInventoryKey::Object(id) => ("object", 0, id.as_bytes()),
        ReplicaInventoryKey::Reference(name) => ("reference", 1, name.as_bytes()),
        ReplicaInventoryKey::Transaction(id) => ("transaction", 2, id.as_bytes()),
        ReplicaInventoryKey::RefEvent(id) => ("ref_event", 3, id.as_bytes()),
    };
    let mut encoded = b"gitb/cli/exchange-diff/key/v1\0".to_vec();
    encoded.extend_from_slice(project.as_bytes());
    encoded.push(tag);
    encoded.extend_from_slice(&(bytes.len() as u64).to_be_bytes());
    encoded.extend_from_slice(bytes);
    (kind, ContentId::hash(&encoded))
}
fn redacted(project: ProjectId, row: &ReplicaInventoryDifferenceRow) -> RedactedRow {
    fn descriptor(row: &ReplicaInventoryRow) -> Descriptor {
        Descriptor {
            value_bytes: row.value_bytes,
            value_commitment: row.value_commitment,
        }
    }
    let (key_kind, key_commitment) = key_identity(project, row.key());
    let (kind, source, target) = match row {
        ReplicaInventoryDifferenceRow::SourceOnly(row) => {
            ("source_only", Some(descriptor(row)), None)
        }
        ReplicaInventoryDifferenceRow::TargetOnly(row) => {
            ("target_only", None, Some(descriptor(row)))
        }
        ReplicaInventoryDifferenceRow::Different { source, target } => (
            "different",
            Some(descriptor(source)),
            Some(descriptor(target)),
        ),
    };
    RedactedRow {
        kind,
        key_kind,
        key_commitment,
        source,
        target,
    }
}
fn distinct_paths(source: &Path, target: &Path) -> super::Result<(PathBuf, PathBuf)> {
    let source = source
        .canonicalize()
        .map_err(|error| protected(error, "source path validation failed"))?;
    let target = target
        .canonicalize()
        .map_err(|error| protected(error, "target path validation failed"))?;
    let source_db = source
        .join("repository.redb")
        .canonicalize()
        .map_err(|error| protected(error, "source database path validation failed"))?;
    let target_db = target
        .join("repository.redb")
        .canonicalize()
        .map_err(|error| protected(error, "target database path validation failed"))?;
    let alias = source == target || source_db == target_db;
    #[cfg(unix)]
    let alias = {
        use std::os::unix::fs::MetadataExt;
        let a = std::fs::metadata(&source_db)
            .map_err(|error| protected(error, "source database identity validation failed"))?;
        let b = std::fs::metadata(&target_db)
            .map_err(|error| protected(error, "target database identity validation failed"))?;
        alias || (a.dev() == b.dev() && a.ino() == b.ino())
    };
    if alias {
        return Err("comparison requires two distinct native repositories".into());
    }
    Ok((source, target))
}
fn finish(output: Output, maximum: usize) -> super::Result<Value> {
    finish_observed(output, maximum, || false)
}
fn finish_observed(
    mut output: Output,
    maximum: usize,
    expired: impl FnOnce() -> bool,
) -> super::Result<Value> {
    output.truncated = !output.complete;
    output.recount();
    while success_bytes(&output)? > maximum {
        if output.rows.pop().is_none() {
            return Err("comparison output budget cannot fit the success envelope".into());
        }
        output.complete = false;
        output.truncated = true;
        if output.stop_reason != "global_time_limit" {
            output.stop_reason = "output_bytes";
        }
        output.recount();
    }
    let value = serde_json::to_value(&output)?;
    // Serialization is cooperative too. Never publish a complete result after
    // observing expiry; preserve a bounded valid prefix rather than claiming a
    // hard interrupt or turning an already timed-out prefix into false failure.
    if expired() {
        output.complete = false;
        output.truncated = true;
        output.stop_reason = "global_time_limit";
        // The longer diagnostic footer must still fit the exact stdout cap.
        // This fixed fallback does not start another deadline or native pass.
        return finish(output, maximum);
    }
    Ok(value)
}
pub(crate) fn run(args: DifferenceArgs) -> super::Result<Value> {
    let start = Instant::now();
    let maximum = args.maintenance.limits().max_duration;
    let check = || remaining_budget(maximum, start.elapsed());
    check().map_err(|error| {
        protected(
            error,
            "comparison time budget exhausted before verification",
        )
    })?;
    let (source_path, target_path) = distinct_paths(&args.source, &args.target)?;
    check().map_err(|error| {
        protected(
            error,
            "comparison time budget exhausted before verification",
        )
    })?;
    let source = Repository::open(&source_path)
        .map_err(|error| protected(error, "source native open failed"))?;
    check().map_err(|error| {
        protected(
            error,
            "comparison time budget exhausted before verification",
        )
    })?;
    let target = Repository::open(&target_path)
        .map_err(|error| protected(error, "target native open failed"))?;
    let remaining = check().map_err(|error| {
        protected(
            error,
            "comparison time budget exhausted before verification",
        )
    })?;
    let source_limits = ReplicaInventoryLimits {
        maintenance: maintenance_budget(args.maintenance.limits(), start.elapsed(), remaining)
            .map_err(|error| protected(error, "source inventory time budget exhausted"))?,
        max_rows: args.source_max_rows,
        max_descriptor_bytes: args.source_max_descriptor_bytes,
        max_work_rows: args.source_max_work_rows,
        max_work_bytes: args.source_max_work_bytes,
        max_snapshot_age: Duration::from_secs(args.source_max_seconds).min(remaining),
        ..ReplicaInventoryLimits::default()
    };
    let source_pin = source
        .replica_inventory(source_limits)
        .map_err(|error| protected(error, "source inventory verification failed"))?;
    let remaining = check().map_err(|error| {
        protected(
            error,
            "comparison time budget exhausted before verification",
        )
    })?;
    let target_limits = ReplicaInventoryLimits {
        maintenance: maintenance_budget(args.maintenance.limits(), start.elapsed(), remaining)
            .map_err(|error| protected(error, "target inventory time budget exhausted"))?,
        max_rows: args.target_max_rows,
        max_descriptor_bytes: args.target_max_descriptor_bytes,
        max_work_rows: args.target_max_work_rows,
        max_work_bytes: args.target_max_work_bytes,
        max_snapshot_age: Duration::from_secs(args.target_max_seconds).min(remaining),
        ..ReplicaInventoryLimits::default()
    };
    let target_pin = target
        .replica_inventory(target_limits)
        .map_err(|error| protected(error, "target inventory verification failed"))?;
    let project = source_pin.summary().project;
    let mut output = Output::new();
    let remaining = check().map_err(|error| {
        protected(
            error,
            "comparison time budget exhausted before pair verification",
        )
    })?;
    let pair_limits = ReplicaInventoryDifferenceLimits {
        max_page_rows: args.page_rows,
        max_page_bytes: args.page_bytes,
        max_page_scan_rows: args.page_scan_rows,
        max_page_scan_bytes: args.page_scan_bytes,
        max_work_rows: args.pair_max_work_rows,
        max_work_bytes: args.pair_max_work_bytes,
        max_duration: Duration::from_secs(args.pair_max_seconds).min(remaining),
    };
    let pair = PinnedReplicaInventoryDifference::new(source_pin, target_pin, pair_limits)
        .map_err(|error| protected(error, "native inventory comparison initialization failed"))?;
    let mut cursor = None;
    let reserved = reserved_success_bytes()?;
    let mut admitted_row_bytes = 0usize;
    'pages: loop {
        if check().is_err() {
            output.stop_reason = "global_time_limit";
            break;
        }
        if output.rows.len() >= args.max_output_rows {
            output.stop_reason = "output_rows";
            break;
        }
        if output.pages >= args.max_pages {
            output.stop_reason = "page_limit";
            break;
        }
        let requested = args.page_rows.min(args.max_output_rows - output.rows.len());
        let page = match pair.page(cursor.as_ref(), requested) {
            Ok(page) => page,
            Err(Error::Limit(_)) => {
                output.stop_reason = "comparison_limit";
                break;
            }
            Err(error) => return Err(protected(error, "native inventory comparison failed")),
        };
        output.pages += 1;
        output.set_work(pair.work());
        for row in &page.rows {
            if output.rows.len() >= args.max_output_rows {
                output.stop_reason = "output_rows";
                break 'pages;
            }
            if check().is_err() {
                output.stop_reason = "global_time_limit";
                break 'pages;
            }
            let row = redacted(project, row);
            let next = admitted_row_bytes
                .checked_add(row_bytes(&row)?)
                .and_then(|bytes| bytes.checked_add(usize::from(!output.rows.is_empty())))
                .ok_or("comparison response size overflow")?;
            if reserved
                .checked_add(next)
                .is_none_or(|bytes| bytes > args.max_output_bytes)
            {
                output.stop_reason = "output_bytes";
                break 'pages;
            }
            output
                .rows
                .try_reserve(1)
                .map_err(|_| "comparison output allocation refused")?;
            output.rows.push(row);
            admitted_row_bytes = next;
        }
        if check().is_err() {
            output.stop_reason = "global_time_limit";
            break;
        }
        cursor = page.next;
        if cursor.is_none() {
            output.complete = true;
            output.stop_reason = "complete";
            break;
        }
    }
    output.set_work(pair.work());
    if check().is_err() {
        output.complete = false;
        output.stop_reason = "global_time_limit";
    }
    finish_observed(output, args.max_output_bytes, || check().is_err())
}

#[cfg(test)]
#[path = "exchange_difference_tests.rs"]
mod tests;
