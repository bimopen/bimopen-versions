// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use gitb_core::{
    Change, CommitRequest, ContentId, ElementId, ProjectId, Repository, TransactionId,
};
use serde_json::{Value, json};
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
fn commit(
    repo: &Repository,
    branch: &str,
    head: Option<ContentId>,
    transaction: u8,
    key: u8,
    before: Option<&[u8]>,
    after: Option<&[u8]>,
) -> ContentId {
    repo.commit(&CommitRequest {
        branch: branch.into(),
        expected_head: head,
        transaction: tx(transaction),
        changes: vec![Change {
            element: element(key),
            expected: before.map(Repository::blob_id),
            value: after.map(<[u8]>::to_vec),
        }],
        message: "Review fixture".into(),
    })
    .unwrap()
    .revision
}
fn call(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_gitb"))
        .args(args)
        .output()
        .unwrap()
}
fn success(args: &[&str]) -> Value {
    let output = call(args);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["ok"], true);
    value["result"].clone()
}
fn refuse(args: &[&str], reason: &str) {
    let output = call(args);
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(reason), "{stderr}");
}
fn p(path: &Path) -> &str {
    path.to_str().unwrap()
}

#[test]
fn local_review_pins_model_context_and_retains_comments_after_later_edits() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("model");
    let repo = Repository::create(&path, ProjectId::from_bytes([12; 16])).unwrap();
    let base = commit(&repo, "main", None, 1, 1, None, Some(b"base"));
    repo.create_branch("feature", Some(base)).unwrap();
    let source = commit(
        &repo,
        "feature",
        Some(base),
        2,
        1,
        Some(b"base"),
        Some(b"proposal"),
    );
    let destination = commit(&repo, "main", Some(base), 3, 2, None, Some(b"destination"));
    drop(repo);

    let review = tx(4).to_string();
    let source_id = source.to_string();
    let destination_id = destination.to_string();
    let base_id = base.to_string();
    let open = [
        "review",
        "open",
        p(&path),
        "--source-branch",
        "feature",
        "--source",
        &source_id,
        "--destination",
        &destination_id,
        "--base",
        &base_id,
        "--transaction",
        &review,
        "--title",
        "Review the design",
    ];
    let witness = path.join(".gitb-storage/witness.json");
    let before = fs::read(&witness).unwrap();
    let mut stale = open;
    stale[8] = &base_id;
    refuse(&stale, "head changed");
    let mut unrelated = open;
    unrelated[10] = &source_id;
    refuse(&unrelated, "not an ancestor of both");
    let invalid_candidate = [open.as_slice(), &["--candidate", &source_id]].concat();
    refuse(&invalid_candidate, "does not descend");
    assert_eq!(fs::read(&witness).unwrap(), before);

    let opened = success(&open);
    assert_eq!(opened["verified_user_identity"], false);
    assert_eq!(opened["approved"], false);
    assert_eq!(opened["shared_admission"], false);
    let opening = opened["local_review"]["receipt"]["revision"]
        .as_str()
        .unwrap();
    let history = ["review", "history", p(&path), &review];
    let observed = success(&history);
    assert_eq!(observed["local_review"]["heads_match_proposal"], true);
    assert_eq!(observed["local_review"]["proposal"]["source"], source_id);
    assert_eq!(
        observed["local_review"]["proposal"]["destination"],
        destination_id
    );

    let anchor_file = temp.path().join("anchor.json");
    let comment_id = tx(5).to_string();
    let comment = [
        "review",
        "comment",
        p(&path),
        &review,
        "--expected-head",
        opening,
        "--transaction",
        &comment_id,
        "--anchor",
        p(&anchor_file),
        "--text",
        "Check the opening width.",
    ];
    let anchor = |record| {
        json!({
            "kind":"property","revision":source,"element":record,"path":"width"
        })
    };
    let before_comment = fs::read(&witness).unwrap();
    fs::write(&anchor_file, anchor(element(99)).to_string()).unwrap();
    refuse(&comment, "absent from its anchored revision");
    assert_eq!(fs::read(&witness).unwrap(), before_comment);
    let original_anchor = anchor(element(1));
    fs::write(&anchor_file, original_anchor.to_string()).unwrap();
    let appended = success(&comment);
    let comment_head = appended["local_review"]["receipt"]["revision"]
        .as_str()
        .unwrap();

    let repo = Repository::open(&path).unwrap();
    assert_eq!(repo.head("main").unwrap(), Some(destination));
    assert_eq!(repo.head("feature").unwrap(), Some(source));
    let advanced = commit(
        &repo,
        "feature",
        Some(source),
        6,
        1,
        Some(b"proposal"),
        None,
    );
    drop(repo);
    let floor = fs::read(&witness).unwrap();
    assert_eq!(success(&open)["local_review"]["receipt"]["replayed"], true);
    assert_eq!(
        success(&comment)["local_review"]["receipt"]["replayed"],
        true
    );
    let mut duplicate = comment;
    duplicate[11] = "Changed text";
    refuse(&duplicate, "transaction identifier was reused");
    assert_eq!(fs::read(&witness).unwrap(), floor);

    let first = success(&[history.as_slice(), &["--limit", "1"]].concat());
    let page = &first["local_review"];
    assert_eq!(page["observed_source"], advanced.to_string());
    assert_eq!(page["heads_match_proposal"], false);
    assert_eq!(page["proposal"]["source"], source_id);
    assert_eq!(page["events"][0]["revision"], comment_head);
    assert_eq!(
        page["events"][0]["event"]["data"]["anchor"],
        original_anchor
    );
    assert_eq!(page["next"], opening);
    let second = success(&[history.as_slice(), &["--start", opening, "--limit", "1"]].concat());
    assert_eq!(second["local_review"]["events"][0]["event"]["kind"], "open");
    assert_eq!(second["local_review"]["next"], Value::Null);

    let backup = temp.path().join("backup");
    let restored = temp.path().join("restored");
    success(&["backup", p(&path), p(&backup)]);
    success(&["restore", p(&backup), p(&restored)]);
    let after = success(&["review", "history", p(&restored), &review]);
    assert_eq!(
        after["local_review"]["events"][0]["event"]["data"]["anchor"],
        original_anchor
    );
    assert_eq!(after["local_review"]["proposal"], page["proposal"]);
    assert_eq!(after["local_review"]["head"], comment_head);
}
