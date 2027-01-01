// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Bounded all-parent revision graph queries, without model-content closure.
//!
//! Providers supply bounded bytes from one consistent snapshot and a monotonic
//! elapsed duration. No native clock is assumed by this portable module. Scratch
//! accounting is conservative logical storage, not an allocator or RSS ceiling.
use crate::{
    ContentId, Error, ProjectId, Result,
    revision::{MAX_REVISION_BYTES, RevisionEnvelope, StoredRevisionEnvelope},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    mem::size_of,
    time::Duration,
};

#[derive(Clone, Copy, Debug)]
pub struct GraphLimits {
    pub max_revisions: usize,
    pub max_edges: usize,
    pub max_revision_bytes: usize,
    pub max_pending_work: usize,
    pub max_work: usize,
    pub max_scratch_bytes: usize,
    pub max_duration: Duration,
}
impl Default for GraphLimits {
    fn default() -> Self {
        Self {
            max_revisions: 100_000,
            max_edges: 800_000,
            max_revision_bytes: 64 << 20,
            max_pending_work: 100_000,
            max_work: 4_000_000,
            max_scratch_bytes: 64 << 20,
            max_duration: Duration::from_secs(30),
        }
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphReport {
    pub revisions: usize,
    pub edges: usize,
    pub revision_bytes: usize,
    pub work: usize,
    pub peak_pending_work: usize,
    pub scratch_bytes: usize,
}
#[derive(Clone, Debug, Serialize)]
pub struct GraphResult<T> {
    pub value: T,
    pub report: GraphReport,
}
/// Maximum merge bases returned in one response.
pub const MAX_MERGE_BASE_PAGE: u16 = 64;

/// An ordered page of the maximal common ancestors of two exact revisions.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct MergeBasePage {
    pub left: ContentId,
    pub right: ContentId,
    pub total_bases: usize,
    pub bases: Vec<ContentId>,
    pub next_after: Option<ContentId>,
    pub graph_report: GraphReport,
}
/// A verified graph observation containing only the candidate IDs and counters.
pub struct MergeBaseObservation {
    pub(crate) left: ContentId,
    pub(crate) right: ContentId,
    pub(crate) result: GraphResult<Vec<ContentId>>,
}

impl MergeBaseObservation {
    pub fn endpoints(&self) -> [ContentId; 2] {
        [self.left, self.right]
    }

    pub fn retained_candidate_capacity(&self) -> usize {
        self.result.value.capacity()
    }

    /// Page the original graph observation without reading storage again.
    pub fn page(&self, after: Option<ContentId>, limit: u16) -> Result<MergeBasePage> {
        if !(1..=MAX_MERGE_BASE_PAGE).contains(&limit) {
            return Err(Error::Limit("merge base page size"));
        }
        let candidates = &self.result.value;
        let total_bases = candidates.len();
        let start = after.map_or(0, |after| candidates.partition_point(|base| *base <= after));
        let end = (start + usize::from(limit)).min(total_bases);
        let bases = candidates[start..end].to_vec();
        let next_after = if end < total_bases {
            bases.last().copied()
        } else {
            None
        };
        Ok(MergeBasePage {
            left: self.left,
            right: self.right,
            total_bases,
            bases,
            next_after,
            graph_report: self.result.report,
        })
    }
}
/// A consistent source, not a public verification certificate. Reject values
/// exceeding max_bytes BEFORE allocating their returned copy. The graph layer
/// independently checks exact hash, strict revision codec and project.
/// elapsed() must be operation-relative and monotonic; native implementations
/// can use Instant, while browser/embedded hosts provide their own safe clock.
pub trait RevisionStore {
    fn read_revision(&mut self, id: ContentId, max_bytes: usize) -> Result<Vec<u8>>;
    fn elapsed(&self) -> Duration;
    /// Optional operation-wide cancellation or deadline check.
    fn check(&self) -> Result<()> {
        Ok(())
    }
}
#[derive(Clone, Copy)]
enum RevisionEncoding {
    Model,
    #[cfg(all(feature = "native-store", not(target_family = "wasm")))]
    Inventory,
}

impl RevisionEncoding {
    fn max_bytes(self) -> usize {
        match self {
            Self::Model => MAX_REVISION_BYTES,
            #[cfg(all(feature = "native-store", not(target_family = "wasm")))]
            Self::Inventory => MAX_REVISION_BYTES + 128,
        }
    }
}

struct Budget {
    limits: GraphLimits,
    report: GraphReport,
    scratch: usize,
    last_elapsed: Duration,
    encoding: RevisionEncoding,
}
impl Budget {
    fn new(limits: GraphLimits) -> Self {
        Self {
            limits,
            report: GraphReport::default(),
            scratch: 0,
            last_elapsed: Duration::ZERO,
            encoding: RevisionEncoding::Model,
        }
    }
    fn check(&mut self, store: &impl RevisionStore) -> Result<()> {
        store.check()?;
        let elapsed = store.elapsed();
        if elapsed < self.last_elapsed {
            return Err(Error::Invalid(
                "revision graph clock moved backwards".into(),
            ));
        }
        self.last_elapsed = elapsed;
        if elapsed > self.limits.max_duration {
            return Err(Error::Limit("revision graph duration"));
        }
        Ok(())
    }
    fn step(&mut self, store: &impl RevisionStore) -> Result<()> {
        self.check(store)?;
        self.report.work = self
            .report
            .work
            .checked_add(1)
            .ok_or(Error::Limit("revision graph work"))?;
        if self.report.work > self.limits.max_work {
            return Err(Error::Limit("revision graph work"));
        }
        Ok(())
    }
    fn add_scratch(&mut self, n: usize) -> Result<()> {
        let next = self
            .scratch
            .checked_add(n)
            .ok_or(Error::Limit("revision graph scratch bytes"))?;
        if next > self.limits.max_scratch_bytes {
            return Err(Error::Limit("revision graph scratch bytes"));
        }
        self.scratch = next;
        self.report.scratch_bytes = self.report.scratch_bytes.max(next);
        Ok(())
    }
    fn release(&mut self, n: usize) {
        self.scratch = self.scratch.checked_sub(n).expect("balanced graph scratch");
    }
    fn pending(&mut self, n: usize) -> Result<()> {
        if n > self.limits.max_pending_work {
            return Err(Error::Limit("revision graph pending work"));
        }
        self.report.peak_pending_work = self.report.peak_pending_work.max(n);
        Ok(())
    }
}
struct Vertex {
    parents: Vec<ContentId>,
}
type Graph = BTreeMap<ContentId, Vertex>;
#[derive(Clone, Copy)]
enum Task {
    Enter(ContentId),
    Finish(ContentId),
}
const NODE_METADATA: usize = 192;
const MAP_FLAG: usize = 96;
const READY_ENTRY: usize = 96;
fn push(stack: &mut Vec<Task>, task: Task, budget: &mut Budget) -> Result<()> {
    budget.pending(
        stack
            .len()
            .checked_add(1)
            .ok_or(Error::Limit("revision graph pending work"))?,
    )?;
    budget.add_scratch(size_of::<Task>())?;
    stack.push(task);
    Ok(())
}
fn read_parents(
    store: &mut impl RevisionStore,
    project: ProjectId,
    id: ContentId,
    first_only: bool,
    budget: &mut Budget,
) -> Result<Vec<ContentId>> {
    if budget.report.revisions >= budget.limits.max_revisions {
        return Err(Error::Limit("revision graph revisions"));
    }
    let remaining = budget
        .limits
        .max_revision_bytes
        .checked_sub(budget.report.revision_bytes)
        .ok_or(Error::Limit("revision graph revision bytes"))?;
    let max_bytes = budget.encoding.max_bytes();
    let temporary_bytes = 2 * max_bytes;
    budget.add_scratch(temporary_bytes)?;
    let bytes = store.read_revision(id, max_bytes.min(remaining))?;
    budget.check(store)?;
    if bytes.len() > max_bytes {
        return Err(Error::Integrity("oversized graph revision".into()));
    }
    if bytes.len() > remaining {
        return Err(Error::Limit("revision graph revision bytes"));
    }
    if ContentId::hash(&bytes) != id {
        return Err(Error::Integrity(
            "revision graph content hash mismatch".into(),
        ));
    }
    let envelope = match budget.encoding {
        RevisionEncoding::Model => StoredRevisionEnvelope::Model(RevisionEnvelope::decode(&bytes)?),
        #[cfg(all(feature = "native-store", not(target_family = "wasm")))]
        RevisionEncoding::Inventory => StoredRevisionEnvelope::decode(&bytes)?,
    };
    if envelope.project() != project {
        return Err(Error::Integrity("foreign project revision graph".into()));
    }
    if envelope.parents().contains(&id) {
        return Err(Error::Integrity("self-parent revision".into()));
    }
    let mut parents = match envelope {
        StoredRevisionEnvelope::Model(RevisionEnvelope::Linear(r)) => {
            r.parent.into_iter().collect::<Vec<_>>()
        }
        StoredRevisionEnvelope::Model(RevisionEnvelope::Merge(r)) => r.parents,
        StoredRevisionEnvelope::Inventory(r) => r.parents,
    };
    if first_only {
        parents.truncate(1);
    }
    budget.report.revisions += 1;
    budget.report.revision_bytes = budget
        .report
        .revision_bytes
        .checked_add(bytes.len())
        .ok_or(Error::Limit("revision graph revision bytes"))?;
    budget.report.edges = budget
        .report
        .edges
        .checked_add(parents.len())
        .ok_or(Error::Limit("revision graph edges"))?;
    if budget.report.edges > budget.limits.max_edges {
        return Err(Error::Limit("revision graph edges"));
    }
    drop(bytes);
    budget.release(temporary_bytes);
    Ok(parents)
}

/// Traverse the shortest parent-edge distances from pinned tips, in caller
/// order at equal distance. The visitor may stop at a verified prefix.
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
pub(crate) fn walk_ancestor_prefix(
    store: &mut impl RevisionStore,
    project: ProjectId,
    tips: &[ContentId],
    limits: GraphLimits,
    mut visit: impl FnMut(ContentId) -> bool,
) -> Result<GraphReport> {
    use std::collections::VecDeque;
    fn enqueue(
        id: ContentId,
        queue: &mut VecDeque<ContentId>,
        seen: &mut BTreeSet<ContentId>,
        budget: &mut Budget,
    ) -> Result<()> {
        if seen.contains(&id) {
            return Ok(());
        }
        budget.pending(queue.len() + 1)?;
        budget.add_scratch(MAP_FLAG + size_of::<ContentId>())?;
        queue
            .try_reserve(1)
            .map_err(|_| Error::Limit("revision graph queue allocation"))?;
        seen.insert(id);
        queue.push_back(id);
        Ok(())
    }

    let mut budget = Budget::new(limits);
    budget.check(store)?;
    let mut queue = VecDeque::new();
    let mut seen = BTreeSet::new();
    for &tip in tips {
        enqueue(tip, &mut queue, &mut seen, &mut budget)?;
    }
    while let Some(id) = queue.pop_front() {
        budget.release(size_of::<ContentId>());
        budget.step(store)?;
        let parents = read_parents(store, project, id, false, &mut budget)?;
        if !visit(id) {
            break;
        }
        let retained = parents.capacity() * size_of::<ContentId>();
        budget.add_scratch(retained)?;
        for parent in parents {
            budget.step(store)?;
            enqueue(parent, &mut queue, &mut seen, &mut budget)?;
        }
        budget.release(retained);
    }
    budget.check(store)?;
    Ok(budget.report)
}

/// Keep the candidate roots whose closures are not covered by another root.
/// Every parent in this graph is a strict ancestor of at least one candidate.
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
pub(crate) fn maximal_roots(
    store: &mut impl RevisionStore,
    project: ProjectId,
    candidates: &[ContentId],
    limits: GraphLimits,
) -> Result<Vec<ContentId>> {
    let mut budget = Budget::new(limits);
    let graph = load(store, project, candidates, false, &mut budget)?;
    budget.add_scratch(
        candidates
            .len()
            .checked_mul(READY_ENTRY)
            .ok_or(Error::Limit("revision graph scratch bytes"))?,
    )?;
    let mut roots: BTreeSet<_> = candidates.iter().copied().collect();
    for vertex in graph.values() {
        budget.step(store)?;
        for parent in &vertex.parents {
            budget.step(store)?;
            roots.remove(parent);
        }
    }
    budget.add_scratch(roots.len() * size_of::<ContentId>())?;
    budget.check(store)?;
    Ok(roots.into_iter().collect())
}

fn load(
    store: &mut impl RevisionStore,
    project: ProjectId,
    tips: &[ContentId],
    first_only: bool,
    budget: &mut Budget,
) -> Result<Graph> {
    load_with_postorder(store, project, tips, first_only, budget, None)
}

fn load_with_postorder(
    store: &mut impl RevisionStore,
    project: ProjectId,
    tips: &[ContentId],
    first_only: bool,
    budget: &mut Budget,
    mut postorder: Option<&mut Vec<ContentId>>,
) -> Result<Graph> {
    budget.check(store)?;
    if tips.len() > budget.limits.max_pending_work {
        return Err(Error::Limit("revision graph tips"));
    }
    // Input deduplication is bounded before retaining a caller-owned tip list.
    budget.add_scratch(
        tips.len()
            .checked_mul(READY_ENTRY)
            .ok_or(Error::Limit("revision graph scratch bytes"))?,
    )?;
    let roots: BTreeSet<_> = tips.iter().copied().collect();
    let mut stack = Vec::new();
    for root in roots.iter().rev() {
        push(&mut stack, Task::Enter(*root), budget)?;
    }
    let mut graph = Graph::new();
    let mut states = BTreeMap::new();
    while let Some(task) = stack.pop() {
        budget.release(size_of::<Task>());
        budget.step(store)?;
        match task {
            Task::Finish(id) => {
                states.insert(id, 2u8);
                if let Some(order) = &mut postorder {
                    budget.add_scratch(size_of::<ContentId>())?;
                    order
                        .try_reserve(1)
                        .map_err(|_| Error::Limit("revision graph postorder allocation"))?;
                    order.push(id);
                }
            }
            Task::Enter(id) => {
                match states.get(&id).copied() {
                    Some(1) => return Err(Error::Integrity("cyclic revision graph".into())),
                    Some(2) => continue,
                    _ => {}
                }
                let parents = read_parents(store, project, id, first_only, budget)?;
                let parent_bytes = parents
                    .capacity()
                    .checked_mul(size_of::<ContentId>())
                    .ok_or(Error::Limit("revision graph scratch bytes"))?;
                budget.add_scratch(
                    NODE_METADATA
                        .checked_add(parent_bytes)
                        .ok_or(Error::Limit("revision graph scratch bytes"))?,
                )?;
                states.insert(id, 1u8);
                push(&mut stack, Task::Finish(id), budget)?;
                for parent in parents.iter().rev() {
                    push(&mut stack, Task::Enter(*parent), budget)?;
                }
                graph.insert(id, Vertex { parents });
            }
        }
    }
    budget.release(tips.len() * READY_ENTRY);
    Ok(graph)
}
fn topo(store: &impl RevisionStore, graph: &Graph, budget: &mut Budget) -> Result<Vec<ContentId>> {
    budget.add_scratch(
        graph
            .len()
            .checked_mul(MAP_FLAG)
            .ok_or(Error::Limit("revision graph scratch bytes"))?,
    )?;
    let mut children: BTreeMap<_, usize> = graph.keys().map(|id| (*id, 0)).collect();
    for vertex in graph.values() {
        budget.step(store)?;
        for parent in &vertex.parents {
            budget.step(store)?;
            let count = children
                .get_mut(parent)
                .ok_or_else(|| Error::Integrity("missing graph parent".into()))?;
            *count = count
                .checked_add(1)
                .ok_or(Error::Limit("revision graph edges"))?;
        }
    }
    let mut ready = BTreeSet::new();
    for (&id, &count) in &children {
        if count == 0 {
            budget.pending(ready.len() + 1)?;
            budget.add_scratch(READY_ENTRY)?;
            ready.insert(id);
        }
    }
    let mut result = Vec::new();
    while let Some(id) = ready.pop_first() {
        budget.release(READY_ENTRY);
        budget.step(store)?;
        budget.add_scratch(size_of::<ContentId>())?;
        result.push(id);
        for parent in &graph[&id].parents {
            budget.step(store)?;
            let count = children
                .get_mut(parent)
                .ok_or_else(|| Error::Integrity("missing graph parent".into()))?;
            *count = count
                .checked_sub(1)
                .ok_or_else(|| Error::Integrity("invalid graph child count".into()))?;
            if *count == 0 {
                budget.pending(ready.len() + 1)?;
                budget.add_scratch(READY_ENTRY)?;
                ready.insert(*parent);
            }
        }
    }
    if result.len() != graph.len() {
        return Err(Error::Integrity("cyclic revision graph".into()));
    }
    budget.release(graph.len() * MAP_FLAG);
    Ok(result)
}
fn seed_flags(
    graph: &Graph,
    a: ContentId,
    b: Option<ContentId>,
    budget: &mut Budget,
) -> Result<BTreeMap<ContentId, u8>> {
    budget.add_scratch(
        graph
            .len()
            .checked_mul(MAP_FLAG)
            .ok_or(Error::Limit("revision graph scratch bytes"))?,
    )?;
    let mut flags: BTreeMap<_, u8> = graph.keys().map(|id| (*id, 0)).collect();
    *flags.get_mut(&a).ok_or(Error::Missing(a))? = 1;
    if let Some(b) = b {
        *flags.get_mut(&b).ok_or(Error::Missing(b))? |= 2;
    }
    Ok(flags)
}

fn reachable_flags(
    store: &mut impl RevisionStore,
    project: ProjectId,
    tips: [ContentId; 2],
    mark_both: bool,
    budget: &mut Budget,
) -> Result<BTreeMap<ContentId, u8>> {
    let mut postorder = Vec::new();
    let graph = load_with_postorder(store, project, &tips, false, budget, Some(&mut postorder))?;
    let mut flags = seed_flags(&graph, tips[0], mark_both.then_some(tips[1]), budget)?;
    // The verified traversal finishes every parent before its children.
    for id in postorder.into_iter().rev() {
        budget.step(store)?;
        let bits = flags[&id];
        for parent in &graph[&id].parents {
            budget.step(store)?;
            *flags.get_mut(parent).expect("loaded parent") |= bits;
        }
    }
    Ok(flags)
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevisionDistance {
    pub left_only: usize,
    pub right_only: usize,
    pub shared: usize,
}

/// Count the exact all-parent history reachable only from each tip and from both.
/// Budgets apply to their combined graph and no partial count is returned.
pub fn revision_distance(
    store: &mut impl RevisionStore,
    project: ProjectId,
    left: ContentId,
    right: ContentId,
    limits: GraphLimits,
) -> Result<GraphResult<RevisionDistance>> {
    let mut budget = Budget::new(limits);
    let flags = reachable_flags(store, project, [left, right], true, &mut budget)?;
    let mut distance = RevisionDistance::default();
    for bits in flags.values() {
        budget.step(store)?;
        match bits {
            1 => distance.left_only += 1,
            2 => distance.right_only += 1,
            3 => distance.shared += 1,
            _ => {
                return Err(Error::Integrity(
                    "unreachable revision in combined history".into(),
                ));
            }
        }
    }
    budget.check(store)?;
    Ok(GraphResult {
        value: distance,
        report: budget.report,
    })
}

/// Reflexive all-parent ancestry. False is returned only after complete bounded
/// graph inspection; missing/corrupt/foreign inputs and exhausted budgets fail.
pub fn is_ancestor(
    store: &mut impl RevisionStore,
    project: ProjectId,
    ancestor: ContentId,
    descendant: ContentId,
    limits: GraphLimits,
) -> Result<GraphResult<bool>> {
    let mut budget = Budget::new(limits);
    let flags = reachable_flags(store, project, [descendant, ancestor], false, &mut budget)?;
    budget.check(store)?;
    Ok(GraphResult {
        value: flags[&ancestor] & 1 != 0,
        report: budget.report,
    })
}
/// Test one selected base against both tips in a shared bounded graph walk.
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
pub(crate) fn is_common_ancestor(
    store: &mut impl RevisionStore,
    project: ProjectId,
    base: ContentId,
    tips: [ContentId; 2],
    limits: GraphLimits,
) -> Result<bool> {
    let mut budget = Budget::new(limits);
    let flags = reachable_flags(store, project, tips, true, &mut budget)?;
    budget.check(store)?;
    Ok(flags.get(&base).is_some_and(|bits| bits & 3 == 3))
}

/// Explicit first-parent narrative. Additional edges are decoded but not walked;
/// use topological_log for complete history rather than treating this as a DAG log.
pub fn first_parent_log(
    store: &mut impl RevisionStore,
    project: ProjectId,
    tip: ContentId,
    limits: GraphLimits,
) -> Result<GraphResult<Vec<ContentId>>> {
    first_parent_log_budgeted(store, project, tip, Budget::new(limits))
}

fn first_parent_log_budgeted(
    store: &mut impl RevisionStore,
    project: ProjectId,
    tip: ContentId,
    mut budget: Budget,
) -> Result<GraphResult<Vec<ContentId>>> {
    let graph = load(store, project, &[tip], true, &mut budget)?;
    let mut value = Vec::new();
    let mut next = Some(tip);
    while let Some(id) = next {
        budget.step(store)?;
        budget.add_scratch(size_of::<ContentId>())?;
        value.push(id);
        next = graph[&id].parents.first().copied();
    }
    budget.check(store)?;
    Ok(GraphResult {
        value,
        report: budget.report,
    })
}
/// Complete children-before-parents log. Among currently eligible vertices,
/// lexicographically smallest content identity is emitted first.
pub fn topological_log(
    store: &mut impl RevisionStore,
    project: ProjectId,
    tips: &[ContentId],
    limits: GraphLimits,
) -> Result<GraphResult<Vec<ContentId>>> {
    topological_log_budgeted(store, project, tips, Budget::new(limits))
}

fn topological_log_budgeted(
    store: &mut impl RevisionStore,
    project: ProjectId,
    tips: &[ContentId],
    mut budget: Budget,
) -> Result<GraphResult<Vec<ContentId>>> {
    let graph = load(store, project, tips, false, &mut budget)?;
    let value = topo(store, &graph, &mut budget)?;
    budget.check(store)?;
    Ok(GraphResult {
        value,
        report: budget.report,
    })
}

#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
pub(crate) fn stored_inventory_log(
    store: &mut impl RevisionStore,
    project: ProjectId,
    tip: ContentId,
    first_parent: bool,
    limits: GraphLimits,
) -> Result<GraphResult<Vec<ContentId>>> {
    let mut budget = Budget::new(limits);
    budget.encoding = RevisionEncoding::Inventory;
    if first_parent {
        first_parent_log_budgeted(store, project, tip, budget)
    } else {
        topological_log_budgeted(store, project, &[tip], budget)
    }
}

/// All maximal common ancestors, sorted by identity. Criss-cross histories can
/// return multiple bases; this function never chooses a semantic virtual base.
pub fn merge_bases(
    store: &mut impl RevisionStore,
    project: ProjectId,
    a: ContentId,
    b: ContentId,
    limits: GraphLimits,
) -> Result<GraphResult<Vec<ContentId>>> {
    merge_bases_with_encoding(store, project, a, b, limits, RevisionEncoding::Model)
}

#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
pub(crate) fn merge_stored_inventory_bases(
    store: &mut impl RevisionStore,
    project: ProjectId,
    a: ContentId,
    b: ContentId,
    limits: GraphLimits,
) -> Result<GraphResult<Vec<ContentId>>> {
    merge_bases_with_encoding(store, project, a, b, limits, RevisionEncoding::Inventory)
}

fn merge_bases_with_encoding(
    store: &mut impl RevisionStore,
    project: ProjectId,
    a: ContentId,
    b: ContentId,
    limits: GraphLimits,
    encoding: RevisionEncoding,
) -> Result<GraphResult<Vec<ContentId>>> {
    let mut budget = Budget::new(limits);
    budget.encoding = encoding;
    let mut postorder = Vec::new();
    let graph = load_with_postorder(
        store,
        project,
        &[a, b],
        false,
        &mut budget,
        Some(&mut postorder),
    )?;
    let mut flags = seed_flags(&graph, a, Some(b), &mut budget)?;
    let mut value = Vec::new();
    // Reversing DFS completion visits every child before any of its parents.
    // Once a vertex is reached, both reachability and strict common-descendant
    // flags are complete. Propagate them together in the same edge traversal.
    for id in postorder.into_iter().rev() {
        budget.step(store)?;
        let bits = flags[&id];
        let common = bits & 3 == 3;
        if common && bits & 4 == 0 {
            budget.add_scratch(size_of::<ContentId>())?;
            value.push(id);
        }
        let inherited = if common { bits | 4 } else { bits };
        for parent in &graph[&id].parents {
            budget.step(store)?;
            *flags.get_mut(parent).expect("loaded parent") |= inherited;
        }
    }
    value.sort_unstable();
    budget.check(store)?;
    Ok(GraphResult {
        value,
        report: budget.report,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        TransactionId,
        revision::{MergeRevision, Revision},
    };
    #[derive(Default)]
    struct Store {
        rows: BTreeMap<ContentId, Vec<u8>>,
        reads: usize,
    }
    impl RevisionStore for Store {
        fn read_revision(&mut self, id: ContentId, max: usize) -> Result<Vec<u8>> {
            self.reads += 1;
            let bytes = self.rows.get(&id).ok_or(Error::Missing(id))?;
            if bytes.len() > max {
                return Err(Error::Limit("test bounded revision bytes"));
            }
            Ok(bytes.clone())
        }
        fn elapsed(&self) -> Duration {
            Duration::from_millis(self.reads as u64)
        }
    }
    fn project() -> ProjectId {
        ProjectId::from_bytes([7; 16])
    }
    fn linear(s: &mut Store, parent: Option<ContentId>, marker: u8) -> ContentId {
        let bytes = RevisionEnvelope::Linear(Revision {
            project: project(),
            transaction: TransactionId::from_bytes([marker; 16]),
            parent,
            root: None,
            request: ContentId::from_bytes([marker; 32]),
            message: format!("{marker}"),
        })
        .encode()
        .unwrap();
        let id = ContentId::hash(&bytes);
        s.rows.insert(id, bytes);
        id
    }
    fn merge(s: &mut Store, first: ContentId, extra: &[ContentId], marker: u8) -> ContentId {
        let mut extra = extra.to_vec();
        extra.sort_unstable();
        let mut parents = vec![first];
        parents.extend(extra);
        let bytes = MergeRevision {
            project: project(),
            transaction: TransactionId::from_bytes([marker; 16]),
            parents,
            root: None,
            request: ContentId::from_bytes([marker; 32]),
            message: format!("{marker}"),
        }
        .encode()
        .unwrap();
        let id = ContentId::hash(&bytes);
        s.rows.insert(id, bytes);
        id
    }
    fn fixture() -> (Store, [ContentId; 5]) {
        let mut s = Store::default();
        let a = linear(&mut s, None, 1);
        let b = linear(&mut s, Some(a), 2);
        let c = linear(&mut s, Some(a), 3);
        let d = merge(&mut s, b, &[c], 4);
        let e = merge(&mut s, c, &[b], 5);
        (s, [a, b, c, d, e])
    }
    #[test]
    fn all_parent_ancestry_and_criss_cross_bases_preserve_both_maximal_inputs() {
        let (s, [a, b, c, d, e]) = fixture();
        let mut s = s;
        assert!(
            is_ancestor(&mut s, project(), c, d, GraphLimits::default())
                .unwrap()
                .value
        );
        assert!(
            is_ancestor(&mut s, project(), a, a, GraphLimits::default())
                .unwrap()
                .value
        );
        assert!(
            !is_ancestor(&mut s, project(), d, c, GraphLimits::default())
                .unwrap()
                .value
        );
        #[cfg(all(feature = "native-store", not(target_family = "wasm")))]
        {
            let mut tips = vec![d, e];
            tips.sort_unstable();
            assert_eq!(
                maximal_roots(&mut s, project(), &[a, d, c, e, b], GraphLimits::default()).unwrap(),
                tips
            );
        }
        let mut expected = vec![b, c];
        expected.sort_unstable();
        assert_eq!(
            merge_bases(&mut s, project(), d, e, GraphLimits::default())
                .unwrap()
                .value,
            expected
        );
        assert_eq!(
            merge_bases(&mut s, project(), a, d, GraphLimits::default())
                .unwrap()
                .value,
            vec![a]
        );
    }
    #[test]
    fn merged_reachability_and_dominance_match_an_independent_ancestry_oracle() {
        let (mut store, [a, b, c, d, e]) = fixture();
        let f = linear(&mut store, Some(d), 6);
        let g = merge(&mut store, e, &[f], 7);
        let h = merge(&mut store, f, &[c], 8);
        let isolated = linear(&mut store, None, 9);
        let vertices = [a, b, c, d, e, f, g, h, isolated];
        let mut ancestry = BTreeSet::new();
        for tip in vertices {
            for ancestor in vertices {
                if is_ancestor(&mut store, project(), ancestor, tip, GraphLimits::default())
                    .unwrap()
                    .value
                {
                    ancestry.insert((ancestor, tip));
                }
            }
        }
        for left in vertices {
            for right in vertices {
                let common: Vec<_> = vertices
                    .into_iter()
                    .filter(|id| {
                        ancestry.contains(&(*id, left)) && ancestry.contains(&(*id, right))
                    })
                    .collect();
                let mut expected: Vec<_> = common
                    .iter()
                    .copied()
                    .filter(|id| {
                        !common
                            .iter()
                            .any(|other| other != id && ancestry.contains(&(*id, *other)))
                    })
                    .collect();
                expected.sort_unstable();
                assert_eq!(
                    merge_bases(&mut store, project(), left, right, GraphLimits::default())
                        .unwrap()
                        .value,
                    expected,
                );
            }
        }
    }

    #[test]
    fn reachability_checks_both_histories_within_a_smaller_work_budget() {
        let (mut store, [a, b, _, d, e]) = fixture();
        let other = linear(&mut store, None, 6);
        let mut baseline = Budget::new(GraphLimits::default());
        let graph = load(&mut store, project(), &[d, e], false, &mut baseline).unwrap();
        let order = topo(&store, &graph, &mut baseline).unwrap();
        let mut flags = seed_flags(&graph, d, Some(e), &mut baseline).unwrap();
        for id in order {
            baseline.step(&store).unwrap();
            let bits = flags[&id];
            for parent in &graph[&id].parents {
                baseline.step(&store).unwrap();
                *flags.get_mut(parent).unwrap() |= bits;
            }
        }
        let limits = GraphLimits {
            max_work: baseline.report.work - 1,
            ..GraphLimits::default()
        };
        let result = revision_distance(&mut store, project(), d, e, limits).unwrap();
        assert_eq!(
            result.value,
            RevisionDistance {
                left_only: 1,
                right_only: 1,
                shared: 3
            }
        );
        assert!(
            is_ancestor(&mut store, project(), b, e, limits)
                .unwrap()
                .value
        );
        assert!(
            !is_ancestor(&mut store, project(), other, e, limits)
                .unwrap()
                .value
        );
        assert!(
            is_ancestor(&mut store, project(), a, d, limits)
                .unwrap()
                .value
        );
        #[cfg(all(feature = "native-store", not(target_family = "wasm")))]
        {
            assert!(is_common_ancestor(&mut store, project(), b, [d, e], limits).unwrap());
            assert!(!is_common_ancestor(&mut store, project(), d, [d, e], limits).unwrap());
        }
    }

    #[test]
    fn topological_log_is_deterministic_and_first_parent_is_explicitly_narrower() {
        let (mut s, [a, b, c, d, e]) = fixture();
        assert_eq!(
            first_parent_log(&mut s, project(), d, GraphLimits::default())
                .unwrap()
                .value,
            vec![d, b, a]
        );
        let one = topological_log(&mut s, project(), &[e, d], GraphLimits::default()).unwrap();
        let two = topological_log(&mut s, project(), &[d, e], GraphLimits::default()).unwrap();
        assert_eq!(one.value, two.value);
        let mut tips = vec![d, e];
        tips.sort_unstable();
        let mut middle = vec![b, c];
        middle.sort_unstable();
        tips.extend(middle);
        tips.push(a);
        assert_eq!(one.value, tips);
        assert_eq!(one.report.revisions, 5);
        assert_eq!(one.report.edges, 6);
    }
    #[test]
    fn disconnected_histories_are_complete_negative_answers_not_missing_errors() {
        let (mut s, [_, b, _, _, _]) = fixture();
        let other = linear(&mut s, None, 8);
        assert!(
            merge_bases(&mut s, project(), b, other, GraphLimits::default())
                .unwrap()
                .value
                .is_empty()
        );
        assert!(
            !is_ancestor(&mut s, project(), b, other, GraphLimits::default())
                .unwrap()
                .value
        );
        assert!(
            is_ancestor(
                &mut s,
                project(),
                ContentId::from_bytes([0; 32]),
                other,
                GraphLimits::default()
            )
            .is_err()
        );
    }
    #[test]
    fn each_exact_work_budget_passes_and_one_below_never_returns_partial_bases() {
        let (s, [_, _, _, d, e]) = fixture();
        let mut initial = Store {
            rows: s.rows.clone(),
            reads: 0,
        };
        let report = merge_bases(&mut initial, project(), d, e, GraphLimits::default())
            .unwrap()
            .report;
        for field in 0..6 {
            let mut limits = GraphLimits::default();
            let exact = match field {
                0 => report.revisions,
                1 => report.edges,
                2 => report.revision_bytes,
                3 => report.peak_pending_work,
                4 => report.work,
                _ => report.scratch_bytes,
            };
            let set = |v: &mut GraphLimits, n| match field {
                0 => v.max_revisions = n,
                1 => v.max_edges = n,
                2 => v.max_revision_bytes = n,
                3 => v.max_pending_work = n,
                4 => v.max_work = n,
                _ => v.max_scratch_bytes = n,
            };
            set(&mut limits, exact);
            let mut source = Store {
                rows: s.rows.clone(),
                reads: 0,
            };
            assert!(
                merge_bases(&mut source, project(), d, e, limits).is_ok(),
                "exact {field}"
            );
            set(&mut limits, exact - 1);
            let mut source = Store {
                rows: s.rows.clone(),
                reads: 0,
            };
            assert!(
                matches!(
                    merge_bases(&mut source, project(), d, e, limits),
                    Err(Error::Limit(_))
                ),
                "below {field}"
            );
        }
    }
    #[test]
    fn corruption_project_and_duration_are_errors_instead_of_false_ancestry() {
        let (mut s, [a, _, _, d, _]) = fixture();
        let mut bad = s.rows[&a].clone();
        bad.push(0);
        s.rows.insert(a, bad);
        assert!(matches!(
            is_ancestor(&mut s, project(), a, d, GraphLimits::default()),
            Err(Error::Integrity(_))
        ));
        let (mut s, [a, _, _, d, _]) = fixture();
        assert!(
            is_ancestor(
                &mut s,
                ProjectId::from_bytes([8; 16]),
                a,
                d,
                GraphLimits::default()
            )
            .is_err()
        );
        let limits = GraphLimits {
            max_duration: Duration::ZERO,
            ..Default::default()
        };
        assert!(matches!(
            is_ancestor(&mut s, project(), a, d, limits),
            Err(Error::Limit(_))
        ));
    }
    #[test]
    fn long_history_uses_graph_limits_not_the_model_tree_depth() {
        let mut s = Store::default();
        let mut tip = linear(&mut s, None, 0);
        let first = tip;
        for n in 1..3000 {
            let bytes = RevisionEnvelope::Linear(Revision {
                project: project(),
                transaction: TransactionId::from_bytes((n as u128).to_be_bytes()),
                parent: Some(tip),
                root: None,
                request: ContentId::from_bytes([0; 32]),
                message: n.to_string(),
            })
            .encode()
            .unwrap();
            tip = ContentId::hash(&bytes);
            s.rows.insert(tip, bytes);
        }
        let result = first_parent_log(&mut s, project(), tip, GraphLimits::default()).unwrap();
        assert_eq!(result.value.len(), 3000);
        assert_eq!(result.value.last(), Some(&first));
    }
    #[test]
    fn cycle_rejection_is_independent_of_topological_tie_breaking() {
        // Deliberate internal malformed graph: actual hash-bound self-referential
        // objects are also rejected, but cannot be manufactured as a fixture.
        let a = ContentId::from_bytes([1; 32]);
        let b = ContentId::from_bytes([2; 32]);
        let graph = BTreeMap::from([
            (a, Vertex { parents: vec![b] }),
            (b, Vertex { parents: vec![a] }),
        ]);
        let mut budget = Budget::new(GraphLimits::default());
        assert!(matches!(
            topo(&Store::default(), &graph, &mut budget),
            Err(Error::Integrity(_))
        ));
    }
}
