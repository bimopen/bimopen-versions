// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Rebuildable recognized-reference indexes with staged persistent updates.
//!
//! These diagnostics are not native validation or writer authority. Only the
//! owning native facade binds staged roots to an acknowledged native operation.
mod tree;
use crate::{
    Error, NativeSnapshot, RecordKey, Result,
    references::{
        ParsedRecord, RecordParser, ReferenceEdge, ReferenceLimits, ReferenceNode,
        ReferenceParseWork, ReferenceSource,
    },
};
use serde::Serialize;
#[cfg(any(test, all(feature = "native", not(target_family = "wasm"))))]
use std::collections::BTreeSet;
use std::{collections::BTreeMap, mem::size_of, sync::Arc};
use tree::Map;

type EdgeKey = (u64, RecordKey, usize);
type Facts = Arc<ParsedRecord>;

#[derive(Clone, Copy, Debug)]
pub struct IndexLimits {
    pub references: ReferenceLimits,
    /// Logical storage of one root set; excludes allocator/Arc overhead.
    pub max_index_bytes: usize,
    /// Cumulative new facts, keys, path copies and temporary update metadata.
    pub max_update_bytes: usize,
    /// Includes old/new outgoing edges and visited affected incoming edges.
    pub max_affected_edges: usize,
    /// Old/new unsupported facts admitted for retention or retirement.
    pub max_affected_observations: usize,
    pub max_unsupported_observations: usize,
    /// Cumulative allocations charged while opening, not peak resident bytes.
    pub max_build_bytes: usize,
}
impl Default for IndexLimits {
    fn default() -> Self {
        Self {
            references: ReferenceLimits::default(),
            max_index_bytes: 512 << 20,
            max_update_bytes: 64 << 20,
            max_affected_edges: 1_000_000,
            max_affected_observations: 1_000_000,
            max_unsupported_observations: 1_000_000,
            max_build_bytes: 8usize.saturating_mul(1 << 30),
        }
    }
}
#[derive(Clone, Debug, Serialize)]
pub struct IndexSummary {
    pub profile: u16,
    pub source: ReferenceSource,
    pub records: usize,
    pub elements: usize,
    pub edges: usize,
    pub missing_targets: usize,
    pub unexpected_target_kinds: usize,
    pub unsupported_records: usize,
    pub unsupported_observations: usize,
    pub index_bytes_charged: usize,
    pub complete_reference_coverage: bool,
    pub semantically_validated: bool,
}
#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct IndexWork {
    pub parsed_records: usize,
    pub parser_work: ReferenceParseWork,
    pub copied_nodes: usize,
    pub edge_visits: usize,
    pub unsupported_visits: usize,
    pub bytes_charged: usize,
}
#[derive(Debug, Serialize)]
pub struct IndexDependents {
    pub source: ReferenceSource,
    #[serde(with = "crate::decimal_id")]
    pub target: u64,
    pub total: usize,
    pub samples: Vec<ReferenceEdge>,
    pub truncated: bool,
    pub complete_reference_coverage: bool,
    pub semantically_validated: bool,
}

/// O(1) roots are shared privately by outstanding preparations. Each root set
/// satisfies the index bound; retained roots additionally obey facade pending
/// operation ceilings. Newly allocated bytes are charged independently.
pub struct ReferenceIndex {
    records: Map<RecordKey, Facts>,
    nodes: Map<u64, Facts>,
    reverse: Map<EdgeKey, Facts>,
    summary: IndexSummary,
    limits: IndexLimits,
}
impl ReferenceIndex {
    #[cfg(any(test, all(feature = "native", not(target_family = "wasm"))))]
    fn shared_copy(&self) -> Self {
        Self {
            records: self.records.clone(),
            nodes: self.nodes.clone(),
            reverse: self.reverse.clone(),
            summary: self.summary.clone(),
            limits: self.limits,
        }
    }
}
#[cfg(any(test, all(feature = "native", not(target_family = "wasm"))))]
pub(crate) struct IndexChange<'a> {
    pub key: &'a RecordKey,
    pub replacement: Option<&'a [u8]>,
}
#[cfg(any(test, all(feature = "native", not(target_family = "wasm"))))]
pub(crate) struct PreparedIndex {
    next: ReferenceIndex,
    work: IndexWork,
}
#[cfg(any(test, all(feature = "native", not(target_family = "wasm"))))]
impl PreparedIndex {
    pub(crate) fn work(&self) -> IndexWork {
        self.work
    }
    pub(crate) fn staged_bytes(&self) -> usize {
        self.work.bytes_charged
    }
}

fn add(a: usize, b: usize) -> Result<usize> {
    a.checked_add(b)
        .ok_or(Error::Limit("reference index arithmetic"))
}
fn subtract(a: usize, b: usize) -> Result<usize> {
    a.checked_sub(b)
        .ok_or(Error::Invalid("reference index accounting"))
}
trait KeyBytes {
    fn heap_bytes(&self) -> usize;
}
impl KeyBytes for u64 {
    fn heap_bytes(&self) -> usize {
        0
    }
}
impl KeyBytes for RecordKey {
    fn heap_bytes(&self) -> usize {
        match self {
            RecordKey::Meta(s) => s.len(),
            RecordKey::Blob(b) => b.len(),
            _ => 0,
        }
    }
}
impl KeyBytes for EdgeKey {
    fn heap_bytes(&self) -> usize {
        self.1.heap_bytes()
    }
}
struct Meter {
    work: IndexWork,
    limit: usize,
    max_edges: usize,
    max_observations: usize,
}
impl Meter {
    fn new(limit: usize, max_edges: usize, max_observations: usize) -> Self {
        Self {
            work: IndexWork::default(),
            limit,
            max_edges,
            max_observations,
        }
    }
    fn charge(&mut self, bytes: usize) -> Result<()> {
        let total = add(self.work.bytes_charged, bytes)?;
        if total > self.limit {
            return Err(Error::Limit("reference index allocated bytes"));
        }
        self.work.bytes_charged = total;
        Ok(())
    }
    fn edge(&mut self) -> Result<()> {
        let count = add(self.work.edge_visits, 1)?;
        if count > self.max_edges {
            return Err(Error::Limit("reference index affected edges"));
        }
        self.work.edge_visits = count;
        Ok(())
    }
    fn observations(&mut self, count: usize) -> Result<()> {
        let total = add(self.work.unsupported_visits, count)?;
        if total > self.max_observations {
            return Err(Error::Limit(
                "reference index affected unsupported observations",
            ));
        }
        self.work.unsupported_visits = total;
        Ok(())
    }
    fn remaining(&self) -> usize {
        self.limit - self.work.bytes_charged
    }
}
#[cfg(any(test, all(feature = "native", not(target_family = "wasm"))))]
fn insert<K: Ord + Clone + KeyBytes, V: Clone>(
    map: &Map<K, V>,
    key: K,
    value: V,
    meter: &mut Meter,
) -> Result<Map<K, V>> {
    map.insert(key, value, &mut |key| {
        meter.charge(add(Map::<K, V>::node_bytes(), key.heap_bytes())?)?;
        meter.work.copied_nodes = add(meter.work.copied_nodes, 1)?;
        Ok(())
    })
}
#[cfg(any(test, all(feature = "native", not(target_family = "wasm"))))]
fn remove<K: Ord + Clone + KeyBytes, V: Clone>(
    map: &Map<K, V>,
    key: &K,
    meter: &mut Meter,
) -> Result<Map<K, V>> {
    map.remove(key, &mut |key| {
        meter.charge(add(Map::<K, V>::node_bytes(), key.heap_bytes())?)?;
        meter.work.copied_nodes = add(meter.work.copied_nodes, 1)?;
        Ok(())
    })
}
fn bounds(target: u64) -> (EdgeKey, EdgeKey) {
    (
        (target, RecordKey::Meta(String::new()), 0),
        (target, RecordKey::Journal(u64::MAX), usize::MAX),
    )
}
fn storage_bytes(key: &RecordKey, facts: &ParsedRecord) -> Result<usize> {
    let mut n = add(Map::<RecordKey, Facts>::node_bytes(), key.heap_bytes())?;
    n = add(n, add(size_of::<ParsedRecord>(), facts.bytes)?)?;
    if facts.node.is_some() {
        n = add(n, Map::<u64, Facts>::node_bytes())?;
    }
    for edge in &facts.edges {
        n = add(
            n,
            add(
                Map::<EdgeKey, Facts>::node_bytes(),
                edge.source.heap_bytes(),
            )?,
        )?;
    }
    Ok(n)
}
fn problem(edge: &ReferenceEdge, nodes: &Map<u64, Facts>) -> (usize, usize) {
    let node = nodes
        .get(&edge.target)
        .and_then(|facts| facts.node.as_ref());
    match node {
        None => (1, 0),
        Some(n)
            if !edge.expected_kinds.is_empty()
                && !n
                    .kind
                    .as_ref()
                    .is_some_and(|k| edge.expected_kinds.contains(&k.as_str())) =>
        {
            (0, 1)
        }
        _ => (0, 0),
    }
}
fn adjust(summary: &mut IndexSummary, issue: (usize, usize), increase: bool) -> Result<()> {
    let operation = if increase { add } else { subtract };
    summary.missing_targets = operation(summary.missing_targets, issue.0)?;
    summary.unexpected_target_kinds = operation(summary.unexpected_target_kinds, issue.1)?;
    Ok(())
}
#[cfg(any(test, all(feature = "native", not(target_family = "wasm"))))]
fn signature(nodes: &Map<u64, Facts>, id: u64) -> Option<Option<&str>> {
    nodes
        .get(&id)
        .and_then(|f| f.node.as_ref())
        .map(|n| n.kind.as_deref())
}
impl ReferenceIndex {
    fn empty(source: ReferenceSource, limits: IndexLimits) -> Self {
        Self {
            records: Map::new(),
            nodes: Map::new(),
            reverse: Map::new(),
            limits,
            summary: IndexSummary {
                profile: crate::references::REFERENCE_PROFILE,
                source,
                records: 0,
                elements: 0,
                edges: 0,
                missing_targets: 0,
                unexpected_target_kinds: 0,
                unsupported_records: 0,
                unsupported_observations: 0,
                index_bytes_charged: 0,
                complete_reference_coverage: false,
                semantically_validated: false,
            },
        }
    }
    pub fn from_snapshot(snapshot: &NativeSnapshot, limits: IndexLimits) -> Result<Self> {
        let commitment = crate::merge::snapshot_id(snapshot, limits.references.adapter)?;
        let mut builder = IndexBuilder::new(limits)?;
        for (key, raw) in &snapshot.records {
            builder.observe(key, raw)?;
        }
        builder.finish(ReferenceSource::Snapshot { commitment })
    }
    pub fn summary(&self) -> &IndexSummary {
        &self.summary
    }
    /// Explicit complete traversal. Callback observations are provisional until success.
    pub fn visit_nodes(
        &self,
        visitor: &mut impl FnMut(&ReferenceNode) -> Result<()>,
    ) -> Result<()> {
        self.nodes
            .visit_all(&mut |_, facts| visitor(facts.node.as_ref().expect("node index entry")))
    }
    /// Target/source/occurrence order; duplicates are retained independently.
    pub fn visit_edges(
        &self,
        visitor: &mut impl FnMut(&ReferenceEdge) -> Result<()>,
    ) -> Result<()> {
        self.reverse
            .visit_all(&mut |key, facts| visitor(&facts.edges[key.2]))
    }
    /// Exact count uses subtree ranks; only requested samples are traversed/copied.
    /// The byte cap is logical owned output, not a serialized envelope or RSS cap.
    pub fn dependents(
        &self,
        target: u64,
        max_samples: usize,
        max_output_bytes: usize,
    ) -> Result<IndexDependents> {
        let (lower, upper) = bounds(target);
        let total = self.reverse.rank(&upper) - self.reverse.rank(&lower);
        let mut charged = size_of::<IndexDependents>();
        if charged > max_output_bytes {
            return Err(Error::Limit("reference index query bytes"));
        }
        let mut samples = Vec::new();
        let wanted = max_samples.min(total);
        if wanted > 0 {
            let result = self.reverse.visit_range(&lower, &upper, &mut |key, facts| {
                if samples.len() == wanted {
                    return Err(Error::Invalid("reference index sample complete"));
                }
                let edge = &facts.edges[key.2];
                charged = add(
                    charged,
                    add(size_of::<ReferenceEdge>(), edge.source.heap_bytes())?,
                )?;
                if charged > max_output_bytes {
                    return Err(Error::Limit("reference index query bytes"));
                }
                samples
                    .try_reserve(1)
                    .map_err(|_| Error::Limit("reference index query allocation"))?;
                samples.push(edge.clone());
                Ok(())
            });
            match result {
                Err(Error::Invalid("reference index sample complete")) => {}
                other => other?,
            }
        }
        Ok(IndexDependents {
            source: self.summary.source,
            target,
            total,
            truncated: total > samples.len(),
            samples,
            complete_reference_coverage: false,
            semantically_validated: false,
        })
    }
    fn check_limits(&mut self) -> Result<()> {
        self.summary.records = self.records.len();
        self.summary.elements = self.nodes.len();
        self.summary.edges = self.reverse.len();
        if self.records.len() > self.limits.references.adapter.max_records
            || self.nodes.len() > self.limits.references.max_elements
            || self.reverse.len() > self.limits.references.max_edges
            || self.summary.unsupported_observations > self.limits.max_unsupported_observations
            || self.summary.index_bytes_charged > self.limits.max_index_bytes
        {
            return Err(Error::Limit("reference index retained storage"));
        }
        Ok(())
    }
    #[cfg(any(test, all(feature = "native", not(target_family = "wasm"))))]
    fn remove_facts(&mut self, key: &RecordKey, facts: &Facts, meter: &mut Meter) -> Result<()> {
        self.records = remove(&self.records, key, meter)?;
        if let Some(node) = &facts.node {
            self.nodes = remove(&self.nodes, &node.id, meter)?;
        }
        for (ordinal, edge) in facts.edges.iter().enumerate() {
            meter.edge()?;
            meter.charge(edge.source.heap_bytes())?;
            self.reverse = remove(
                &self.reverse,
                &(edge.target, edge.source.clone(), ordinal),
                meter,
            )?;
        }
        self.summary.index_bytes_charged =
            subtract(self.summary.index_bytes_charged, storage_bytes(key, facts)?)?;
        self.summary.unsupported_records = subtract(
            self.summary.unsupported_records,
            usize::from(!facts.unsupported.is_empty()),
        )?;
        self.summary.unsupported_observations = subtract(
            self.summary.unsupported_observations,
            facts.unsupported.len(),
        )?;
        Ok(())
    }
    #[cfg(any(test, all(feature = "native", not(target_family = "wasm"))))]
    fn insert_facts(&mut self, key: &RecordKey, facts: Facts, meter: &mut Meter) -> Result<()> {
        if self.records.get(key).is_some() {
            return Err(Error::Invalid("duplicate indexed record"));
        }
        if let Some(node) = &facts.node {
            if self.nodes.get(&node.id).is_some() {
                return Err(Error::Invalid("duplicate indexed element placement"));
            }
            self.nodes = insert(&self.nodes, node.id, Arc::clone(&facts), meter)?;
        }
        for (ordinal, edge) in facts.edges.iter().enumerate() {
            meter.edge()?;
            meter.charge(edge.source.heap_bytes())?;
            self.reverse = insert(
                &self.reverse,
                (edge.target, edge.source.clone(), ordinal),
                Arc::clone(&facts),
                meter,
            )?;
        }
        self.summary.index_bytes_charged = add(
            self.summary.index_bytes_charged,
            storage_bytes(key, &facts)?,
        )?;
        self.summary.unsupported_records = add(
            self.summary.unsupported_records,
            usize::from(!facts.unsupported.is_empty()),
        )?;
        self.summary.unsupported_observations = add(
            self.summary.unsupported_observations,
            facts.unsupported.len(),
        )?;
        meter.charge(key.heap_bytes())?;
        self.records = insert(&self.records, key.clone(), facts, meter)?;
        self.check_limits()
    }
    #[cfg(any(test, all(feature = "native", not(target_family = "wasm"))))]
    pub(crate) fn prepare(&self, changes: &[IndexChange<'_>]) -> Result<PreparedIndex> {
        let mut meter = Meter::new(
            self.limits.max_update_bytes,
            self.limits.max_affected_edges,
            self.limits.max_affected_observations,
        );
        let mut parser = RecordParser::new(self.limits.references)?;
        let mut replacements = BTreeMap::new();
        let mut touched = BTreeSet::new();
        for change in changes {
            if replacements.contains_key(change.key) {
                return Err(Error::Invalid("duplicate reference index change"));
            }
            meter.charge(add(
                size_of::<(RecordKey, Option<Facts>)>(),
                change.key.heap_bytes(),
            )?)?;
            if let RecordKey::Element(id) | RecordKey::Type(id) | RecordKey::View(id) = change.key {
                meter.charge(size_of::<u64>())?;
                touched.insert(*id);
            }
            let facts = if let Some(raw) = change.replacement {
                meter.charge(size_of::<ParsedRecord>())?;
                parser.limit_remaining(meter.remaining())?;
                let parsed = parser.observe(change.key, raw)?;
                meter.charge(parsed.bytes)?;
                meter.observations(parsed.unsupported.len())?;
                meter.work.parsed_records = add(meter.work.parsed_records, 1)?;
                Some(Arc::new(parsed))
            } else {
                None
            };
            replacements.insert(change.key.clone(), facts);
        }
        let mut next = self.shared_copy();
        for key in replacements.keys() {
            if let Some(old) = self.records.get(key) {
                meter.observations(old.unsupported.len())?;
                for edge in &old.edges {
                    meter.edge()?;
                    adjust(&mut next.summary, problem(edge, &self.nodes), false)?;
                }
                next.remove_facts(key, old, &mut meter)?;
            }
        }
        for (key, facts) in &replacements {
            if let Some(facts) = facts {
                next.insert_facts(key, Arc::clone(facts), &mut meter)?;
            }
        }
        for facts in replacements.values().flatten() {
            for edge in &facts.edges {
                meter.edge()?;
                adjust(&mut next.summary, problem(edge, &next.nodes), true)?;
            }
        }
        for id in touched {
            // Raw/placement changes with the same presence/kind do not affect
            // incoming classification, even for a target with huge fanout.
            if signature(&self.nodes, id) == signature(&next.nodes, id) {
                continue;
            }
            let (lower, upper) = bounds(id);
            self.reverse
                .visit_range(&lower, &upper, &mut |key, facts| {
                    meter.edge()?;
                    if !replacements.contains_key(&key.1) {
                        adjust(
                            &mut next.summary,
                            problem(&facts.edges[key.2], &self.nodes),
                            false,
                        )?;
                    }
                    Ok(())
                })?;
            next.reverse
                .visit_range(&lower, &upper, &mut |key, facts| {
                    meter.edge()?;
                    if !replacements.contains_key(&key.1) {
                        adjust(
                            &mut next.summary,
                            problem(&facts.edges[key.2], &next.nodes),
                            true,
                        )?;
                    }
                    Ok(())
                })?;
        }
        next.check_limits()?;
        meter.work.parser_work = parser.work();
        Ok(PreparedIndex {
            next,
            work: meter.work,
        })
    }
    #[cfg(any(test, all(feature = "native", not(target_family = "wasm"))))]
    pub(crate) fn adopt(&mut self, mut prepared: PreparedIndex, source: ReferenceSource) {
        prepared.next.summary.source = source;
        *self = prepared.next;
    }
}

/// Complete opening may sort once. Persistent path copying is reserved for
/// updates; initial roots are built in linear time from ordered staging rows.
pub(crate) struct IndexBuilder {
    records: BTreeMap<RecordKey, Facts>,
    nodes: BTreeMap<u64, Facts>,
    reverse: Vec<(EdgeKey, Facts)>,
    summary: IndexSummary,
    limits: IndexLimits,
    parser: RecordParser,
    meter: Meter,
}
impl IndexBuilder {
    pub(crate) fn new(limits: IndexLimits) -> Result<Self> {
        let summary = ReferenceIndex::empty(
            ReferenceSource::Snapshot {
                commitment: gitb_core::ContentId::hash(b"unpublished reference index"),
            },
            limits,
        )
        .summary;
        Ok(Self {
            records: BTreeMap::new(),
            nodes: BTreeMap::new(),
            reverse: Vec::new(),
            summary,
            limits,
            parser: RecordParser::new(limits.references)?,
            meter: Meter::new(limits.max_build_bytes, usize::MAX, usize::MAX),
        })
    }
    pub(crate) fn observe(&mut self, key: &RecordKey, raw: &[u8]) -> Result<()> {
        if self.records.contains_key(key) {
            return Err(Error::Invalid("duplicate indexed record"));
        }
        self.meter.charge(size_of::<ParsedRecord>())?;
        self.parser.limit_remaining(self.meter.remaining())?;
        let parsed = self.parser.observe(key, raw)?;
        self.meter.charge(parsed.bytes)?;
        self.meter.observations(parsed.unsupported.len())?;
        let bytes = add(
            self.summary.index_bytes_charged,
            storage_bytes(key, &parsed)?,
        )?;
        let unsupported = add(
            self.summary.unsupported_observations,
            parsed.unsupported.len(),
        )?;
        let elements = add(self.nodes.len(), usize::from(parsed.node.is_some()))?;
        let edges = add(self.reverse.len(), parsed.edges.len())?;
        if add(self.records.len(), 1)? > self.limits.references.adapter.max_records
            || elements > self.limits.references.max_elements
            || edges > self.limits.references.max_edges
            || bytes > self.limits.max_index_bytes
            || unsupported > self.limits.max_unsupported_observations
        {
            return Err(Error::Limit("reference index retained storage"));
        }
        self.summary.index_bytes_charged = bytes;
        self.summary.unsupported_records = add(
            self.summary.unsupported_records,
            usize::from(!parsed.unsupported.is_empty()),
        )?;
        self.summary.unsupported_observations = unsupported;
        let facts = Arc::new(parsed);
        if let Some(node) = &facts.node {
            if self.nodes.contains_key(&node.id) {
                return Err(Error::Invalid("duplicate indexed element placement"));
            }
            self.meter.charge(size_of::<(u64, Facts)>())?;
            self.nodes.insert(node.id, Arc::clone(&facts));
        }
        self.meter.charge(
            facts
                .edges
                .len()
                .checked_mul(size_of::<(EdgeKey, Facts)>())
                .ok_or(Error::Limit("reference index opening edges"))?,
        )?;
        self.reverse
            .try_reserve(facts.edges.len())
            .map_err(|_| Error::Limit("reference index opening allocation"))?;
        for (ordinal, edge) in facts.edges.iter().enumerate() {
            self.meter.charge(edge.source.heap_bytes())?;
            self.reverse.push((
                (edge.target, edge.source.clone(), ordinal),
                Arc::clone(&facts),
            ));
        }
        self.meter
            .charge(add(size_of::<(RecordKey, Facts)>(), key.heap_bytes())?)?;
        self.records.insert(key.clone(), facts);
        Ok(())
    }
    pub(crate) fn finish(mut self, source: ReferenceSource) -> Result<ReferenceIndex> {
        fn ordered<K: Ord + Clone + KeyBytes, V: Clone>(
            rows: BTreeMap<K, V>,
            meter: &mut Meter,
        ) -> Result<Map<K, V>> {
            meter.charge(
                rows.len()
                    .checked_mul(size_of::<(K, V)>())
                    .ok_or(Error::Limit("reference index opening rows"))?,
            )?;
            let mut entries = Vec::new();
            entries
                .try_reserve_exact(rows.len())
                .map_err(|_| Error::Limit("reference index opening allocation"))?;
            entries.extend(rows);
            Map::from_sorted(entries, &mut |key| {
                meter.charge(add(Map::<K, V>::node_bytes(), key.heap_bytes())?)
            })
        }
        let records = ordered(self.records, &mut self.meter)?;
        let nodes = ordered(self.nodes, &mut self.meter)?;
        self.reverse.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        let reverse = Map::from_sorted(self.reverse, &mut |key| {
            self.meter
                .charge(add(Map::<EdgeKey, Facts>::node_bytes(), key.heap_bytes())?)
        })?;
        let mut index = ReferenceIndex {
            records,
            nodes,
            reverse,
            summary: self.summary,
            limits: self.limits,
        };
        index.reverse.visit_all(&mut |key, facts| {
            self.meter.edge()?;
            adjust(
                &mut index.summary,
                problem(&facts.edges[key.2], &index.nodes),
                true,
            )
        })?;
        index.summary.source = source;
        index.check_limits()?;
        Ok(index)
    }
}
#[cfg(test)]
mod tests;
