// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use bimv_core::{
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
    Command::new(env!("CARGO_BIN_EXE_bimv"))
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
    let witness = target_path.join(".bimv-storage/witness.json");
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
fn selected_pull_requires_explicit_scope_and_refuses_transaction_collisions() {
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
    let witness = target_path.join(".bimv-storage/witness.json");
    let before = fs::read(&witness).unwrap();
    refusal(call(&source_path, &target_path, head, &[]), "transaction");
    assert_eq!(fs::read(&witness).unwrap(), before);
    let source = Repository::open(&source_path).unwrap();
    source.upgrade_merge_dag(Default::default()).unwrap();
    source.upgrade_ref_events(Default::default()).unwrap();
    drop(source);
    refusal(
        call(&source_path, &target_path, head, &[]),
        "select model-only",
    );
    let target = Repository::open(&target_path).unwrap();
    target.upgrade_merge_dag(Default::default()).unwrap();
    drop(target);
    let before = fs::read(&witness).unwrap();
    refusal(
        call(&source_path, &target_path, head, &["--model-only"]),
        "transaction",
    );
    let target = Repository::open(&target_path).unwrap();
    assert_eq!(target.head("main").unwrap(), Some(local));
    assert!(target.head(&format!("received/closure/{head}")).is_err());
    assert_eq!(fs::read(&witness).unwrap(), before);
    drop(target);
    let source = Repository::open(&source_path).unwrap();
    source.create_branch("clean", None).unwrap();
    let clean = commit(&source, "clean", 2, None, vec![row(2, 3)]);
    drop(source);
    let copied = result(call(
        &source_path,
        &target_path,
        clean,
        &["--branch", "clean", "--model-only"],
    ));
    assert_eq!(copied["model_closure_only"], true);
    let target = Repository::open(&target_path).unwrap();
    assert_eq!(target.head("main").unwrap(), Some(local));
    assert_eq!(
        target.head(&format!("received/closure/{clean}")).unwrap(),
        Some(clean)
    );
}

#[test]
fn portable_delta_verifies_the_exact_difference_and_keeps_the_local_branch() {
    let directory = tempfile::tempdir().unwrap();
    let source_path = directory.path().join("source");
    let target_path = directory.path().join("target");
    let bundle = directory.path().join("changes.gbdelta");
    let second_bundle = directory.path().join("changes-copy.gbdelta");
    let changed_bundle = directory.path().join("changed.gbdelta");
    let witness = target_path.join(".bimv-storage/witness.json");
    let project = ProjectId::from_bytes([91; 16]);
    let source = Repository::create(&source_path, project).unwrap();
    let target = Repository::create(&target_path, project).unwrap();
    let initial = (0..256).map(|n| row(n, n)).collect::<Vec<_>>();
    let base = commit(&source, "main", 1, None, initial.clone());
    let head = commit(&source, "main", 2, Some(base), vec![row(300, 41)]);
    drop(source);
    drop(target);

    let export = |path: &Path, expected_head: ContentId| {
        Command::new(env!("CARGO_BIN_EXE_bimv"))
            .args(["exchange", "export-delta"])
            .arg(&source_path)
            .arg(path)
            .args([
                "--base",
                &base.to_string(),
                "--expected-head",
                &expected_head.to_string(),
            ])
            .output()
            .unwrap()
    };
    let import = |path: &Path, extra: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_bimv"))
            .args(["exchange", "import-delta"])
            .arg(&target_path)
            .arg(path)
            .args(extra)
            .output()
            .unwrap()
    };
    refusal(export(&bundle, base), "head changed");
    assert!(!bundle.exists());
    let sent = result(export(&bundle, head));
    let sent = &sent["bundle"];
    let bytes = fs::read(&bundle).unwrap();
    assert_eq!(sent["base"], base.to_string());
    assert_eq!(sent["head"], head.to_string());
    assert_eq!(sent["bundle_bytes"], bytes.len());
    assert!(!export(&bundle, head).status.success());
    assert_eq!(fs::read(&bundle).unwrap(), bytes);
    assert_eq!(result(export(&second_bundle, head))["bundle"], *sent);
    assert_eq!(fs::read(&second_bundle).unwrap(), bytes);

    let before_base = fs::read(&witness).unwrap();
    refusal(import(&bundle, &[]), "missing object");
    assert_eq!(fs::read(&witness).unwrap(), before_base);
    let target = Repository::open(&target_path).unwrap();
    assert_eq!(commit(&target, "main", 1, None, initial), base);
    let local = commit(&target, "main", 3, Some(base), vec![row(301, 42)]);
    drop(target);
    let before = fs::read(&witness).unwrap();
    let mut corrupt = bytes.clone();
    *corrupt.last_mut().unwrap() ^= 1;
    fs::write(&changed_bundle, corrupt).unwrap();
    refusal(import(&changed_bundle, &[]), "checksum mismatch");
    refusal(
        import(&bundle, &["--expected-checksum", &"01".repeat(32)]),
        "checksum mismatch",
    );
    assert_eq!(fs::read(&witness).unwrap(), before);

    let checksum = sent["checksum"].as_str().unwrap();
    let received = result(import(&bundle, &["--expected-checksum", checksum]));
    assert_eq!(received["verified_user_identity"], false);
    assert_eq!(received["model_branches_updated"], false);
    let received = &received["bundle"];
    assert_eq!(received["objects_inserted"], sent["objects"]);
    assert_eq!(received["receipts_inserted"], 1);
    assert!(
        received["objects"].as_u64().unwrap()
            < received["verification"]["objects"].as_u64().unwrap()
    );
    let alias = format!("received/closure/{head}");
    assert_eq!(received["received_ref"], alias);
    let after = fs::read(&witness).unwrap();
    assert_ne!(after, before);
    let retry = result(import(&bundle, &[]));
    assert_eq!(retry["bundle"]["objects_inserted"], 0);
    assert_eq!(retry["bundle"]["receipts_inserted"], 0);
    assert_eq!(retry["bundle"]["ref_created"], false);
    assert_eq!(fs::read(&witness).unwrap(), after);

    // Even with the full head already present, a rechecksummed but incomplete
    // artifact must not pass as a portable delta against the declared base.
    const HEADER_BYTES: usize = 8 + 16 + 1 + 32 + 32;
    let mut incomplete = bytes[..HEADER_BYTES].to_vec();
    incomplete.push(0);
    let digest = ContentId::hash(&incomplete);
    incomplete.extend_from_slice(digest.as_bytes());
    fs::write(&changed_bundle, incomplete).unwrap();
    refusal(import(&changed_bundle, &[]), "rows do not match");
    assert_eq!(fs::read(&witness).unwrap(), after);
    let target = Repository::open(&target_path).unwrap();
    assert_eq!(target.head(&alias).unwrap(), Some(head));
    assert_eq!(target.head("main").unwrap(), Some(local));
    assert_eq!(
        target.value(head, row(300, 41).element).unwrap(),
        Some(41_u16.to_be_bytes().to_vec())
    );
}

#[test]
fn sparse_transfer_resumes_from_cache_and_verifies_a_base_larger_than_the_wire_budget() {
    let directory = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o700)).unwrap();
    }
    let source_path = directory.path().join("source");
    let target_path = directory.path().join("target");
    let cache = directory.path().join("cache");
    let delta = directory.path().join("changes.gbdelta");
    let manifest = directory.path().join("manifest");
    let corrupt = directory.path().join("corrupt.gbdelta");
    let witness = target_path.join(".bimv-storage/witness.json");
    let project = ProjectId::from_bytes([92; 16]);
    let source = Repository::create(&source_path, project).unwrap();
    drop(Repository::create(&target_path, project).unwrap());
    let initial = vec![Change {
        value: Some(vec![0x38; 128 << 10]),
        ..row(1, 1)
    }];
    let base = commit(&source, "main", 1, None, initial.clone());
    let head = commit(&source, "main", 2, Some(base), vec![row(2, 42)]);
    drop(source);
    let path = |value: &Path| value.to_str().unwrap().to_owned();
    let source_path = path(&source_path);
    let target_path = path(&target_path);
    let cache = path(&cache);
    let delta = path(&delta);
    let manifest = path(&manifest);
    let corrupt = path(&corrupt);
    let command = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_bimv"))
            .arg("exchange")
            .args(args)
            .output()
            .unwrap()
    };
    let transfer = |args: &[&str]| {
        let mut command_line = vec!["transfer"];
        command_line.extend_from_slice(args);
        command_line.extend_from_slice(&["--max-transfer-bytes", "4096"]);
        command(&command_line)
    };
    let sent = result(command(&[
        "export-delta",
        &source_path,
        &delta,
        "--base",
        &base.to_string(),
        "--expected-head",
        &head.to_string(),
    ]));
    let mut malformed = fs::read(&delta).unwrap();
    *malformed.last_mut().unwrap() ^= 1;
    fs::write(&corrupt, malformed).unwrap();
    refusal(
        transfer(&["prepare-delta", &corrupt, &manifest]),
        "checksum mismatch",
    );
    assert!(!Path::new(&manifest).exists());
    let prepared = result(transfer(&["prepare-delta", &delta, &manifest]));
    let id = prepared["transfer_id"].as_str().unwrap();
    let checksum = prepared["bundle_checksum"].as_str().unwrap();
    assert_eq!(prepared["bundle_checksum"], sent["bundle"]["checksum"]);
    assert_eq!(prepared["base"], base.to_string());
    assert_eq!(prepared["head"], head.to_string());
    let receive = [
        "receive",
        &cache,
        &delta,
        &manifest,
        "--expected-manifest",
        id,
    ];
    let partial = result(transfer(
        &[receive.as_slice(), &["--max-chunks-per-run", "1"]].concat(),
    ));
    assert_eq!(partial["received_chunks"], 1);
    assert_eq!(partial["transport_complete"], false);
    let status = result(transfer(&["status", &cache, id]));
    assert_eq!(status["missing_chunks"], partial["missing_chunks"]);
    let import = |checksum: &str| {
        transfer(&[
            "import-delta",
            &target_path,
            &cache,
            id,
            "--expected-manifest",
            id,
            "--expected-bundle",
            checksum,
        ])
    };
    let empty_witness = fs::read(&witness).unwrap();
    refusal(import(checksum), "incomplete");
    assert_eq!(fs::read(&witness).unwrap(), empty_witness);
    let complete = result(transfer(&receive));
    assert_eq!(complete["received_chunks"], status["missing_chunks"]);
    assert_eq!(complete["transport_complete"], true);
    fs::remove_file(&delta).unwrap();
    fs::remove_file(&manifest).unwrap();
    refusal(import(checksum), "missing object");
    assert_eq!(fs::read(&witness).unwrap(), empty_witness);

    let target = Repository::open(&target_path).unwrap();
    assert_eq!(commit(&target, "main", 1, None, initial), base);
    let local = commit(&target, "main", 3, Some(base), vec![row(3, 3)]);
    drop(target);
    let before = fs::read(&witness).unwrap();
    refusal(
        import(&"01".repeat(32)),
        "unexpected transfer bundle identity",
    );
    assert_eq!(fs::read(&witness).unwrap(), before);
    let missing_config = directory.path().join("unavailable-ssh-config");
    let received = result(transfer(&[
        "sync-ssh",
        "offline-source",
        &target_path,
        &cache,
        "--resume",
        id,
        "--ssh-config",
        missing_config.to_str().unwrap(),
    ]));
    assert_eq!(received["state"], "received");
    assert_eq!(received["transfer"]["received_chunks"], 0);
    assert_eq!(received["transfer"]["transfer_id"], id);
    let alias = format!("received/closure/{head}");
    assert_eq!(received["delta"]["received_ref"], alias);
    assert_eq!(received["delta"]["ref_created"], true);
    assert_eq!(
        received["delta"]["objects_inserted"],
        sent["bundle"]["objects"]
    );
    let after = fs::read(&witness).unwrap();
    let retry = result(import(checksum));
    assert_eq!(retry["model_branches_updated"], false);
    assert_eq!(retry["delta"]["ref_created"], false);
    assert_eq!(retry["delta"]["objects_inserted"], 0);
    assert_eq!(fs::read(&witness).unwrap(), after);
    let target = Repository::open(&target_path).unwrap();
    assert_eq!(target.head("main").unwrap(), Some(local));
    assert_eq!(target.head(&alias).unwrap(), Some(head));
    assert_eq!(
        target.value(head, row(2, 42).element).unwrap(),
        Some(42_u16.to_be_bytes().to_vec())
    );
}

#[test]
fn portable_offer_selects_a_common_merge_parent_after_offline_divergence() {
    let directory = tempfile::tempdir().unwrap();
    let source_path = directory.path().join("source");
    let target_path = directory.path().join("target");
    let offer = directory.path().join("recipient.json");
    let too_short = directory.path().join("tip-only.json");
    let up_to_date = directory.path().join("already-current.json");
    let delta = directory.path().join("delta");
    let explicit = directory.path().join("explicit");
    let empty = directory.path().join("empty");
    let project = ProjectId::from_bytes([93; 16]);
    let source = Repository::create(&source_path, project).unwrap();
    let target = Repository::create(&target_path, project).unwrap();
    let base = commit(&source, "main", 1, None, vec![row(1, 10)]);
    assert_eq!(commit(&target, "main", 1, None, vec![row(1, 10)]), base);
    for repo in [&source, &target] {
        repo.upgrade_merge_dag(MaintenanceLimits::default())
            .unwrap();
        repo.create_branch("side", Some(base)).unwrap();
    }
    let common = commit(&source, "side", 2, Some(base), vec![row(2, 20)]);
    assert_eq!(
        commit(&target, "side", 2, Some(base), vec![row(2, 20)]),
        common
    );
    let ours = commit(&source, "main", 3, Some(base), vec![row(3, 30)]);
    let proof = source
        .prepare_merge_parents(ours, &[common], Default::default())
        .unwrap();
    let head = source
        .commit_merge(
            &MergeCommitRequest {
                branch: "main".into(),
                transaction: tx(4),
                expected_head: ours,
                additional_parents: vec![common],
                changes: vec![row(2, 20)],
                message: "Join a shared side branch".into(),
            },
            &proof,
        )
        .unwrap()
        .revision;
    let local = commit(&target, "side", 5, Some(common), vec![row(5, 50)]);
    drop(proof);
    drop(source);
    drop(target);

    let offer_command = |repo: &Path, path: &Path, branch: &str, limit: &str| {
        Command::new(env!("CARGO_BIN_EXE_bimv"))
            .args(["exchange", "offer-delta"])
            .arg(repo)
            .arg(path)
            .args(["--branch", branch, "--limit", limit])
            .output()
            .unwrap()
    };
    let export = |output: &Path, expected: ContentId, args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_bimv"))
            .args(["exchange", "export-delta"])
            .arg(&source_path)
            .arg(output)
            .args(["--expected-head", &expected.to_string()])
            .args(args)
            .output()
            .unwrap()
    };
    let witness = target_path.join(".bimv-storage/witness.json");
    let before = fs::read(&witness).unwrap();
    assert_eq!(
        result(offer_command(&target_path, &too_short, "side", "1"))["candidates"],
        1
    );
    refusal(
        export(&delta, head, &["--offer", too_short.to_str().unwrap()]),
        "no offered delta base",
    );
    assert!(!delta.exists());
    let offered = result(offer_command(&target_path, &offer, "side", "3"));
    assert_eq!(offered["head"], local.to_string());
    assert_eq!(offered["graph"]["revisions"], 3);
    assert_eq!(fs::read(&witness).unwrap(), before);

    let offered_path = offer.to_str().unwrap();
    refusal(
        export(&delta, base, &["--offer", offered_path]),
        "head changed",
    );
    refusal(
        export(
            &delta,
            head,
            &["--offer", offered_path, "--max-transactions", "2"],
        ),
        "revision graph revisions",
    );
    assert!(!delta.exists());
    let sent = result(export(&delta, head, &["--offer", offered_path]));
    assert_eq!(sent["bundle"]["base"], common.to_string());
    assert_eq!(sent["base_search"]["revisions"], 3);
    let manual = result(export(&explicit, head, &["--base", &common.to_string()]));
    assert_eq!(sent["bundle"], manual["bundle"]);
    assert_eq!(fs::read(&delta).unwrap(), fs::read(&explicit).unwrap());

    result(offer_command(&source_path, &up_to_date, "main", "1"));
    let no_change = result(export(
        &empty,
        head,
        &["--offer", up_to_date.to_str().unwrap()],
    ));
    assert_eq!(no_change["bundle"]["base"], head.to_string());
    assert_eq!(no_change["bundle"]["objects"], 0);
    assert_eq!(no_change["base_search"]["revisions"], 1);

    let scoped = directory.path().join("scoped");
    let source = Repository::open(&source_path).unwrap();
    source
        .upgrade_ref_events(MaintenanceLimits::default())
        .unwrap();
    drop(source);
    refusal(
        export(&scoped, head, &["--offer", offered_path]),
        "select model-only",
    );
    assert!(!scoped.exists());
    let model_only = result(export(
        &scoped,
        head,
        &["--offer", offered_path, "--model-only"],
    ));
    assert_eq!(model_only["model_closure_only"], true);
    assert_eq!(fs::read(&scoped).unwrap(), fs::read(&delta).unwrap());

    let checksum = sent["bundle"]["checksum"].as_str().unwrap();
    let imported = result(
        Command::new(env!("CARGO_BIN_EXE_bimv"))
            .args(["exchange", "import-delta"])
            .arg(&target_path)
            .arg(&delta)
            .args(["--expected-checksum", checksum])
            .output()
            .unwrap(),
    );
    let alias = format!("received/closure/{head}");
    assert_eq!(imported["bundle"]["received_ref"], alias);
    let target = Repository::open(&target_path).unwrap();
    assert_eq!(target.head("side").unwrap(), Some(local));
    assert_eq!(target.head(&alias).unwrap(), Some(head));
    assert_eq!(
        target.value(head, row(3, 30).element).unwrap(),
        Some(30_u16.to_be_bytes().to_vec())
    );
}
