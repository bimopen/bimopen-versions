// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
#![cfg(all(feature = "native-store", not(target_family = "wasm")))]
//! Native shape-cache behavior must preserve canonical state and durable ACKs.
//! Read-count bounds are structural assertions, never elapsed-time claims.
use gitb_core::{
    Change, CommitRequest, ContentId, ElementId, Error, MaintenanceLimits, ProjectId, Receipt,
    RecordReadLimits, Repository, TransactionId,
};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, path::PathBuf};

const RECORDS: usize = 10_000;
const WARM_READ_CEILING: u64 = (RECORDS / 8) as u64;

fn key(number: u128) -> ElementId {
    ElementId::from_bytes(number.to_be_bytes())
}
fn priority(key: ElementId) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(b"gitb/treap-priority/v1\0");
    hash.update(key.as_bytes());
    hash.finalize().into()
}
fn value(number: u128) -> Vec<u8> {
    number.to_be_bytes().to_vec()
}
fn transaction(number: u8) -> TransactionId {
    TransactionId::from_bytes([number; 16])
}
struct Fixture {
    path: PathBuf,
    repository: Repository,
    initial_request: CommitRequest,
    initial: Receipt,
    winner: ElementId,
    expected: BTreeMap<ElementId, Vec<u8>>,
    // The native handle drops before the owned directory (Windows locks).
    _directory: tempfile::TempDir,
}
impl Fixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("repo");
        let repository = Repository::create(&path, ProjectId::from_bytes([79; 16])).unwrap();
        let winner = (0..=RECORDS as u128)
            .map(key)
            .min_by_key(|candidate| (priority(*candidate), *candidate))
            .unwrap();
        // In the canonical treap the globally highest-priority inserted key is
        // the new root. Its strictly interior position proves two nonempty
        // children, so its later deletion exercises a genuine two-child join.
        assert!(key(0) < winner && winner < key(RECORDS as u128));
        let expected: BTreeMap<_, _> = (0..=RECORDS as u128)
            .map(|number| (key(number), value(number)))
            .filter(|(candidate, _)| *candidate != winner)
            .collect();
        assert_eq!(expected.len(), RECORDS);
        let initial_request = CommitRequest {
            branch: "main".into(),
            transaction: transaction(1),
            expected_head: None,
            message: "Complete native shape-cache fixture".into(),
            changes: expected
                .iter()
                .map(|(element, value)| Change {
                    element: *element,
                    expected: None,
                    value: Some(value.clone()),
                })
                .collect(),
        };
        let initial = repository.commit(&initial_request).unwrap();
        assert_eq!(initial.stats.objects_inserted, (2 * RECORDS + 1) as u64);
        Self {
            _directory: directory,
            path,
            repository,
            initial_request,
            initial,
            winner,
            expected,
        }
    }
    fn root(&self, revision: ContentId) -> ContentId {
        self.repository
            .bounded_revision(revision)
            .unwrap()
            .root
            .unwrap()
    }
    fn insertion(&self, head: ContentId, tx: u8) -> CommitRequest {
        CommitRequest {
            branch: "main".into(),
            transaction: transaction(tx),
            expected_head: Some(head),
            message: format!("Promote the independent global priority winner {tx}"),
            changes: vec![Change {
                element: self.winner,
                expected: None,
                value: Some(self.winner.as_bytes().to_vec()),
            }],
        }
    }
    fn deletion(&self, head: ContentId, tx: u8) -> CommitRequest {
        CommitRequest {
            branch: "main".into(),
            transaction: transaction(tx),
            expected_head: Some(head),
            message: format!("Delete the two-child promoted root {tx}"),
            changes: vec![Change {
                element: self.winner,
                expected: Some(Repository::blob_id(self.winner.as_bytes())),
                value: None,
            }],
        }
    }
    fn reopen(self) -> Self {
        let Self {
            _directory,
            path,
            repository,
            initial_request,
            initial,
            winner,
            expected,
        } = self;
        drop(repository);
        let repository = Repository::open(&path).unwrap();
        Self {
            _directory,
            path,
            repository,
            initial_request,
            initial,
            winner,
            expected,
        }
    }
    fn witness(&self) -> Vec<u8> {
        std::fs::read(self.path.join(".gitb-storage/witness.json")).unwrap()
    }
    fn assert_records(&self, revision: ContentId, expected: &BTreeMap<ElementId, Vec<u8>>) {
        let mut oracle = expected.iter();
        let report = self
            .repository
            .visit_records(revision, RecordReadLimits::default(), |element, bytes| {
                let (expected_key, expected_value) = oracle.next().expect("unexpected extra row");
                assert_eq!(element, *expected_key);
                assert_eq!(bytes, expected_value);
                Ok(())
            })
            .unwrap();
        assert_eq!(report.records, expected.len());
        assert!(oracle.next().is_none());
    }
}
fn assert_warm(receipt: &Receipt) {
    assert!(!receipt.replayed);
    assert!(
        receipt.stats.objects_read < WARM_READ_CEILING,
        "resident exact heights must avoid a whole-model proof: {:?}",
        receipt.stats
    );
}

#[test]
fn acknowledged_build_warms_real_root_promotion_and_two_child_deletion() {
    let fixture = Fixture::new();
    let initial_root = fixture.root(fixture.initial.revision);
    fixture.assert_records(fixture.initial.revision, &fixture.expected);
    let mut head = fixture.initial.revision;
    let mut promoted_root = None;
    let mut requests = Vec::new();
    for cycle in 0..2u8 {
        let insertion = fixture.insertion(head, 2 + cycle * 2);
        let inserted = fixture.repository.commit(&insertion).unwrap();
        assert_warm(&inserted);
        let root = fixture.root(inserted.revision);
        assert_eq!(*promoted_root.get_or_insert(root), root);
        let mut with_winner = fixture.expected.clone();
        with_winner.insert(fixture.winner, fixture.winner.as_bytes().to_vec());
        fixture.assert_records(inserted.revision, &with_winner);
        let deletion = fixture.deletion(inserted.revision, 3 + cycle * 2);
        let deleted = fixture.repository.commit(&deletion).unwrap();
        assert_warm(&deleted);
        assert_eq!(fixture.root(deleted.revision), initial_root);
        fixture.assert_records(deleted.revision, &fixture.expected);
        head = deleted.revision;
        requests.push((insertion, inserted.revision));
        requests.push((deletion, deleted.revision));
    }
    assert_eq!(fixture.repository.head("main").unwrap(), Some(head));
    let witness = fixture.witness();
    for (request, revision) in requests {
        let retry = fixture.repository.commit(&request).unwrap();
        assert!(retry.replayed);
        assert_eq!(retry.revision, revision);
        // Read-only exact transition proof remains independent of writer cache.
        fixture
            .repository
            .verify_draft_revision(revision, &request, gitb_core::Limits::default())
            .unwrap();
    }
    assert_eq!(fixture.repository.head("main").unwrap(), Some(head));
    assert_eq!(fixture.witness(), witness);
    fixture.assert_records(fixture.initial.revision, &fixture.expected);
    fixture
        .repository
        .verify(MaintenanceLimits::default())
        .unwrap();
}

#[test]
fn normal_reopen_is_cold_and_complete_record_reads_do_not_hydrate_writer_cache() {
    let mut fixture = Fixture::new();
    let initial_root = fixture.root(fixture.initial.revision);
    fixture = fixture.reopen();
    fixture.assert_records(fixture.initial.revision, &fixture.expected);
    let insertion = fixture.insertion(fixture.initial.revision, 2);
    let inserted = fixture.repository.commit(&insertion).unwrap();
    assert!(
        inserted.stats.objects_read >= RECORDS as u64,
        "first cold structural proof must actually traverse the uncached model"
    );
    let deletion = fixture.deletion(inserted.revision, 3);
    let deleted = fixture.repository.commit(&deletion).unwrap();
    assert_warm(&deleted);
    assert_eq!(fixture.root(deleted.revision), initial_root);
    fixture.assert_records(deleted.revision, &fixture.expected);
    assert_eq!(
        fixture
            .repository
            .commit(&fixture.initial_request)
            .unwrap()
            .revision,
        fixture.initial.revision
    );
}

#[test]
fn value_rewrites_transfer_known_heights_but_unknown_heights_remain_path_only() {
    let mut fixture = Fixture::new();
    let edited = key(0);
    assert_ne!(edited, fixture.winner);
    let request = CommitRequest {
        branch: "main".into(),
        transaction: transaction(2),
        expected_head: Some(fixture.initial.revision),
        message: "Rewrite a value while preserving known shape".into(),
        changes: vec![Change {
            element: edited,
            expected: Some(Repository::blob_id(&fixture.expected[&edited])),
            value: Some(vec![0xa5; 16]),
        }],
    };
    let changed = fixture.repository.commit(&request).unwrap();
    assert_warm(&changed);
    fixture.expected.insert(edited, vec![0xa5; 16]);
    let changed_root = fixture.root(changed.revision);
    assert_ne!(changed_root, fixture.root(fixture.initial.revision));
    let inserted = fixture
        .repository
        .commit(&fixture.insertion(changed.revision, 3))
        .unwrap();
    assert_warm(&inserted);
    let deleted = fixture
        .repository
        .commit(&fixture.deletion(inserted.revision, 4))
        .unwrap();
    assert_warm(&deleted);
    assert_eq!(fixture.root(deleted.revision), changed_root);
    fixture = fixture.reopen();
    let cold_request = CommitRequest {
        branch: "main".into(),
        transaction: transaction(5),
        expected_head: Some(deleted.revision),
        message: "Cold value rewrite must not force a full shape proof".into(),
        changes: vec![Change {
            element: edited,
            expected: Some(Repository::blob_id(&fixture.expected[&edited])),
            value: Some(vec![0x5a; 16]),
        }],
    };
    let cold_value = fixture.repository.commit(&cold_request).unwrap();
    assert_warm(&cold_value); // Path work bound; the physical height cache is cold.
    fixture.expected.insert(edited, vec![0x5a; 16]);
    let promoted = fixture
        .repository
        .commit(&fixture.insertion(cold_value.revision, 6))
        .unwrap();
    assert!(
        promoted.stats.objects_read >= (RECORDS / 2) as u64,
        "a path-only cold value edit must not invent an entire inherited subtree height"
    );
    let removed = fixture
        .repository
        .commit(&fixture.deletion(promoted.revision, 7))
        .unwrap();
    assert_warm(&removed);
    fixture.assert_records(removed.revision, &fixture.expected);
}

#[test]
fn aborted_second_paired_request_does_not_publish_first_shape_stage() {
    let mut fixture = Fixture::new();
    fixture.repository.create_branch("audit", None).unwrap();
    fixture = fixture.reopen();
    let witness = fixture.witness();
    let main = fixture.initial.revision;
    let root = fixture.root(main);
    let first = fixture.insertion(main, 2);
    let result = fixture.repository.commit_pair(&first, |_first_revision| {
        Ok(CommitRequest {
            branch: "audit".into(),
            transaction: transaction(3),
            expected_head: None,
            message: "Fail the second request after the first structural proof".into(),
            changes: vec![Change {
                element: key(42),
                expected: Some(ContentId::hash(b"absent preimage")),
                value: Some(vec![1]),
            }],
        })
    });
    assert!(matches!(result, Err(Error::Precondition(_))));
    assert_eq!(fixture.repository.head("main").unwrap(), Some(main));
    assert_eq!(fixture.repository.head("audit").unwrap(), None);
    assert_eq!(fixture.root(main), root);
    assert_eq!(fixture.witness(), witness);
    assert!(
        fixture
            .repository
            .retained_draft_receipt(&first)
            .unwrap()
            .is_none()
    );
    fixture.assert_records(main, &fixture.expected);
    let inserted = fixture.repository.commit(&first).unwrap();
    assert!(
        inserted.stats.objects_read >= RECORDS as u64,
        "an aborted stage cannot warm the next independent transaction"
    );
    let deleted = fixture
        .repository
        .commit(&fixture.deletion(inserted.revision, 4))
        .unwrap();
    assert_warm(&deleted);
    assert_eq!(fixture.root(deleted.revision), root);
    fixture.assert_records(deleted.revision, &fixture.expected);
}

#[derive(Default)]
struct CanonicalOracle(BTreeMap<ContentId, Vec<u8>>);
impl gitb_core::tree::Objects for CanonicalOracle {
    fn get(&mut self, id: ContentId) -> gitb_core::Result<Vec<u8>> {
        let bytes = self.0.get(&id).ok_or(Error::Missing(id))?;
        if ContentId::hash(bytes) != id {
            return Err(Error::Integrity("oracle object hash mismatch".into()));
        }
        Ok(bytes.clone())
    }
    fn put(&mut self, bytes: &[u8]) -> gitb_core::Result<ContentId> {
        let id = ContentId::hash(bytes);
        if let Some(previous) = self.0.get(&id) {
            if previous != bytes {
                return Err(Error::Integrity("oracle identity collision".into()));
            }
        } else {
            self.0.insert(id, bytes.to_vec());
        }
        Ok(id)
    }
}
fn compare_with_uncached_build(
    repository: &Repository,
    revision: ContentId,
    expected: &BTreeMap<ElementId, Vec<u8>>,
) {
    let entries: Vec<_> = expected
        .iter()
        .map(|(key, value)| (*key, Repository::blob_id(value)))
        .collect();
    let mut oracle = CanonicalOracle::default();
    // The public portable build explicitly uses NoShapeProofs, independent of
    // this physical native handle's warm staged/committed height observations.
    let root = gitb_core::tree::build(&mut oracle, &entries).unwrap();
    assert_eq!(repository.bounded_revision(revision).unwrap().root, root);
    let mut rows = expected.iter();
    let report = repository
        .visit_records(revision, RecordReadLimits::default(), |element, bytes| {
            let (key, value) = rows.next().expect("unexpected extra native row");
            assert_eq!(element, *key);
            assert_eq!(bytes, value.as_slice());
            Ok(())
        })
        .unwrap();
    assert_eq!(report.records, expected.len());
    assert!(rows.next().is_none());
}

#[test]
fn deterministic_native_mutations_match_uncached_canonical_build_and_retained_history() {
    let directory = tempfile::tempdir().unwrap();
    // Declared after directory, so this native handle is closed first.
    let repository = Repository::create(
        directory.path().join("repo"),
        ProjectId::from_bytes([81; 16]),
    )
    .unwrap();
    let mut expected: BTreeMap<_, _> = (0..128u128)
        .map(|number| (key(number), value(number)))
        .collect();
    let initial = CommitRequest {
        branch: "main".into(),
        transaction: transaction(1),
        expected_head: None,
        message: "Randomized canonical shape oracle baseline".into(),
        changes: expected
            .iter()
            .map(|(element, value)| Change {
                element: *element,
                expected: None,
                value: Some(value.clone()),
            })
            .collect(),
    };
    let mut head = repository.commit(&initial).unwrap().revision;
    let mut historical = vec![(initial, head, expected.clone())];
    compare_with_uncached_build(&repository, head, &expected);
    let mut seed = 0x7d9b_f42c_83e0_1125u64;
    let (mut additions, mut removals, mut modifications) = (0, 0, 0);
    for step in 0..200u8 {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        let number = u128::from((seed >> 16) & 255);
        let element = key(number);
        let old = expected.get(&element).cloned();
        let next = if (seed >> 40).is_multiple_of(3) {
            None
        } else {
            Some(value((u128::from(step) + 1) << 64 | number))
        };
        match (&old, &next) {
            (None, Some(_)) => additions += 1,
            (Some(_), None) => removals += 1,
            (Some(before), Some(after)) if before != after => modifications += 1,
            _ => {}
        }
        let request = CommitRequest {
            branch: "main".into(),
            transaction: transaction(step + 2),
            expected_head: Some(head),
            message: format!("Deterministic mixed shape mutation {step}"),
            changes: vec![Change {
                element,
                expected: old.as_deref().map(Repository::blob_id),
                value: next.clone(),
            }],
        };
        let receipt = repository.commit(&request).unwrap();
        assert!(!receipt.replayed);
        head = receipt.revision;
        if let Some(value) = next {
            expected.insert(element, value);
        } else {
            expected.remove(&element);
        }
        if step % 10 == 0 || step == 199 {
            compare_with_uncached_build(&repository, head, &expected);
            historical.push((request, head, expected.clone()));
        }
    }
    assert!(additions > 0 && removals > 0 && modifications > 0);
    assert_eq!(repository.head("main").unwrap(), Some(head));
    let witness = std::fs::read(directory.path().join("repo/.gitb-storage/witness.json")).unwrap();
    for (request, revision, state) in historical {
        compare_with_uncached_build(&repository, revision, &state);
        repository
            .verify_draft_revision(revision, &request, gitb_core::Limits::default())
            .unwrap();
        let replay = repository.commit(&request).unwrap();
        assert!(replay.replayed);
        assert_eq!(replay.revision, revision);
    }
    assert_eq!(repository.head("main").unwrap(), Some(head));
    assert_eq!(
        std::fs::read(directory.path().join("repo/.gitb-storage/witness.json")).unwrap(),
        witness
    );
    repository.verify(MaintenanceLimits::default()).unwrap();
}
