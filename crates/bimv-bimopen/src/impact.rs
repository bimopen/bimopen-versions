// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Full-scan, read-only recognized-reference consequences of an explicit candidate.
//! One parser allowance covers both endpoints. Graphs exist one at a time;
//! caller-owned snapshots and native validation remain separate from report caps.
//! No report is accepted by a writer as semantic or dependency validation.
use crate::{
    Error, NativeSnapshot, RecordKey, Result,
    references::{
        self, ReferenceEdge, ReferenceIssue, ReferenceLimits, ReferenceParseWork, ReferenceSummary,
    },
};
use serde::Serialize;
use std::{
    io::{self, Write},
    mem::size_of,
};

#[derive(Clone, Copy, Debug)]
pub struct ImpactLimits {
    pub references: ReferenceLimits,
    pub max_targets: usize,
    pub max_samples: usize,
    /// Bounds logical owned report entries AND its streamed JSON representation.
    /// Graph construction, allocator overhead and caller snapshots are separate.
    pub max_output_bytes: usize,
}
impl Default for ImpactLimits {
    fn default() -> Self {
        Self {
            references: ReferenceLimits::default(),
            max_targets: 10_000,
            max_samples: 100,
            max_output_bytes: 4 << 20,
        }
    }
}
#[derive(Debug, Serialize)]
pub struct TargetImpact {
    #[serde(with = "crate::decimal_id")]
    pub id: u64,
    pub before_count: usize,
    pub candidate_count: usize,
    pub before: Vec<ReferenceEdge>,
    pub candidate: Vec<ReferenceEdge>,
    pub before_truncated: bool,
    pub candidate_truncated: bool,
}
#[derive(Debug, Serialize)]
pub struct ReferenceImpact {
    pub before: ReferenceSummary,
    pub candidate: ReferenceSummary,
    pub targets: Vec<TargetImpact>,
    pub before_issues: Vec<ReferenceIssue>,
    pub candidate_issues: Vec<ReferenceIssue>,
    pub before_issues_truncated: bool,
    pub candidate_issues_truncated: bool,
    pub parser_work: ReferenceParseWork,
    pub output_bytes_charged: usize,
    pub complete_reference_coverage: bool,
    pub semantically_validated: bool,
}
fn add(a: usize, b: usize) -> Result<usize> {
    a.checked_add(b).ok_or(Error::Limit("impact report bytes"))
}
fn heap_key(key: &RecordKey) -> usize {
    match key {
        RecordKey::Meta(s) => s.len(),
        RecordKey::Blob(b) => b.len(),
        _ => 0,
    }
}
fn charge(used: &mut usize, bytes: usize, limit: usize) -> Result<()> {
    *used = add(*used, bytes)?;
    if *used > limit {
        return Err(Error::Limit("impact report bytes"));
    }
    Ok(())
}
fn samples(
    edges: &[ReferenceEdge],
    limits: ImpactLimits,
    used: &mut usize,
) -> Result<Vec<ReferenceEdge>> {
    let count = edges.len().min(limits.max_samples);
    let mut out = Vec::new();
    for edge in edges.iter().take(count) {
        charge(
            used,
            add(size_of::<ReferenceEdge>(), heap_key(&edge.source))?,
            limits.max_output_bytes,
        )?;
        out.try_reserve(1)
            .map_err(|_| Error::Limit("impact report allocation"))?;
        out.push(edge.clone());
    }
    Ok(out)
}
fn issues(
    values: &[ReferenceIssue],
    limits: ImpactLimits,
    used: &mut usize,
) -> Result<Vec<ReferenceIssue>> {
    let mut out = Vec::new();
    for issue in values.iter().take(limits.max_samples) {
        let bytes = add(
            size_of::<ReferenceIssue>(),
            add(
                heap_key(&issue.edge.source),
                issue.actual_kind.as_ref().map_or(0, String::len),
            )?,
        )?;
        charge(used, bytes, limits.max_output_bytes)?;
        out.try_reserve(1)
            .map_err(|_| Error::Limit("impact report allocation"))?;
        out.push(issue.clone());
    }
    Ok(out)
}
struct BoundedCount {
    used: usize,
    limit: usize,
}
impl Write for BoundedCount {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let next = self
            .used
            .checked_add(bytes.len())
            .filter(|v| *v <= self.limit)
            .ok_or_else(|| io::Error::other("impact JSON bytes"))?;
        self.used = next;
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
/// Targets must be strictly increasing, so no hidden sort/set/copy is required.
/// Incoming lists are direct occurrences, not transitive cascades or geometric
/// consequences. Unchanged sources can acquire missing/wrong-kind findings when
/// a target is deleted or changes kind. Refusal returns no successful partial report.
pub fn inspect(
    before: &NativeSnapshot,
    candidate: &NativeSnapshot,
    targets: &[u64],
    limits: ImpactLimits,
) -> Result<ReferenceImpact> {
    if targets.len() > limits.max_targets {
        return Err(Error::Limit("impact target count"));
    }
    if targets.windows(2).any(|pair| pair[0] >= pair[1]) {
        return Err(Error::Invalid("impact targets must be strictly ordered"));
    }
    let mut used = size_of::<ReferenceImpact>();
    charge(
        &mut used,
        targets
            .len()
            .checked_mul(size_of::<TargetImpact>())
            .ok_or(Error::Limit("impact report bytes"))?,
        limits.max_output_bytes,
    )?;
    let mut output_targets = Vec::new();
    output_targets
        .try_reserve_exact(targets.len())
        .map_err(|_| Error::Limit("impact report allocation"))?;
    let left = references::audit_snapshot(before, limits.references)?;
    let left_summary = left.summary().clone();
    for &id in targets {
        let incoming = left.dependents(id);
        let copied = samples(incoming, limits, &mut used)?;
        output_targets.push(TargetImpact {
            id,
            before_count: incoming.len(),
            candidate_count: 0,
            before_truncated: copied.len() < incoming.len(),
            candidate_truncated: false,
            before: copied,
            candidate: Vec::new(),
        });
    }
    let left_issues = issues(left.issues(), limits, &mut used)?;
    drop(left);
    let mut remaining = limits.references;
    remaining.parser.max_nodes = remaining
        .parser
        .max_nodes
        .checked_sub(left_summary.parser_work.nodes)
        .ok_or(Error::Limit("impact parser nodes"))?;
    remaining.parser.max_bytes = remaining
        .parser
        .max_bytes
        .checked_sub(left_summary.parser_work.bytes)
        .ok_or(Error::Limit("impact parser bytes"))?;
    remaining.parser.max_work = remaining
        .parser
        .max_work
        .checked_sub(left_summary.parser_work.work)
        .ok_or(Error::Limit("impact parser work"))?;
    let right = references::audit_snapshot(candidate, remaining)?;
    let right_summary = right.summary().clone();
    for target in &mut output_targets {
        let incoming = right.dependents(target.id);
        target.candidate_count = incoming.len();
        target.candidate = samples(incoming, limits, &mut used)?;
        target.candidate_truncated = target.candidate.len() < incoming.len();
    }
    let right_issues = issues(right.issues(), limits, &mut used)?;
    drop(right);
    let work = ReferenceParseWork {
        nodes: left_summary
            .parser_work
            .nodes
            .checked_add(right_summary.parser_work.nodes)
            .ok_or(Error::Limit("impact parser nodes"))?,
        bytes: left_summary
            .parser_work
            .bytes
            .checked_add(right_summary.parser_work.bytes)
            .ok_or(Error::Limit("impact parser bytes"))?,
        work: left_summary
            .parser_work
            .work
            .checked_add(right_summary.parser_work.work)
            .ok_or(Error::Limit("impact parser work"))?,
        max_depth: left_summary
            .parser_work
            .max_depth
            .max(right_summary.parser_work.max_depth),
    };
    let report = ReferenceImpact {
        before_issues_truncated: add(
            left_summary.missing_targets,
            left_summary.unexpected_target_kinds,
        )? > left_issues.len(),
        candidate_issues_truncated: add(
            right_summary.missing_targets,
            right_summary.unexpected_target_kinds,
        )? > right_issues.len(),
        before: left_summary,
        candidate: right_summary,
        targets: output_targets,
        before_issues: left_issues,
        candidate_issues: right_issues,
        parser_work: work,
        output_bytes_charged: used,
        complete_reference_coverage: false,
        semantically_validated: false,
    };
    serde_json::to_writer(
        &mut BoundedCount {
            used: 0,
            limit: limits.max_output_bytes,
        },
        &report,
    )
    .map_err(|_| Error::Limit("impact report JSON bytes"))?;
    Ok(report)
}
