// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Private persistent AVL map. New paths are admitted before cloning their keys.
//!
//! Values should be cheap shared handles. The caller charges each new node's
//! logical size, owned key bytes and any nontrivial value clone in the callback.
//! Allocator slack and the caller's already owned input key/value are separate.
use crate::{Error, Result};
use std::{cmp::Ordering, mem::size_of, sync::Arc};

type Link<K, V> = Option<Arc<Node<K, V>>>;
#[cfg(any(test, all(feature = "native", not(target_family = "wasm"))))]
type DetachedMin<K, V> = (Arc<Node<K, V>>, Link<K, V>);
struct Node<K, V> {
    key: K,
    value: V,
    left: Link<K, V>,
    right: Link<K, V>,
    height: usize,
    len: usize,
}
pub(super) struct Map<K, V> {
    root: Link<K, V>,
}
impl<K, V> Clone for Map<K, V> {
    fn clone(&self) -> Self {
        Self {
            root: self.root.clone(),
        }
    }
}
impl<K, V> Default for Map<K, V> {
    fn default() -> Self {
        Self { root: None }
    }
}
fn build_sorted<K, V>(
    entries: &mut std::vec::IntoIter<(K, V)>,
    len: usize,
    charge: &mut impl FnMut(&K) -> Result<()>,
) -> Result<Link<K, V>> {
    if len == 0 {
        return Ok(None);
    }
    let left_len = len / 2;
    let left = build_sorted(entries, left_len, charge)?;
    let (key, value) = entries.next().expect("validated sorted entry count");
    let right = build_sorted(entries, len - left_len - 1, charge)?;
    let height = height(&left).max(height(&right)) + 1;
    charge(&key)?;
    Ok(Some(Arc::new(Node {
        key,
        value,
        left,
        right,
        height,
        len,
    })))
}
fn height<K, V>(root: &Link<K, V>) -> usize {
    root.as_ref().map_or(0, |node| node.height)
}
fn length<K, V>(root: &Link<K, V>) -> usize {
    root.as_ref().map_or(0, |node| node.len)
}
impl<K: Ord + Clone, V: Clone> Map<K, V> {
    pub(super) fn new() -> Self {
        Self::default()
    }
    /// Logical inline node bytes. The caller additionally accounts for owned
    /// key/value content and, if desired, shared-allocation control metadata.
    pub(super) fn node_bytes() -> usize {
        size_of::<Node<K, V>>()
    }
    /// Build from strictly sorted unique entries in linear work. The input
    /// vector is already caller-owned and is consumed without key/value clones.
    pub(super) fn from_sorted(
        entries: Vec<(K, V)>,
        charge: &mut impl FnMut(&K) -> Result<()>,
    ) -> Result<Self> {
        if entries.windows(2).any(|pair| pair[0].0 >= pair[1].0) {
            return Err(Error::Invalid(
                "reference index entries must be strictly ordered",
            ));
        }
        let len = entries.len();
        let mut entries = entries.into_iter();
        Ok(Self {
            root: build_sorted(&mut entries, len, charge)?,
        })
    }
    pub(super) fn len(&self) -> usize {
        length(&self.root)
    }
    /// Number of keys strictly less than `key`, using cached subtree lengths.
    pub(super) fn rank(&self, key: &K) -> usize {
        let mut cursor = self.root.as_deref();
        let mut count = 0;
        while let Some(node) = cursor {
            if key <= &node.key {
                cursor = node.left.as_deref();
            } else {
                // Cached lengths were checked on construction; this prefix is
                // bounded by the complete map length and cannot overflow.
                count += length(&node.left) + 1;
                cursor = node.right.as_deref();
            }
        }
        count
    }
    pub(super) fn get(&self, key: &K) -> Option<&V> {
        let mut cursor = self.root.as_deref();
        while let Some(node) = cursor {
            match key.cmp(&node.key) {
                Ordering::Less => cursor = node.left.as_deref(),
                Ordering::Greater => cursor = node.right.as_deref(),
                Ordering::Equal => return Some(&node.value),
            }
        }
        None
    }
    #[cfg(any(test, all(feature = "native", not(target_family = "wasm"))))]
    pub(super) fn insert(
        &self,
        key: K,
        value: V,
        charge: &mut impl FnMut(&K) -> Result<()>,
    ) -> Result<Self> {
        Ok(Self {
            root: Some(insert(&self.root, &key, &value, charge)?),
        })
    }
    #[cfg(any(test, all(feature = "native", not(target_family = "wasm"))))]
    pub(super) fn remove(
        &self,
        key: &K,
        charge: &mut impl FnMut(&K) -> Result<()>,
    ) -> Result<Self> {
        let (root, _) = remove(&self.root, key, charge)?;
        Ok(Self { root })
    }
    pub(super) fn visit_all(&self, visitor: &mut impl FnMut(&K, &V) -> Result<()>) -> Result<()> {
        visit_all(&self.root, visitor)
    }
    /// Inclusive ordered range. Out-of-range subtrees are never visited.
    pub(super) fn visit_range(
        &self,
        lower: &K,
        upper: &K,
        visitor: &mut impl FnMut(&K, &V) -> Result<()>,
    ) -> Result<()> {
        if lower > upper {
            return Ok(());
        }
        visit_range(&self.root, lower, upper, visitor)
    }
}
#[cfg(any(test, all(feature = "native", not(target_family = "wasm"))))]
fn node<K: Clone, V: Clone>(
    key: &K,
    value: &V,
    left: Link<K, V>,
    right: Link<K, V>,
    charge: &mut impl FnMut(&K) -> Result<()>,
) -> Result<Arc<Node<K, V>>> {
    let height = height(&left)
        .max(height(&right))
        .checked_add(1)
        .ok_or(Error::Limit("reference index height"))?;
    let len = length(&left)
        .checked_add(length(&right))
        .and_then(|n| n.checked_add(1))
        .ok_or(Error::Limit("reference index entries"))?;
    // No key/value clone or new allocation occurs until admission succeeds.
    charge(key)?;
    Ok(Arc::new(Node {
        key: key.clone(),
        value: value.clone(),
        left,
        right,
        height,
        len,
    }))
}
#[cfg(any(test, all(feature = "native", not(target_family = "wasm"))))]
fn balance<K: Clone, V: Clone>(
    key: &K,
    value: &V,
    left: Link<K, V>,
    right: Link<K, V>,
    charge: &mut impl FnMut(&K) -> Result<()>,
) -> Result<Arc<Node<K, V>>> {
    if height(&left) > height(&right).saturating_add(1) {
        let pivot = left.as_ref().expect("left-heavy node");
        if height(&pivot.left) >= height(&pivot.right) {
            let moved = node(key, value, pivot.right.clone(), right, charge)?;
            return node(
                &pivot.key,
                &pivot.value,
                pivot.left.clone(),
                Some(moved),
                charge,
            );
        }
        let middle = pivot.right.as_ref().expect("left-right rotation");
        let l = node(
            &pivot.key,
            &pivot.value,
            pivot.left.clone(),
            middle.left.clone(),
            charge,
        )?;
        let r = node(key, value, middle.right.clone(), right, charge)?;
        return node(&middle.key, &middle.value, Some(l), Some(r), charge);
    }
    if height(&right) > height(&left).saturating_add(1) {
        let pivot = right.as_ref().expect("right-heavy node");
        if height(&pivot.right) >= height(&pivot.left) {
            let moved = node(key, value, left, pivot.left.clone(), charge)?;
            return node(
                &pivot.key,
                &pivot.value,
                Some(moved),
                pivot.right.clone(),
                charge,
            );
        }
        let middle = pivot.left.as_ref().expect("right-left rotation");
        let l = node(key, value, left, middle.left.clone(), charge)?;
        let r = node(
            &pivot.key,
            &pivot.value,
            middle.right.clone(),
            pivot.right.clone(),
            charge,
        )?;
        return node(&middle.key, &middle.value, Some(l), Some(r), charge);
    }
    node(key, value, left, right, charge)
}
#[cfg(any(test, all(feature = "native", not(target_family = "wasm"))))]
fn insert<K: Ord + Clone, V: Clone>(
    root: &Link<K, V>,
    key: &K,
    value: &V,
    charge: &mut impl FnMut(&K) -> Result<()>,
) -> Result<Arc<Node<K, V>>> {
    let Some(old) = root else {
        return node(key, value, None, None, charge);
    };
    match key.cmp(&old.key) {
        Ordering::Less => balance(
            &old.key,
            &old.value,
            Some(insert(&old.left, key, value, charge)?),
            old.right.clone(),
            charge,
        ),
        Ordering::Greater => balance(
            &old.key,
            &old.value,
            old.left.clone(),
            Some(insert(&old.right, key, value, charge)?),
            charge,
        ),
        Ordering::Equal => node(key, value, old.left.clone(), old.right.clone(), charge),
    }
}
#[cfg(any(test, all(feature = "native", not(target_family = "wasm"))))]
fn detach_min<K: Clone, V: Clone>(
    root: &Arc<Node<K, V>>,
    charge: &mut impl FnMut(&K) -> Result<()>,
) -> Result<DetachedMin<K, V>> {
    let Some(left) = &root.left else {
        return Ok((Arc::clone(root), root.right.clone()));
    };
    let (minimum, left) = detach_min(left, charge)?;
    let rebuilt = balance(&root.key, &root.value, left, root.right.clone(), charge)?;
    Ok((minimum, Some(rebuilt)))
}
#[cfg(any(test, all(feature = "native", not(target_family = "wasm"))))]
fn remove<K: Ord + Clone, V: Clone>(
    root: &Link<K, V>,
    key: &K,
    charge: &mut impl FnMut(&K) -> Result<()>,
) -> Result<(Link<K, V>, bool)> {
    let Some(old) = root else {
        return Ok((None, false));
    };
    match key.cmp(&old.key) {
        Ordering::Less => {
            let (left, changed) = remove(&old.left, key, charge)?;
            if !changed {
                return Ok((root.clone(), false));
            }
            Ok((
                Some(balance(
                    &old.key,
                    &old.value,
                    left,
                    old.right.clone(),
                    charge,
                )?),
                true,
            ))
        }
        Ordering::Greater => {
            let (right, changed) = remove(&old.right, key, charge)?;
            if !changed {
                return Ok((root.clone(), false));
            }
            Ok((
                Some(balance(
                    &old.key,
                    &old.value,
                    old.left.clone(),
                    right,
                    charge,
                )?),
                true,
            ))
        }
        Ordering::Equal => match (&old.left, &old.right) {
            (None, _) => Ok((old.right.clone(), true)),
            (_, None) => Ok((old.left.clone(), true)),
            (Some(_), Some(right)) => {
                let (successor, right) = detach_min(right, charge)?;
                Ok((
                    Some(balance(
                        &successor.key,
                        &successor.value,
                        old.left.clone(),
                        right,
                        charge,
                    )?),
                    true,
                ))
            }
        },
    }
}
fn visit_all<K, V>(
    root: &Link<K, V>,
    visitor: &mut impl FnMut(&K, &V) -> Result<()>,
) -> Result<()> {
    if let Some(node) = root {
        visit_all(&node.left, visitor)?;
        visitor(&node.key, &node.value)?;
        visit_all(&node.right, visitor)?;
    }
    Ok(())
}
fn visit_range<K: Ord, V>(
    root: &Link<K, V>,
    lower: &K,
    upper: &K,
    visitor: &mut impl FnMut(&K, &V) -> Result<()>,
) -> Result<()> {
    if let Some(node) = root {
        if lower < &node.key {
            visit_range(&node.left, lower, upper, visitor)?;
        }
        if lower <= &node.key && &node.key <= upper {
            visitor(&node.key, &node.value)?;
        }
        if &node.key < upper {
            visit_range(&node.right, lower, upper, visitor)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, collections::BTreeMap, rc::Rc};
    fn allow(_: &u64) -> Result<()> {
        Ok(())
    }
    fn rows(map: &Map<u64, u64>) -> Vec<(u64, u64)> {
        let mut out = Vec::new();
        map.visit_all(&mut |k, v| {
            out.push((*k, *v));
            Ok(())
        })
        .unwrap();
        out
    }
    fn invariants<K: Ord, V>(root: &Link<K, V>) -> (usize, usize) {
        let Some(n) = root else {
            return (0, 0);
        };
        let (lh, ll) = invariants(&n.left);
        let (rh, rl) = invariants(&n.right);
        assert!(lh.abs_diff(rh) <= 1);
        assert_eq!(n.height, 1 + lh.max(rh));
        assert_eq!(n.len, ll + rl + 1);
        if let Some(l) = &n.left {
            assert!(l.key < n.key);
        }
        if let Some(r) = &n.right {
            assert!(n.key < r.key);
        }
        (n.height, n.len)
    }
    #[test]
    fn deterministic_mixed_operations_match_btree_and_preserve_old_roots() {
        for seed in 1..=24u64 {
            let mut state = seed;
            let mut map = Map::new();
            let mut expected = BTreeMap::new();
            for step in 0..512u64 {
                state = state
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                let key = (state >> 24) % 128;
                let old = map.clone();
                let old_rows = rows(&old);
                if state & 3 == 0 {
                    map = map.remove(&key, &mut allow).unwrap();
                    expected.remove(&key);
                } else {
                    map = map.insert(key, step, &mut allow).unwrap();
                    expected.insert(key, step);
                }
                assert_eq!(rows(&old), old_rows);
                assert_eq!(
                    rows(&map),
                    expected.iter().map(|(k, v)| (*k, *v)).collect::<Vec<_>>()
                );
                assert_eq!(map.len(), expected.len());
                invariants(&map.root);
                assert_eq!(map.get(&key), expected.get(&key));
                for query in [0, key, key + 1, 128] {
                    assert_eq!(map.rank(&query), expected.range(..query).count());
                }
                let lower = key.saturating_sub(9);
                let upper = key + 11;
                let mut range = Vec::new();
                map.visit_range(&lower, &upper, &mut |k, v| {
                    range.push((*k, *v));
                    Ok(())
                })
                .unwrap();
                assert_eq!(
                    range,
                    expected
                        .range(lower..=upper)
                        .map(|(k, v)| (*k, *v))
                        .collect::<Vec<_>>()
                );
            }
        }
    }
    #[test]
    fn sorted_insertions_and_two_child_deletions_keep_logarithmic_paths() {
        let mut map = Map::new();
        for key in 0..4096 {
            let mut calls = 0;
            map = map
                .insert(key, key, &mut |_| {
                    calls += 1;
                    Ok(())
                })
                .unwrap();
            assert!(calls <= 64);
        }
        for key in (0..4096).step_by(2) {
            let old = map.clone();
            map = map.remove(&key, &mut allow).unwrap();
            assert_eq!(old.get(&key), Some(&key));
            invariants(&map.root);
        }
        for key in (1..4096).step_by(2) {
            map = map.remove(&key, &mut allow).unwrap();
            invariants(&map.root);
        }
        assert_eq!(map.len(), 0);
        assert!(map.get(&0).is_none());
    }
    #[test]
    fn exact_node_admission_and_every_one_below_failure_leave_base_unchanged() {
        let mut base = Map::new();
        for key in 0..64 {
            base = base.insert(key, key, &mut allow).unwrap();
        }
        let old = rows(&base);
        let mut required = 0;
        base.insert(100, 100, &mut |_| {
            required += 1;
            Ok(())
        })
        .unwrap();
        assert!(required > 1);
        for cap in 0..required {
            let mut calls = 0;
            let result = base.insert(100, 100, &mut |_| {
                if calls == cap {
                    return Err(Error::Limit("test node cap"));
                }
                calls += 1;
                Ok(())
            });
            assert!(result.is_err());
            assert_eq!(rows(&base), old);
        }
        let mut calls = 0;
        let added = base
            .insert(100, 100, &mut |_| {
                calls += 1;
                assert!(calls <= required);
                Ok(())
            })
            .unwrap();
        assert_eq!(calls, required);
        assert_eq!(added.len(), 65);
        let mut absent_calls = 0;
        let same = base
            .remove(&999, &mut |_| {
                absent_calls += 1;
                Ok(())
            })
            .unwrap();
        assert_eq!(absent_calls, 0);
        assert_eq!(rows(&same), old);
        assert!(Map::<u64, u64>::node_bytes() >= size_of::<(u64, u64)>());
    }
    struct WatchedKey {
        key: u64,
        clones: Rc<Cell<usize>>,
    }
    impl PartialEq for WatchedKey {
        fn eq(&self, other: &Self) -> bool {
            self.key == other.key
        }
    }
    impl Eq for WatchedKey {}
    impl PartialOrd for WatchedKey {
        fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
            Some(self.cmp(other))
        }
    }
    impl Ord for WatchedKey {
        fn cmp(&self, other: &Self) -> Ordering {
            self.key.cmp(&other.key)
        }
    }
    impl Clone for WatchedKey {
        fn clone(&self) -> Self {
            self.clones.set(self.clones.get() + 1);
            Self {
                key: self.key,
                clones: Rc::clone(&self.clones),
            }
        }
    }
    #[test]
    fn admission_precedes_key_clone_and_visitors_stop_immediately() {
        let clones = Rc::new(Cell::new(0));
        let map = Map::new();
        let refused = map.insert(
            WatchedKey {
                key: 1,
                clones: Rc::clone(&clones),
            },
            (),
            &mut |_| Err(Error::Limit("no admission")),
        );
        assert!(refused.is_err());
        assert_eq!(clones.get(), 0);
        let mut map = Map::new();
        for key in 0..20 {
            map = map.insert(key, key, &mut allow).unwrap();
        }
        let mut seen = Vec::new();
        assert!(
            map.visit_range(&5, &15, &mut |key, _| {
                seen.push(*key);
                if seen.len() == 3 {
                    Err(Error::Invalid("stop"))
                } else {
                    Ok(())
                }
            })
            .is_err()
        );
        assert_eq!(seen, vec![5, 6, 7]);
        let mut seen = 0;
        assert!(
            map.visit_all(&mut |_, _| {
                seen += 1;
                Err(Error::Invalid("stop"))
            })
            .is_err()
        );
        assert_eq!(seen, 1);
        map.visit_range(&15, &5, &mut |_, _| panic!("empty range"))
            .unwrap();
    }
    #[test]
    fn linear_sorted_build_consumes_keys_and_refuses_bad_order_before_allocation() {
        for len in [0, 1, 2, 3, 7, 128, 4096] {
            let entries: Vec<_> = (0..len).map(|key| (key, key + 1)).collect();
            let mut calls = 0;
            let map = Map::from_sorted(entries.clone(), &mut |_| {
                calls += 1;
                Ok(())
            })
            .unwrap();
            assert_eq!(calls, len as usize);
            assert_eq!(rows(&map), entries);
            invariants(&map.root);
        }
        for entries in [vec![(2u64, 0), (1, 0)], vec![(1, 0), (1, 1)]] {
            let mut calls = 0;
            assert!(
                Map::from_sorted(entries, &mut |_| {
                    calls += 1;
                    Ok(())
                })
                .is_err()
            );
            assert_eq!(calls, 0);
        }
        let clones = Rc::new(Cell::new(0));
        let entries: Vec<_> = (0..16)
            .map(|key| {
                (
                    WatchedKey {
                        key,
                        clones: Rc::clone(&clones),
                    },
                    (),
                )
            })
            .collect();
        let mut admitted = 0;
        let built = Map::from_sorted(entries, &mut |_| {
            admitted += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!(built.len(), 16);
        assert_eq!(admitted, 16);
        assert_eq!(clones.get(), 0);
        let mut calls = 0;
        assert!(
            Map::from_sorted(vec![(1u64, 1u64), (2, 2), (3, 3)], &mut |_| {
                if calls == 2 {
                    return Err(Error::Limit("sorted allocation cap"));
                }
                calls += 1;
                Ok(())
            })
            .is_err()
        );
        assert_eq!(calls, 2);
    }
}
