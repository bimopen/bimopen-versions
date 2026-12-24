// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Bounded ID-only comparison of canonical immutable treaps.
//!
//! Equal subtrees are compared by content identity and skipped. Consequently a
//! successful comparison is not complete integrity/closure verification of
//! either input: missing or malformed data inside skipped regions is not read.
//! Verify untrusted baselines separately. Loaded nodes are bounded, hashed,
//! decoded, and checked against their physical BST/heap ancestry. Values are
//! identifiers only; blobs are never fetched. This is not semantic comparison,
//! provenance, freshness, authorization, or shared admission.
use crate::tree::{self, Node, Objects};
use crate::{ContentId, ElementId, Error, Result};
use serde::{Deserialize, Serialize};

const MAX_NODE_BYTES: usize = 118;
const MIN_NODE_BYTES: u64 = 54;

#[derive(Clone, Copy, Debug)]
pub struct ChangeLimits {
    /// Counts every node fetch, including repeated reads of one immutable ID.
    pub max_node_reads: u64,
    /// Maximum encoded node bytes accepted for hashing/decoding. The provider
    /// can return one additional bounded node before its exact size is known;
    /// this is not a physical I/O/allocation limit. Revisions are excluded.
    pub max_read_bytes: u64,
    pub max_changes: usize,
    /// Exact maximum number of live comparison/emission tasks.
    pub max_pending_work: usize,
    /// Counts comparison and emission tasks, including empty/equal comparisons.
    pub max_work: u64,
}
impl Default for ChangeLimits {
    fn default() -> Self {
        Self {
            max_node_reads: 1_000_000,
            max_read_bytes: 128 << 20,
            max_changes: 100_000,
            max_pending_work: 2048,
            max_work: 4_000_000,
        }
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeReport {
    pub nodes_read: u64,
    pub node_bytes: u64,
    pub work: u64,
    pub peak_pending_work: usize,
    /// Subtree comparisons skipped; no count of their unseen entries is claimed.
    pub equal_subtrees_skipped: u64,
    /// Greatest physical depth of an accepted loaded node in the AFTER tree.
    /// Identity-skipped nodes are not loaded and do not contribute.
    pub max_loaded_after_depth: Option<usize>,
    /// Greatest positive AFTER-minus-BEFORE physical root-depth shift among
    /// nonempty equal-context identity skips, including logically clipped ones.
    /// Together with a separately trusted baseline bound this is conservative
    /// shape evidence, not a closure, validity or adoption certificate.
    pub max_positive_skipped_depth_shift: usize,
    pub changes: usize,
    pub added: usize,
    pub removed: usize,
    pub modified: usize,
}
/// Preflight hooks share the same traversal as the legacy ID-only visitor.
/// Earlier events are provisional until the complete comparison succeeds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeEvent {
    BeforeTask,
    Changed {
        element: ElementId,
        before: Option<ContentId>,
        after: Option<ContentId>,
    },
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Bounds {
    lower: Option<ElementId>,
    upper: Option<ElementId>,
}
impl Bounds {
    fn contains(self, key: ElementId) -> bool {
        !self.lower.is_some_and(|bound| key <= bound)
            && !self.upper.is_some_and(|bound| key >= bound)
    }
    fn left(self, key: ElementId) -> Self {
        Self {
            upper: Some(key),
            ..self
        }
    }
    fn right(self, key: ElementId) -> Self {
        Self {
            lower: Some(key),
            ..self
        }
    }
}
/// Physical ancestry is distinct from the logical interval of a comparison.
/// Virtual partitioning never changes this ancestry or materializes new nodes.
#[derive(Clone, Copy, Debug, Default)]
struct View {
    root: Option<ContentId>,
    physical: Bounds,
    parent: Option<ElementId>,
    depth: usize,
}
impl View {
    fn root(root: Option<ContentId>) -> Self {
        Self {
            root,
            ..Self::default()
        }
    }
    fn child(self, node: &Node, left: bool) -> Self {
        Self {
            root: if left { node.left } else { node.right },
            physical: if left {
                self.physical.left(node.key)
            } else {
                self.physical.right(node.key)
            },
            parent: Some(node.key),
            depth: self.depth + 1,
        }
    }
    fn same_context(self, other: Self) -> bool {
        self.root == other.root && self.physical == other.physical && self.parent == other.parent
    }
}
#[derive(Clone, Copy)]
enum Side {
    Before,
    After,
}
struct Exposed {
    view: View,
    node: Node,
}
#[derive(Clone, Copy)]
enum Task {
    Compare {
        before: View,
        after: View,
        interval: Bounds,
    },
    Emit {
        key: ElementId,
        before: Option<ContentId>,
        after: Option<ContentId>,
    },
}
struct Walk<'a, O, F> {
    store: &'a mut O,
    visitor: F,
    limits: ChangeLimits,
    report: ChangeReport,
    pending: Vec<Task>,
    previous: Option<ElementId>,
}
impl<O: Objects, F: FnMut(&mut O, ChangeEvent) -> Result<()>> Walk<'_, O, F> {
    fn push(&mut self, tasks: &[Task]) -> Result<()> {
        let next = self
            .pending
            .len()
            .checked_add(tasks.len())
            .ok_or(Error::Limit("change pending work"))?;
        if next > self.limits.max_pending_work {
            return Err(Error::Limit("change pending work"));
        }
        self.pending.extend_from_slice(tasks);
        self.report.peak_pending_work = self.report.peak_pending_work.max(next);
        Ok(())
    }
    fn load(&mut self, view: View, id: ContentId, side: Side) -> Result<Node> {
        if view.depth > tree::MAX_DEPTH {
            return Err(Error::Limit("persistent tree depth"));
        }
        if self.report.nodes_read >= self.limits.max_node_reads {
            return Err(Error::Limit("change node reads"));
        }
        if self
            .limits
            .max_read_bytes
            .saturating_sub(self.report.node_bytes)
            < MIN_NODE_BYTES
        {
            return Err(Error::Limit("change read bytes"));
        }
        self.report.nodes_read += 1;
        // Objects providers must impose allocation limits before returning a
        // Vec; this portable layer can inspect its size only after get returns.
        let bytes = self.store.get(id)?;
        if bytes.len() > MAX_NODE_BYTES {
            return Err(Error::Limit("change encoded node bytes"));
        }
        let total = self
            .report
            .node_bytes
            .checked_add(bytes.len() as u64)
            .ok_or(Error::Limit("change read bytes"))?;
        if total > self.limits.max_read_bytes {
            return Err(Error::Limit("change read bytes"));
        }
        self.report.node_bytes = total;
        if ContentId::hash(&bytes) != id {
            return Err(Error::Integrity("change node hash mismatch".into()));
        }
        let node = Node::decode(&bytes)?;
        if !view.physical.contains(node.key)
            || view
                .parent
                .is_some_and(|parent| !tree::above(parent, node.key))
        {
            return Err(Error::Integrity("invalid persistent tree order".into()));
        }
        if matches!(side, Side::After) {
            self.report.max_loaded_after_depth = Some(
                self.report
                    .max_loaded_after_depth
                    .map_or(view.depth, |maximum| maximum.max(view.depth)),
            );
        }
        Ok(node)
    }
    fn expose(&mut self, mut view: View, interval: Bounds, side: Side) -> Result<Option<Exposed>> {
        while let Some(id) = view.root {
            let node = self.load(view, id, side)?;
            if interval.lower.is_some_and(|bound| node.key <= bound) {
                view = view.child(&node, false);
            } else if interval.upper.is_some_and(|bound| node.key >= bound) {
                view = view.child(&node, true);
            } else {
                return Ok(Some(Exposed { view, node }));
            }
        }
        Ok(None)
    }
    fn compare(&mut self, before: View, after: View, interval: Bounds) -> Result<()> {
        if before.root.is_none() && after.root.is_none() {
            return Ok(());
        }
        // Context equality avoids hiding a newly invalid attachment merely
        // because its referenced subtree already existed elsewhere. Different
        // valid bounds after a rotation are exposed only along boundary spines.
        if before.same_context(after) {
            if before.depth > tree::MAX_DEPTH || after.depth > tree::MAX_DEPTH {
                return Err(Error::Limit("persistent tree depth"));
            }
            self.report.equal_subtrees_skipped += 1;
            self.report.max_positive_skipped_depth_shift = self
                .report
                .max_positive_skipped_depth_shift
                .max(after.depth.saturating_sub(before.depth));
            return Ok(());
        }
        let a = self.expose(before, interval, Side::Before)?;
        let b = self.expose(after, interval, Side::After)?;
        match (a, b) {
            (None, None) => Ok(()),
            (Some(a), Some(b)) if a.node.key == b.node.key => {
                let key = a.node.key;
                let right = Task::Compare {
                    before: a.view.child(&a.node, false),
                    after: b.view.child(&b.node, false),
                    interval: interval.right(key),
                };
                let left = Task::Compare {
                    before: a.view.child(&a.node, true),
                    after: b.view.child(&b.node, true),
                    interval: interval.left(key),
                };
                if a.node.value != b.node.value {
                    self.push(&[
                        right,
                        Task::Emit {
                            key,
                            before: Some(a.node.value),
                            after: Some(b.node.value),
                        },
                        left,
                    ])
                } else {
                    self.push(&[right, left])
                }
            }
            (Some(a), Some(b)) if tree::above(a.node.key, b.node.key) => {
                self.pivot(a, Some(b.view), interval, true)
            }
            (Some(a), Some(b)) => self.pivot(b, Some(a.view), interval, false),
            (Some(a), None) => self.pivot(a, None, interval, true),
            (None, Some(b)) => self.pivot(b, None, interval, false),
        }
    }
    fn pivot(
        &mut self,
        pivot: Exposed,
        other: Option<View>,
        interval: Bounds,
        old: bool,
    ) -> Result<()> {
        let key = pivot.node.key;
        let other = other.unwrap_or_default();
        let left = pivot.view.child(&pivot.node, true);
        let right = pivot.view.child(&pivot.node, false);
        let (before, after) = if old {
            (Some(pivot.node.value), None)
        } else {
            (None, Some(pivot.node.value))
        };
        // The chosen root has higher deterministic priority. In canonical
        // treaps its key cannot occur below the other root; clipped views align
        // that other tree around the pivot without writing a split tree.
        self.push(&[
            Task::Compare {
                before: if old { right } else { other },
                after: if old { other } else { right },
                interval: interval.right(key),
            },
            Task::Emit { key, before, after },
            Task::Compare {
                before: if old { left } else { other },
                after: if old { other } else { left },
                interval: interval.left(key),
            },
        ])
    }
    fn emit(
        &mut self,
        key: ElementId,
        before: Option<ContentId>,
        after: Option<ContentId>,
    ) -> Result<()> {
        if self.previous.is_some_and(|previous| key <= previous) {
            return Err(Error::Integrity("duplicate or unordered change key".into()));
        }
        if self.report.changes >= self.limits.max_changes {
            return Err(Error::Limit("change count"));
        }
        (self.visitor)(
            self.store,
            ChangeEvent::Changed {
                element: key,
                before,
                after,
            },
        )?;
        self.previous = Some(key);
        self.report.changes += 1;
        match (before, after) {
            (None, Some(_)) => self.report.added += 1,
            (Some(_), None) => self.report.removed += 1,
            (Some(_), Some(_)) => self.report.modified += 1,
            (None, None) => unreachable!("emission has a value"),
        }
        Ok(())
    }
}
/// Visit exactly the added, removed and changed blob identifiers in increasing
/// element-ID order, without reading values or writing objects. Missing differs
/// from a present empty blob; equal value IDs produce no event.
///
/// Both roots must describe canonical treaps from the same object namespace.
/// Every accepted node is hash/encoding/order checked. Identity-skipped roots
/// themselves and their descendants are not read; successful return is not full validation of either tree or its
/// value objects. Call verify/visit_in_order separately for that purpose.
///
/// Limits cover node-fetch calls, accepted encoded bytes, emitted changes,
/// total task work and live pending tasks. The minimum canonical node length is
/// checked before get; a final failed get can still return one bounded node
/// beyond the byte allowance before its exact length is known. These counters
/// are not physical-I/O caps and exclude provider allocation/cache overhead and
/// callback work; blocked I/O/callbacks cannot be interrupted by these counters.
/// Callbacks are provisional until this returns Ok: earlier effects are not
/// rolled back on a later missing node, malformed input, budget or callback
/// error. A caller requiring atomic publication must privately stage output.
/// The callback receives IDs only and must not mutate either input tree.
pub fn visit_changes<O: Objects>(
    store: &mut O,
    before: Option<ContentId>,
    after: Option<ContentId>,
    limits: ChangeLimits,
    mut visitor: impl FnMut(ElementId, Option<ContentId>, Option<ContentId>) -> Result<()>,
) -> Result<ChangeReport> {
    visit_changes_preflight(store, before, after, limits, |_, event| match event {
        ChangeEvent::BeforeTask => Ok(()),
        ChangeEvent::Changed {
            element,
            before,
            after,
        } => visitor(element, before, after),
    })
}
/// Same comparison and counters, with a gate before every task. The provider is
/// passed to the gate so wrappers can share one callback with pre-hash reads.
/// Providers/callbacks remain trusted code; successful comparison still skips
/// equal interiors and does not establish complete closure or writer authority.
pub fn visit_changes_preflight<O: Objects>(
    store: &mut O,
    before: Option<ContentId>,
    after: Option<ContentId>,
    limits: ChangeLimits,
    visitor: impl FnMut(&mut O, ChangeEvent) -> Result<()>,
) -> Result<ChangeReport> {
    let mut walk = Walk {
        store,
        visitor,
        limits,
        report: ChangeReport::default(),
        pending: Vec::new(),
        previous: None,
    };
    walk.push(&[Task::Compare {
        before: View::root(before),
        after: View::root(after),
        interval: Bounds::default(),
    }])?;
    while let Some(task) = walk.pending.pop() {
        if walk.report.work >= walk.limits.max_work {
            return Err(Error::Limit("change work"));
        }
        (walk.visitor)(walk.store, ChangeEvent::BeforeTask)?;
        walk.report.work += 1;
        match task {
            Task::Compare {
                before,
                after,
                interval,
            } => walk.compare(before, after, interval)?,
            Task::Emit { key, before, after } => walk.emit(key, before, after)?,
        }
    }
    Ok(walk.report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, BTreeSet};
    #[derive(Default)]
    struct Memory {
        bytes: BTreeMap<ContentId, Vec<u8>>,
        reads: Vec<ContentId>,
        puts: usize,
    }
    impl Objects for Memory {
        fn get(&mut self, id: ContentId) -> Result<Vec<u8>> {
            self.reads.push(id);
            self.bytes.get(&id).cloned().ok_or(Error::Missing(id))
        }
        fn put(&mut self, bytes: &[u8]) -> Result<ContentId> {
            self.puts += 1;
            let id = ContentId::hash(bytes);
            self.bytes.insert(id, bytes.to_vec());
            Ok(id)
        }
    }
    fn key(n: u128) -> ElementId {
        ElementId::from_bytes(n.to_be_bytes())
    }
    fn value(n: u128) -> ContentId {
        ContentId::hash(&n.to_be_bytes())
    }
    fn root(store: &mut Memory, map: &BTreeMap<ElementId, ContentId>) -> Option<ContentId> {
        tree::build(
            store,
            &map.iter().map(|(k, v)| (*k, *v)).collect::<Vec<_>>(),
        )
        .unwrap()
    }
    type Change = (ElementId, Option<ContentId>, Option<ContentId>);
    fn run(
        store: &mut Memory,
        a: Option<ContentId>,
        b: Option<ContentId>,
    ) -> (Vec<Change>, ChangeReport) {
        let writes = store.puts;
        store.reads.clear();
        let mut changes = Vec::new();
        let report = visit_changes(store, a, b, ChangeLimits::default(), |k, a, b| {
            changes.push((k, a, b));
            Ok(())
        })
        .unwrap();
        assert_eq!(
            store.puts, writes,
            "comparison must not materialize split nodes"
        );
        assert_eq!(report.nodes_read as usize, store.reads.len());
        (changes, report)
    }
    fn reference(
        a: &BTreeMap<ElementId, ContentId>,
        b: &BTreeMap<ElementId, ContentId>,
    ) -> Vec<Change> {
        let keys: BTreeSet<_> = a.keys().chain(b.keys()).copied().collect();
        keys.into_iter()
            .filter_map(|key| {
                let old = a.get(&key).copied();
                let new = b.get(&key).copied();
                (old != new).then_some((key, old, new))
            })
            .collect()
    }
    #[test]
    fn preflight_preserves_legacy_changes_counters_and_provider_reads() {
        let mut store = Memory::default();
        let before: BTreeMap<_, _> = (0..64).map(|n| (key(n), value(n))).collect();
        let mut after = before.clone();
        after.remove(&key(10));
        after.insert(key(20), value(999));
        after.insert(key(100), value(100));
        let a = root(&mut store, &before);
        let b = root(&mut store, &after);
        let (expected, report) = run(&mut store, a, b);
        let reads = std::mem::take(&mut store.reads);
        let puts = store.puts;
        let mut actual = Vec::new();
        let mut tasks = 0;
        let preflight =
            visit_changes_preflight(&mut store, a, b, ChangeLimits::default(), |_, event| {
                match event {
                    ChangeEvent::BeforeTask => tasks += 1,
                    ChangeEvent::Changed {
                        element,
                        before,
                        after,
                    } => {
                        actual.push((element, before, after));
                    }
                }
                Ok(())
            })
            .unwrap();
        assert_eq!(actual, expected);
        assert_eq!(preflight, report);
        assert_eq!(tasks, report.work);
        assert_eq!(store.reads, reads);
        assert_eq!(store.puts, puts);
    }
    #[test]
    fn preflight_refusal_precedes_provider_reads_and_equal_tree_skips() {
        let mut store = Memory::default();
        let root = root(&mut store, &BTreeMap::from([(key(1), value(1))]));
        let puts = store.puts;
        store.reads.clear();
        for before in [None, root] {
            let mut calls = 0;
            let error = visit_changes_preflight(
                &mut store,
                before,
                root,
                ChangeLimits::default(),
                |_, event| {
                    calls += 1;
                    assert_eq!(event, ChangeEvent::BeforeTask);
                    Err(Error::Limit("before first task"))
                },
            )
            .unwrap_err();
            assert!(matches!(error, Error::Limit("before first task")));
            assert_eq!(calls, 1);
            assert!(store.reads.is_empty());
            assert_eq!(store.puts, puts);
        }
    }
    #[test]
    fn changed_ids_match_ordered_maps_across_insert_delete_and_value_updates() {
        let mut store = Memory::default();
        let mut before = BTreeMap::new();
        for n in 0..128u128 {
            before.insert(key(n * 4), value(n));
        }
        let mut seed = 7u64;
        for round in 0..48 {
            let mut after = before.clone();
            for _ in 0..12 {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                let k = key(u128::from((seed >> 16) % 600));
                if seed & 3 == 0 {
                    after.remove(&k);
                } else {
                    after.insert(k, value(u128::from(seed)));
                }
            }
            let a = root(&mut store, &before);
            let b = root(&mut store, &after);
            let (actual, report) = run(&mut store, a, b);
            assert_eq!(actual, reference(&before, &after), "round {round}");
            assert_eq!(report.changes, actual.len());
            let before_depth =
                tree::visit_in_order_report(&mut store, a, usize::MAX, |_, _, _| Ok(()))
                    .unwrap()
                    .max_depth;
            let after_depth =
                tree::visit_in_order_report(&mut store, b, usize::MAX, |_, _, _| Ok(()))
                    .unwrap()
                    .max_depth;
            assert!(after_depth <= observed_bound(before_depth, report));
            let (reverse, reverse_report) = run(&mut store, b, a);
            assert!(before_depth <= observed_bound(after_depth, reverse_report));
            assert_eq!(
                reverse,
                actual
                    .iter()
                    .map(|(k, a, b)| (*k, *b, *a))
                    .collect::<Vec<_>>()
            );
            before = after;
        }
    }
    #[test]
    fn highest_priority_prefix_insertion_and_root_deletion_skip_unchanged_interiors() {
        let mut store = Memory::default();
        let base: BTreeMap<_, _> = (1_000_000..1_004_096u128)
            .map(|n| (key(n), value(n)))
            .collect();
        let a = root(&mut store, &base);
        let old_root = Node::decode(store.bytes.get(&a.unwrap()).unwrap()).unwrap();
        let inserted = (0..1_000_000u128)
            .map(key)
            .find(|candidate| tree::above(*candidate, old_root.key))
            .unwrap();
        let mut next = base.clone();
        next.insert(inserted, value(99));
        let b = root(&mut store, &next);
        assert_eq!(
            Node::decode(store.bytes.get(&b.unwrap()).unwrap())
                .unwrap()
                .key,
            inserted
        );
        let (changes, report) = run(&mut store, a, b);
        assert_eq!(changes, vec![(inserted, None, Some(value(99)))]);
        assert!(
            report.nodes_read < 512,
            "a root rotation must not scan 4096 unchanged entries: {report:?}"
        );
        assert!(report.equal_subtrees_skipped > 0);
        let (reverse, reverse_report) = run(&mut store, b, a);
        assert_eq!(reverse, vec![(inserted, Some(value(99)), None)]);
        assert!(reverse_report.nodes_read < 512);
    }
    #[test]
    fn one_value_edit_has_no_unchanged_value_fetches_or_full_tree_walk() {
        let mut store = Memory::default();
        let base: BTreeMap<_, _> = (0..4096u128).map(|n| (key(n), value(n))).collect();
        let mut next = base.clone();
        next.insert(key(2048), value(9999));
        let a = root(&mut store, &base);
        let b = root(&mut store, &next);
        let (changes, report) = run(&mut store, a, b);
        assert_eq!(
            changes,
            vec![(key(2048), Some(value(2048)), Some(value(9999)))]
        );
        assert!(report.nodes_read < 512);
        assert!(
            store.reads.iter().all(|id| store.bytes.contains_key(id)),
            "no absent blob identifier may be fetched"
        );
    }
    #[test]
    fn equality_is_an_explicit_identity_skip_not_complete_closure_verification() {
        let mut store = Memory::default();
        let missing = Some(value(123));
        let (changes, report) = run(&mut store, missing, missing);
        assert!(changes.is_empty());
        assert_eq!(report.nodes_read, 0);
        assert_eq!(report.equal_subtrees_skipped, 1);
    }
    #[test]
    fn changed_attachment_cannot_hide_invalid_bst_bounds_behind_equal_subtree_id() {
        let mut store = Memory::default();
        let child = Node {
            key: key(1000),
            value: value(1),
            left: None,
            right: None,
        };
        let old = store.put(&child.encode()).unwrap();
        let parent = (0..1000u128)
            .map(key)
            .find(|candidate| tree::above(*candidate, child.key))
            .unwrap();
        let bad = Node {
            key: parent,
            value: value(2),
            left: Some(old),
            right: None,
        };
        let new = store.put(&bad.encode()).unwrap();
        let mut callbacks = 0;
        assert!(matches!(
            visit_changes(
                &mut store,
                Some(old),
                Some(new),
                ChangeLimits::default(),
                |_, _, _| {
                    callbacks += 1;
                    Ok(())
                }
            ),
            Err(Error::Integrity(_))
        ));
        assert_eq!(callbacks, 0);
    }
    #[test]
    fn exact_work_read_byte_change_and_pending_caps_are_enforced() {
        let mut store = Memory::default();
        let id = store
            .put(
                &Node {
                    key: key(1),
                    value: value(1),
                    left: None,
                    right: None,
                }
                .encode(),
            )
            .unwrap();
        let exact = ChangeLimits {
            max_node_reads: 1,
            max_read_bytes: store.bytes[&id].len() as u64,
            max_changes: 1,
            max_pending_work: 3,
            max_work: 4,
        };
        let report = visit_changes(&mut store, None, Some(id), exact, |_, _, _| Ok(())).unwrap();
        assert_eq!(report.nodes_read, 1);
        assert_eq!(report.changes, 1);
        assert_eq!(report.work, 4);
        assert_eq!(report.peak_pending_work, 3);
        for limits in [
            ChangeLimits {
                max_node_reads: 0,
                ..exact
            },
            ChangeLimits {
                max_read_bytes: exact.max_read_bytes - 1,
                ..exact
            },
            ChangeLimits {
                max_changes: 0,
                ..exact
            },
            ChangeLimits {
                max_pending_work: 2,
                ..exact
            },
            ChangeLimits {
                max_work: 3,
                ..exact
            },
        ] {
            let mut callbacks = 0;
            assert!(matches!(
                visit_changes(&mut store, None, Some(id), limits, |_, _, _| {
                    callbacks += 1;
                    Ok(())
                }),
                Err(Error::Limit(_))
            ));
            assert!(
                callbacks <= 1,
                "failure must not emit beyond the allowed changes"
            );
        }
    }
    #[test]
    fn loaded_nodes_reject_wrong_hash_kind_size_order_and_depth() {
        let mut store = Memory::default();
        let id = store
            .put(
                &Node {
                    key: key(1),
                    value: value(1),
                    left: None,
                    right: None,
                }
                .encode(),
            )
            .unwrap();
        store.bytes.get_mut(&id).unwrap().push(0);
        assert!(matches!(
            visit_changes(
                &mut store,
                None,
                Some(id),
                ChangeLimits::default(),
                |_, _, _| Ok(())
            ),
            Err(Error::Integrity(_))
        ));
        let oversized = vec![0; MAX_NODE_BYTES + 1];
        let id = store.put(&oversized).unwrap();
        assert!(matches!(
            visit_changes(
                &mut store,
                None,
                Some(id),
                ChangeLimits::default(),
                |_, _, _| Ok(())
            ),
            Err(Error::Limit(_))
        ));
        let wrong_kind = store.put(b"GB\x01\x00value").unwrap();
        assert!(matches!(
            visit_changes(
                &mut store,
                None,
                Some(wrong_kind),
                ChangeLimits::default(),
                |_, _, _| Ok(())
            ),
            Err(Error::Integrity(_))
        ));
        let mut walk = Walk {
            store: &mut store,
            visitor: |_: &mut Memory, _: ChangeEvent| Ok(()),
            limits: ChangeLimits::default(),
            report: ChangeReport::default(),
            pending: Vec::new(),
            previous: None,
        };
        assert!(matches!(
            walk.expose(
                View {
                    root: Some(id),
                    depth: tree::MAX_DEPTH + 1,
                    ..View::default()
                },
                Bounds::default(),
                Side::After,
            ),
            Err(Error::Limit(_))
        ));
    }
    #[test]
    fn callback_failure_and_later_missing_nodes_leave_only_provisional_output() {
        let mut store = Memory::default();
        let map: BTreeMap<_, _> = (0..64u128).map(|n| (key(n), value(n))).collect();
        let root = root(&mut store, &map);
        let mut calls = 0;
        assert!(matches!(
            visit_changes(
                &mut store,
                None,
                root,
                ChangeLimits::default(),
                |_, _, _| {
                    calls += 1;
                    Err(Error::Invalid("cancelled callback".into()))
                }
            ),
            Err(Error::Invalid(message)) if message == "cancelled callback"
        ));
        assert_eq!(calls, 1);
        let node = Node::decode(&store.bytes[&root.unwrap()]).unwrap();
        let missing = node.right.expect("fixture has a right subtree");
        store.bytes.remove(&missing);
        let mut calls = 0;
        assert!(
            matches!(visit_changes(&mut store,None,root,ChangeLimits::default(),|_,_,_|{calls+=1;Ok(())}),Err(Error::Missing(id)) if id==missing)
        );
        assert!(
            calls > 0,
            "valid early callbacks are not rolled back on a later failure"
        );
    }

    fn observation_chain(wanted: usize) -> Vec<ElementId> {
        use sha2::{Digest, Sha256};
        let mut keys = Vec::new();
        let mut priorities = Vec::new();
        let mut predecessors = Vec::new();
        let mut tails: Vec<usize> = Vec::new();
        for n in 0..100_000u128 {
            let k = key(n);
            let mut hash = Sha256::new();
            hash.update(b"bimv/treap-priority/v1\0");
            hash.update(k.as_bytes());
            let priority: [u8; 32] = hash.finalize().into();
            let position = tails.partition_point(|index| priorities[*index] < priority);
            let index = keys.len();
            keys.push(k);
            priorities.push(priority);
            predecessors.push(position.checked_sub(1).map(|previous| tails[previous]));
            if position == tails.len() {
                tails.push(index);
            } else {
                tails[position] = index;
            }
            if tails.len() == wanted {
                break;
            }
        }
        assert_eq!(tails.len(), wanted, "deterministic bounded priority search");
        let mut chain = Vec::new();
        let mut cursor = tails.last().copied();
        while let Some(index) = cursor {
            chain.push(keys[index]);
            cursor = predecessors[index];
        }
        chain.reverse();
        assert!(
            chain
                .windows(2)
                .all(|pair| pair[0] < pair[1] && tree::above(pair[0], pair[1]))
        );
        chain
    }
    fn observed_bound(before: Option<usize>, report: ChangeReport) -> Option<usize> {
        let skipped = (report.equal_subtrees_skipped > 0).then(|| {
            before
                .expect("a nonempty shared subtree requires nonempty baseline")
                .checked_add(report.max_positive_skipped_depth_shift)
                .expect("test depth arithmetic")
        });
        report
            .max_loaded_after_depth
            .into_iter()
            .chain(skipped)
            .max()
    }
    #[test]
    fn depth_observations_distinguish_empty_skipped_and_completely_loaded_targets() {
        let mut store = Memory::default();
        let map: BTreeMap<_, _> = (0..16u128).map(|n| (key(n), value(n))).collect();
        let full = root(&mut store, &map);
        let actual = tree::visit_in_order_report(&mut store, full, 16, |_, _, _| Ok(())).unwrap();
        let (_, empty) = run(&mut store, None, None);
        assert_eq!(empty.max_loaded_after_depth, None);
        assert_eq!(empty.max_positive_skipped_depth_shift, 0);
        assert_eq!(empty.equal_subtrees_skipped, 0);
        let (_, equal) = run(&mut store, full, full);
        assert_eq!(equal.max_loaded_after_depth, None);
        assert_eq!(equal.max_positive_skipped_depth_shift, 0);
        assert_eq!(equal.equal_subtrees_skipped, 1);
        assert_eq!(equal.nodes_read, 0);
        assert_eq!(observed_bound(actual.max_depth, equal), actual.max_depth);
        let (_, added) = run(&mut store, None, full);
        assert_eq!(added.equal_subtrees_skipped, 0);
        assert_eq!(added.max_loaded_after_depth, actual.max_depth);
        assert_eq!(observed_bound(None, added), actual.max_depth);
        let (_, removed) = run(&mut store, full, None);
        assert_eq!(removed.max_loaded_after_depth, None);
        assert_eq!(removed.equal_subtrees_skipped, 0);
        assert_eq!(observed_bound(actual.max_depth, removed), None);
    }
    #[test]
    fn virtual_partitions_do_not_redepth_a_deepest_leaf_target() {
        let mut store = Memory::default();
        let chain = observation_chain(tree::MAX_DEPTH + 1);
        let entries: Vec<_> = chain.iter().map(|k| (*k, value(1))).collect();
        let before = tree::build(&mut store, &entries).unwrap();
        let after = tree::build(&mut store, &entries[entries.len() - 1..]).unwrap();
        let initial =
            tree::visit_in_order_report(&mut store, before, entries.len(), |_, _, _| Ok(()))
                .unwrap();
        assert_eq!(initial.max_depth, Some(tree::MAX_DEPTH));
        let (changes, report) = run(&mut store, before, after);
        assert_eq!(changes.len(), tree::MAX_DEPTH);
        assert_eq!(report.max_loaded_after_depth, Some(0));
        assert_eq!(report.equal_subtrees_skipped, 0);
        assert_eq!(observed_bound(initial.max_depth, report), Some(0));
        let (_, reverse) = run(&mut store, after, before);
        assert_eq!(reverse.max_loaded_after_depth, Some(tree::MAX_DEPTH));
        assert_eq!(observed_bound(Some(0), reverse), Some(tree::MAX_DEPTH));
    }
    #[test]
    fn hidden_overdepth_tail_is_observed_as_a_positive_physical_shift() {
        let mut store = Memory::default();
        let chain = observation_chain(tree::MAX_DEPTH + 2);
        let entries: Vec<_> = chain[1..].iter().map(|k| (*k, value(1))).collect();
        let before = tree::build(&mut store, &entries).unwrap();
        let initial =
            tree::visit_in_order_report(&mut store, before, entries.len(), |_, _, _| Ok(()))
                .unwrap();
        assert_eq!(initial.max_depth, Some(tree::MAX_DEPTH));
        // Deliberately untrusted target; bypass the now-checked writer without
        // altering the valid inherited baseline or any canonical encoding.
        let after = Some(
            store
                .put(
                    &Node {
                        key: chain[0],
                        value: value(1),
                        left: None,
                        right: before,
                    }
                    .encode(),
                )
                .unwrap(),
        );
        let (changes, report) = run(&mut store, before, after);
        assert_eq!(changes, vec![(chain[0], None, Some(value(1)))]);
        assert!(report.equal_subtrees_skipped > 0);
        assert_eq!(report.max_positive_skipped_depth_shift, 1);
        assert_eq!(
            observed_bound(initial.max_depth, report),
            Some(tree::MAX_DEPTH + 1)
        );
        assert!(matches!(
            tree::visit_in_order_report(&mut store, after, usize::MAX, |_, _, _| Ok(())),
            Err(Error::Limit("persistent tree depth"))
        ));
        assert_eq!(
            tree::visit_in_order_report(&mut store, before, entries.len(), |_, _, _| Ok(()))
                .unwrap(),
            initial
        );
    }
    #[test]
    fn clipped_equal_views_measure_real_depth_and_not_virtual_interval_nesting() {
        let mut store = Memory::default();
        let subtree = root(
            &mut store,
            &[
                (key(10), value(1)),
                (key(20), value(2)),
                (key(30), value(3)),
            ]
            .into_iter()
            .collect(),
        );
        let mut walk = Walk {
            store: &mut store,
            visitor: |_: &mut Memory, _: ChangeEvent| Ok(()),
            limits: ChangeLimits::default(),
            report: ChangeReport::default(),
            pending: Vec::new(),
            previous: None,
        };
        let before = View {
            root: subtree,
            depth: 2,
            ..View::default()
        };
        let after = View {
            root: subtree,
            depth: 5,
            ..View::default()
        };
        walk.compare(
            before,
            after,
            Bounds {
                lower: Some(key(15)),
                upper: Some(key(25)),
            },
        )
        .unwrap();
        assert_eq!(walk.report.equal_subtrees_skipped, 1);
        assert_eq!(walk.report.max_positive_skipped_depth_shift, 3);
        assert_eq!(walk.report.max_loaded_after_depth, None);
        assert_eq!(walk.report.nodes_read, 0);
        walk.report = ChangeReport::default();
        walk.compare(
            after,
            before,
            Bounds {
                lower: Some(key(15)),
                upper: Some(key(25)),
            },
        )
        .unwrap();
        assert_eq!(walk.report.max_positive_skipped_depth_shift, 0);
        assert_eq!(walk.report.max_loaded_after_depth, None);
    }
}
