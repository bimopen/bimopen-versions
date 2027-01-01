// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later

use bimv_core::{ContentId, MaintenanceLimits, ProjectId, Repository, TransactionId};
use serde_json::Value;
use std::{path::Path, process::Command};

fn path(path: &Path) -> &str {
    path.to_str().unwrap()
}

fn run(args: &[&str], success: bool) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_bimv"))
        .args(args)
        .output()
        .unwrap();
    assert_eq!(
        output.status.success(),
        success,
        "{args:?}\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    if success {
        serde_json::from_slice::<Value>(&output.stdout).unwrap()["result"].clone()
    } else {
        Value::Null
    }
}

#[test]
fn explicit_transition_backs_up_and_restores_one_shared_history() {
    let mut builder = tempfile::Builder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    let directory = builder.prefix("inventory-").tempdir().unwrap();
    let repository_path = directory.path().join("repo");
    let project = ProjectId::from_bytes([31; 16]);
    drop(Repository::create(&repository_path, project).unwrap());
    let original = directory.path().join("original.bin");
    let payload = b"\x00inventory artifact\n\xff";
    std::fs::write(&original, payload).unwrap();
    let saved = run(
        &[
            "opaque",
            "save",
            path(&repository_path),
            path(&original),
            "--transaction",
            &TransactionId::from_bytes([32; 16]).to_string(),
        ],
        true,
    );
    let base: ContentId = saved["receipt"]["revision"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let repo = Repository::open(&repository_path).unwrap();
    repo.upgrade_merge_dag(MaintenanceLimits::default())
        .unwrap();
    repo.upgrade_ref_events(MaintenanceLimits::default())
        .unwrap();
    let record_root = repo.revision(base).unwrap().root.unwrap();
    drop(repo);
    let pack_path = directory.path().join("transition.pack");
    let base_text = base.to_string();
    let identity = ContentId::hash(b"model artifact").to_string();
    let transaction = TransactionId::from_bytes([34; 16]).to_string();
    let prepare_args = [
        "inventory-pack",
        "prepare",
        path(&repository_path),
        path(&pack_path),
        "--base",
        &base_text,
        "--identity",
        &identity,
        "--name",
        "model",
        "--key",
        "model",
        "--transaction",
        &transaction,
    ];
    let prepared = run(&prepare_args, true);
    run(&prepare_args, false);
    assert_eq!(prepared["published"], false);
    let head_text = prepared["head"].as_str().unwrap().to_owned();
    let root: ContentId = prepared["directory"].as_str().unwrap().parse().unwrap();
    let artifact_id: ContentId = prepared["artifact"].as_str().unwrap().parse().unwrap();
    let mut args = vec![
        "inventory-pack",
        "transition",
        path(&repository_path),
        path(&pack_path),
        "main",
        "--base",
        &base_text,
        "--head",
        &head_text,
    ];
    run(&args, false);
    assert_eq!(
        Repository::open(&repository_path)
            .unwrap()
            .head("main")
            .unwrap(),
        Some(base)
    );
    args.push("--confirm-transition");
    run(&args, true);
    assert!(Repository::open(&repository_path).is_err());

    let inspection = run(&["inventory", "inspect", path(&repository_path)], true);
    assert_eq!(inspection["head"], head_text);
    assert_eq!(inspection["parents"], serde_json::json!([base_text]));
    assert_eq!(inspection["content"]["root"], root.to_string());

    let page = run(&["inventory", "list", path(&repository_path)], true);
    assert_eq!(page["revision"], head_text);
    assert_eq!(
        page["entries"],
        serde_json::json!([
            {"name": "model", "key": "model", "kind": "artifact", "id": artifact_id}
        ])
    );
    assert!(page["next_after"].is_null());
    let saved_artifact = run(
        &[
            "inventory",
            "artifact",
            path(&repository_path),
            "--path",
            "model",
            "--revision",
            &head_text,
        ],
        true,
    );
    assert_eq!(saved_artifact["record_root"], record_root.to_string());
    assert_eq!(saved_artifact["identity"], identity);
    assert_eq!(saved_artifact["artifact"], artifact_id.to_string());
    assert_eq!(
        saved_artifact["declaration"]["project"],
        project.to_string()
    );

    let destination = directory.path().join("checked-out.bin");
    let checkout_args = [
        "inventory",
        "checkout",
        path(&repository_path),
        path(&destination),
        "--path",
        "model",
        "--revision",
        &head_text,
    ];
    let checkout = run(&checkout_args, true);
    assert_eq!(checkout["artifact"], artifact_id.to_string());
    assert_eq!(checkout["file_bytes"], payload.len());
    assert_eq!(std::fs::read(&destination).unwrap(), payload);
    std::fs::write(&destination, b"existing bytes").unwrap();
    run(&checkout_args, false);
    assert_eq!(std::fs::read(&destination).unwrap(), b"existing bytes");

    let next_pack = directory.path().join("advance.pack");
    let rename = run(
        &[
            "inventory-pack",
            "rename",
            path(&repository_path),
            path(&next_pack),
            "--base",
            &head_text,
            "--path",
            "model",
            "--name",
            "Modèle 東京",
            "--key",
            "renamed-model",
            "--transaction",
            &TransactionId::from_bytes([35; 16]).to_string(),
        ],
        true,
    );
    let next_head_text = rename["head"].as_str().unwrap().to_owned();
    assert_eq!(
        run(&["inventory", "inspect", path(&repository_path)], true)["head"],
        head_text
    );
    let apply = [
        "inventory-pack",
        "apply",
        path(&repository_path),
        path(&next_pack),
        "main",
        "--base",
        &head_text,
        "--head",
        &next_head_text,
    ];
    let applied = run(&apply, true);
    assert_eq!(applied["receipt"]["stats"]["objects_inserted"], 2);
    assert_eq!(applied["receipt"]["replayed"], false);
    assert_eq!(run(&apply, true)["receipt"]["replayed"], true);
    run(
        &[
            "inventory-pack",
            "apply",
            path(&repository_path),
            path(&pack_path),
            "main",
            "--base",
            &base_text,
            "--head",
            &head_text,
        ],
        false,
    );
    let inspection = run(&["inventory", "inspect", path(&repository_path)], true);
    assert_eq!(inspection["head"], next_head_text);
    let listed = run(&["inventory", "list", path(&repository_path)], true);
    assert_eq!(listed["entries"][0]["name"], "Modèle 東京");
    assert_eq!(listed["entries"][0]["key"], "renamed-model");
    assert_eq!(listed["entries"][0]["id"], artifact_id.to_string());
    assert_eq!(inspection["parents"], serde_json::json!([head_text]));
    let historical = run(
        &[
            "inventory",
            "artifact",
            path(&repository_path),
            "--path",
            "model",
            "--revision",
            &head_text,
        ],
        true,
    );
    assert_eq!(historical["artifact"], artifact_id.to_string());

    let report_identity = ContentId::hash(b"report birth").to_string();
    let report_path = directory.path().join("report.bin");
    let mut report = vec![0x31; 600_000];
    let mut base = next_head_text;
    let mut versions = Vec::new();
    let mut descriptor = None::<String>;
    for version in 0..2u8 {
        report[10] = version;
        std::fs::write(&report_path, &report).unwrap();
        let pack = directory.path().join(format!("document-{version}.pack"));
        let transaction = TransactionId::from_bytes([36 + version; 16]).to_string();
        let mut args = vec![
            "inventory-pack",
            "file",
            path(&repository_path),
            path(&report_path),
            path(&pack),
            "--base",
            &base,
            "--path",
            "report.bin",
            "--name",
            "Report.bin",
            "--identity",
            &report_identity,
            "--transaction",
            &transaction,
        ];
        if let Some(expected) = &descriptor {
            run(&args, false);
            assert!(!pack.exists());
            args.extend(["--expected", expected]);
        }
        let prepared = run(&args, true);
        let target = prepared["head"].as_str().unwrap().to_owned();
        if version == 1 {
            assert!(std::fs::metadata(&pack).unwrap().len() < 300_000);
        }
        run(
            &[
                "inventory-pack",
                "apply",
                path(&repository_path),
                path(&pack),
                "main",
                "--base",
                &base,
                "--head",
                &target,
            ],
            true,
        );
        let document = run(
            &[
                "inventory",
                "artifact",
                path(&repository_path),
                "--path",
                "report.bin",
            ],
            true,
        );
        assert_eq!(document["identity"], report_identity);
        descriptor = Some(document["artifact"].as_str().unwrap().to_owned());
        let model = run(
            &[
                "inventory",
                "artifact",
                path(&repository_path),
                "--path",
                "renamed-model",
            ],
            true,
        );
        assert_eq!(model["artifact"], artifact_id.to_string());
        versions.push(target.clone());
        base = target;
    }
    let inspection = run(&["inventory", "inspect", path(&repository_path)], true);
    assert_eq!(inspection["head"], base);
    let archive = directory.path().join("inventory.backup");
    let backup = run(
        &[
            "inventory",
            "backup",
            path(&repository_path),
            path(&archive),
        ],
        true,
    );
    let snapshot = backup["inventory_backup"]["snapshot"].as_str().unwrap();
    let restored_path = directory.path().join("restored");
    run(
        &[
            "inventory",
            "restore",
            path(&archive),
            path(&restored_path),
            "--project",
            &project.to_string(),
            "--snapshot",
            snapshot,
        ],
        true,
    );
    assert_eq!(
        run(&["inventory", "inspect", path(&restored_path)], true),
        inspection
    );
    for (index, revision) in versions.iter().enumerate() {
        let output = directory.path().join(format!("restored-{index}.bin"));
        run(
            &[
                "inventory",
                "checkout",
                path(&restored_path),
                path(&output),
                "--path",
                "report.bin",
                "--revision",
                revision,
            ],
            true,
        );
        report[10] = index as u8;
        assert_eq!(std::fs::read(output).unwrap(), report);
    }

    let notes = directory.path().join("notes.md");
    std::fs::write(&notes, b"Field notes").unwrap();
    report[10] = 2;
    std::fs::write(&report_path, &report).unwrap();
    let insert = serde_json::json!({
        "input": notes, "path":"notes.md", "name":"Notes.md",
        "identity": ContentId::hash(b"field notes")
    })
    .to_string();
    let mut update = serde_json::json!({
        "input": report_path, "path":"report.bin", "name":"Report.bin",
        "identity": report_identity, "expected": descriptor
    });
    let valid_update = update.to_string();
    update["expected"] = serde_json::json!(artifact_id);
    let batch = |output: &Path, first: &str, second: &str, success| {
        run(
            &[
                "inventory-pack",
                "batch",
                path(&repository_path),
                path(output),
                "--base",
                &base,
                "--transaction",
                &TransactionId::from_bytes([41; 16]).to_string(),
                "--message",
                "Update report and add notes",
                "--file",
                first,
                "--file",
                second,
            ],
            success,
        )
    };
    let pack = directory.path().join("batch.pack");
    batch(&pack, &insert, &update.to_string(), false);
    batch(&pack, &insert, &insert, false);
    assert!(!pack.exists());
    assert_eq!(
        run(&["inventory", "inspect", path(&repository_path)], true),
        inspection
    );
    let planned = batch(&pack, &insert, &valid_update, true);
    let reversed = directory.path().join("reversed.pack");
    batch(&reversed, &valid_update, &insert, true);
    assert_eq!(
        std::fs::read(&pack).unwrap(),
        std::fs::read(reversed).unwrap()
    );
    let tip = planned["head"].as_str().unwrap();
    run(
        &[
            "inventory-pack",
            "apply",
            path(&repository_path),
            path(&pack),
            "main",
            "--base",
            &base,
            "--head",
            tip,
        ],
        true,
    );
    let final_state = run(&["inventory", "inspect", path(&repository_path)], true);
    assert_eq!(final_state["parents"], serde_json::json!([base]));
    assert_eq!(final_state["head"], tip);
    let exported = directory.path().join("exported.pack");
    let export = run(
        &[
            "inventory-pack",
            "export",
            path(&repository_path),
            path(&exported),
            "--base",
            &base,
            "--head",
            tip,
        ],
        true,
    );
    assert!(export["pack_bytes"].as_u64().unwrap() < 300_000);
    let received = run(
        &[
            "inventory-pack",
            "apply",
            path(&restored_path),
            path(&exported),
            "main",
            "--base",
            &base,
            "--head",
            tip,
        ],
        true,
    );
    assert_eq!(
        received["receipt"]["stats"]["objects_inserted"],
        export["objects"]
    );
    assert_eq!(
        run(&["inventory", "inspect", path(&restored_path)], true),
        final_state
    );
    let refused = directory.path().join("wrong-base.pack");
    run(
        &[
            "inventory-pack",
            "export",
            path(&repository_path),
            path(&refused),
            "--base",
            &head_text,
            "--head",
            tip,
        ],
        false,
    );
    assert!(!refused.exists());
    for (key, bytes) in [
        ("report.bin", report.as_slice()),
        ("notes.md", b"Field notes".as_slice()),
        ("renamed-model", payload.as_slice()),
    ] {
        let output = directory.path().join(format!("batch-{key}"));
        run(
            &[
                "inventory",
                "checkout",
                path(&restored_path),
                path(&output),
                "--path",
                key,
            ],
            true,
        );
        assert_eq!(std::fs::read(output).unwrap(), bytes);
    }

    let peer = directory.path().join("peer");
    run(
        &[
            "inventory",
            "restore",
            path(&archive),
            path(&peer),
            "--project",
            &project.to_string(),
            "--snapshot",
            snapshot,
        ],
        true,
    );
    let local_pack = directory.path().join("local.pack");
    let local = run(
        &[
            "inventory-pack",
            "rename",
            path(&peer),
            path(&local_pack),
            "--base",
            &base,
            "--path",
            "report.bin",
            "--name",
            "Local report",
            "--key",
            "local-report",
            "--transaction",
            &TransactionId::from_bytes([42; 16]).to_string(),
        ],
        true,
    );
    let local_tip = local["head"].as_str().unwrap();
    run(
        &[
            "inventory-pack",
            "apply",
            path(&peer),
            path(&local_pack),
            "main",
            "--base",
            &base,
            "--head",
            local_tip,
        ],
        true,
    );
    let receive = [
        "inventory-pack",
        "receive",
        path(&peer),
        path(&exported),
        "--base",
        &base,
        "--head",
        tip,
    ];
    let incoming = run(&receive, true);
    let received_branch = incoming["branch"].as_str().unwrap();
    assert_eq!(received_branch, format!("received/closure/{tip}"));
    assert_eq!(run(&receive, true)["receipt"]["replayed"], true);
    assert_eq!(
        run(&["inventory", "inspect", path(&peer)], true)["head"],
        local_tip
    );
    assert_eq!(
        run(
            &[
                "inventory",
                "inspect",
                path(&peer),
                "--branch",
                received_branch
            ],
            true
        )["head"],
        tip
    );
    let backup = directory.path().join("peer.backup");
    let peer_backup = run(&["inventory", "backup", path(&peer), path(&backup)], true);

    let conflict_pack = directory.path().join("conflict.pack");
    let conflict = run(
        &[
            "inventory-pack",
            "merge",
            path(&peer),
            path(&conflict_pack),
            "--ours",
            local_tip,
            "--theirs",
            tip,
            "--transaction",
            &TransactionId::from_bytes([43; 16]).to_string(),
        ],
        true,
    );
    assert_eq!(conflict["pack_created"], false);
    assert_eq!(
        conflict["conflicts"][0]["path"],
        serde_json::json!(["report.bin"])
    );
    assert!(!conflict_pack.exists());
    let independent = directory.path().join("independent.pack");
    let other = run(
        &[
            "inventory-pack",
            "rename",
            path(&peer),
            path(&independent),
            "--base",
            &base,
            "--path",
            "renamed-model",
            "--name",
            "Model",
            "--key",
            "model",
            "--transaction",
            &TransactionId::from_bytes([44; 16]).to_string(),
        ],
        true,
    );
    let other_tip = other["head"].as_str().unwrap();
    run(
        &[
            "inventory-pack",
            "receive",
            path(&peer),
            path(&independent),
            "--base",
            &base,
            "--head",
            other_tip,
        ],
        true,
    );
    let merge_pack = directory.path().join("merged.pack");
    let merged = run(
        &[
            "inventory-pack",
            "merge",
            path(&peer),
            path(&merge_pack),
            "--ours",
            local_tip,
            "--theirs",
            other_tip,
            "--transaction",
            &TransactionId::from_bytes([45; 16]).to_string(),
        ],
        true,
    );
    assert_eq!(merged["merge_base"], base);
    assert_eq!(merged["semantically_validated"], false);
    run(
        &[
            "inventory-pack",
            "apply",
            path(&peer),
            path(&merge_pack),
            "main",
            "--base",
            local_tip,
            "--head",
            merged["head"].as_str().unwrap(),
        ],
        true,
    );
    let inspection = run(&["inventory", "inspect", path(&peer)], true);
    assert_eq!(
        inspection["parents"],
        serde_json::json!([local_tip, other_tip])
    );
    let list = run(&["inventory", "list", path(&peer)], true);
    assert_eq!(list["entries"][0]["key"], "local-report");
    assert_eq!(list["entries"][1]["key"], "model");

    let resolved = directory.path().join("resolved");
    run(
        &[
            "inventory",
            "restore",
            path(&backup),
            path(&resolved),
            "--project",
            &project.to_string(),
            "--snapshot",
            peer_backup["inventory_backup"]["snapshot"]
                .as_str()
                .unwrap(),
        ],
        true,
    );
    let tx = TransactionId::from_bytes([46; 16]).to_string();
    let mut args = vec![
        "inventory-pack",
        "merge",
        path(&resolved),
        path(&conflict_pack),
        "--ours",
        local_tip,
        "--theirs",
        tip,
        "--transaction",
        &tx,
    ];
    let choice = r#"{"path":["report.bin"],"choice":"theirs"}"#;
    for invalid in [r#"{"path":["unknown"],"choice":"ours"}"#, choice] {
        let mut bad = args.clone();
        bad.extend(["--resolve", choice, "--resolve", invalid]);
        run(&bad, false);
        assert!(!conflict_pack.exists());
    }
    args.extend(["--resolve", choice]);
    let result = run(&args, true);
    assert_eq!(result["semantically_validated"], false);
    run(
        &[
            "inventory-pack",
            "apply",
            path(&resolved),
            path(&conflict_pack),
            "main",
            "--base",
            local_tip,
            "--head",
            result["head"].as_str().unwrap(),
        ],
        true,
    );
    let entries = run(&["inventory", "list", path(&resolved)], true);
    let keys: Vec<_> = entries["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["key"].as_str().unwrap())
        .collect();
    assert_eq!(keys, ["notes.md", "renamed-model", "report.bin"]);
    let output = directory.path().join("resolved.bin");
    run(
        &[
            "inventory",
            "checkout",
            path(&resolved),
            path(&output),
            "--path",
            "report.bin",
        ],
        true,
    );
    assert_eq!(std::fs::read(output).unwrap(), report);

    let edited_peer = directory.path().join("edited-peer");
    run(
        &[
            "inventory",
            "restore",
            path(&backup),
            path(&edited_peer),
            "--project",
            &project.to_string(),
            "--snapshot",
            peer_backup["inventory_backup"]["snapshot"]
                .as_str()
                .unwrap(),
        ],
        true,
    );
    let renamed = run(
        &[
            "inventory",
            "artifact",
            path(&edited_peer),
            "--path",
            "local-report",
        ],
        true,
    );
    let local_file = directory.path().join("edited-local-report.bin");
    std::fs::write(&local_file, b"Local report edited after rename").unwrap();
    let local_notes = directory.path().join("local-notes.md");
    std::fs::write(&local_notes, b"Unrelated local notes").unwrap();
    let edit_report = serde_json::json!({
        "input": local_file, "path": "local-report", "name": "Local report",
        "identity": report_identity, "expected": renamed["artifact"],
    })
    .to_string();
    let add_local_notes = serde_json::json!({
        "input": local_notes, "path": "local-notes.md", "name": "Local notes",
        "identity": ContentId::hash(b"local notes birth"),
    })
    .to_string();
    let edited_pack = directory.path().join("edit-after-rename.pack");
    let edited = run(
        &[
            "inventory-pack",
            "batch",
            path(&edited_peer),
            path(&edited_pack),
            "--base",
            local_tip,
            "--transaction",
            &TransactionId::from_bytes([47; 16]).to_string(),
            "--message",
            "Edit renamed report and add local notes",
            "--file",
            &edit_report,
            "--file",
            &add_local_notes,
        ],
        true,
    );
    let edited_tip = edited["head"].as_str().unwrap();
    run(
        &[
            "inventory-pack",
            "apply",
            path(&edited_peer),
            path(&edited_pack),
            "main",
            "--base",
            local_tip,
            "--head",
            edited_tip,
        ],
        true,
    );
    let edited_report = run(
        &[
            "inventory",
            "artifact",
            path(&edited_peer),
            "--path",
            "local-report",
        ],
        true,
    );
    assert_ne!(edited_report["artifact"], renamed["artifact"]);
    let edited_merge = directory.path().join("edited-rename-merge.pack");
    let edited_merge_tx = TransactionId::from_bytes([48; 16]).to_string();
    let mut args = vec![
        "inventory-pack",
        "merge",
        path(&edited_peer),
        path(&edited_merge),
        "--ours",
        edited_tip,
        "--theirs",
        tip,
        "--transaction",
        &edited_merge_tx,
    ];
    let conflict = run(&args, true);
    assert_eq!(conflict["pack_created"], false);
    assert_eq!(conflict["conflicts"].as_array().unwrap().len(), 1);
    let row = &conflict["conflicts"][0];
    assert_eq!(row["path"], serde_json::json!(["report.bin"]));
    assert_eq!(row["ours"]["key"], "local-report");
    assert_eq!(row["ours"]["id"], edited_report["artifact"]);
    assert!(!edited_merge.exists());

    args.extend(["--resolve", choice]);
    let resolved_edit = run(&args, true);
    run(
        &[
            "inventory-pack",
            "apply",
            path(&edited_peer),
            path(&edited_merge),
            "main",
            "--base",
            edited_tip,
            "--head",
            resolved_edit["head"].as_str().unwrap(),
        ],
        true,
    );
    let listing = run(&["inventory", "list", path(&edited_peer)], true);
    let keys: Vec<_> = listing["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["key"].as_str().unwrap())
        .collect();
    assert_eq!(
        keys,
        ["local-notes.md", "notes.md", "renamed-model", "report.bin"]
    );
    for (key, expected) in [
        ("report.bin", report.as_slice()),
        ("notes.md", b"Field notes".as_slice()),
        ("local-notes.md", b"Unrelated local notes".as_slice()),
    ] {
        let checked_out = directory.path().join(format!("edited-merge-{key}"));
        run(
            &[
                "inventory",
                "checkout",
                path(&edited_peer),
                path(&checked_out),
                "--path",
                key,
            ],
            true,
        );
        assert_eq!(std::fs::read(checked_out).unwrap(), expected);
    }

    let directory_base = resolved_edit["head"].as_str().unwrap();
    let nested_input = directory.path().join("nested-input.bin");
    let nested_bytes = b"Nested inventory plan";
    std::fs::write(&nested_input, nested_bytes).unwrap();
    let nested_file = |key| {
        serde_json::json!({
            "input": nested_input,
            "path": key,
            "name": "Détail 東京.bin",
            "identity": ContentId::hash(b"nested plan birth"),
        })
        .to_string()
    };
    let nested = nested_file("plans/details/detail.bin");
    let occupied = nested_file("notes.md/detail.bin");
    let plans = r#"{"path":"plans","name":"Plans"}"#;
    let details = r#"{"path":"plans/details","name":"Details"}"#;
    let unused = r#"{"path":"unused","name":"Unused"}"#;
    let occupied_path = r#"{"path":"notes.md","name":"Directory over a file"}"#;
    let directory_tx = TransactionId::from_bytes([49; 16]).to_string();
    let directory_batch = |output: &Path, file: &str, directories: &[&str], success| {
        let mut args = vec![
            "inventory-pack",
            "batch",
            path(&edited_peer),
            path(output),
            "--base",
            directory_base,
            "--transaction",
            &directory_tx,
            "--message",
            "Add nested drawings",
            "--file",
            file,
        ];
        for directory in directories {
            args.extend(["--directory", directory]);
        }
        run(&args, success)
    };
    let nested_pack = directory.path().join("nested-directories.pack");
    for (file, directories) in [
        (nested.as_str(), vec![details]),
        (nested.as_str(), vec![plans, details, unused]),
        (occupied.as_str(), vec![occupied_path]),
        (nested.as_str(), vec![plans, details, plans]),
    ] {
        directory_batch(&nested_pack, file, &directories, false);
        assert!(!nested_pack.exists());
    }
    assert_eq!(
        run(&["inventory", "inspect", path(&edited_peer)], true)["head"],
        directory_base
    );
    let nested_result = directory_batch(&nested_pack, &nested, &[plans, details], true);
    let reversed_directories = directory.path().join("reversed-directories.pack");
    let reversed_result = directory_batch(&reversed_directories, &nested, &[details, plans], true);
    assert_eq!(nested_result["head"], reversed_result["head"]);
    assert_eq!(
        std::fs::read(&nested_pack).unwrap(),
        std::fs::read(reversed_directories).unwrap()
    );
    run(
        &[
            "inventory-pack",
            "apply",
            path(&edited_peer),
            path(&nested_pack),
            "main",
            "--base",
            directory_base,
            "--head",
            nested_result["head"].as_str().unwrap(),
        ],
        true,
    );
    let entries = run(
        &[
            "inventory",
            "list",
            path(&edited_peer),
            "--path",
            "plans/details",
        ],
        true,
    );
    assert_eq!(entries["entries"].as_array().unwrap().len(), 1);
    assert_eq!(entries["entries"][0]["key"], "detail.bin");
    assert_eq!(entries["entries"][0]["name"], "Détail 東京.bin");
    let nested_output = directory.path().join("nested-output.bin");
    run(
        &[
            "inventory",
            "checkout",
            path(&edited_peer),
            path(&nested_output),
            "--path",
            "plans/details/detail.bin",
        ],
        true,
    );
    assert_eq!(std::fs::read(nested_output).unwrap(), nested_bytes);

    let move_base = nested_result["head"].as_str().unwrap();
    let before_move = run(
        &[
            "inventory",
            "artifact",
            path(&edited_peer),
            "--path",
            "report.bin",
        ],
        true,
    );
    let move_pack = directory.path().join("move-report.pack");
    let move_tx = TransactionId::from_bytes([50; 16]).to_string();
    let move_report = |destination: &str, key: &str, success| {
        run(
            &[
                "inventory-pack",
                "rename",
                path(&edited_peer),
                path(&move_pack),
                "--base",
                move_base,
                "--path",
                "report.bin",
                "--destination",
                destination,
                "--name",
                "Moved report",
                "--key",
                key,
                "--transaction",
                &move_tx,
            ],
            success,
        )
    };
    move_report("plans/missing", "report.bin", false);
    assert!(!move_pack.exists());
    move_report("plans/details", "detail.bin", false);
    assert!(!move_pack.exists());
    assert_eq!(
        run(&["inventory", "inspect", path(&edited_peer)], true)["head"],
        move_base
    );
    let moved = move_report("plans/details", "report.bin", true);
    assert!(std::fs::metadata(&move_pack).unwrap().len() < 16 * 1024);
    let moved_tip = moved["head"].as_str().unwrap();
    run(
        &[
            "inventory-pack",
            "apply",
            path(&edited_peer),
            path(&move_pack),
            "main",
            "--base",
            move_base,
            "--head",
            moved_tip,
        ],
        true,
    );
    assert_eq!(
        run(&["inventory", "inspect", path(&edited_peer)], true)["parents"],
        serde_json::json!([move_base])
    );
    let moved_descriptor = run(
        &[
            "inventory",
            "artifact",
            path(&edited_peer),
            "--path",
            "plans/details/report.bin",
        ],
        true,
    );
    assert_eq!(moved_descriptor["artifact"], before_move["artifact"]);
    let historical = run(
        &[
            "inventory",
            "artifact",
            path(&edited_peer),
            "--path",
            "report.bin",
            "--revision",
            move_base,
        ],
        true,
    );
    assert_eq!(historical["artifact"], before_move["artifact"]);
    run(
        &[
            "inventory",
            "artifact",
            path(&edited_peer),
            "--path",
            "report.bin",
        ],
        false,
    );
    let moved_output = directory.path().join("moved-report.bin");
    run(
        &[
            "inventory",
            "checkout",
            path(&edited_peer),
            path(&moved_output),
            "--path",
            "plans/details/report.bin",
        ],
        true,
    );
    assert_eq!(std::fs::read(moved_output).unwrap(), report);

    let back_pack = directory.path().join("move-report-back.pack");
    let back = run(
        &[
            "inventory-pack",
            "rename",
            path(&edited_peer),
            path(&back_pack),
            "--base",
            moved_tip,
            "--path",
            "plans/details/report.bin",
            "--destination",
            "",
            "--name",
            "Report.bin",
            "--key",
            "report.bin",
            "--transaction",
            &TransactionId::from_bytes([51; 16]).to_string(),
        ],
        true,
    );
    run(
        &[
            "inventory-pack",
            "apply",
            path(&edited_peer),
            path(&back_pack),
            "main",
            "--base",
            moved_tip,
            "--head",
            back["head"].as_str().unwrap(),
        ],
        true,
    );
    let returned = run(
        &[
            "inventory",
            "artifact",
            path(&edited_peer),
            "--path",
            "report.bin",
        ],
        true,
    );
    assert_eq!(returned["artifact"], before_move["artifact"]);
    run(
        &[
            "inventory",
            "artifact",
            path(&edited_peer),
            "--path",
            "plans/details/report.bin",
        ],
        false,
    );
    let returned_output = directory.path().join("returned-report.bin");
    run(
        &[
            "inventory",
            "checkout",
            path(&edited_peer),
            path(&returned_output),
            "--path",
            "report.bin",
        ],
        true,
    );
    assert_eq!(std::fs::read(returned_output).unwrap(), report);
    exercise_inventory_diff(&edited_peer, &base, tip, edited_tip, move_base, moved_tip);
    let mut before_local_edit = report.clone();
    before_local_edit[10] = 1;
    exercise_inventory_range(RangeFixture {
        merge_source: &peer,
        merge_tip: merged["head"].as_str().unwrap(),
        scratch: directory.path(),
        source: &edited_peer,
        archive: &archive,
        snapshot,
        project,
        base: &base,
        intermediate: local_tip,
        tip: edited_tip,
        alternate_pack: &independent,
        alternate_tip: other_tip,
        intermediate_bytes: &before_local_edit,
    });
    exercise_artifact_removal(
        directory.path(),
        &edited_peer,
        back["head"].as_str().unwrap(),
        nested_bytes,
        &report,
    );
}

fn exercise_artifact_removal(
    fixture: &Path,
    repository: &Path,
    base: &str,
    removed_bytes: &[u8],
    report: &[u8],
) {
    let nested_path = "plans/details/detail.bin";
    let nested = run(
        &[
            "inventory",
            "artifact",
            path(repository),
            "--path",
            nested_path,
        ],
        true,
    );
    let descriptor = nested["artifact"].as_str().unwrap();
    let pack = fixture.join("remove-detail.pack");
    let transaction = TransactionId::from_bytes([52; 16]).to_string();
    let wrong = ContentId::hash(b"incorrect removal descriptor").to_string();
    let remove = |key: &str, expected: &str, success| {
        run(
            &[
                "inventory-pack",
                "remove",
                path(repository),
                path(&pack),
                "--base",
                base,
                "--path",
                key,
                "--expected",
                expected,
                "--transaction",
                &transaction,
                "--message",
                "Remove retired detail",
            ],
            success,
        )
    };
    for (key, expected) in [
        (nested_path, wrong.as_str()),
        ("plans/details/missing.bin", descriptor),
        ("plans/details", descriptor),
    ] {
        remove(key, expected, false);
        assert!(!pack.exists());
    }
    assert_eq!(
        run(&["inventory", "inspect", path(repository)], true)["head"],
        base
    );
    let result = remove(nested_path, descriptor, true);
    let head = result["head"].as_str().unwrap();
    run(
        &[
            "inventory-pack",
            "apply",
            path(repository),
            path(&pack),
            "main",
            "--base",
            base,
            "--head",
            head,
        ],
        true,
    );
    assert_eq!(
        run(&["inventory", "inspect", path(repository)], true)["parents"],
        serde_json::json!([base])
    );
    run(
        &[
            "inventory",
            "artifact",
            path(repository),
            "--path",
            nested_path,
        ],
        false,
    );
    let historical = fixture.join("removed-detail-historical.bin");
    run(
        &[
            "inventory",
            "checkout",
            path(repository),
            path(&historical),
            "--path",
            nested_path,
            "--revision",
            base,
        ],
        true,
    );
    assert_eq!(std::fs::read(historical).unwrap(), removed_bytes);
    let removed = inventory_diff(repository, base, head, &[], true);
    assert_eq!(removed["total"], 1);
    let change = &removed["changes"][0];
    assert_eq!(change["kind"], "removed");
    assert_eq!(
        change["before"]["path"],
        serde_json::json!(["plans", "details", "detail.bin"])
    );
    assert_eq!(change["before"]["descriptor"], descriptor);
    assert!(change["after"].is_null());

    for (key, expected) in [
        ("report.bin", report),
        ("notes.md", b"Field notes".as_slice()),
        ("local-notes.md", b"Unrelated local notes".as_slice()),
    ] {
        let output = fixture.join(format!("after-removal-{key}"));
        run(
            &[
                "inventory",
                "checkout",
                path(repository),
                path(&output),
                "--path",
                key,
            ],
            true,
        );
        assert_eq!(std::fs::read(output).unwrap(), expected);
    }
}

fn inventory_diff(
    repository: &Path,
    base: &str,
    head: &str,
    extra: &[&str],
    success: bool,
) -> Value {
    let mut args = vec![
        "inventory",
        "diff",
        path(repository),
        "--base",
        base,
        "--head",
        head,
    ];
    args.extend_from_slice(extra);
    let result = run(&args, success);
    if success {
        assert_eq!(result["base"], base);
        assert_eq!(result["head"], head);
        assert_eq!(result["semantically_validated"], false);
    }
    result
}

fn exercise_inventory_diff(
    repository: &Path,
    common_base: &str,
    incoming_tip: &str,
    edited_tip: &str,
    move_base: &str,
    moved_tip: &str,
) {
    let moved = inventory_diff(repository, move_base, moved_tip, &[], true);
    assert_eq!(moved["total"], 1);
    let change = &moved["changes"][0];
    assert_eq!(change["kind"], "moved");
    assert_eq!(change["before"]["path"], serde_json::json!(["report.bin"]));
    assert_eq!(
        change["after"]["path"],
        serde_json::json!(["plans", "details", "report.bin"])
    );
    assert_eq!(change["after"]["name"], "Moved report");
    assert_eq!(change["before"]["identity"], change["after"]["identity"]);
    assert_eq!(
        change["before"]["descriptor"],
        change["after"]["descriptor"]
    );

    let edited = inventory_diff(repository, common_base, edited_tip, &[], true);
    assert_eq!(edited["total"], 2);
    let changes = edited["changes"].as_array().unwrap();
    let moved_modified = changes
        .iter()
        .find(|row| row["kind"] == "moved_modified")
        .unwrap();
    assert_eq!(
        moved_modified["before"]["path"],
        serde_json::json!(["report.bin"])
    );
    assert_eq!(
        moved_modified["after"]["path"],
        serde_json::json!(["local-report"])
    );
    assert_eq!(
        moved_modified["before"]["identity"],
        moved_modified["after"]["identity"]
    );
    assert_ne!(
        moved_modified["before"]["descriptor"],
        moved_modified["after"]["descriptor"]
    );
    let added = changes.iter().find(|row| row["kind"] == "added").unwrap();
    assert!(added["before"].is_null());
    assert_eq!(
        added["after"]["path"],
        serde_json::json!(["local-notes.md"])
    );

    let incoming = inventory_diff(repository, common_base, incoming_tip, &[], true);
    let modified = incoming["changes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["kind"] == "modified")
        .unwrap();
    assert_eq!(
        modified["before"]["path"],
        serde_json::json!(["report.bin"])
    );
    assert_eq!(modified["before"]["path"], modified["after"]["path"]);
    assert_ne!(
        modified["before"]["descriptor"],
        modified["after"]["descriptor"]
    );

    let first = inventory_diff(repository, common_base, edited_tip, &["--limit", "1"], true);
    assert_eq!(first["total"], 2);
    assert_eq!(first["changes"].as_array().unwrap(), &changes[..1]);
    assert_eq!(first["next_offset"], 1);
    let last = inventory_diff(
        repository,
        common_base,
        edited_tip,
        &["--offset", "1", "--limit", "1"],
        true,
    );
    assert_eq!(last["total"], 2);
    assert_eq!(last["changes"].as_array().unwrap(), &changes[1..]);
    assert!(last["next_offset"].is_null());
    for invalid in [["--limit", "0"], ["--limit", "257"], ["--offset", "3"]] {
        inventory_diff(repository, common_base, edited_tip, &invalid, false);
    }

    let same = inventory_diff(repository, moved_tip, moved_tip, &[], true);
    assert_eq!(same["total"], 0);
    assert_eq!(same["changes"], serde_json::json!([]));
    assert!(same["next_offset"].is_null());

    let pages = inventory_diff_stream(repository, common_base, edited_tip, None, true);
    assert_eq!(pages, [first, last.clone()]);
    assert_eq!(
        inventory_diff_stream(repository, common_base, edited_tip, Some("1"), true),
        [last]
    );
    assert!(
        inventory_diff_stream(repository, common_base, edited_tip, Some("3"), false).is_empty()
    );
    assert_eq!(
        inventory_diff_stream(repository, moved_tip, moved_tip, None, true),
        [same]
    );
}

fn inventory_diff_stream(
    repository: &Path,
    base: &str,
    head: &str,
    offset: Option<&str>,
    success: bool,
) -> Vec<Value> {
    let mut args = vec![
        "inventory",
        "diff",
        path(repository),
        "--base",
        base,
        "--head",
        head,
        "--stream",
        "--limit",
        "1",
    ];
    if let Some(offset) = offset {
        args.extend(["--offset", offset]);
    }
    let output = Command::new(env!("CARGO_BIN_EXE_bimv"))
        .args(&args)
        .output()
        .unwrap();
    assert_eq!(
        output.status.success(),
        success,
        "{args:?}\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    if !success {
        assert!(output.stdout.is_empty(), "failed stream emitted stdout");
        return Vec::new();
    }
    assert!(output.stdout.ends_with(b"\n"));
    std::str::from_utf8(&output.stdout)
        .unwrap()
        .lines()
        .map(|line| {
            let envelope: Value = serde_json::from_str(line).unwrap();
            assert_eq!(envelope["api_version"], 1);
            assert_eq!(envelope["ok"], true);
            assert!(envelope["result"].is_object());
            envelope["result"].clone()
        })
        .collect()
}

struct RangeFixture<'a> {
    merge_source: &'a Path,
    merge_tip: &'a str,
    scratch: &'a Path,
    source: &'a Path,
    archive: &'a Path,
    snapshot: &'a str,
    project: ProjectId,
    base: &'a str,
    intermediate: &'a str,
    tip: &'a str,
    alternate_pack: &'a Path,
    alternate_tip: &'a str,
    intermediate_bytes: &'a [u8],
}

fn exercise_inventory_range(fixture: RangeFixture<'_>) {
    let RangeFixture {
        merge_source,
        merge_tip,
        scratch,
        source,
        archive,
        snapshot,
        project,
        base,
        intermediate,
        tip,
        alternate_pack,
        alternate_tip,
        intermediate_bytes,
    } = fixture;
    let project = project.to_string();
    let pack = scratch.join("inventory-range.pack");
    let reversed = scratch.join("reversed-inventory-range.pack");
    run(
        &[
            "inventory-pack",
            "export",
            path(source),
            path(&reversed),
            "--base",
            tip,
            "--head",
            base,
            "--range",
        ],
        false,
    );
    assert!(!reversed.exists());
    run(
        &[
            "inventory-pack",
            "export",
            path(source),
            path(&pack),
            "--base",
            base,
            "--head",
            tip,
            "--range",
        ],
        true,
    );
    let restore = |archive: &Path, snapshot: &str, repository: &Path| {
        run(
            &[
                "inventory",
                "restore",
                path(archive),
                path(repository),
                "--project",
                &project,
                "--snapshot",
                snapshot,
            ],
            true,
        );
    };
    let recipient = scratch.join("inventory-transfer-recipient");
    restore(archive, snapshot, &recipient);
    exercise_inventory_transfer(scratch, &recipient, &pack, &project, base, tip);

    let direct = scratch.join("inventory-range-direct");
    restore(archive, snapshot, &direct);
    let mut apply = vec![
        "inventory-pack",
        "apply",
        path(&direct),
        path(&pack),
        "main",
        "--base",
        base,
        "--head",
        tip,
    ];
    run(&apply, false);
    assert_eq!(
        run(&["inventory", "inspect", path(&direct)], true)["head"],
        base
    );
    apply.push("--range");
    assert_eq!(run(&apply, true)["receipt"]["replayed"], false);
    assert_eq!(run(&apply, true)["receipt"]["replayed"], true);

    let assert_checkout = |repository: &Path, filename: &str, revision: &str, bytes: &[u8]| {
        let output = scratch.join(filename);
        run(
            &[
                "inventory",
                "checkout",
                path(repository),
                path(&output),
                "--path",
                "local-report",
                "--revision",
                revision,
            ],
            true,
        );
        assert_eq!(std::fs::read(output).unwrap(), bytes);
    };
    let latest_bytes = b"Local report edited after rename";
    assert_eq!(
        run(&["inventory", "inspect", path(&direct)], true)["head"],
        tip
    );
    assert_checkout(
        &direct,
        "range-intermediate.bin",
        intermediate,
        intermediate_bytes,
    );
    assert_checkout(&direct, "range-tip.bin", tip, latest_bytes);

    let backup = scratch.join("inventory-range.backup");
    let saved = run(&["inventory", "backup", path(&direct), path(&backup)], true);
    let restored = scratch.join("inventory-range-restored");
    restore(
        &backup,
        saved["inventory_backup"]["snapshot"].as_str().unwrap(),
        &restored,
    );
    assert_eq!(
        run(&["inventory", "inspect", path(&restored)], true)["head"],
        tip
    );
    assert_checkout(
        &restored,
        "range-restored-intermediate.bin",
        intermediate,
        intermediate_bytes,
    );
    assert_checkout(&restored, "range-restored-tip.bin", tip, latest_bytes);

    // A competing edit used the intermediate transaction on another copy.
    let conflict = scratch.join("range-conflict");
    restore(archive, snapshot, &conflict);
    let competing = scratch.join("competing.pack");
    let other = run(
        &[
            "inventory-pack",
            "rename",
            path(&conflict),
            path(&competing),
            "--base",
            base,
            "--path",
            "report.bin",
            "--name",
            "Other report",
            "--key",
            "other-report",
            "--transaction",
            &TransactionId::from_bytes([42; 16]).to_string(),
        ],
        true,
    );
    let other_head = other["head"].as_str().unwrap();
    run(
        &[
            "inventory-pack",
            "apply",
            path(&conflict),
            path(&competing),
            "main",
            "--base",
            base,
            "--head",
            other_head,
        ],
        true,
    );
    let capture = |file: &str| {
        run(
            &[
                "inventory",
                "backup",
                path(&conflict),
                path(&scratch.join(file)),
            ],
            true,
        )["inventory_backup"]["snapshot"]
            .clone()
    };
    let before = capture("before-conflict.backup");
    assert!(before.is_string());
    run(
        &[
            "inventory-pack",
            "receive",
            path(&conflict),
            path(&pack),
            "--base",
            base,
            "--head",
            tip,
            "--range",
        ],
        false,
    );
    assert_eq!(capture("after-conflict.backup"), before);

    exercise_merge_log(merge_source, merge_tip, intermediate, alternate_tip, base);

    // A receiver may start at the shared ancestor or the second parent.
    // In both cases the pack must carry the missing first-parent history.
    for (label, from) in [("ancestor", base), ("second", alternate_tip)] {
        let target = scratch.join(format!("merge-range-{label}"));
        restore(archive, snapshot, &target);
        if from == alternate_tip {
            run(
                &[
                    "inventory-pack",
                    "apply",
                    path(&target),
                    path(alternate_pack),
                    "main",
                    "--base",
                    base,
                    "--head",
                    alternate_tip,
                ],
                true,
            );
        }
        let delta = scratch.join(format!("merge-range-{label}.pack"));
        run(
            &[
                "inventory-pack",
                "export",
                path(merge_source),
                path(&delta),
                "--base",
                from,
                "--head",
                merge_tip,
                "--range",
            ],
            true,
        );
        let advance = [
            "inventory-pack",
            "apply",
            path(&target),
            path(&delta),
            "main",
            "--base",
            from,
            "--head",
            merge_tip,
            "--range",
        ];
        assert_eq!(run(&advance, true)["receipt"]["replayed"], false);
        assert_eq!(run(&advance, true)["receipt"]["replayed"], true);
        let state = run(&["inventory", "inspect", path(&target)], true);
        assert_eq!(state["head"], merge_tip);
        assert_eq!(
            state["parents"],
            serde_json::json!([intermediate, alternate_tip])
        );
        let files = run(&["inventory", "list", path(&target)], true);
        assert_eq!(files["entries"][0]["key"], "local-report");
        assert_eq!(files["entries"][1]["key"], "model");
        for (name, revision) in [("parent", intermediate), ("merged", merge_tip)] {
            assert_checkout(
                &target,
                &format!("merge-{label}-{name}.bin"),
                revision,
                intermediate_bytes,
            );
        }
    }

    // Review an incoming second parent locally, then advance only the review branch.
    let review = scratch.join("merge-range-second");
    let repository = path(&review);
    let incoming = run(
        &[
            "inventory-pack",
            "receive",
            repository,
            path(alternate_pack),
            "--base",
            base,
            "--head",
            alternate_tip,
        ],
        true,
    );
    let reserved = incoming["branch"].as_str().unwrap();
    let create = |name: &str, from: &str, ok| {
        run(
            &["inventory", "branch", repository, name, "--from", from],
            ok,
        )
    };
    let advance = |name: &str, from: &str, to: &str, ok| {
        run(
            &[
                "inventory",
                "fast-forward",
                repository,
                name,
                "--base",
                from,
                "--head",
                to,
            ],
            ok,
        )
    };
    let branch_head = |repo: &Path, name: &str| {
        run(
            &["inventory", "inspect", path(repo), "--branch", name],
            true,
        )["head"]
            .clone()
    };
    let name = "review/structure";
    let created = create(name, alternate_tip, true);
    assert_eq!(created["branch"], name);
    assert_eq!(created["head"], alternate_tip);
    create(name, intermediate, false);
    create("received/manual", base, false);
    advance(reserved, alternate_tip, merge_tip, false);
    run(
        &[
            "inventory-pack",
            "apply",
            repository,
            path(&scratch.join("merge-range-second.pack")),
            reserved,
            "--base",
            alternate_tip,
            "--head",
            merge_tip,
            "--range",
        ],
        false,
    );
    run(
        &[
            "inventory",
            "branch",
            repository,
            "review/over-limit",
            "--from",
            base,
            "--max-branches",
            "1",
        ],
        false,
    );
    assert!(branch_head(&review, "review/over-limit").is_null());
    advance(name, base, merge_tip, false);
    advance(name, alternate_tip, intermediate, false);
    assert_eq!(branch_head(&review, name), alternate_tip);
    assert_eq!(branch_head(&review, reserved), alternate_tip);
    let advanced = advance(name, alternate_tip, merge_tip, true);
    assert_eq!(advanced["branch"], name);
    assert_eq!(advanced["head"], merge_tip);
    advance(name, merge_tip, base, false);
    let archive_refs = scratch.join("inventory-branches.backup");
    let saved = run(
        &["inventory", "backup", repository, path(&archive_refs)],
        true,
    );
    let restored_refs = scratch.join("inventory-branches-restored");
    restore(
        &archive_refs,
        saved["inventory_backup"]["snapshot"].as_str().unwrap(),
        &restored_refs,
    );
    for copy in [&review, &restored_refs] {
        assert_eq!(branch_head(copy, "main"), merge_tip);
        assert_eq!(branch_head(copy, name), merge_tip);
        assert_eq!(branch_head(copy, reserved), alternate_tip);
    }

    let divergent = scratch.join("inventory-range-divergent");
    restore(archive, snapshot, &divergent);
    run(
        &[
            "inventory-pack",
            "apply",
            path(&divergent),
            path(alternate_pack),
            "main",
            "--base",
            base,
            "--head",
            alternate_tip,
        ],
        true,
    );
    let pulled = scratch.join("inventory-pull");
    restore(archive, snapshot, &pulled);
    let inspect = |repo: &Path| run(&["inventory", "inspect", path(repo)], true)["head"].clone();
    assert_eq!(inspect(&direct), tip);
    assert_eq!(inspect(&divergent), alternate_tip);
    #[cfg(unix)]
    {
        let local = scratch.join("inventory-watch-ssh");
        restore(archive, snapshot, &local);
        exercise_inventory_ssh_watch(scratch, &local, &direct, &project, base, intermediate, tip);
        assert_eq!(inspect(&direct), tip);
    }
    for fetch_only in [false, true] {
        let local = scratch.join(format!("inventory-watch-{fetch_only}"));
        restore(archive, snapshot, &local);
        let mut args = vec![
            "inventory",
            "watch",
            path(&local),
            path(&direct),
            "--project",
            &project,
            "--attempts",
            "2",
            "--interval-seconds",
            "1",
        ];
        if fetch_only {
            args.push("--fetch-only");
        } else {
            let wrong = ProjectId::from_bytes([99; 16]).to_string();
            assert_ne!(wrong, project);
            let mut mismatch = args.clone();
            mismatch[5] = &wrong;
            run(&mismatch, false);
            assert_eq!(inspect(&local), base);
        }
        let output = Command::new(env!("CARGO_BIN_EXE_bimv"))
            .args(&args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?} {output:?}");
        let events: Vec<Value> = std::str::from_utf8(&output.stdout)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(events.len(), 2, "{events:?}");
        let first = &events[0]["result"];
        let second = &events[1]["result"];
        assert_eq!(second["pack_bytes"], 0);
        if fetch_only {
            assert_eq!(first["action"], "received");
            assert_eq!(second["action"], "already_received");
            assert_eq!(inspect(&local), base);
            let branch = format!("received/closure/{tip}");
            assert_eq!(
                run(
                    &["inventory", "inspect", path(&local), "--branch", &branch],
                    true
                )["head"],
                tip
            );
        } else {
            assert_eq!(first["action"], "fast_forward");
            assert_eq!(second["action"], "up_to_date");
            assert_eq!(inspect(&local), tip);
        }
    }
    let pull = ["inventory", "pull", path(&pulled), path(&direct)];
    let mut preview = pull.to_vec();
    preview.push("--dry-run");
    let checkpoint = |filename: &str| {
        let file = scratch.join(filename);
        let saved = run(&["inventory", "backup", path(&pulled), path(&file)], true);
        saved["inventory_backup"]["snapshot"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let cached = scratch.join("inventory-cached");
    restore(archive, snapshot, &cached);
    run(
        &[
            "inventory-pack",
            "receive",
            path(&cached),
            path(&pack),
            "--base",
            base,
            "--head",
            tip,
            "--range",
        ],
        true,
    );
    assert_eq!(inspect(&cached), base);
    let promoted = run(&["inventory", "pull", path(&cached), path(&direct)], true);
    assert_eq!(promoted["action"], "fast_forward");
    assert_eq!(promoted["replayed"], true);
    assert_eq!(promoted["pack_bytes"], 0);
    assert_eq!(inspect(&cached), tip);
    let initial = checkpoint("before-preview.backup");
    let mut limited = pull.to_vec();
    limited.extend(["--max-revision-edges", "0"]);
    run(&limited, false);
    assert_eq!(checkpoint("after-limited.backup"), initial);
    assert_eq!(run(&preview, true)["action"], "fast_forward");
    assert_eq!(checkpoint("after-preview.backup"), initial);
    assert_eq!(inspect(&pulled), base);
    let reverse = ["inventory", "pull", path(&direct), path(&pulled)];
    assert_eq!(run(&reverse, true)["action"], "local_ahead");
    assert_eq!(inspect(&direct), tip);
    assert_eq!(run(&pull, true)["action"], "fast_forward");
    assert_eq!(inspect(&pulled), tip);
    assert_eq!(run(&pull, true)["action"], "up_to_date");
    assert_checkout(&pulled, "pulled-report.bin", tip, latest_bytes);

    let fork = ["inventory", "pull", path(&pulled), path(&divergent)];
    let incoming = run(&fork, true);
    assert_eq!(incoming["action"], "received");
    assert_eq!(incoming["replayed"], false);
    let branch = incoming["branch"].as_str().unwrap();
    assert_eq!(branch, format!("received/closure/{alternate_tip}"));
    let branch_args = ["inventory", "inspect", path(&pulled), "--branch", branch];
    assert_eq!(run(&branch_args, true)["head"], alternate_tip);
    assert_eq!(inspect(&pulled), tip);
    let repeated = run(&fork, true);
    assert_eq!(repeated["action"], "received");
    assert_eq!(repeated["replayed"], true);
    assert_eq!(inspect(&pulled), tip);
    assert_eq!(inspect(&divergent), alternate_tip);

    let receive = [
        "inventory-pack",
        "receive",
        path(&divergent),
        path(&pack),
        "--base",
        base,
        "--head",
        tip,
        "--range",
    ];
    // A genuine pack with an unrelated local base substituted in the header
    // must not advance main, even when the head closure is otherwise valid.
    let unrelated = scratch.join("unrelated-base.pack");
    let mut bytes = std::fs::read(&pack).unwrap();
    let other = alternate_tip.parse::<ContentId>().unwrap();
    bytes[8..40].copy_from_slice(other.as_bytes());
    std::fs::write(&unrelated, bytes).unwrap();
    run(
        &[
            "inventory-pack",
            "apply",
            path(&divergent),
            path(&unrelated),
            "main",
            "--base",
            alternate_tip,
            "--head",
            tip,
            "--range",
        ],
        false,
    );
    assert_eq!(
        run(&["inventory", "inspect", path(&divergent)], true)["head"],
        alternate_tip
    );
    let received = run(&receive, true);
    let received_branch = received["branch"].as_str().unwrap();
    let repo = path(&divergent);
    let first = run(&["inventory", "branches", repo, "--limit", "1"], true);
    assert_eq!(
        first["branches"],
        serde_json::json!([{"name":"main","head":alternate_tip}])
    );
    assert_eq!(first["next_after"], "main");
    let rest = run(&["inventory", "branches", repo, "--after", "main"], true);
    assert_eq!(
        rest["branches"],
        serde_json::json!([{"name":received_branch,"head":tip}])
    );
    assert!(rest["next_after"].is_null());
    let filtered = run(&["inventory", "branches", repo, "--received-only"], true);
    assert_eq!(filtered["branches"], rest["branches"]);
    run(
        &[
            "inventory",
            "branches",
            repo,
            "--received-only",
            "--after",
            "main",
        ],
        false,
    );
    let history = run(
        &["inventory", "log", repo, "--branch", received_branch],
        true,
    );
    assert_eq!(history["head"], tip);
    assert_eq!(
        history["revisions"][0]["message"],
        "Edit renamed report and add local notes"
    );

    assert_eq!(received_branch, format!("received/closure/{tip}"));
    assert_eq!(run(&receive, true)["receipt"]["replayed"], true);
    assert_eq!(
        run(&["inventory", "inspect", path(&divergent)], true)["head"],
        alternate_tip
    );
    assert_eq!(
        run(
            &[
                "inventory",
                "inspect",
                path(&divergent),
                "--branch",
                received_branch
            ],
            true
        )["head"],
        tip
    );
    assert_checkout(
        &divergent,
        "range-received-intermediate.bin",
        intermediate,
        intermediate_bytes,
    );
    assert_checkout(&divergent, "range-received-tip.bin", tip, latest_bytes);
}

fn exercise_inventory_transfer(
    scratch: &Path,
    recipient: &Path,
    pack: &Path,
    project: &str,
    base: &str,
    tip: &str,
) {
    let manifest = scratch.join("inventory-transfer.manifest");
    let cache = scratch.join("inventory-transfer-cache");
    let transfer = |args: &[&str], success| {
        let mut command = vec!["exchange", "transfer"];
        command.extend_from_slice(args);
        run(&command, success)
    };
    let prepared = transfer(
        &[
            "prepare-inventory",
            path(pack),
            path(&manifest),
            "--project",
            project,
            "--base",
            base,
            "--head",
            tip,
        ],
        true,
    );
    let id = prepared["transfer_id"].as_str().unwrap();
    let receive = [
        "receive",
        path(&cache),
        path(pack),
        path(&manifest),
        "--expected-manifest",
        id,
    ];
    let publish = |from: &str, to: &str, success| {
        transfer(
            &[
                "receive-inventory",
                path(recipient),
                path(&cache),
                id,
                "--base",
                from,
                "--head",
                to,
            ],
            success,
        )
    };
    let checkpoint = |name: &str| {
        run(
            &[
                "inventory",
                "backup",
                path(recipient),
                path(&scratch.join(name)),
            ],
            true,
        )["inventory_backup"]["snapshot"]
            .clone()
    };
    let before = checkpoint("inventory-transfer-before.backup");
    assert!(before.is_string());
    let mut paused = receive.to_vec();
    paused.extend(["--max-chunks-per-run", "0"]);
    let partial = transfer(&paused, true);
    assert_eq!(partial["received_chunks"], 0);
    assert_eq!(partial["transport_complete"], false);
    publish(base, tip, false);
    assert_eq!(checkpoint("inventory-transfer-paused.backup"), before);
    // Exercise the binary subsystem over pipes, without a network or SSH keys.
    use std::process::Stdio;
    let mut server = Command::new(env!("CARGO_BIN_EXE_bimv"))
        .args(["exchange", "transfer", "serve", path(pack), path(&manifest)])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let download = bimv_exchange::transfer::stream::Download::connect(
        server.stdout.take().unwrap(),
        server.stdin.take().unwrap(),
        id.parse().unwrap(),
        bimv_exchange::transfer::Limits::default(),
    )
    .unwrap();
    let report = download.receive(&cache, usize::MAX).unwrap();
    assert!(server.wait().unwrap().success());
    assert!(report.transport_complete);
    assert_eq!(
        report.received_chunks as u64,
        partial["missing_chunks"].as_u64().unwrap()
    );
    let complete = transfer(&receive, true);
    assert_eq!(complete["transport_complete"], true);
    assert_eq!(complete["received_chunks"], 0);
    publish(tip, base, false);
    assert_eq!(checkpoint("inventory-transfer-rejected.backup"), before);

    let received = publish(base, tip, true);
    let branch = received["branch"].as_str().unwrap();
    assert_eq!(branch, format!("received/closure/{tip}"));
    assert_eq!(received["replayed"], false);
    assert_eq!(publish(base, tip, true)["replayed"], true);
    assert_eq!(
        run(
            &["inventory", "inspect", path(recipient), "--branch", branch],
            true
        )["head"],
        tip
    );
    assert_eq!(
        run(&["inventory", "inspect", path(recipient)], true)["head"],
        base
    );
}

#[cfg(unix)]
fn exercise_inventory_ssh_watch(
    scratch: &Path,
    local: &Path,
    source: &Path,
    project: &str,
    base: &str,
    intermediate: &str,
    tip: &str,
) {
    use std::os::unix::fs::PermissionsExt;

    // Substitute only the transport. Both processes run the real inventory protocol.
    let wrapper = scratch.join("ssh");
    std::fs::write(
        &wrapper,
        r#"#!/bin/sh
exec "$TEST_BIMV" exchange transfer serve-inventory "$TEST_SOURCE" --project "$TEST_PROJECT"
"#,
    )
    .unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o700)).unwrap();
    let cache = scratch.join("inventory-watch-ssh-cache");
    let watch = |expected: &str, extra: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_bimv"))
            .args([
                "exchange",
                "transfer",
                "watch-inventory-ssh",
                "test-peer",
                path(local),
                path(&cache),
                "--project",
                expected,
                "--base",
                base,
                "--attempts",
                "2",
                "--interval-seconds",
                "1",
            ])
            .args(extra)
            .env("PATH", scratch)
            .env("TEST_BIMV", env!("CARGO_BIN_EXE_bimv"))
            .env("TEST_SOURCE", source)
            .env("TEST_PROJECT", project)
            .output()
            .unwrap()
    };
    let wrong = ProjectId::from_bytes([99; 16]).to_string();
    assert_ne!(wrong, project);
    assert!(!watch(&wrong, &[]).status.success());
    let branch = format!("received/closure/{tip}");
    let received = ["inventory", "inspect", path(local), "--branch", &branch];
    assert_eq!(run(&received, true)["head"], Value::Null);
    assert_eq!(
        run(&["inventory", "inspect", path(local)], true)["head"],
        base
    );
    // Resume an earlier selection even though the source has advanced.
    let partial = scratch.join("pinned.pack");
    let manifest = scratch.join("pinned.manifest");
    run(
        &[
            "inventory-pack",
            "export",
            path(source),
            path(&partial),
            "--base",
            base,
            "--head",
            intermediate,
            "--range",
        ],
        true,
    );
    let prepared = run(
        &[
            "exchange",
            "transfer",
            "prepare-inventory",
            path(&partial),
            path(&manifest),
            "--base",
            base,
            "--head",
            intermediate,
            "--project",
            project,
        ],
        true,
    );
    let id = prepared["transfer_id"].as_str().unwrap();
    let wrong_id = ContentId::hash(b"incorrect selection").to_string();
    let resume = |selection: &str| {
        watch(
            project,
            &[
                "--resume-head",
                intermediate,
                "--resume-transfer",
                selection,
            ],
        )
    };
    assert!(!resume(&wrong_id).status.success());
    let pinned = format!("received/closure/{intermediate}");
    let inspect_pinned = ["inventory", "inspect", path(local), "--branch", &pinned];
    assert_eq!(run(&inspect_pinned, true)["head"], Value::Null);
    let resumed = resume(id);
    assert!(resumed.status.success(), "{resumed:?}");
    let passes: Vec<Value> = std::str::from_utf8(&resumed.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(passes.len(), 2);
    assert_eq!(passes[0]["result"]["head"], intermediate);
    assert_eq!(passes[1]["result"]["base"], intermediate);
    assert_eq!(passes[1]["result"]["head"], tip);
    assert_eq!(run(&inspect_pinned, true)["head"], intermediate);
    let output = watch(project, &[]);
    assert!(output.status.success(), "{output:?}");
    let events: Vec<Value> = std::str::from_utf8(&output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(events.len(), 2, "{events:?}");
    assert_eq!(events[0]["result"]["action"], "received");
    assert_eq!(events[1]["result"]["action"], "up_to_date");
    assert_eq!(run(&received, true)["head"], tip);
    assert_eq!(
        run(&["inventory", "inspect", path(local)], true)["head"],
        base
    );
}

fn exercise_merge_log(repo: &Path, head: &str, left: &str, right: &str, base: &str) {
    let repo = path(repo);
    let log = |args: &[&str], ok| {
        let mut command = vec!["inventory", "log", repo];
        command.extend_from_slice(args);
        run(&command, ok)
    };
    let page = log(&["--revision", head, "--limit", "1"], true);
    assert_eq!(page["head"], head);
    assert_eq!(page["next_after"], head);
    let revisions = page["revisions"].as_array().unwrap();
    assert_eq!(revisions.len(), 1);
    assert_eq!(revisions[0]["id"], head);
    assert_eq!(revisions[0]["parents"], serde_json::json!([left, right]));
    assert_eq!(revisions[0]["kind"], "inventory");
    let rest = log(&["--revision", head, "--after", head], true);
    let rows = rest["revisions"].as_array().unwrap();
    assert_eq!(rows[0]["id"], left.min(right));
    assert_eq!(rows[1]["id"], left.max(right));
    assert_eq!(rows[2]["id"], base);
    assert_eq!(rows.last().unwrap()["kind"], "records");
    let oldest = rows.last().unwrap()["id"].as_str().unwrap();
    let original = log(&["--revision", oldest], true);
    assert_eq!(original["revisions"][0], *rows.last().unwrap());
    let stream = Command::new(env!("CARGO_BIN_EXE_bimv"))
        .args([
            "inventory",
            "log",
            repo,
            "--revision",
            head,
            "--stream",
            "--limit",
            "1",
        ])
        .output()
        .unwrap();
    assert!(stream.status.success(), "{stream:?}");
    let streamed: Vec<Value> = std::str::from_utf8(&stream.stdout)
        .unwrap()
        .lines()
        .map(|line| {
            let result = serde_json::from_str::<Value>(line).unwrap();
            assert_eq!(result["result"]["revisions"].as_array().unwrap().len(), 1);
            result["result"]["revisions"][0].clone()
        })
        .collect();
    assert_eq!(streamed[0], revisions[0]);
    assert_eq!(streamed[1..], rows[..]);
    assert!(rest["next_after"].is_null());
    let linear = log(&["--revision", head, "--first-parent"], true);
    let chain = linear["revisions"].as_array().unwrap();
    assert_eq!(chain[0], revisions[0]);
    assert_eq!(chain[1]["id"], left);
    assert_eq!(chain[2..], rows[2..]);
    log(&["--after", head], false);
    log(
        &["--revision", head, "--first-parent", "--after", right],
        false,
    );
}
