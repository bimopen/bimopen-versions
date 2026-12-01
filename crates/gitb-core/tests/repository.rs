// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
#![cfg(all(feature = "native-store", not(target_family = "wasm")))]

use gitb_core::{
    Change, CommitRequest, ContentId, ElementId, Error, ProjectId, Repository, TransactionId,
};
use tempfile::TempDir;

fn id(n: u128) -> ElementId {
    ElementId::from_bytes(n.to_be_bytes())
}
fn request(n: u128, head: Option<ContentId>, changes: Vec<Change>) -> CommitRequest {
    CommitRequest {
        branch: "main".into(),
        transaction: TransactionId::from_bytes(n.to_be_bytes()),
        expected_head: head,
        changes,
        message: format!("Draft {n}"),
    }
}
fn add(n: u128, value: &[u8]) -> Change {
    Change {
        element: id(n),
        expected: None,
        value: Some(value.to_vec()),
    }
}
fn repo() -> (TempDir, Repository) {
    let t = TempDir::new().unwrap();
    let r = Repository::create(t.path().join("repo"), ProjectId::from_bytes([1; 16])).unwrap();
    (t, r)
}

#[test]
fn persistent_history_branch_isolation_and_portable_folder() {
    let (t, r) = repo();
    let a = r
        .commit(&request(1, None, vec![add(1, b"wall"), add(2, b"window")]))
        .unwrap();
    r.create_branch("proposal", Some(a.revision)).unwrap();
    let mut q = request(
        2,
        Some(a.revision),
        vec![Change {
            element: id(1),
            expected: Some(Repository::blob_id(b"wall")),
            value: Some(b"new wall".to_vec()),
        }],
    );
    q.branch = "proposal".into();
    let b = r.commit(&q).unwrap();
    assert_eq!(r.head("main").unwrap(), Some(a.revision));
    assert_eq!(r.value(a.revision, id(1)).unwrap().unwrap(), b"wall");
    assert_eq!(r.value(b.revision, id(1)).unwrap().unwrap(), b"new wall");
    drop(r);
    std::fs::rename(t.path().join("repo"), t.path().join("moved")).unwrap();
    let r = Repository::open(t.path().join("moved")).unwrap();
    assert_eq!(r.head("proposal").unwrap(), Some(b.revision));
    assert_eq!(r.value(b.revision, id(2)).unwrap().unwrap(), b"window");
}
#[test]
fn retry_after_later_commits_is_idempotent_and_reuse_is_rejected() {
    let (_t, r) = repo();
    let q = request(1, None, vec![add(1, b"a")]);
    let a = r.commit(&q).unwrap();
    let b = r
        .commit(&request(2, Some(a.revision), vec![add(2, b"b")]))
        .unwrap();
    let retry = r.commit(&q).unwrap();
    assert!(retry.replayed);
    assert_eq!(retry.revision, a.revision);
    assert_eq!(r.head("main").unwrap(), Some(b.revision));
    let mut changed = q.clone();
    changed.message = "Different".into();
    assert!(matches!(r.commit(&changed), Err(Error::TransactionReused)));
}
#[test]
fn precondition_failure_and_stale_head_leave_no_partial_changes() {
    let (_t, r) = repo();
    let a = r.commit(&request(1, None, vec![add(1, b"a")])).unwrap();
    let invalid = request(
        2,
        Some(a.revision),
        vec![add(2, b"b"), add(1, b"overwrite")],
    );
    assert!(matches!(r.commit(&invalid), Err(Error::Precondition(_))));
    assert_eq!(r.head("main").unwrap(), Some(a.revision));
    assert_eq!(r.value(a.revision, id(2)).unwrap(), None);
    let stale = request(3, None, vec![add(3, b"c")]);
    assert!(matches!(r.commit(&stale), Err(Error::HeadChanged)));
    let good = r
        .commit(&request(2, Some(a.revision), vec![add(2, b"b")]))
        .unwrap();
    assert_ne!(good.revision, a.revision);
}
#[test]
fn canonical_request_order_and_empty_value_are_unambiguous() {
    let (_t, r) = repo();
    let q = request(1, None, vec![add(2, b""), add(1, b"a")]);
    let a = r.commit(&q).unwrap();
    let mut reordered = q;
    reordered.changes.reverse();
    assert!(r.commit(&reordered).unwrap().replayed);
    assert_eq!(r.value(a.revision, id(2)).unwrap(), Some(vec![]));
    assert_eq!(r.value(a.revision, id(3)).unwrap(), None);
    let b = r
        .commit(&request(
            2,
            Some(a.revision),
            vec![Change {
                element: id(2),
                expected: Some(Repository::blob_id(b"")),
                value: None,
            }],
        ))
        .unwrap();
    assert_eq!(r.value(b.revision, id(2)).unwrap(), None);
    assert_eq!(r.value(a.revision, id(2)).unwrap(), Some(vec![]));
}

#[test]
fn bounded_point_reads_refuse_oversized_values_and_preserve_empty_values() {
    let (_t, repository) = repo();
    let revision = repository
        .commit(&request(1, None, vec![add(1, b"small"), add(2, b"")]))
        .unwrap()
        .revision;
    assert!(matches!(
        repository.value_with_limit(revision, id(1), 4),
        Err(Error::Limit(_))
    ));
    assert_eq!(
        repository.value_with_limit(revision, id(1), 5).unwrap(),
        Some(b"small".to_vec())
    );
    assert_eq!(
        repository.value_with_limit(revision, id(2), 0).unwrap(),
        Some(Vec::new())
    );
    assert_eq!(
        repository.value_with_limit(revision, id(3), 0).unwrap(),
        None
    );
}

#[test]
fn limits_duplicates_and_existing_paths_fail_safely() {
    let (t, mut r) = repo();
    assert!(Repository::create(t.path().join("repo"), ProjectId::from_bytes([2; 16])).is_err());
    assert!(matches!(
        r.commit(&request(1, None, vec![add(1, b"a"), add(1, b"b")])),
        Err(Error::Invalid(_))
    ));
    r.set_limits(gitb_core::Limits {
        max_value_bytes: 1,
        ..Default::default()
    })
    .unwrap();
    assert!(matches!(
        r.commit(&request(1, None, vec![add(1, b"large")])),
        Err(Error::Limit(_))
    ));
    assert_eq!(r.head("main").unwrap(), None);
    for name in ["../outside", "bad name", "a//b", "/absolute", ""] {
        assert!(r.create_branch(name, None).is_err());
    }
}
#[test]
fn repository_owner_excludes_second_process_handle() {
    let (t, _r) = repo();
    assert!(Repository::open(t.path().join("repo")).is_err());
}
#[test]
fn one_edit_does_not_rewrite_the_model() {
    let (_t, r) = repo();
    let changes = (0..2000).map(|n| add(n, b"common resource")).collect();
    let a = r.commit(&request(1, None, changes)).unwrap();
    let b = r
        .commit(&request(
            2,
            Some(a.revision),
            vec![Change {
                element: id(1000),
                expected: Some(Repository::blob_id(b"common resource")),
                value: Some(b"edited resource".to_vec()),
            }],
        ))
        .unwrap();
    assert!(b.stats.objects_read < 128, "{:?}", b.stats);
    assert!(b.stats.objects_inserted < 64, "{:?}", b.stats);
    assert!(b.stats.bytes_inserted < 8192, "{:?}", b.stats);
}

#[test]
fn concurrent_writers_cannot_publish_over_an_advanced_head() {
    let (_t, r) = repo();
    let barrier = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        let first = scope.spawn(|| {
            barrier.wait();
            r.commit(&request(1, None, vec![add(1, b"first")]))
        });
        let second = scope.spawn(|| {
            barrier.wait();
            r.commit(&request(2, None, vec![add(2, b"second")]))
        });
        let a = first.join().unwrap();
        let b = second.join().unwrap();
        assert_eq!(usize::from(a.is_ok()) + usize::from(b.is_ok()), 1);
        let rejected = if a.is_err() { a } else { b };
        assert!(matches!(rejected, Err(Error::HeadChanged)));
    });
}
