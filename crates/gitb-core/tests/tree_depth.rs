// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! A shallow insertion path must preserve the depth of every attached subtree.
use gitb_core::{
    ContentId, ElementId, Error, Result,
    tree::{self, Objects},
};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

fn priority(key: ElementId) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(b"gitb/treap-priority/v1\0");
    hash.update(key.as_bytes());
    hash.finalize().into()
}
fn ascending_chain() -> Vec<ElementId> {
    ascending_chain_of_length(tree::MAX_DEPTH + 2)
}
fn ascending_chain_of_length(wanted: usize) -> Vec<ElementId> {
    // Strictly increasing keys and priorities form a canonical right-only
    // treap. The bounded search matches the existing core depth fixture.
    let mut entries = Vec::new();
    let mut priorities = Vec::new();
    let mut previous = Vec::new();
    let mut tails: Vec<usize> = Vec::new();
    for number in 0..100_000u128 {
        let key = ElementId::from_bytes(number.to_be_bytes());
        let p = priority(key);
        let position = tails.partition_point(|index| priorities[*index] < p);
        let index = entries.len();
        entries.push(key);
        priorities.push(p);
        previous.push(position.checked_sub(1).map(|before| tails[before]));
        if position == tails.len() {
            tails.push(index);
        } else {
            tails[position] = index;
        }
        if tails.len() == wanted {
            break;
        }
    }
    assert_eq!(tails.len(), wanted);
    let mut chain = Vec::new();
    let mut cursor = tails.last().copied();
    while let Some(index) = cursor {
        chain.push(entries[index]);
        cursor = previous[index];
    }
    chain.reverse();
    assert!(
        chain
            .windows(2)
            .all(|pair| { pair[0] < pair[1] && priority(pair[0]) < priority(pair[1]) })
    );
    chain
}
#[derive(Default)]
struct MemoryObjects(BTreeMap<ContentId, Vec<u8>>);
impl Objects for MemoryObjects {
    fn get(&mut self, id: ContentId) -> Result<Vec<u8>> {
        let bytes = self.0.get(&id).ok_or(Error::Missing(id))?;
        assert_eq!(ContentId::hash(bytes), id);
        Ok(bytes.clone())
    }
    fn put(&mut self, bytes: &[u8]) -> Result<ContentId> {
        let id = ContentId::hash(bytes);
        if let Some(existing) = self.0.insert(id, bytes.to_vec()) {
            assert_eq!(existing, bytes);
        }
        Ok(id)
    }
}

#[test]
fn new_root_cannot_hide_an_overdepth_unchanged_tail() {
    let keys = ascending_chain();
    let mut memory = MemoryObjects::default();
    let raw_blob = b"GB\x01\x00x";
    let value = memory.put(raw_blob).unwrap();
    let entries: Vec<_> = keys[1..].iter().map(|key| (*key, value)).collect();
    let root = tree::build(&mut memory, &entries).unwrap();
    let mut visited = Vec::new();
    assert_eq!(
        tree::visit_in_order(&mut memory, root, usize::MAX, |store, key, blob| {
            assert_eq!(store.get(blob)?, raw_blob);
            visited.push(key);
            Ok(())
        })
        .unwrap(),
        tree::MAX_DEPTH + 1
    );
    assert_eq!(visited, keys[1..]);
    for key in &keys[1..] {
        assert_eq!(tree::get(&mut memory, root, *key).unwrap(), Some(value));
    }
    // The omitted first key is smaller and outranks every old node. Inserting
    // it would shift the existing valid deepest leaf from depth256 to257.
    assert!(matches!(
        tree::set(&mut memory, root, keys[0], Some(value)),
        Err(Error::Limit(_))
    ));
    assert_eq!(
        tree::visit_in_order(&mut memory, root, usize::MAX, |_, _, _| Ok(())).unwrap(),
        tree::MAX_DEPTH + 1
    );
    assert_eq!(
        tree::get(&mut memory, root, *keys.last().unwrap()).unwrap(),
        Some(value)
    );
}

#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
#[test]
fn native_commit_refuses_depth_shift_without_head_receipt_or_witness_changes() {
    use gitb_core::{
        Change, CommitRequest, ProjectId, RecordReadLimits, Repository, TransactionId,
    };
    let keys = ascending_chain();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("repo");
    let repository = Repository::create(&path, ProjectId::from_bytes([95; 16])).unwrap();
    let initial_request = CommitRequest {
        branch: "main".into(),
        transaction: TransactionId::from_bytes([1; 16]),
        expected_head: None,
        changes: keys[1..]
            .iter()
            .map(|key| Change {
                element: *key,
                expected: None,
                value: Some(vec![1]),
            })
            .collect(),
        message: "Valid maximum-depth tail".into(),
    };
    let initial = repository.commit(&initial_request).unwrap();
    let mut visited = Vec::new();
    repository
        .visit_records(
            initial.revision,
            RecordReadLimits::default(),
            |key, bytes| {
                assert_eq!(bytes, [1]);
                visited.push(key);
                Ok(())
            },
        )
        .unwrap();
    assert_eq!(visited, keys[1..]);
    for key in &keys[1..] {
        assert_eq!(
            repository.value(initial.revision, *key).unwrap(),
            Some(vec![1])
        );
    }
    let witness_before = std::fs::read(path.join(".gitb-storage/witness.json")).unwrap();
    let root_before = repository.revision(initial.revision).unwrap().root;
    let request = CommitRequest {
        branch: "main".into(),
        transaction: TransactionId::from_bytes([2; 16]),
        expected_head: Some(initial.revision),
        changes: vec![Change {
            element: keys[0],
            expected: None,
            value: Some(vec![1]),
        }],
        message: "Root insertion must preserve whole-tree depth".into(),
    };
    assert!(matches!(repository.commit(&request), Err(Error::Limit(_))));
    assert_eq!(repository.head("main").unwrap(), Some(initial.revision));
    assert!(
        repository
            .retained_draft_receipt(&request)
            .unwrap()
            .is_none()
    );
    assert_eq!(
        std::fs::read(path.join(".gitb-storage/witness.json")).unwrap(),
        witness_before
    );
    let replay = repository.commit(&initial_request).unwrap();
    assert!(replay.replayed);
    assert_eq!(replay.revision, initial.revision);
    assert_eq!(
        repository.revision(replay.revision).unwrap().root,
        root_before
    );
    assert_eq!(
        repository
            .visit_records(replay.revision, RecordReadLimits::default(), |_, bytes| {
                assert_eq!(bytes, [1]);
                Ok(())
            })
            .unwrap()
            .records,
        tree::MAX_DEPTH + 1
    );
    assert_eq!(
        std::fs::read(path.join(".gitb-storage/witness.json")).unwrap(),
        witness_before
    );
}

#[test]
fn legal_maximum_depth_edits_absence_and_leaf_deletion_need_no_shape_reads() {
    let keys = ascending_chain();
    let mut memory = MemoryObjects::default();
    let first = memory.put(b"first").unwrap();
    let replacement = memory.put(b"replacement").unwrap();
    let root = tree::build(
        &mut memory,
        &keys[1..].iter().map(|k| (*k, first)).collect::<Vec<_>>(),
    )
    .unwrap();
    let last = *keys.last().unwrap();
    let absent = ElementId::from_bytes([255; 16]);
    assert_eq!(tree::get(&mut memory, root, absent).unwrap(), None);
    let mut budget = tree::EditBudget::new(0);
    let replaced =
        tree::set_with_budget(&mut memory, root, last, Some(replacement), &mut budget).unwrap();
    assert_eq!(
        tree::get(&mut memory, replaced, last).unwrap(),
        Some(replacement)
    );
    assert_eq!(
        tree::set_with_budget(&mut memory, replaced, last, Some(replacement), &mut budget).unwrap(),
        replaced
    );
    assert_eq!(
        tree::set_with_budget(&mut memory, replaced, absent, None, &mut budget).unwrap(),
        replaced
    );
    let deleted = tree::set_with_budget(&mut memory, replaced, last, None, &mut budget).unwrap();
    assert_eq!(tree::get(&mut memory, deleted, last).unwrap(), None);
    assert_eq!(
        tree::visit_in_order(&mut memory, deleted, usize::MAX, |_, _, _| Ok(())).unwrap(),
        tree::MAX_DEPTH
    );
    let restored =
        tree::set_with_budget(&mut memory, deleted, last, Some(replacement), &mut budget).unwrap();
    assert_eq!(restored, replaced);
    assert_eq!(budget.shape_reads(), 0);
    assert_eq!(
        tree::visit_in_order(&mut memory, restored, usize::MAX, |_, _, _| Ok(())).unwrap(),
        tree::MAX_DEPTH + 1
    );
}

#[test]
fn promotion_budget_has_exact_success_and_one_below_rejection() {
    let keys = ascending_chain();
    let mut memory = MemoryObjects::default();
    let value = memory.put(b"value").unwrap();
    let root = tree::build(
        &mut memory,
        &keys[1..4].iter().map(|k| (*k, value)).collect::<Vec<_>>(),
    )
    .unwrap();
    let mut exact = tree::EditBudget::new(3);
    let promoted =
        tree::set_with_budget(&mut memory, root, keys[0], Some(value), &mut exact).unwrap();
    assert_eq!(exact.shape_reads(), 3);
    assert_eq!(exact.remaining_shape_reads(), 0);
    assert_eq!(
        tree::visit_in_order(&mut memory, promoted, 4, |_, _, _| Ok(())).unwrap(),
        4
    );
    let mut smaller = tree::EditBudget::new(2);
    assert!(matches!(
        tree::set_with_budget(&mut memory, root, keys[0], Some(value), &mut smaller),
        Err(Error::Limit("tree reshape verification reads"))
    ));
    assert_eq!(smaller.shape_reads(), 2);
    assert_eq!(
        tree::visit_in_order(&mut memory, root, 3, |_, _, _| Ok(())).unwrap(),
        3
    );
}

#[test]
fn shared_budget_is_not_reset_between_structural_edits() {
    let keys = ascending_chain();
    let mut memory = MemoryObjects::default();
    let value = memory.put(b"value").unwrap();
    let root = tree::build(
        &mut memory,
        &keys[2..4].iter().map(|k| (*k, value)).collect::<Vec<_>>(),
    )
    .unwrap();
    let mut shared = tree::EditBudget::new(4);
    let first =
        tree::set_with_budget(&mut memory, root, keys[1], Some(value), &mut shared).unwrap();
    assert_eq!(shared.shape_reads(), 2);
    assert!(matches!(
        tree::set_with_budget(&mut memory, first, keys[0], Some(value), &mut shared),
        Err(Error::Limit("tree reshape verification reads"))
    ));
    assert_eq!(shared.shape_reads(), 4);
    assert_eq!(
        tree::visit_in_order(&mut memory, first, 3, |_, _, _| Ok(())).unwrap(),
        3
    );
    let second = tree::set_with_budget(
        &mut memory,
        first,
        keys[0],
        Some(value),
        &mut tree::EditBudget::new(3),
    )
    .unwrap();
    assert_eq!(
        tree::visit_in_order(&mut memory, second, 4, |_, _, _| Ok(())).unwrap(),
        4
    );
}

#[test]
fn two_child_deletion_checks_the_resulting_join_with_the_shared_budget() {
    let middle = (1..10_000u128)
        .map(|n| ElementId::from_bytes(n.to_be_bytes()))
        .find(|k| {
            let n = u128::from_be_bytes(*k.as_bytes());
            priority(*k) < priority(ElementId::from_bytes((n - 1).to_be_bytes()))
                && priority(*k) < priority(ElementId::from_bytes((n + 1).to_be_bytes()))
        })
        .unwrap();
    let n = u128::from_be_bytes(*middle.as_bytes());
    let keys = [
        ElementId::from_bytes((n - 1).to_be_bytes()),
        middle,
        ElementId::from_bytes((n + 1).to_be_bytes()),
    ];
    let mut memory = MemoryObjects::default();
    let value = memory.put(b"value").unwrap();
    let root = tree::build(&mut memory, &keys.map(|k| (k, value))).unwrap();
    let mut empty = tree::EditBudget::new(0);
    assert!(matches!(
        tree::set_with_budget(&mut memory, root, middle, None, &mut empty),
        Err(Error::Limit("tree reshape verification reads"))
    ));
    assert_eq!(empty.shape_reads(), 0);
    let mut exact = tree::EditBudget::new(2);
    let joined = tree::set_with_budget(&mut memory, root, middle, None, &mut exact).unwrap();
    assert_eq!(exact.shape_reads(), 2);
    assert_eq!(tree::get(&mut memory, joined, middle).unwrap(), None);
    assert_eq!(
        tree::visit_in_order(&mut memory, joined, 2, |_, _, _| Ok(())).unwrap(),
        2
    );
    assert_eq!(
        tree::visit_in_order(&mut memory, root, 3, |_, _, _| Ok(())).unwrap(),
        3
    );
}

#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
#[test]
fn large_valid_promotion_remains_exactly_replayable_with_bounded_output_scratch() {
    use gitb_core::{
        Change, CommitRequest, Limits, ProjectId, RecordReadLimits, Repository, TransactionId,
    };
    let keys: Vec<_> = (1_000_000..1_010_000u128)
        .map(|n| ElementId::from_bytes(n.to_be_bytes()))
        .collect();
    let old_priority = keys.iter().map(|k| priority(*k)).min().unwrap();
    let new_key = (0..1_000_000u128)
        .map(|n| ElementId::from_bytes(n.to_be_bytes()))
        .find(|k| priority(*k) < old_priority)
        .unwrap();
    let directory = tempfile::tempdir().unwrap();
    let repository = Repository::create(
        directory.path().join("repo"),
        ProjectId::from_bytes([96; 16]),
    )
    .unwrap();
    let initial = repository
        .commit(&CommitRequest {
            branch: "main".into(),
            transaction: TransactionId::from_bytes([1; 16]),
            expected_head: None,
            changes: keys
                .iter()
                .map(|key| Change {
                    element: *key,
                    expected: None,
                    value: Some(vec![1]),
                })
                .collect(),
            message: "Valid baseline for structural replay".into(),
        })
        .unwrap();
    // The retained-transition verifier is deliberately uncached. Reopen the
    // writer too so this regression still exercises a complete cold depth
    // proof beyond the old path-only allowance, rather than a warm cache hit.
    drop(repository);
    let repository = Repository::open(directory.path().join("repo")).unwrap();
    let request = CommitRequest {
        branch: "main".into(),
        transaction: TransactionId::from_bytes([2; 16]),
        expected_head: Some(initial.revision),
        changes: vec![Change {
            element: new_key,
            expected: None,
            value: Some(vec![2]),
        }],
        message: "Valid root promotion with a large unchanged subtree".into(),
    };
    let result = repository.commit(&request).unwrap();
    // The shape proof exceeds the old single-change path-only read allowance.
    assert!(result.stats.objects_read > 10_000);
    repository
        .verify_draft_revision(result.revision, &request, Limits::default())
        .unwrap();
    let replay = repository.commit(&request).unwrap();
    assert!(replay.replayed);
    assert_eq!(replay.revision, result.revision);
    assert_eq!(
        repository
            .visit_records(
                result.revision,
                RecordReadLimits::default(),
                |key, value| {
                    assert_eq!(value, if key == new_key { &[2] } else { &[1] });
                    Ok(())
                }
            )
            .unwrap()
            .records,
        10_001
    );
    assert_eq!(
        repository
            .visit_records(initial.revision, RecordReadLimits::default(), |_, value| {
                assert_eq!(value, &[1]);
                Ok(())
            })
            .unwrap()
            .records,
        10_000
    );
}

#[test]
fn two_child_deletion_cannot_hide_an_overdepth_join_remainder() {
    // Use a suffix of a longer increasing-priority chain so the independent
    // root search has priority headroom. Only the final valid inherited tree
    // is built; the longer key sequence is never stored as an invalid tree.
    let candidates = ascending_chain_of_length(tree::MAX_DEPTH + 64);
    let chain = &candidates[candidates.len() - (tree::MAX_DEPTH + 2)..];
    let lower = u128::from_be_bytes(*chain[1].as_bytes()) + 1;
    let upper = u128::from_be_bytes(*chain[chain.len() - 3].as_bytes());
    let removed = (lower..upper)
        .map(|number| ElementId::from_bytes(number.to_be_bytes()))
        .find(|key| priority(*key) < priority(chain[0]))
        .expect("bounded fixture must find a root above both chains");
    let left = chain.partition_point(|key| *key < removed);
    let right = chain.len() - left;
    assert!((2..=tree::MAX_DEPTH - 1).contains(&left));
    assert!((3..=tree::MAX_DEPTH).contains(&right));
    let mut memory = MemoryObjects::default();
    let raw_blob = b"GB\x01\x00join";
    let value = memory.put(raw_blob).unwrap();
    let mut expected = chain.to_vec();
    expected.push(removed);
    expected.sort_unstable();
    let root = tree::build(
        &mut memory,
        &expected.iter().map(|key| (*key, value)).collect::<Vec<_>>(),
    )
    .unwrap();
    let mut seen = Vec::new();
    tree::visit_in_order(&mut memory, root, usize::MAX, |store, key, blob| {
        assert_eq!(store.get(blob)?, raw_blob);
        seen.push(key);
        Ok(())
    })
    .unwrap();
    assert_eq!(seen, expected);
    for key in &expected {
        assert_eq!(tree::get(&mut memory, root, *key).unwrap(), Some(value));
    }
    // Removing the minimum-priority middle root joins its left/right chains.
    // Every left priority precedes every right priority, so join exhausts the
    // left side and returns the unvisited right remainder. The resulting
    //258-node chain would have depth257 despite the inherited tree fitting256.
    let mut budget = tree::EditBudget::new(chain.len());
    assert!(matches!(
        tree::set_with_budget(&mut memory, root, removed, None, &mut budget),
        Err(Error::Limit("persistent tree depth"))
    ));
    // The invalid depth is checked before charging/fetching its node. This is
    // a depth rejection, not a false positive from an insufficient proof cap.
    assert_eq!(budget.shape_reads(), tree::MAX_DEPTH + 1);
    assert_eq!(
        tree::visit_in_order(&mut memory, root, usize::MAX, |_, _, _| Ok(())).unwrap(),
        expected.len()
    );
    assert_eq!(tree::get(&mut memory, root, removed).unwrap(), Some(value));
    assert_eq!(
        tree::get(&mut memory, root, *chain.last().unwrap()).unwrap(),
        Some(value)
    );
}

#[test]
fn failed_shape_provider_fetch_remains_charged_across_retry() {
    struct FailThirdRead<'a> {
        inner: &'a mut MemoryObjects,
        reads: usize,
        failures: usize,
    }
    impl Objects for FailThirdRead<'_> {
        fn get(&mut self, id: ContentId) -> Result<Vec<u8>> {
            self.reads += 1;
            if self.reads == 3 {
                self.failures += 1;
                return Err(std::io::Error::other("injected shape-provider failure").into());
            }
            self.inner.get(id)
        }
        fn put(&mut self, bytes: &[u8]) -> Result<ContentId> {
            self.inner.put(bytes)
        }
    }
    let keys = ascending_chain();
    let mut memory = MemoryObjects::default();
    let value = memory.put(b"GB\x01\x00value").unwrap();
    let root = tree::build(
        &mut memory,
        &keys[1..4]
            .iter()
            .map(|key| (*key, value))
            .collect::<Vec<_>>(),
    )
    .unwrap();
    let mut provider = FailThirdRead {
        inner: &mut memory,
        reads: 0,
        failures: 0,
    };
    let mut budget = tree::EditBudget::new(4);
    // This extreme-key promotion reads the root for set and split, then the
    // first shape-proof fetch fails. The failed fetch still consumes its unit.
    assert!(matches!(
        tree::set_with_budget(&mut provider, root, keys[0], Some(value), &mut budget),
        Err(Error::Io(_))
    ));
    assert_eq!(provider.failures, 1);
    assert_eq!(budget.shape_reads(), 1);
    assert_eq!(budget.remaining_shape_reads(), 3);
    assert_eq!(
        tree::visit_in_order(&mut provider, root, 3, |_, _, _| Ok(())).unwrap(),
        3
    );
    let promoted =
        tree::set_with_budget(&mut provider, root, keys[0], Some(value), &mut budget).unwrap();
    assert_eq!(budget.shape_reads(), 4);
    assert_eq!(budget.remaining_shape_reads(), 0);
    assert_eq!(
        tree::visit_in_order(&mut provider, promoted, 4, |_, _, _| Ok(())).unwrap(),
        4
    );
    assert_eq!(
        tree::visit_in_order(&mut provider, root, 3, |_, _, _| Ok(())).unwrap(),
        3
    );
}
