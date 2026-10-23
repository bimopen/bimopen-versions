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
use serde::Serialize;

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
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ChangeReport {
    pub nodes_read: u64,
    pub node_bytes: u64,
    pub work: u64,
    pub peak_pending_work: usize,
    /// Subtree comparisons skipped; no count of their unseen entries is claimed.
    pub equal_subtrees_skipped: u64,
    pub changes: usize,
    pub added: usize,
    pub removed: usize,
    pub modified: usize,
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
impl<O: Objects, F: FnMut(ElementId, Option<ContentId>, Option<ContentId>) -> Result<()>>
    Walk<'_, O, F>
{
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
    fn load(&mut self, view: View, id: ContentId) -> Result<Node> {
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
        Ok(node)
    }
    fn expose(&mut self, mut view: View, interval: Bounds) -> Result<Option<Exposed>> {
        while let Some(id) = view.root {
            let node = self.load(view, id)?;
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
            return Ok(());
        }
        let a = self.expose(before, interval)?;
        let b = self.expose(after, interval)?;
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
        (self.visitor)(key, before, after)?;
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
    visitor: impl FnMut(ElementId, Option<ContentId>, Option<ContentId>) -> Result<()>,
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
            let (reverse, _) = run(&mut store, b, a);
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
            visitor: |_, _, _| Ok(()),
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
                Bounds::default()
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
}
