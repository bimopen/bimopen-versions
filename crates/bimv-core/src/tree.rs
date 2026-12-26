// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use crate::codec::{self, Reader};
use crate::{ContentId, ElementId, Error, Result};
use sha2::{Digest, Sha256};

pub use crate::tree_changes::{
    ChangeEvent, ChangeLimits, ChangeReport, visit_changes, visit_changes_preflight,
};

pub const MAX_DEPTH: usize = 256;

/// Default additional structural reads used to prove that reshaped subtrees
/// still fit the fixed depth bound. These reads exclude ordinary edit paths.
pub const DEFAULT_MAX_SHAPE_READS: usize = 32_000_000;

/// Crate-private exact intrinsic edge height. Only verified construction or a
/// complete structural proof may associate this value with a content ID.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct ExactHeight(u16);
impl ExactHeight {
    pub(crate) fn leaf() -> Self {
        Self(0)
    }
    pub(crate) fn node(left: Option<Self>, right: Option<Self>) -> Option<Self> {
        match (left, right) {
            (None, None) => Some(Self::leaf()),
            _ => {
                let child = left.into_iter().chain(right).max()?;
                let edges = child.0.checked_add(1)?;
                (usize::from(edges) <= MAX_DEPTH).then_some(Self(edges))
            }
        }
    }
    pub(crate) fn edges(self) -> usize {
        usize::from(self.0)
    }
    pub(crate) fn fits_at(self, depth: usize) -> bool {
        depth
            .checked_add(self.edges())
            .is_some_and(|n| n <= MAX_DEPTH)
    }
}

/// Private advisory facts, never an input supplied by a portable caller.
/// Implementations must not hold a borrow or cache lock across object I/O.
pub(crate) trait ShapeProofs {
    fn lookup(&mut self, id: ContentId) -> Option<ExactHeight>;
    fn remember(&mut self, id: ContentId, height: ExactHeight);
    fn consistent(&self) -> bool;
}
struct NoShapeProofs;
impl ShapeProofs for NoShapeProofs {
    fn lookup(&mut self, _: ContentId) -> Option<ExactHeight> {
        None
    }
    fn remember(&mut self, _: ContentId, _: ExactHeight) {}
    fn consistent(&self) -> bool {
        true
    }
}
fn proof_health(proofs: &impl ShapeProofs) -> Result<()> {
    if proofs.consistent() {
        Ok(())
    } else {
        Err(Error::Integrity("inconsistent derived tree height".into()))
    }
}

/// A missing height is distinct from an empty child. Eviction cannot invent a
/// leaf or change a parent result; derive only when both child facts exist.
fn known_children(node: &Node, proofs: &mut impl ShapeProofs) -> Option<ExactHeight> {
    let left = match node.left {
        None => None,
        Some(id) => Some(proofs.lookup(id)?),
    };
    let right = match node.right {
        None => None,
        Some(id) => Some(proofs.lookup(id)?),
    };
    ExactHeight::node(left, right)
}
fn save_proven(
    store: &mut impl Objects,
    node: &Node,
    same_shape_height: Option<ExactHeight>,
    proofs: &mut impl ShapeProofs,
) -> Result<ContentId> {
    let height = same_shape_height.or_else(|| known_children(node, proofs));
    let id = node.save(store)?;
    if let Some(height) = height {
        proofs.remember(id, height);
    }
    Ok(id)
}

/// One operation's shared depth-proof allowance. It counts attempted nonempty
/// node fetches, not bytes, payload reads, caches or total process work. Reuse
/// one budget across a batch/atomic operation rather than resetting per edit.
#[derive(Debug)]
pub struct EditBudget {
    remaining: usize,
    reads: usize,
}
impl Default for EditBudget {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_SHAPE_READS)
    }
}
impl EditBudget {
    pub fn new(max_shape_node_reads: usize) -> Self {
        Self {
            remaining: max_shape_node_reads,
            reads: 0,
        }
    }
    pub fn shape_reads(&self) -> usize {
        self.reads
    }
    pub fn remaining_shape_reads(&self) -> usize {
        self.remaining
    }
    fn charge(&mut self) -> Result<()> {
        if self.remaining == 0 {
            return Err(Error::Limit("tree reshape verification reads"));
        }
        self.remaining -= 1;
        self.reads += 1;
        Ok(())
    }
}

/// Backend-neutral immutable object access. Implementations must verify content
/// hashes on reads and reject conflicting bytes under an existing identity.
/// These methods alone make no durability or identity-authentication claim.
pub trait Objects {
    fn get(&mut self, id: ContentId) -> Result<Vec<u8>>;
    fn put(&mut self, bytes: &[u8]) -> Result<ContentId>;
}

#[derive(Clone, Debug)]
pub(crate) struct Node {
    pub(crate) key: ElementId,
    pub(crate) value: ContentId,
    pub(crate) left: Option<ContentId>,
    pub(crate) right: Option<ContentId>,
}
impl Node {
    fn load(store: &mut impl Objects, id: ContentId) -> Result<Self> {
        let bytes = store.get(id)?;
        Self::decode(&bytes)
    }
    pub(crate) fn decode(bytes: &[u8]) -> Result<Self> {
        let mut r = Reader::new(bytes, codec::NODE)?;
        let node = Self {
            key: ElementId::from_bytes(r.array()?),
            value: ContentId::from_bytes(r.array()?),
            left: r.option()?,
            right: r.option()?,
        };
        r.finish()?;
        Ok(node)
    }
    pub(crate) fn encode(&self) -> Vec<u8> {
        let mut bytes = codec::header(codec::NODE);
        bytes.extend_from_slice(self.key.as_bytes());
        bytes.extend_from_slice(self.value.as_bytes());
        codec::put_option(&mut bytes, self.left);
        codec::put_option(&mut bytes, self.right);
        bytes
    }
    fn save(&self, store: &mut impl Objects) -> Result<ContentId> {
        store.put(&self.encode())
    }
}

fn priority(key: ElementId) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(b"bimv/treap-priority/v1\0");
    h.update(key.as_bytes());
    h.finalize().into()
}
pub(crate) type Rank = ([u8; 32], ElementId);

pub(crate) fn rank(key: ElementId) -> Rank {
    (priority(key), key)
}

pub(crate) fn above(a: ElementId, b: ElementId) -> bool {
    rank(a) < rank(b)
}
fn bounded(depth: usize) -> Result<()> {
    if depth > MAX_DEPTH {
        return Err(Error::Limit("persistent tree depth"));
    }
    Ok(())
}

pub fn get(
    store: &mut impl Objects,
    root: Option<ContentId>,
    key: ElementId,
) -> Result<Option<ContentId>> {
    get_with(root, key, |id| Node::load(store, id))
}

#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
pub(crate) const MAX_NODE_BYTES: usize = 118;

pub(crate) fn get_with(
    mut root: Option<ContentId>,
    key: ElementId,
    mut load: impl FnMut(ContentId) -> Result<Node>,
) -> Result<Option<ContentId>> {
    for _ in 0..=MAX_DEPTH {
        let Some(id) = root else {
            return Ok(None);
        };
        let node = load(id)?;
        match key.cmp(&node.key) {
            std::cmp::Ordering::Equal => return Ok(Some(node.value)),
            std::cmp::Ordering::Less => root = node.left,
            std::cmp::Ordering::Greater => root = node.right,
        }
    }
    if root.is_none() {
        Ok(None)
    } else {
        Err(Error::Limit("persistent tree depth"))
    }
}

fn split(
    store: &mut impl Objects,
    root: Option<ContentId>,
    key: ElementId,
    depth: usize,
    proofs: &mut impl ShapeProofs,
) -> Result<(Option<ContentId>, Option<ContentId>)> {
    let Some(id) = root else {
        return Ok((None, None));
    };
    bounded(depth)?;
    let mut node = Node::load(store, id)?;
    let old_children = (node.left, node.right);
    if node.key < key {
        let (left, right) = split(store, node.right, key, depth + 1, proofs)?;
        node.right = left;
        let height = if old_children == (node.left, node.right) {
            proofs.lookup(id)
        } else {
            None
        };
        Ok((Some(save_proven(store, &node, height, proofs)?), right))
    } else {
        let (left, right) = split(store, node.left, key, depth + 1, proofs)?;
        node.left = right;
        let height = if old_children == (node.left, node.right) {
            proofs.lookup(id)
        } else {
            None
        };
        Ok((left, Some(save_proven(store, &node, height, proofs)?)))
    }
}
fn join(
    store: &mut impl Objects,
    left: Option<ContentId>,
    right: Option<ContentId>,
    depth: usize,
    proofs: &mut impl ShapeProofs,
) -> Result<Option<ContentId>> {
    let (Some(l), Some(r)) = (left, right) else {
        return Ok(left.or(right));
    };
    bounded(depth)?;
    let mut a = Node::load(store, l)?;
    let mut b = Node::load(store, r)?;
    if above(a.key, b.key) {
        a.right = join(store, a.right, right, depth + 1, proofs)?;
        Ok(Some(save_proven(store, &a, None, proofs)?))
    } else {
        b.left = join(store, left, b.left, depth + 1, proofs)?;
        Ok(Some(save_proven(store, &b, None, proofs)?))
    }
}

/// Set one key with the default proof budget and no trusted advisory cache.
/// A valid inherited tree is required. Topology-preserving edits remain path
/// only; structural edits can inspect complete affected subtrees.
pub fn set(
    store: &mut impl Objects,
    root: Option<ContentId>,
    key: ElementId,
    value: Option<ContentId>,
) -> Result<Option<ContentId>> {
    set_with_budget(store, root, key, value, &mut EditBudget::default())
}

/// Like set, with a shared operation budget. Failed portable writes can leave
/// unreachable immutable objects; publish no root on failure. Native callers
/// must abort the surrounding transaction after any error.
pub fn set_with_budget(
    store: &mut impl Objects,
    root: Option<ContentId>,
    key: ElementId,
    value: Option<ContentId>,
    budget: &mut EditBudget,
) -> Result<Option<ContentId>> {
    set_with_proofs(store, root, key, value, budget, &mut NoShapeProofs)
}

pub(crate) fn set_with_proofs(
    store: &mut impl Objects,
    root: Option<ContentId>,
    key: ElementId,
    value: Option<ContentId>,
    budget: &mut EditBudget,
    proofs: &mut impl ShapeProofs,
) -> Result<Option<ContentId>> {
    proof_health(proofs)?;
    let result = set_at(store, root, key, value, 0, budget, proofs)?;
    proof_health(proofs)?;
    Ok(result.root)
}

/// Replace values at a strictly ordered set of existing keys. Shared paths
/// are visited once. The existing topology and unchanged subtrees are kept.
/// The caller checks all preimages first and aborts its write on any error.
#[cfg(any(test, all(feature = "native-store", not(target_family = "wasm"))))]
pub(crate) fn replace_existing_sorted(
    store: &mut impl Objects,
    root: Option<ContentId>,
    replacements: &[(ElementId, ContentId)],
    proofs: &mut impl ShapeProofs,
) -> Result<Option<ContentId>> {
    if replacements.windows(2).any(|pair| pair[0].0 >= pair[1].0) {
        return Err(Error::Invalid(
            "tree replacements must have strictly ordered keys".into(),
        ));
    }
    struct Walk<'a, O, P> {
        store: &'a mut O,
        proofs: &'a mut P,
    }
    impl<O: Objects, P: ShapeProofs> Walk<'_, O, P> {
        fn visit(
            &mut self,
            root: Option<ContentId>,
            replacements: &[(ElementId, ContentId)],
            depth: usize,
            lower: Option<ElementId>,
            upper: Option<ElementId>,
            parent: Option<ElementId>,
        ) -> Result<Option<ContentId>> {
            if replacements.is_empty() {
                return Ok(root);
            }
            let id = root.ok_or_else(|| {
                Error::Integrity("missing tree key during value replacement".into())
            })?;
            bounded(depth)?;
            let mut node = Node::load(self.store, id)?;
            if lower.is_some_and(|key| node.key <= key)
                || upper.is_some_and(|key| node.key >= key)
                || parent.is_some_and(|key| !above(key, node.key))
            {
                return Err(Error::Integrity("invalid persistent tree order".into()));
            }
            let pivot = replacements.partition_point(|(key, _)| *key < node.key);
            let (left, right) = replacements.split_at(pivot);
            let (value, right) = match right.split_first() {
                Some(((key, value), remaining)) if *key == node.key => (*value, remaining),
                _ => (node.value, right),
            };
            let key = Some(node.key);
            let left = self.visit(node.left, left, depth + 1, lower, key, key)?;
            let right = self.visit(node.right, right, depth + 1, key, upper, key)?;
            if (node.left, node.right, node.value) == (left, right, value) {
                return Ok(Some(id));
            }
            (node.left, node.right, node.value) = (left, right, value);
            let height = self.proofs.lookup(id);
            Ok(Some(save_proven(self.store, &node, height, self.proofs)?))
        }
    }
    proof_health(proofs)?;
    let root = Walk { store, proofs }.visit(root, replacements, 0, None, None, None)?;
    proof_health(proofs)?;
    Ok(root)
}

/// Resolve exact child heights bottom-up. A trusted hit checks its intrinsic
/// height at the NEW physical placement; it is never an old absolute depth.
/// Only actual nonempty proof fetches spend the existing shared allowance.
fn prove_depth(
    store: &mut impl Objects,
    root: Option<ContentId>,
    depth: usize,
    budget: &mut EditBudget,
    proofs: &mut impl ShapeProofs,
) -> Result<Option<ExactHeight>> {
    let Some(id) = root else { return Ok(None) };
    bounded(depth)?;
    if let Some(height) = proofs.lookup(id) {
        if !height.fits_at(depth) {
            return Err(Error::Limit("persistent tree depth"));
        }
        return Ok(Some(height));
    }
    budget.charge()?;
    let node = Node::load(store, id)?;
    let left = prove_depth(store, node.left, depth + 1, budget, proofs)?;
    let right = prove_depth(store, node.right, depth + 1, budget, proofs)?;
    let height = ExactHeight::node(left, right).ok_or(Error::Limit("persistent tree depth"))?;
    if !height.fits_at(depth) {
        return Err(Error::Limit("persistent tree depth"));
    }
    proofs.remember(id, height);
    Ok(Some(height))
}
struct EditResult {
    root: Option<ContentId>,
    same_shape: bool,
}
fn set_at(
    store: &mut impl Objects,
    root: Option<ContentId>,
    key: ElementId,
    value: Option<ContentId>,
    depth: usize,
    budget: &mut EditBudget,
    proofs: &mut impl ShapeProofs,
) -> Result<EditResult> {
    let Some(id) = root else {
        let Some(value) = value else {
            return Ok(EditResult {
                root: None,
                same_shape: true,
            });
        };
        bounded(depth)?;
        let node = Node {
            key,
            value,
            left: None,
            right: None,
        };
        return Ok(EditResult {
            root: Some(save_proven(
                store,
                &node,
                Some(ExactHeight::leaf()),
                proofs,
            )?),
            same_shape: false,
        });
    };
    bounded(depth)?;
    let mut node = Node::load(store, id)?;
    if node.key == key {
        return match value {
            None => match (node.left, node.right) {
                (None, child) | (child, None) => Ok(EditResult {
                    root: child,
                    same_shape: false,
                }),
                (Some(left), Some(right)) => {
                    let root = join(store, Some(left), Some(right), depth, proofs)?;
                    prove_depth(store, root, depth, budget, proofs)?;
                    Ok(EditResult {
                        root,
                        same_shape: false,
                    })
                }
            },
            Some(value) if value == node.value => Ok(EditResult {
                root: Some(id),
                same_shape: true,
            }),
            Some(value) => {
                node.value = value;
                let old_height = proofs.lookup(id);
                Ok(EditResult {
                    root: Some(save_proven(store, &node, old_height, proofs)?),
                    same_shape: true,
                })
            }
        };
    }
    if let Some(value) = value
        && above(key, node.key)
    {
        let (left, right) = split(store, root, key, depth + 1, proofs)?;
        // Carry exact results directly: bounded cache admission can decline or
        // evict either child while proving the other child.
        let left_height = prove_depth(store, left, depth + 1, budget, proofs)?;
        let right_height = prove_depth(store, right, depth + 1, budget, proofs)?;
        let height = ExactHeight::node(left_height, right_height)
            .ok_or(Error::Limit("persistent tree depth"))?;
        let node = Node {
            key,
            value,
            left,
            right,
        };
        return Ok(EditResult {
            root: Some(save_proven(store, &node, Some(height), proofs)?),
            same_shape: false,
        });
    }
    let result = if key < node.key {
        let result = set_at(store, node.left, key, value, depth + 1, budget, proofs)?;
        node.left = result.root;
        result
    } else {
        let result = set_at(store, node.right, key, value, depth + 1, budget, proofs)?;
        node.right = result.root;
        result
    };
    let old_height = if result.same_shape {
        proofs.lookup(id)
    } else {
        None
    };
    Ok(EditResult {
        root: Some(save_proven(store, &node, old_height, proofs)?),
        same_shape: result.same_shape,
    })
}

/// Completed structural observations from a complete successful tree walk.
/// This report is not a retained-closure, authorization or adoption certificate.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TreeReadReport {
    pub records: usize,
    /// Actual maximum physical node depth; empty is None and a leaf is Some(0).
    pub max_depth: Option<usize>,
}

/// Visit entries using the same complete walker, returning only their count.
/// See [`visit_in_order_report`] for validation and provisional callback rules.
pub fn visit_in_order<O: Objects>(
    store: &mut O,
    root: Option<ContentId>,
    max_records: usize,
    visitor: impl FnMut(&mut O, ElementId, ContentId) -> Result<()>,
) -> Result<usize> {
    visit_in_order_report(store, root, max_records, visitor).map(|report| report.records)
}

/// Visit immutable tree entries in strictly increasing key order.
///
/// Traversal uses O([`MAX_DEPTH`]) frames and checks ancestor key
/// bounds, treap priorities and total entry count. The bounds and increasing
/// order also reject repeated subtrees and cycles without an O(n) visited set.
/// `Objects` must enforce its content-hash read contract. The callback can use
/// the same store to read the value object; it must not mutate the traversed
/// tree. Earlier callbacks are not rolled back if a later entry fails.
///
/// The completed report additionally observes physical maximum depth without
/// another traversal. On failure no report is returned; prior callbacks remain
/// provisional. It cannot establish an independently trusted baseline token.
pub fn visit_in_order_report<O: Objects>(
    store: &mut O,
    root: Option<ContentId>,
    max_records: usize,
    visitor: impl FnMut(&mut O, ElementId, ContentId) -> Result<()>,
) -> Result<TreeReadReport> {
    visit_in_order_report_with(store, root, max_records, Node::load, visitor)
}

pub(crate) fn visit_in_order_report_with<O>(
    store: &mut O,
    root: Option<ContentId>,
    max_records: usize,
    load: impl FnMut(&mut O, ContentId) -> Result<Node>,
    mut visitor: impl FnMut(&mut O, ElementId, ContentId) -> Result<()>,
) -> Result<TreeReadReport> {
    struct Walk<'a, O, L, F> {
        store: &'a mut O,
        load: L,
        visitor: &'a mut F,
        max_records: usize,
        count: usize,
        max_depth: Option<usize>,
        previous: Option<ElementId>,
    }
    impl<O, L, F> Walk<'_, O, L, F>
    where
        L: FnMut(&mut O, ContentId) -> Result<Node>,
        F: FnMut(&mut O, ElementId, ContentId) -> Result<()>,
    {
        fn visit(
            &mut self,
            root: Option<ContentId>,
            lower: Option<ElementId>,
            upper: Option<ElementId>,
            parent: Option<Rank>,
            depth: usize,
        ) -> Result<()> {
            let Some(id) = root else { return Ok(()) };
            bounded(depth)?;
            let node = (self.load)(self.store, id)?;
            let rank = rank(node.key);
            if lower.is_some_and(|key| node.key <= key)
                || upper.is_some_and(|key| node.key >= key)
                || parent.is_some_and(|parent_rank| parent_rank >= rank)
            {
                return Err(Error::Integrity("invalid persistent tree order".into()));
            }
            self.max_depth = Some(self.max_depth.map_or(depth, |maximum| maximum.max(depth)));
            self.visit(node.left, lower, Some(node.key), Some(rank), depth + 1)?;
            if self.previous.is_some_and(|key| node.key <= key) {
                return Err(Error::Integrity("duplicate or unordered tree key".into()));
            }
            if self.count >= self.max_records {
                return Err(Error::Limit("record count"));
            }
            (self.visitor)(self.store, node.key, node.value)?;
            self.count += 1;
            self.previous = Some(node.key);
            self.visit(node.right, Some(node.key), upper, Some(rank), depth + 1)
        }
    }
    let mut walk = Walk {
        store,
        load,
        visitor: &mut visitor,
        max_records,
        count: 0,
        max_depth: None,
        previous: None,
    };
    walk.visit(root, None, None, None, 0)?;
    Ok(TreeReadReport {
        records: walk.count,
        max_depth: walk.max_depth,
    })
}

/// Build an empty model from strictly sorted keys. The output tree is
/// deterministic regardless of insertion history.
pub fn build(
    store: &mut impl Objects,
    entries: &[(ElementId, ContentId)],
) -> Result<Option<ContentId>> {
    build_with_proofs(store, entries, &mut NoShapeProofs)
}
pub(crate) fn build_with_proofs(
    store: &mut impl Objects,
    entries: &[(ElementId, ContentId)],
    proofs: &mut impl ShapeProofs,
) -> Result<Option<ContentId>> {
    build_sorted_with_proofs(store, entries.iter().copied().map(Ok), proofs)
}

/// Build the same deterministic tree from an ordered stream while retaining
/// only the live right spine. A native caller must abort its write transaction
/// if the iterator or validation fails.
pub(crate) fn build_sorted_with_proofs(
    store: &mut impl Objects,
    entries: impl IntoIterator<Item = Result<(ElementId, ContentId)>>,
    proofs: &mut impl ShapeProofs,
) -> Result<Option<ContentId>> {
    let mut builder = SortedTreeBuilder::new();
    for entry in entries {
        let (key, value) = entry?;
        builder.push(store, key, value, proofs)?;
    }
    builder.finish(store, proofs)
}

struct PendingStreamNode {
    node: StreamNode,
    priority: [u8; 32],
}

/// Stateful ordered tree builder for storage-backed callers that need to
/// create each value blob immediately before adding it. It retains only the
/// live right spine, bounded by the persistent tree depth.
pub(crate) struct SortedTreeBuilder {
    spine: Vec<PendingStreamNode>,
    previous: Option<ElementId>,
}

impl SortedTreeBuilder {
    pub(crate) fn new() -> Self {
        Self {
            spine: Vec::with_capacity(MAX_DEPTH + 1),
            previous: None,
        }
    }

    pub(crate) fn push(
        &mut self,
        store: &mut impl Objects,
        key: ElementId,
        value: ContentId,
        proofs: &mut impl ShapeProofs,
    ) -> Result<()> {
        proof_health(proofs)?;
        if self.previous.is_some_and(|last| last >= key) {
            return Err(Error::Invalid(
                "bulk tree keys must be strictly sorted".into(),
            ));
        }
        self.previous = Some(key);
        let p = priority(key);
        let mut left = None;
        while self
            .spine
            .last()
            .is_some_and(|top| (top.priority, top.node.key) > (p, key))
        {
            left = save_stream_node(
                store,
                self.spine.pop().expect("stack top was checked").node,
                left,
                proofs,
            )?;
        }
        if self.spine.len() > MAX_DEPTH {
            return Err(Error::Limit("persistent tree depth"));
        }
        self.spine.push(PendingStreamNode {
            node: StreamNode { key, value, left },
            priority: p,
        });
        Ok(())
    }

    pub(crate) fn finish(
        mut self,
        store: &mut impl Objects,
        proofs: &mut impl ShapeProofs,
    ) -> Result<Option<ContentId>> {
        proof_health(proofs)?;
        let mut root = None;
        while let Some(node) = self.spine.pop() {
            root = save_stream_node(store, node.node, root, proofs)?;
        }
        proof_health(proofs)?;
        Ok(root.map(|(id, _)| id))
    }
}

fn save_stream_node(
    store: &mut impl Objects,
    node: StreamNode,
    right: Option<(ContentId, ExactHeight)>,
    proofs: &mut impl ShapeProofs,
) -> Result<Option<(ContentId, ExactHeight)>> {
    let height = ExactHeight::node(
        node.left.map(|(_, height)| height),
        right.map(|(_, height)| height),
    )
    .ok_or(Error::Limit("persistent tree depth"))?;
    let id = save_proven(
        store,
        &Node {
            key: node.key,
            value: node.value,
            left: node.left.map(|(id, _)| id),
            right: right.map(|(id, _)| id),
        },
        Some(height),
        proofs,
    )?;
    Ok(Some((id, height)))
}

struct StreamNode {
    key: ElementId,
    value: ContentId,
    left: Option<(ContentId, ExactHeight)>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, HashMap};

    #[derive(Default)]
    struct Memory {
        objects: HashMap<ContentId, Vec<u8>>,
        reads: usize,
        writes: usize,
    }
    impl Objects for Memory {
        fn get(&mut self, id: ContentId) -> Result<Vec<u8>> {
            self.reads += 1;
            self.objects.get(&id).cloned().ok_or(Error::Missing(id))
        }
        fn put(&mut self, bytes: &[u8]) -> Result<ContentId> {
            self.writes += 1;
            let id = ContentId::hash(bytes);
            self.objects.entry(id).or_insert_with(|| bytes.to_vec());
            Ok(id)
        }
    }
    fn key(n: u128) -> ElementId {
        ElementId::from_bytes(n.to_be_bytes())
    }
    fn value(n: u128) -> ContentId {
        ContentId::hash(&n.to_be_bytes())
    }

    #[test]
    fn deterministic_shape_independent_of_insertion_order() {
        let mut a = Memory::default();
        let mut b = Memory::default();
        let mut first = None;
        let mut second = None;
        for n in 0..200 {
            first = set(&mut a, first, key(n), Some(value(n))).unwrap();
        }
        for n in (0..200).rev() {
            second = set(&mut b, second, key(n), Some(value(n))).unwrap();
        }
        assert_eq!(first, second);
        let old = first;
        for n in (0..200).step_by(3) {
            first = set(&mut a, first, key(n), None).unwrap();
            second = set(&mut b, second, key(n), None).unwrap();
        }
        assert_eq!(first, second);
        for n in 0..200 {
            assert_eq!(get(&mut a, old, key(n)).unwrap(), Some(value(n)));
            assert_eq!(
                get(&mut a, first, key(n)).unwrap(),
                (n % 3 != 0).then(|| value(n))
            );
        }
    }
    #[test]
    fn grouped_value_replacement_matches_sequential_edits_with_fewer_writes() {
        let mut grouped = Memory::default();
        let entries: Vec<_> = (0..256).map(|id| (key(id), value(id))).collect();
        let original = build(&mut grouped, &entries).unwrap();
        let replacements: Vec<_> = (32..96).map(|id| (key(id), value(id + 256))).collect();
        let mut sequential = Memory {
            objects: grouped.objects.clone(),
            ..Memory::default()
        };
        let mut expected = original;
        for &(key, value) in &replacements {
            expected = set(&mut sequential, expected, key, Some(value)).unwrap();
        }
        grouped.writes = 0;
        let result =
            replace_existing_sorted(&mut grouped, original, &replacements, &mut NoShapeProofs)
                .unwrap();
        assert_eq!(result, expected);
        assert!(grouped.writes < sequential.writes);
        assert_eq!(
            get(&mut grouped, original, key(48)).unwrap(),
            Some(value(48))
        );
        grouped.writes = 0;
        assert_eq!(
            replace_existing_sorted(&mut grouped, result, &replacements, &mut NoShapeProofs)
                .unwrap(),
            result
        );
        assert_eq!(grouped.writes, 0);
        assert!(matches!(
            replace_existing_sorted(
                &mut grouped,
                original,
                &[(key(999), value(0))],
                &mut NoShapeProofs
            ),
            Err(Error::Integrity(_))
        ));
    }

    #[test]
    fn randomized_edits_match_ordered_map_and_keep_old_roots() {
        let mut store = Memory::default();
        let mut root = None;
        let mut reference = BTreeMap::new();
        let mut seed = 0xaabbccdd_u64;
        for step in 0..3000 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            let n = (seed >> 24) % 250;
            let key = key(n as u128);
            let new = (seed & 7 != 0).then(|| value(step));
            root = set(&mut store, root, key, new).unwrap();
            if let Some(v) = new {
                reference.insert(key, v);
            } else {
                reference.remove(&key);
            }
            if step % 100 == 0 {
                for n in 0..250 {
                    let key = super::tests::key(n);
                    assert_eq!(
                        get(&mut store, root, key).unwrap(),
                        reference.get(&key).copied()
                    );
                }
            }
        }
    }
    #[test]
    fn bulk_build_matches_incremental_shape_and_writes_only_final_nodes() {
        let mut a = Memory::default();
        let mut b = Memory::default();
        let mut root = None;
        let entries: Vec<_> = (0..1000).map(|n| (key(n), value(n))).collect();
        for &(key, value) in &entries {
            root = set(&mut a, root, key, Some(value)).unwrap();
        }
        let bulk = build(&mut b, &entries).unwrap();
        assert_eq!(root, bulk);
        assert_eq!(b.writes, entries.len());
        assert!(build(&mut b, &[(key(1), value(1)), (key(1), value(2))]).is_err());
        assert!(build(&mut b, &[(key(2), value(2)), (key(1), value(1))]).is_err());
    }
    #[test]
    fn streaming_bulk_build_matches_root_and_rejects_late_invalid_rows() {
        let mut expected_store = Memory::default();
        let mut streamed_store = Memory::default();
        let entries: Vec<_> = (0..4096).map(|n| (key(n), value(n))).collect();
        let expected = build(&mut expected_store, &entries).unwrap();
        let streamed = build_sorted_with_proofs(
            &mut streamed_store,
            (0..4096).map(|n| Ok((key(n), value(n)))),
            &mut NoShapeProofs,
        )
        .unwrap();
        assert_eq!(streamed, expected);
        assert_eq!(streamed_store.objects, expected_store.objects);

        let mut failed_store = Memory::default();
        let rows = [
            Ok((key(1), value(1))),
            Ok((key(2), value(2))),
            Err(Error::Limit("test")),
        ];
        assert!(build_sorted_with_proofs(&mut failed_store, rows, &mut NoShapeProofs).is_err());
        assert!(failed_store.objects.len() <= 2);

        assert!(
            build_sorted_with_proofs(
                &mut Memory::default(),
                [Ok((key(1), value(1))), Ok((key(1), value(2)))],
                &mut NoShapeProofs,
            )
            .is_err()
        );
    }
    #[test]
    fn canonical_node_vector_preserves_large_identifiers() {
        let mut store = Memory::default();
        let root = set(
            &mut store,
            None,
            ElementId::from_bytes([255; 16]),
            Some(ContentId::from_bytes([7; 32])),
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            root.to_string(),
            "672ea833cf5d47c0e96b2303d62bc6b4175cef700a633437bb5108c8fc4af0c5"
        );
        assert_eq!(
            hex::encode(store.objects.get(&root).unwrap()),
            "47420101ffffffffffffffffffffffffffffffff07070707070707070707070707070707070707070707070707070707070707070000"
        );
    }
    #[test]
    fn single_update_is_incremental() {
        let mut store = Memory::default();
        let mut root = None;
        for n in 0..10_000 {
            root = set(&mut store, root, key(n), Some(value(n))).unwrap();
        }
        store.reads = 0;
        store.writes = 0;
        let next = set(&mut store, root, key(5000), Some(value(90_000))).unwrap();
        assert_ne!(root, next);
        assert!(store.reads < 128);
        assert!(store.writes < 128);
        assert_eq!(get(&mut store, root, key(5000)).unwrap(), Some(value(5000)));
    }
    #[test]
    fn visitor_rejects_reused_subtrees_duplicate_keys_and_wrong_priorities() {
        let mut store = Memory::default();
        let child = Node {
            key: key(10),
            value: value(10),
            left: None,
            right: None,
        }
        .save(&mut store)
        .unwrap();
        let root = Node {
            key: key(20),
            value: value(20),
            left: Some(child),
            right: Some(child),
        }
        .save(&mut store)
        .unwrap();
        assert!(matches!(
            visit_in_order(&mut store, Some(root), 10, |_, _, _| Ok(())),
            Err(Error::Integrity(_))
        ));
        let duplicate = Node {
            key: key(10),
            value: value(20),
            left: Some(child),
            right: None,
        }
        .save(&mut store)
        .unwrap();
        assert!(matches!(
            visit_in_order(&mut store, Some(duplicate), 10, |_, _, _| Ok(())),
            Err(Error::Integrity(_))
        ));
        let (parent, child_key) = if above(key(1), key(2)) {
            (key(2), key(1))
        } else {
            (key(1), key(2))
        };
        let child = Node {
            key: child_key,
            value: value(10),
            left: None,
            right: None,
        }
        .save(&mut store)
        .unwrap();
        let root = Node {
            key: parent,
            value: value(20),
            left: (child_key < parent).then_some(child),
            right: (child_key > parent).then_some(child),
        }
        .save(&mut store)
        .unwrap();
        assert!(matches!(
            visit_in_order(&mut store, Some(root), 10, |_, _, _| Ok(())),
            Err(Error::Integrity(_))
        ));
    }
    #[test]
    fn visitor_rejects_a_cyclic_provider_without_unbounded_work() {
        // A real content-addressed cycle would violate the hash contract.
        // Deliberately bypass that contract to exercise structural defenses too.
        let mut store = Memory::default();
        let id = ContentId::from_bytes([99; 32]);
        store.objects.insert(
            id,
            Node {
                key: key(1),
                value: value(1),
                left: None,
                right: Some(id),
            }
            .encode(),
        );
        assert!(matches!(
            visit_in_order(&mut store, Some(id), usize::MAX, |_, _, _| Ok(())),
            Err(Error::Integrity(_))
        ));
        assert_eq!(store.reads, 2);
    }
    #[test]
    fn visitor_bounds_a_valid_but_excessively_deep_chain() {
        // Find a deterministic increasing subsequence of priority hashes. Its
        // keys and priorities both increase, producing a valid right-only treap
        // whose excessive depth must fail independently of record-count limits.
        let mut entries = Vec::new();
        let mut tails: Vec<usize> = Vec::new();
        let mut previous = Vec::new();
        let mut priorities = Vec::new();
        for n in 0..100_000u128 {
            let k = key(n);
            let p = priority(k);
            let position = tails.partition_point(|&index| priorities[index] < p);
            let index = entries.len();
            entries.push(k);
            priorities.push(p);
            previous.push(position.checked_sub(1).map(|prior| tails[prior]));
            if position == tails.len() {
                tails.push(index);
            } else {
                tails[position] = index;
            }
            if tails.len() == MAX_DEPTH + 2 {
                break;
            }
        }
        assert_eq!(tails.len(), MAX_DEPTH + 2);
        let mut sequence = Vec::new();
        let mut cursor = tails.last().copied();
        while let Some(index) = cursor {
            sequence.push(entries[index]);
            cursor = previous[index];
        }
        let mut store = Memory::default();
        let mut root = None;
        for k in sequence {
            root = Some(
                Node {
                    key: k,
                    value: value(0),
                    left: None,
                    right: root,
                }
                .save(&mut store)
                .unwrap(),
            );
        }
        assert!(matches!(
            visit_in_order(&mut store, root, usize::MAX, |_, _, _| Ok(())),
            Err(Error::Limit("persistent tree depth"))
        ));
    }
}

#[cfg(test)]
mod depth_observation_tests {
    use super::*;
    use std::collections::BTreeMap;
    #[derive(Default)]
    struct Memory {
        bytes: BTreeMap<ContentId, Vec<u8>>,
        reads: usize,
    }
    impl Objects for Memory {
        fn get(&mut self, id: ContentId) -> Result<Vec<u8>> {
            self.reads += 1;
            let bytes = self.bytes.get(&id).ok_or(Error::Missing(id))?;
            if ContentId::hash(bytes) != id {
                return Err(Error::Integrity("test object hash".into()));
            }
            Ok(bytes.clone())
        }
        fn put(&mut self, bytes: &[u8]) -> Result<ContentId> {
            let id = ContentId::hash(bytes);
            self.bytes.insert(id, bytes.to_vec());
            Ok(id)
        }
    }
    fn key(n: u128) -> ElementId {
        ElementId::from_bytes(n.to_be_bytes())
    }
    #[test]
    fn complete_depth_report_preserves_the_single_count_walker() {
        let mut memory = Memory::default();
        assert_eq!(
            visit_in_order_report(&mut memory, None, 0, |_, _, _| Ok(())).unwrap(),
            TreeReadReport::default()
        );
        let value = ContentId::hash(b"opaque identifier");
        let leaf = build(&mut memory, &[(key(1), value)]).unwrap();
        assert_eq!(
            visit_in_order_report(&mut memory, leaf, 1, |_, _, _| Ok(())).unwrap(),
            TreeReadReport {
                records: 1,
                max_depth: Some(0)
            }
        );
        let root = build(
            &mut memory,
            &[(key(1), value), (key(2), value), (key(3), value)],
        )
        .unwrap();
        memory.reads = 0;
        let report = visit_in_order_report(&mut memory, root, 3, |_, _, _| Ok(())).unwrap();
        assert_eq!(
            report,
            TreeReadReport {
                records: 3,
                max_depth: Some(1)
            }
        );
        assert_eq!(
            memory.reads, 3,
            "observing depth must not trigger a second walk"
        );
        memory.reads = 0;
        assert_eq!(
            visit_in_order(&mut memory, root, 3, |_, _, _| Ok(())).unwrap(),
            report.records
        );
        assert_eq!(
            memory.reads, 3,
            "count-only compatibility wrapper must share one walker"
        );
        assert!(matches!(
            visit_in_order_report(&mut memory, root, 2, |_, _, _| Ok(())),
            Err(Error::Limit("record count"))
        ));
        assert!(
            matches!(visit_in_order_report(&mut memory, root, 3, |_, _, _| Err(Error::Invalid("cancelled".into()))), Err(Error::Invalid(message)) if message == "cancelled")
        );
        memory.bytes.remove(&root.unwrap());
        assert!(matches!(
            visit_in_order_report(&mut memory, root, 3, |_, _, _| Ok(())),
            Err(Error::Missing(_))
        ));
    }
}
