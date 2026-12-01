// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
#![cfg(all(feature = "native-store", not(target_family = "wasm")))]

use gitb_core::{
    Change, CommitRequest, ContentId, ElementId, Error, MaintenanceLimits, ProjectId, Repository,
    TransactionId,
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
fn logical_branch_deletion_retains_revisions_objects_and_backup_history() {
    let (t, r) = repo();
    let first = r.commit(&request(1, None, vec![add(1, b"wall")])).unwrap();
    r.create_branch("proposal", Some(first.revision)).unwrap();
    let second = r
        .commit(&CommitRequest {
            branch: "proposal".into(),
            transaction: TransactionId::from_bytes(2u128.to_be_bytes()),
            expected_head: Some(first.revision),
            changes: vec![add(2, b"window")],
            message: "Add a window on proposal".into(),
        })
        .unwrap();

    assert!(matches!(
        r.delete_branch("proposal", Some(first.revision)),
        Err(Error::HeadChanged)
    ));
    assert_eq!(r.head("proposal").unwrap(), Some(second.revision));
    r.delete_branch("proposal", Some(second.revision)).unwrap();
    assert!(matches!(
        r.head("proposal"),
        Err(Error::BranchMissing(name)) if name == "proposal"
    ));
    assert_eq!(r.head("main").unwrap(), Some(first.revision));
    assert_eq!(
        r.value(first.revision, id(1)).unwrap().as_deref(),
        Some(&b"wall"[..])
    );
    assert_eq!(
        r.value(second.revision, id(2)).unwrap().as_deref(),
        Some(&b"window"[..])
    );
    assert_eq!(r.revision(second.revision).unwrap().project, r.project());
    assert!(
        r.branch_page(None, 128)
            .unwrap()
            .branches
            .iter()
            .all(|branch| branch.name != "proposal")
    );

    let backup_path = t.path().join("after-delete.gbbak");
    let backup = r
        .export_backup(&backup_path, MaintenanceLimits::default())
        .unwrap();
    let (restored, restored_backup) = Repository::restore_backup(
        &backup_path,
        t.path().join("restored"),
        Some(backup.snapshot),
        MaintenanceLimits::default(),
    )
    .unwrap();
    assert_eq!(restored_backup.snapshot, backup.snapshot);
    assert!(matches!(
        restored.head("proposal"),
        Err(Error::BranchMissing(_))
    ));
    assert_eq!(
        restored.value(second.revision, id(2)).unwrap().as_deref(),
        Some(&b"window"[..])
    );
}

#[test]
fn branch_deletion_requires_local_draft_and_rejects_managed_namespaces() {
    let (_t, r) = repo();
    r.create_branch("received/transfer", None).unwrap();
    assert!(matches!(
        r.delete_branch("received/transfer", None),
        Err(Error::Invalid(_))
    ));
    assert_eq!(r.head("received/transfer").unwrap(), None);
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
fn preview_measures_exact_transition_without_publishing() {
    let (_t, r) = repo();
    let base = r
        .commit(&request(
            40,
            None,
            vec![
                add(1, b"wall"),
                add(2, b"window"),
                add(3, b"door"),
                add(4, b"tile"),
            ],
        ))
        .unwrap();
    let q = request(
        41,
        Some(base.revision),
        vec![
            Change {
                element: id(2),
                expected: Some(Repository::blob_id(b"window")),
                value: Some(b"window-v2".to_vec()),
            },
            Change {
                element: id(3),
                expected: Some(Repository::blob_id(b"door")),
                value: None,
            },
            add(5, b"new row"),
        ],
    );
    let limits = gitb_core::tree::ChangeLimits::default();
    let preview = r
        .preview_commit_changes(&q, limits, 1 << 20, std::time::Duration::from_secs(30))
        .unwrap();
    assert_eq!(r.head("main").unwrap(), Some(base.revision));

    let receipt = r.commit(&q).unwrap();
    let parent = r.revision(receipt.revision).unwrap().parent;
    let actual = r
        .visit_changes_preflight(parent.unwrap(), receipt.revision, limits, |_| Ok(()))
        .unwrap();
    assert_eq!(preview, actual);
    assert_eq!(preview.changes, 3);
    assert!(preview.work > 0);
}

#[test]
fn preview_respects_shared_staging_cap_and_does_not_consume_transaction() {
    let (_t, r) = repo();
    let base = r.commit(&request(42, None, vec![add(1, b"base")])).unwrap();
    let q = request(43, Some(base.revision), vec![add(2, b"new object")]);
    let error = r
        .preview_commit_changes(
            &q,
            gitb_core::tree::ChangeLimits::default(),
            0,
            std::time::Duration::from_secs(30),
        )
        .unwrap_err();
    assert!(matches!(error, Error::Limit("preview staging bytes")));
    assert_eq!(r.head("main").unwrap(), Some(base.revision));
    assert!(!r.commit(&q).unwrap().replayed);
}

#[test]
fn preview_deadline_refuses_and_aborts_the_candidate_write() {
    let (_t, r) = repo();
    let base = r.commit(&request(44, None, vec![add(1, b"base")])).unwrap();
    let q = request(45, Some(base.revision), vec![add(2, b"candidate")]);
    let error = r
        .preview_commit_changes(
            &q,
            gitb_core::tree::ChangeLimits::default(),
            1 << 20,
            std::time::Duration::ZERO,
        )
        .unwrap_err();
    assert!(matches!(error, Error::Limit("preview duration")));
    assert_eq!(r.head("main").unwrap(), Some(base.revision));
    assert!(!r.commit(&q).unwrap().replayed);
}

#[test]
fn repository_cache_epoch_is_handle_scoped_and_commit_invalidated() {
    let (_ta, a) = repo();
    let (_tb, b) = repo();
    let a_epoch = a.cache_epoch().unwrap();
    let b_epoch = b.cache_epoch().unwrap();
    assert_ne!(a_epoch, b_epoch);

    let preview = request(46, None, vec![add(1, b"preview")]);
    a.preview_commit_changes(
        &preview,
        gitb_core::tree::ChangeLimits::default(),
        1 << 20,
        std::time::Duration::from_secs(30),
    )
    .unwrap();
    assert_eq!(a.cache_epoch().unwrap(), a_epoch);

    a.commit(&preview).unwrap();
    let committed_epoch = a.cache_epoch().unwrap();
    assert_ne!(committed_epoch, a_epoch);
    let committed_head = a.head("main").unwrap().unwrap();
    a.create_branch("secondary", Some(committed_head)).unwrap();
    assert_ne!(a.cache_epoch().unwrap(), committed_epoch);
    assert_eq!(b.cache_epoch().unwrap(), b_epoch);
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
