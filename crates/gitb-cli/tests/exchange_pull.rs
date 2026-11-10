// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use gitb_core::{
    Change, CommitRequest, ContentId, ElementId, MaintenanceLimits, MergeCommitRequest, ProjectId,
    Repository, TransactionId,
};
use serde_json::Value;
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

fn tx(value: u8) -> TransactionId {
    TransactionId::from_bytes([value; 16])
}

fn commit(
    repo: &Repository,
    branch: &str,
    transaction: u8,
    expected_head: Option<ContentId>,
    changes: Vec<Change>,
) -> ContentId {
    repo.commit(&CommitRequest {
        branch: branch.into(),
        transaction: tx(transaction),
        expected_head,
        changes,
        message: "Local pull fixture".into(),
    })
    .unwrap()
    .revision
}

fn row(key: u16, value: u16) -> Change {
    Change {
        element: ElementId::from_bytes((key as u128).to_be_bytes()),
        expected: None,
        value: Some(value.to_be_bytes().to_vec()),
    }
}

fn call(source: &Path, target: &Path, head: ContentId, more: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_gitb"))
        .args(["exchange", "pull"])
        .arg(source)
        .arg(target)
        .args(["--expected-head", &head.to_string()])
        .args(more)
        .output()
        .unwrap()
}

fn result(output: Output) -> Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["ok"], true);
    value["result"].clone()
}

fn refusal(output: Output, text: &str) {
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains(text), "{error}");
}

#[test]
fn selected_pull_skips_shared_data_and_preserves_all_merge_parents_and_local_heads() {
    let directory = tempfile::tempdir().unwrap();
    let source_path = directory.path().join("source");
    let target_path = directory.path().join("target");
    let project = ProjectId::from_bytes([90; 16]);
    let source = Repository::create(&source_path, project).unwrap();
    let target = Repository::create(&target_path, project).unwrap();
    let initial = (0..256).map(|n| row(n, n)).collect::<Vec<_>>();
    let base = commit(&source, "main", 1, None, initial.clone());
    assert_eq!(commit(&target, "main", 1, None, initial), base);
    let limits = MaintenanceLimits::default();
    source.upgrade_merge_dag(limits).unwrap();
    target.upgrade_merge_dag(limits).unwrap();
    target.upgrade_ref_events(limits).unwrap();
    source.create_branch("alternative", Some(base)).unwrap();
    let ours = commit(&source, "main", 2, Some(base), vec![row(300, 41)]);
    let theirs = commit(&source, "alternative", 3, Some(base), vec![row(301, 42)]);
    let proof = source
        .prepare_merge_parents(ours, &[theirs], Default::default())
        .unwrap();
    let head = source
        .commit_merge(
            &MergeCommitRequest {
                branch: "main".into(),
                transaction: tx(4),
                expected_head: ours,
                additional_parents: vec![theirs],
                changes: vec![row(301, 42)],
                message: "Join fixture branches".into(),
            },
            &proof,
        )
        .unwrap()
        .revision;
    let local = commit(&target, "main", 5, Some(base), vec![row(302, 43)]);
    drop(proof);
    drop(source);
    drop(target);
    let alias = format!("received/closure/{head}");
    let witness = target_path.join(".gitb-storage/witness.json");
    let before = fs::read(&witness).unwrap();
    refusal(call(&source_path, &target_path, base, &[]), "head changed");
    refusal(
        call(&source_path, &target_path, head, &["--max-objects", "2"]),
        "object count",
    );
    assert_eq!(fs::read(&witness).unwrap(), before);
    {
        let repo = Repository::open(&target_path).unwrap();
        assert!(repo.head(&alias).is_err());
        assert!(repo.bounded_revision_envelope(head).is_err());
        assert_eq!(repo.head("main").unwrap(), Some(local));
    }
    let pull = result(call(&source_path, &target_path, head, &[]));
    assert_eq!(pull["verified_user_identity"], false);
    assert_eq!(pull["model_branches_updated"], false);
    let pull = &pull["pull"];
    assert_eq!(pull["received_ref"], alias);
    assert_eq!(pull["ref_created"], true);
    assert_eq!(pull["receipts_copied"], 3);
    let verified = pull["verification"]["objects"].as_u64().unwrap();
    let examined = pull["objects_examined"].as_u64().unwrap();
    let copied = pull["objects_copied"].as_u64().unwrap();
    assert!(
        0 < copied && copied < examined && examined < verified,
        "{pull}"
    );
    let after = fs::read(&witness).unwrap();
    assert_ne!(after, before);
    let retry = result(call(&source_path, &target_path, head, &[]));
    assert_eq!(retry["pull"]["ref_created"], false);
    assert_eq!(retry["pull"]["objects_examined"], 1);
    assert_eq!(retry["pull"]["objects_copied"], 0);
    assert_eq!(retry["pull"]["receipts_copied"], 0);
    assert_eq!(fs::read(&witness).unwrap(), after);
    let repo = Repository::open(&target_path).unwrap();
    assert_eq!(repo.head(&alias).unwrap(), Some(head));
    assert_eq!(repo.head("main").unwrap(), Some(local));
    assert_eq!(
        repo.bounded_revision_envelope(head).unwrap().parents(),
        [ours, theirs]
    );
    assert_eq!(
        repo.value(theirs, row(301, 42).element).unwrap(),
        row(301, 42).value
    );
    assert_eq!(repo.verify(limits).unwrap().revisions, 5);
}

#[test]
fn selected_pull_refuses_transaction_collisions_and_event_sources() {
    let directory = tempfile::tempdir().unwrap();
    let source_path = directory.path().join("source");
    let target_path = directory.path().join("target");
    let project = ProjectId::from_bytes([91; 16]);
    let source = Repository::create(&source_path, project).unwrap();
    let target = Repository::create(&target_path, project).unwrap();
    let head = commit(&source, "main", 1, None, vec![row(1, 1)]);
    let local = commit(&target, "main", 1, None, vec![row(1, 2)]);
    drop(source);
    drop(target);
    let witness = target_path.join(".gitb-storage/witness.json");
    let before = fs::read(&witness).unwrap();
    refusal(call(&source_path, &target_path, head, &[]), "transaction");
    assert_eq!(fs::read(&witness).unwrap(), before);
    let source = Repository::open(&source_path).unwrap();
    source.upgrade_merge_dag(Default::default()).unwrap();
    source.upgrade_ref_events(Default::default()).unwrap();
    drop(source);
    refusal(
        call(&source_path, &target_path, head, &[]),
        "without reference-event storage",
    );
    let target = Repository::open(&target_path).unwrap();
    assert_eq!(target.head("main").unwrap(), Some(local));
    assert!(target.head(&format!("received/closure/{head}")).is_err());
    assert_eq!(fs::read(&witness).unwrap(), before);
}
