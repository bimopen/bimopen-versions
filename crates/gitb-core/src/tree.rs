// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use crate::codec::{self, Reader};
use crate::{ContentId, ElementId, Error, Result};
use sha2::{Digest, Sha256};

pub const MAX_DEPTH: usize = 256;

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
    h.update(b"gitb/treap-priority/v1\0");
    h.update(key.as_bytes());
    h.finalize().into()
}
pub(crate) fn above(a: ElementId, b: ElementId) -> bool {
    (priority(a), a) < (priority(b), b)
}
fn bounded(depth: usize) -> Result<()> {
    if depth > MAX_DEPTH {
        return Err(Error::Limit("persistent tree depth"));
    }
    Ok(())
}

pub fn get(
    store: &mut impl Objects,
    mut root: Option<ContentId>,
    key: ElementId,
) -> Result<Option<ContentId>> {
    for _ in 0..=MAX_DEPTH {
        let Some(id) = root else {
            return Ok(None);
        };
        let node = Node::load(store, id)?;
        match key.cmp(&node.key) {
            std::cmp::Ordering::Equal => return Ok(Some(node.value)),
            std::cmp::Ordering::Less => root = node.left,
            std::cmp::Ordering::Greater => root = node.right,
        }
    }
    Err(Error::Limit("persistent tree depth"))
}

fn split(
    store: &mut impl Objects,
    root: Option<ContentId>,
    key: ElementId,
    depth: usize,
) -> Result<(Option<ContentId>, Option<ContentId>)> {
    bounded(depth)?;
    let Some(id) = root else {
        return Ok((None, None));
    };
    let mut node = Node::load(store, id)?;
    if node.key < key {
        let (left, right) = split(store, node.right, key, depth + 1)?;
        node.right = left;
        Ok((Some(node.save(store)?), right))
    } else {
        let (left, right) = split(store, node.left, key, depth + 1)?;
        node.left = right;
        Ok((left, Some(node.save(store)?)))
    }
}

fn join(
    store: &mut impl Objects,
    left: Option<ContentId>,
    right: Option<ContentId>,
    depth: usize,
) -> Result<Option<ContentId>> {
    bounded(depth)?;
    let (Some(l), Some(r)) = (left, right) else {
        return Ok(left.or(right));
    };
    let mut a = Node::load(store, l)?;
    let mut b = Node::load(store, r)?;
    if above(a.key, b.key) {
        a.right = join(store, a.right, right, depth + 1)?;
        Ok(Some(a.save(store)?))
    } else {
        b.left = join(store, left, b.left, depth + 1)?;
        Ok(Some(b.save(store)?))
    }
}

pub fn set(
    store: &mut impl Objects,
    root: Option<ContentId>,
    key: ElementId,
    value: Option<ContentId>,
) -> Result<Option<ContentId>> {
    set_at(store, root, key, value, 0)
}
fn set_at(
    store: &mut impl Objects,
    root: Option<ContentId>,
    key: ElementId,
    value: Option<ContentId>,
    depth: usize,
) -> Result<Option<ContentId>> {
    bounded(depth)?;
    let Some(id) = root else {
        return value
            .map(|value| {
                Node {
                    key,
                    value,
                    left: None,
                    right: None,
                }
                .save(store)
            })
            .transpose();
    };
    let mut node = Node::load(store, id)?;
    if node.key == key {
        return match value {
            None => join(store, node.left, node.right, depth + 1),
            Some(value) if value == node.value => Ok(Some(id)),
            Some(value) => {
                node.value = value;
                Ok(Some(node.save(store)?))
            }
        };
    }
    if let Some(value) = value
        && above(key, node.key)
    {
        let (left, right) = split(store, root, key, depth + 1)?;
        return Ok(Some(
            Node {
                key,
                value,
                left,
                right,
            }
            .save(store)?,
        ));
    }

    if key < node.key {
        node.left = set_at(store, node.left, key, value, depth + 1)?;
    } else {
        node.right = set_at(store, node.right, key, value, depth + 1)?;
    }
    Ok(Some(node.save(store)?))
}

/// Build an empty model from strictly sorted keys without storing intermediate
/// roots for each insertion. Memory and writes are O(number of changed keys).
pub fn build(
    store: &mut impl Objects,
    entries: &[(ElementId, ContentId)],
) -> Result<Option<ContentId>> {
    if entries.is_empty() {
        return Ok(None);
    }
    if entries.windows(2).any(|w| w[0].0 >= w[1].0) {
        return Err(Error::Invalid(
            "bulk tree keys must be strictly sorted".into(),
        ));
    }
    struct Pending {
        node: Node,
        left: Option<usize>,
        right: Option<usize>,
        priority: [u8; 32],
    }
    let mut nodes: Vec<Pending> = Vec::with_capacity(entries.len());
    let mut spine: Vec<usize> = Vec::new();
    for &(key, value) in entries {
        let p = priority(key);
        let mut left = None;
        while spine
            .last()
            .is_some_and(|&i| (nodes[i].priority, nodes[i].node.key) > (p, key))
        {
            left = spine.pop();
        }
        let index = nodes.len();
        if let Some(&parent) = spine.last() {
            nodes[parent].right = Some(index);
        }
        nodes.push(Pending {
            node: Node {
                key,
                value,
                left: None,
                right: None,
            },
            left,
            right: None,
            priority: p,
        });
        spine.push(index);
    }
    let root = spine[0];
    let mut work = vec![(root, false, 0usize)];
    let mut saved = vec![None; nodes.len()];
    while let Some((i, visited, depth)) = work.pop() {
        bounded(depth)?;
        if visited {
            nodes[i].node.left = nodes[i].left.and_then(|child| saved[child]);
            nodes[i].node.right = nodes[i].right.and_then(|child| saved[child]);
            saved[i] = Some(nodes[i].node.save(store)?);
        } else {
            work.push((i, true, depth));
            if let Some(right) = nodes[i].right {
                work.push((right, false, depth + 1));
            }
            if let Some(left) = nodes[i].left {
                work.push((left, false, depth + 1));
            }
        }
    }
    Ok(saved[root])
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
}
