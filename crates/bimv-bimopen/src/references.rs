// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Bounded recognized-reference inspection, independent of archival decoding.
//!
//! Profile 1 reports exact supported ElementId paths. It deliberately does not
//! certify complete dependencies, geometry, resources or permanent identity.
//! Unknown native data stays unchanged and is never guessed from integer values.
mod rules;

pub use crate::msgpack_view::{Limits as ReferenceParseLimits, Work as ReferenceParseWork};
use crate::{AdapterLimits, Error, NativeSnapshot, RecordKey, Result, msgpack_view};
use bimv_core::{ContentId, ProjectId};
use serde::Serialize;
use std::{collections::BTreeMap, mem::size_of};

pub const REFERENCE_PROFILE: u16 = 1;

#[derive(Clone, Copy, Debug)]
pub struct ReferenceLimits {
    pub adapter: AdapterLimits,
    pub parser: ReferenceParseLimits,
    pub max_elements: usize,
    pub max_edges: usize,
    /// Logical owned graph/sample bytes, excluding allocator overhead and RSS.
    pub max_staged_bytes: usize,
    pub max_kind_bytes: usize,
    /// Each diagnostic family is sampled separately; exact totals are retained.
    pub max_diagnostics: usize,
}
impl Default for ReferenceLimits {
    fn default() -> Self {
        Self {
            adapter: AdapterLimits::default(),
            parser: ReferenceParseLimits::default(),
            max_elements: 1_000_000,
            max_edges: 4_000_000,
            max_staged_bytes: 256 << 20,
            max_kind_bytes: 256,
            max_diagnostics: 1000,
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReferenceSource {
    Snapshot {
        commitment: ContentId,
    },
    Revision {
        project: ProjectId,
        revision: ContentId,
    },
}
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct ReferenceNode {
    pub key: RecordKey,
    #[serde(with = "crate::decimal_id")]
    pub id: u64,
    pub kind: Option<String>,
}
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct ReferenceEdge {
    pub source: RecordKey,
    /// Static schema path. [] is a collection wildcard, not an element ID.
    pub path: &'static str,
    #[serde(with = "crate::decimal_id")]
    pub target: u64,
    /// Empty means any saved element kind, rather than a guessed kind.
    pub expected_kinds: &'static [&'static str],
}
#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ReferenceIssueKind {
    MissingTarget,
    UnexpectedTargetKind,
}
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct ReferenceIssue {
    pub edge: ReferenceEdge,
    pub kind: ReferenceIssueKind,
    pub actual_kind: Option<String>,
}
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct UnsupportedReference {
    pub source: RecordKey,
    pub path: &'static str,
    pub reason: &'static str,
}
#[derive(Clone, Debug, Serialize)]
pub struct ReferenceSummary {
    pub profile: u16,
    pub source: ReferenceSource,
    pub records: usize,
    pub elements: usize,
    pub edges: usize,
    pub missing_targets: usize,
    pub unexpected_target_kinds: usize,
    pub unsupported_records: usize,
    pub unsupported_observations: usize,
    pub issue_samples_truncated: bool,
    pub unsupported_samples_truncated: bool,
    pub parser_work: ReferenceParseWork,
    pub staging_bytes_charged: usize,
    pub complete_reference_coverage: bool,
    pub semantically_validated: bool,
}

/// Diagnostic graph derived from actual bounded input bytes. It is not accepted
/// by any writer as validation evidence or a verified dependency certificate.
pub struct ReferenceAudit {
    summary: ReferenceSummary,
    nodes: BTreeMap<u64, ReferenceNode>,
    edges: Vec<ReferenceEdge>,
    issues: Vec<ReferenceIssue>,
    unsupported: Vec<UnsupportedReference>,
}
impl ReferenceAudit {
    pub fn summary(&self) -> &ReferenceSummary {
        &self.summary
    }
    pub fn nodes(&self) -> impl Iterator<Item = &ReferenceNode> {
        self.nodes.values()
    }
    pub fn edges(&self) -> &[ReferenceEdge] {
        &self.edges
    }
    pub fn issues(&self) -> &[ReferenceIssue] {
        &self.issues
    }
    pub fn unsupported(&self) -> &[UnsupportedReference] {
        &self.unsupported
    }
    /// Direct recognized incoming references, including distinct occurrences of
    /// a collection route. This is not transitive deletion/cascade planning.
    pub fn dependents(&self, target: u64) -> &[ReferenceEdge] {
        let start = self.edges.partition_point(|edge| edge.target < target);
        let end = self.edges.partition_point(|edge| edge.target <= target);
        &self.edges[start..end]
    }
}

pub(crate) enum Observation {
    Edge {
        path: &'static str,
        target: u64,
        expected: &'static [&'static str],
    },
    Unsupported {
        path: &'static str,
        reason: &'static str,
    },
}
fn add(a: usize, b: usize) -> Result<usize> {
    a.checked_add(b).ok_or(Error::Limit("reference audit size"))
}
fn copied_key_bytes(key: &RecordKey) -> usize {
    match key {
        RecordKey::Meta(s) => s.len(),
        RecordKey::Blob(b) => b.len(),
        _ => 0,
    }
}

pub(crate) struct Builder {
    limits: ReferenceLimits,
    parser: Option<msgpack_view::Budget>,
    nodes: BTreeMap<u64, ReferenceNode>,
    edges: Vec<ReferenceEdge>,
    unsupported: Vec<UnsupportedReference>,
    records: usize,
    unsupported_records: usize,
    unsupported_observations: usize,
    charged: usize,
}

/// Per-record facts retain all unsupported observations under the staging cap.
/// The cumulative borrowed parser budget is shared across the complete call.
pub(crate) struct ParsedRecord {
    pub node: Option<ReferenceNode>,
    pub edges: Vec<ReferenceEdge>,
    pub unsupported: Vec<UnsupportedReference>,
    pub bytes: usize,
}
pub(crate) struct RecordParser(Builder);
impl RecordParser {
    pub(crate) fn new(mut limits: ReferenceLimits) -> Result<Self> {
        limits.max_diagnostics = usize::MAX;
        Ok(Self(Builder::new(limits)?))
    }
    pub(crate) fn observe(&mut self, key: &RecordKey, raw: &[u8]) -> Result<ParsedRecord> {
        let previous = self.0.charged;
        self.0.observe(key, raw)?;
        Ok(ParsedRecord {
            node: std::mem::take(&mut self.0.nodes).into_values().next(),
            edges: std::mem::take(&mut self.0.edges),
            unsupported: std::mem::take(&mut self.0.unsupported),
            bytes: self.0.charged - previous,
        })
    }
    #[cfg(any(test, all(feature = "native", not(target_family = "wasm"))))]
    pub(crate) fn work(&self) -> ReferenceParseWork {
        self.0
            .parser
            .as_ref()
            .expect("successful parser ownership")
            .work()
    }
    pub(crate) fn limit_remaining(&mut self, remaining: usize) -> Result<()> {
        self.0.limits.max_staged_bytes = self
            .0
            .limits
            .max_staged_bytes
            .min(add(self.0.charged, remaining)?);
        Ok(())
    }
}
impl Builder {
    pub(crate) fn new(limits: ReferenceLimits) -> Result<Self> {
        Ok(Self {
            limits,
            parser: Some(msgpack_view::Budget::new(limits.parser)),
            nodes: BTreeMap::new(),
            edges: Vec::new(),
            unsupported: Vec::new(),
            records: 0,
            unsupported_records: 0,
            unsupported_observations: 0,
            charged: 0,
        })
    }
    fn charge(&mut self, bytes: usize) -> Result<()> {
        let charged = add(self.charged, bytes)?;
        if charged > self.limits.max_staged_bytes {
            return Err(Error::Limit("reference graph staging"));
        }
        self.charged = charged;
        Ok(())
    }
    fn observation(&mut self, key: &RecordKey, event: Observation) -> Result<bool> {
        match event {
            Observation::Edge {
                path,
                target,
                expected,
            } => {
                if self.edges.len() >= self.limits.max_edges {
                    return Err(Error::Limit("reference edge count"));
                }
                self.charge(add(size_of::<ReferenceEdge>(), copied_key_bytes(key))?)?;
                self.edges
                    .try_reserve(1)
                    .map_err(|_| Error::Limit("reference edge allocation"))?;
                self.edges.push(ReferenceEdge {
                    source: key.clone(),
                    path,
                    target,
                    expected_kinds: expected,
                });
                Ok(false)
            }
            Observation::Unsupported { path, reason } => {
                self.unsupported_observations = add(self.unsupported_observations, 1)?;
                if self.unsupported.len() < self.limits.max_diagnostics {
                    self.charge(add(
                        size_of::<UnsupportedReference>(),
                        copied_key_bytes(key),
                    )?)?;
                    self.unsupported
                        .try_reserve(1)
                        .map_err(|_| Error::Limit("reference diagnostic allocation"))?;
                    self.unsupported.push(UnsupportedReference {
                        source: key.clone(),
                        path,
                        reason,
                    });
                }
                Ok(true)
            }
        }
    }
    pub(crate) fn observe(&mut self, key: &RecordKey, raw: &[u8]) -> Result<()> {
        self.records = add(self.records, 1)?;
        if self.records > self.limits.adapter.max_records {
            return Err(Error::Limit("reference native record count"));
        }
        if raw.len() > self.limits.adapter.max_record_bytes {
            return Err(Error::Limit("reference native record bytes"));
        }
        let id = match key {
            RecordKey::Element(id) | RecordKey::Type(id) | RecordKey::View(id) => Some(*id),
            _ => None,
        };
        if matches!(key, RecordKey::Journal(_))
            || matches!(key,RecordKey::Meta(s) if s=="journal_header")
        {
            return Err(Error::Invalid(
                "reference audit requires clean saved snapshots",
            ));
        }
        let parse = id.is_some() || matches!(key,RecordKey::Meta(s) if s=="header");
        if !parse {
            if matches!(key, RecordKey::Blob(_) | RecordKey::Family(_)) {
                self.observation(
                    key,
                    Observation::Unsupported {
                        path: "",
                        reason: "opaque resource reference coverage",
                    },
                )?;
                self.unsupported_records = add(self.unsupported_records, 1)?;
            } else if !matches!(key,RecordKey::Meta(s) if s=="format"||s=="version") {
                self.observation(
                    key,
                    Observation::Unsupported {
                        path: "",
                        reason: "unknown metadata reference coverage",
                    },
                )?;
                self.unsupported_records = add(self.unsupported_records, 1)?;
            }
            return Ok(());
        }
        let bytes = if id.is_some() {
            if raw.first() != Some(&1) {
                return Err(Error::Invalid("reference element schema"));
            }
            &raw[1..]
        } else {
            raw
        };
        let mut parser = self
            .parser
            .take()
            .ok_or(Error::Invalid("reference parser ownership"))?;
        let value = msgpack_view::parse_exact(bytes, &mut parser)?;
        // Temporarily move the one cumulative parser budget, rather than reset
        // it or stage a second observation buffer outside the graph allowance.
        let mut unsupported = false;
        let inspected = rules::inspect(key, value, &mut parser, &mut |event| {
            unsupported |= self.observation(key, event)?;
            Ok(())
        });
        self.parser = Some(parser);
        let kind = inspected?;
        if unsupported {
            self.unsupported_records = add(self.unsupported_records, 1)?;
        }
        if let Some(id) = id {
            if self.nodes.len() >= self.limits.max_elements {
                return Err(Error::Limit("reference element count"));
            }
            if kind.is_some_and(|kind| kind.len() > self.limits.max_kind_bytes) {
                return Err(Error::Limit("reference kind bytes"));
            }
            self.charge(add(
                size_of::<(u64, ReferenceNode)>(),
                kind.map_or(0, str::len),
            )?)?;
            if self
                .nodes
                .insert(
                    id,
                    ReferenceNode {
                        key: key.clone(),
                        id,
                        kind: kind.map(str::to_owned),
                    },
                )
                .is_some()
            {
                return Err(Error::Invalid("duplicate reference element placement"));
            }
        }
        Ok(())
    }
    pub(crate) fn finish(mut self, source: ReferenceSource) -> Result<ReferenceAudit> {
        self.unsupported.sort_unstable_by(|a, b| {
            (&a.source, a.path, a.reason).cmp(&(&b.source, b.path, b.reason))
        });
        self.edges.sort_unstable_by(|a, b| {
            (a.target, &a.source, a.path, a.expected_kinds).cmp(&(
                b.target,
                &b.source,
                b.path,
                b.expected_kinds,
            ))
        });
        let mut missing = 0usize;
        let mut mismatched = 0usize;
        let mut issues = Vec::new();
        for index in 0..self.edges.len() {
            let edge = &self.edges[index];
            let node = self.nodes.get(&edge.target);
            let problem = match node {
                None => {
                    missing = add(missing, 1)?;
                    Some(ReferenceIssueKind::MissingTarget)
                }
                Some(node)
                    if !edge.expected_kinds.is_empty()
                        && !node
                            .kind
                            .as_ref()
                            .is_some_and(|kind| edge.expected_kinds.contains(&kind.as_str())) =>
                {
                    mismatched = add(mismatched, 1)?;
                    Some(ReferenceIssueKind::UnexpectedTargetKind)
                }
                _ => None,
            };
            if let Some(kind) = problem
                && issues.len() < self.limits.max_diagnostics
            {
                let actual = node.and_then(|node| node.kind.as_ref());
                let bytes = add(
                    add(size_of::<ReferenceIssue>(), copied_key_bytes(&edge.source))?,
                    actual.map_or(0, String::len),
                )?;
                // Release immutable borrows before advancing the budget.
                let charged = add(self.charged, bytes)?;
                if charged > self.limits.max_staged_bytes {
                    return Err(Error::Limit("reference graph staging"));
                }
                self.charged = charged;
                issues
                    .try_reserve(1)
                    .map_err(|_| Error::Limit("reference issue allocation"))?;
                issues.push(ReferenceIssue {
                    edge: edge.clone(),
                    kind,
                    actual_kind: actual.cloned(),
                });
            }
        }
        let issue_count = add(missing, mismatched)?;
        let summary = ReferenceSummary {
            profile: REFERENCE_PROFILE,
            source,
            records: self.records,
            elements: self.nodes.len(),
            edges: self.edges.len(),
            missing_targets: missing,
            unexpected_target_kinds: mismatched,
            unsupported_records: self.unsupported_records,
            unsupported_observations: self.unsupported_observations,
            issue_samples_truncated: issue_count > issues.len(),
            unsupported_samples_truncated: self.unsupported_observations > self.unsupported.len(),
            parser_work: self
                .parser
                .as_ref()
                .ok_or(Error::Invalid("reference parser ownership"))?
                .work(),
            staging_bytes_charged: self.charged,
            complete_reference_coverage: false,
            semantically_validated: false,
        };
        Ok(ReferenceAudit {
            summary,
            nodes: self.nodes,
            edges: self.edges,
            issues,
            unsupported: self.unsupported,
        })
    }
}

pub fn audit_snapshot(
    snapshot: &NativeSnapshot,
    limits: ReferenceLimits,
) -> Result<ReferenceAudit> {
    // This validates exact native envelopes, placement and clean Saved state as
    // well as committing the complete input. The graph does not replace it.
    let commitment = crate::merge::snapshot_id(snapshot, limits.adapter)?;
    let mut builder = Builder::new(limits)?;
    for (key, value) in &snapshot.records {
        builder.observe(key, value)?;
    }
    builder.finish(ReferenceSource::Snapshot { commitment })
}
