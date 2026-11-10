// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use gitb_core::{
    Change, CommitRequest, ContentId, ElementId, Error, MergeCommitRequest, ProjectId, Repository,
    RevertRequest, RevertSelection, TransactionId,
};
use serde_json::Value;
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

fn tx(byte: u8) -> TransactionId {
    TransactionId::from_bytes([byte; 16])
}
fn element(byte: u8) -> ElementId {
    ElementId::from_bytes([byte; 16])
}
fn change(key: u8, before: Option<&[u8]>, after: Option<&[u8]>) -> Change {
    Change {
        element: element(key),
        expected: before.map(Repository::blob_id),
        value: after.map(<[u8]>::to_vec),
    }
}
fn commit(
    repo: &Repository,
    branch: &str,
    head: Option<ContentId>,
    transaction: u8,
    changes: Vec<Change>,
) -> ContentId {
    repo.commit(&CommitRequest {
        branch: branch.into(),
        expected_head: head,
        transaction: tx(transaction),
        changes,
        message: "Revert fixture".into(),
    })
    .unwrap()
    .revision
}
fn call(path: &Path, mode: &str, revision: ContentId, head: ContentId, more: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_gitb"))
        .args(["revert", mode])
        .arg(path)
        .args([&revision.to_string(), "--expected-head", &head.to_string()])
        .args(more)
        .output()
        .unwrap()
}
fn success(output: Output) -> Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["ok"], true);
    value["result"].clone()
}
fn refusal(output: Output, reason: &str) {
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(reason), "{stderr}");
}

#[test]
fn prepared_revert_is_bound_to_its_repository_selection_and_format() {
    let temp = tempfile::tempdir().unwrap();
    let project = ProjectId::from_bytes([44; 16]);
    let repo = Repository::create(temp.path().join("repo"), project).unwrap();
    let other = Repository::create(temp.path().join("other"), project).unwrap();
    let selected = commit(
        &repo,
        "main",
        None,
        1,
        vec![change(1, None, Some(b"first"))],
    );
    assert_eq!(
        commit(
            &other,
            "main",
            None,
            1,
            vec![change(1, None, Some(b"first"))]
        ),
        selected
    );
    let mut request = RevertRequest {
        selection: RevertSelection {
            revision: selected,
            expected_head: selected,
            mainline: None,
        },
        branch: "main".into(),
        transaction: tx(2),
        message: String::new(),
        allow_unvalidated: true,
    };
    let prepared = repo
        .prepare_local_revert(request.selection, Default::default())
        .unwrap();
    assert!(matches!(
        other.apply_prepared_local_revert(&request, &prepared),
        Err(Error::Invalid(_))
    ));
    request.selection.expected_head = ContentId::hash(b"different head");
    assert!(matches!(
        repo.apply_prepared_local_revert(&request, &prepared),
        Err(Error::Invalid(_))
    ));
    request.selection.expected_head = selected;
    repo.upgrade_merge_dag(Default::default()).unwrap();
    assert!(matches!(
        repo.apply_prepared_local_revert(&request, &prepared),
        Err(Error::Invalid(_))
    ));
    assert_eq!(repo.head("main").unwrap(), Some(selected));
    assert_eq!(other.head("main").unwrap(), Some(selected));
    assert!(
        !repo
            .revert_local_draft(&request, Default::default())
            .unwrap()
            .replayed
    );
}

#[test]
fn compensates_exact_changes_without_discarding_later_history() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("repo");
    let repo = Repository::create(&path, ProjectId::from_bytes([42; 16])).unwrap();
    let base = commit(
        &repo,
        "main",
        None,
        1,
        vec![
            change(2, None, Some(b"old")),
            change(3, None, Some(b"")),
            change(4, None, Some(b"base")),
        ],
    );
    let original = commit(
        &repo,
        "main",
        Some(base),
        2,
        vec![
            change(1, None, Some(b"added")),
            change(2, Some(b"old"), Some(b"new")),
            change(3, Some(b""), None),
            change(4, Some(b"base"), Some(b"changed")),
        ],
    );
    let conflict_head = commit(
        &repo,
        "main",
        Some(original),
        3,
        vec![
            change(2, Some(b"new"), Some(b"conflict")),
            change(4, Some(b"changed"), Some(b"base")),
            change(5, None, Some(b"later")),
        ],
    );
    drop(repo);

    let witness = path.join(".gitb-storage/witness.json");
    let before = fs::read(&witness).unwrap();
    let preview = success(call(&path, "preview", original, conflict_head, &[]));
    let rows = preview["records"].as_array().unwrap();
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[0]["status"], "apply");
    assert_eq!(rows[1]["status"], "conflict");
    assert_eq!(rows[1]["element"], element(2).to_string());
    assert_eq!(rows[2]["status"], "apply");
    assert_eq!(rows[3]["status"], "already_restored");
    assert_eq!(preview["semantically_validated"], false);
    let transaction = tx(5).to_string();
    let args = [
        "--transaction",
        &transaction,
        "--allow-unvalidated",
        "--message",
        "Correction",
    ];
    refusal(
        call(&path, "apply", original, conflict_head, &args),
        "revert conflict",
    );
    refusal(
        call(&path, "apply", original, conflict_head, &args[..2]),
        "explicit acceptance",
    );
    assert_eq!(fs::read(&witness).unwrap(), before);

    let repo = Repository::open(&path).unwrap();
    let head = commit(
        &repo,
        "main",
        Some(conflict_head),
        4,
        vec![change(2, Some(b"conflict"), Some(b"new"))],
    );
    drop(repo);
    let before = fs::read(&witness).unwrap();
    refusal(
        call(&path, "apply", original, original, &args),
        "head changed",
    );
    refusal(
        call(&path, "preview", head, original, &[]),
        "not an ancestor",
    );
    assert_eq!(fs::read(&witness).unwrap(), before);
    let applied = success(call(&path, "apply", original, head, &args));
    assert_eq!(applied["semantically_validated"], false);
    assert_eq!(applied["receipt"]["replayed"], false);
    let reverted: ContentId = applied["receipt"]["revision"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let after = fs::read(&witness).unwrap();
    let retry = success(call(&path, "apply", original, head, &args));
    assert_eq!(retry["receipt"]["replayed"], true);
    assert_eq!(retry["receipt"]["revision"], reverted.to_string());
    let mut changed = args;
    changed[4] = "Changed explanation";
    refusal(
        call(&path, "apply", original, head, &changed),
        "transaction identifier was reused",
    );
    assert_eq!(fs::read(&witness).unwrap(), after);

    let repo = Repository::open(&path).unwrap();
    assert_eq!(repo.head("main").unwrap(), Some(reverted));
    let revision = repo.bounded_revision_envelope(reverted).unwrap();
    assert_eq!(revision.parents(), [head]);
    assert_eq!(
        revision.message(),
        format!("Revert {original}\n\nCorrection")
    );
    assert_eq!(repo.value(reverted, element(1)).unwrap(), None);
    assert_eq!(
        repo.value(reverted, element(2)).unwrap(),
        Some(b"old".to_vec())
    );
    assert_eq!(repo.value(reverted, element(3)).unwrap(), Some(Vec::new()));
    assert_eq!(
        repo.value(reverted, element(4)).unwrap(),
        Some(b"base".to_vec())
    );
    assert_eq!(
        repo.value(reverted, element(5)).unwrap(),
        Some(b"later".to_vec())
    );
    assert_eq!(
        repo.value(original, element(2)).unwrap(),
        Some(b"new".to_vec())
    );
}

#[test]
fn merge_revert_uses_the_explicit_parent_and_retains_the_dag() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("repo");
    let repo = Repository::create(&path, ProjectId::from_bytes([43; 16])).unwrap();
    repo.upgrade_merge_dag(Default::default()).unwrap();
    let base = commit(&repo, "main", None, 1, vec![change(1, None, Some(b"base"))]);
    repo.create_branch("alternate", Some(base)).unwrap();
    let ours = commit(
        &repo,
        "main",
        Some(base),
        2,
        vec![change(2, None, Some(b"ours"))],
    );
    let theirs = commit(
        &repo,
        "alternate",
        Some(base),
        3,
        vec![change(3, None, Some(b"theirs"))],
    );
    let proof = repo
        .prepare_merge_parents(ours, &[theirs], Default::default())
        .unwrap();
    let merge = repo
        .commit_merge(
            &MergeCommitRequest {
                branch: "main".into(),
                transaction: tx(4),
                expected_head: ours,
                additional_parents: vec![theirs],
                changes: vec![change(3, None, Some(b"theirs"))],
                message: "Join".into(),
            },
            &proof,
        )
        .unwrap()
        .revision;
    drop(proof);
    drop(repo);

    refusal(
        call(&path, "preview", merge, merge, &[]),
        "requires an explicit mainline",
    );
    refusal(
        call(&path, "preview", merge, merge, &["--mainline", "0"]),
        "outside",
    );
    refusal(
        call(&path, "preview", theirs, merge, &["--mainline", "1"]),
        "only to merge",
    );
    let preview = success(call(&path, "preview", merge, merge, &["--mainline", "2"]));
    assert_eq!(preview["parent"], theirs.to_string());
    assert_eq!(preview["records"][0]["element"], element(2).to_string());
    let reverted = success(call(
        &path,
        "apply",
        merge,
        merge,
        &[
            "--mainline",
            "2",
            "--transaction",
            &tx(5).to_string(),
            "--allow-unvalidated",
        ],
    ));
    let reverted: ContentId = reverted["receipt"]["revision"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let repo = Repository::open(&path).unwrap();
    assert_eq!(
        repo.bounded_revision_envelope(reverted).unwrap().parents(),
        [merge]
    );
    assert_eq!(
        repo.bounded_revision_envelope(merge).unwrap().parents(),
        [ours, theirs]
    );
    assert_eq!(repo.head("alternate").unwrap(), Some(theirs));
    assert_eq!(repo.value(reverted, element(2)).unwrap(), None);
    assert_eq!(
        repo.value(reverted, element(3)).unwrap(),
        Some(b"theirs".to_vec())
    );
}
