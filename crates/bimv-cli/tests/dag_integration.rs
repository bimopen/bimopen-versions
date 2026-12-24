// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Explicit DAG workflow selection, complete-parent display and legacy refusal.
use bimv_bimopen::{
    AdapterLimits, NativeSnapshot, RecordKey,
    repository::{ImportRequest, import_snapshot},
};
use bimv_core::{MaintenanceLimits, ProjectId, Repository, TransactionId};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};
fn call(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_bimv"))
        .args(args)
        .output()
        .unwrap()
}
fn ok(args: &[&str]) -> Value {
    let output = call(args);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["ok"], true);
    value["result"].clone()
}
fn fail(args: &[&str]) {
    let output = call(args);
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let value: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(value["ok"], false);
}
fn p(path: &Path) -> &str {
    path.to_str().unwrap()
}
fn tx(n: u128) -> String {
    format!("{n:032x}")
}
fn element(marker: u8) -> Vec<u8> {
    vec![1, 0x82, 0xa2, b'i', b'd', 7, 0xa1, b'x', marker]
}
fn snapshot(marker: u8) -> NativeSnapshot {
    NativeSnapshot {
        records: [
            (RecordKey::Meta("format".into()), b"bimopen".to_vec()),
            (
                RecordKey::Meta("version".into()),
                2u32.to_le_bytes().to_vec(),
            ),
            (RecordKey::Meta("header".into()), vec![0x80]),
            (RecordKey::Element(7), element(marker)),
            (RecordKey::Blob(vec![0, 255]), vec![0xc1, 255]),
        ]
        .into(),
    }
}
struct Fixture {
    path: PathBuf,
    base: String,
    ours: String,
    theirs: String,
    directory: tempfile::TempDir,
}
impl Fixture {
    fn new() -> Self {
        let mut builder = tempfile::Builder::new();
        builder.prefix("dag-cli-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(fs::Permissions::from_mode(0o700));
        }
        let directory = builder.tempdir().unwrap();
        let path = directory.path().join("model");
        let mut repo = Repository::create(&path, ProjectId::from_bytes([81; 16])).unwrap();
        let base = import_snapshot(
            &mut repo,
            &snapshot(0),
            &ImportRequest {
                branch: "main".into(),
                transaction: TransactionId::from_bytes(1u128.to_be_bytes()),
                expected_head: None,
                message: "Base".into(),
            },
            AdapterLimits::default(),
        )
        .unwrap()
        .revision
        .unwrap();
        repo.create_branch("feature", Some(base)).unwrap();
        let ours = import_snapshot(
            &mut repo,
            &snapshot(1),
            &ImportRequest {
                branch: "main".into(),
                transaction: TransactionId::from_bytes(2u128.to_be_bytes()),
                expected_head: Some(base),
                message: "Ours".into(),
            },
            AdapterLimits::default(),
        )
        .unwrap()
        .revision
        .unwrap();
        let theirs = import_snapshot(
            &mut repo,
            &snapshot(2),
            &ImportRequest {
                branch: "feature".into(),
                transaction: TransactionId::from_bytes(3u128.to_be_bytes()),
                expected_head: Some(base),
                message: "Theirs".into(),
            },
            AdapterLimits::default(),
        )
        .unwrap()
        .revision
        .unwrap();
        repo.upgrade_merge_dag(MaintenanceLimits::default())
            .unwrap();
        drop(repo);
        Self {
            path,
            base: base.to_string(),
            ours: ours.to_string(),
            theirs: theirs.to_string(),
            directory,
        }
    }
    fn start(&self) -> Value {
        ok(&[
            "bimopen",
            "integrate",
            "--dag",
            "start",
            p(&self.path),
            "integration/dag",
            "--base",
            &self.base,
            "--ours",
            &self.ours,
            "--theirs",
            &self.theirs,
            "--expected-target-head",
            &self.ours,
            "--transaction",
            &tx(10),
        ])
    }
}
#[test]
fn explicit_profile_three_retains_both_parents_and_dag_history_is_not_first_parent_pagination() {
    let fixture = Fixture::new();
    let begun = fixture.start();
    assert_eq!(begun["integration_profile"], 3);
    let state = ok(&[
        "bimopen",
        "integrate",
        "inspect",
        p(&fixture.path),
        "integration/dag",
        "--dag",
    ]);
    assert_eq!(state["inspection"]["metadata"]["profile"], 3);
    let conflict = state["inspection"]["plan"]["conflicts"][0]["id"]
        .as_str()
        .unwrap();
    let chosen = ok(&[
        "bimopen",
        "integrate",
        "--dag",
        "resolve",
        p(&fixture.path),
        "integration/dag",
        "--expected-head",
        begun["receipt"]["revision"].as_str().unwrap(),
        "--conflict",
        conflict,
        "--choice",
        "theirs",
        "--transaction",
        &tx(11),
    ]);
    let head = chosen["receipt"]["revision"].as_str().unwrap();
    let result = ok(&[
        "bimopen",
        "integrate",
        "finalize",
        p(&fixture.path),
        "integration/dag",
        "--dag",
        "--expected-head",
        head,
        "--transaction",
        &tx(12),
        "--allow-unvalidated",
    ]);
    let model = result["integration"]["target"]["revision"]
        .as_str()
        .unwrap();
    assert_eq!(result["integration_profile"], 3);
    let historical = ok(&[
        "workflow",
        "status",
        p(&fixture.path),
        "--workspace-branch",
        "integration/dag",
        "--checkpoint",
        result["integration"]["workspace"]["revision"]
            .as_str()
            .unwrap(),
    ]);
    assert_eq!(
        ok(&[
            "workflow",
            "status",
            p(&fixture.path),
            "--checkpoint",
            result["integration"]["workspace"]["revision"]
                .as_str()
                .unwrap()
        ]),
        historical
    );
    assert_eq!(historical["history_profile"], 3);
    assert_eq!(historical["state"]["completion"]["result"], model);
    assert_eq!(
        historical["workflow_summary"],
        json!({
            "summary_version": 1,
            "format": "bimopen-integration",
            "schema_version": null,
            "adapter_profile": 3,
            "kind": "integration",
            "phase": "finalized",
            "checkpoint": result["integration"]["workspace"]["revision"],
            "workspace_branch": "integration/dag",
            "model_branch": "main"
        })
    );
    assert!(historical["state"]["completion"]["candidate_request"].is_string());
    let graph = ok(&["bimopen", "history", p(&fixture.path), "--dag"]);
    assert_eq!(graph["resumable"], false);
    assert_eq!(graph["complete_graph_revision_count"], 4);
    assert_eq!(graph["versions"][0]["revision"], model);
    assert_eq!(
        graph["versions"][0]["parents"],
        json!([&fixture.ours, &fixture.theirs])
    );
    fail(&["bimopen", "history", p(&fixture.path)]);
    fail(&["revision", p(&fixture.path), model]);
    let envelope = ok(&["revision", p(&fixture.path), model, "--dag"]);
    assert_eq!(envelope["kind"], 3);
    assert_eq!(envelope["parents"], json!([&fixture.ours, &fixture.theirs]));
    let small = ok(&[
        "bimopen",
        "history",
        p(&fixture.path),
        "--dag",
        "--limit",
        "1",
    ]);
    assert_eq!(small["truncated"], true);
    assert_eq!(small["complete_graph_revision_count"], 4);
    let witness = fs::read(fixture.path.join(".bimv-storage/witness.json")).unwrap();
    fail(&[
        "bimopen",
        "history",
        p(&fixture.path),
        "--dag",
        "--max-graph-revisions",
        "1",
    ]);
    assert_eq!(
        fs::read(fixture.path.join(".bimv-storage/witness.json")).unwrap(),
        witness
    );
    let output = fixture.directory.path().join("result.bimopen");
    ok(&["bimopen", "export", p(&fixture.path), model, p(&output)]);
    assert_eq!(
        bimv_bimopen::native::read_exported_copy(output, AdapterLimits::default()).unwrap(),
        snapshot(2)
    );
    fail(&[
        "bimopen",
        "integrate",
        "--incremental",
        "inspect",
        p(&fixture.path),
        "integration/dag",
    ]);
}
#[test]
fn mutually_exclusive_modes_and_graph_caps_are_not_silently_ignored() {
    fail(&[
        "bimopen",
        "integrate",
        "--dag",
        "--incremental",
        "inspect",
        "unused-model",
        "workspace",
    ]);
    let fixture = Fixture::new();
    fail(&[
        "bimopen",
        "history",
        p(&fixture.path),
        "--max-graph-revisions",
        "1",
    ]);
}

fn resolve_one(fixture: &Fixture) -> String {
    let begun = fixture.start();
    let state = ok(&[
        "bimopen",
        "integrate",
        "--dag",
        "inspect",
        p(&fixture.path),
        "integration/dag",
    ]);
    let conflict = state["inspection"]["plan"]["conflicts"][0]["id"]
        .as_str()
        .unwrap();
    let chosen = ok(&[
        "bimopen",
        "integrate",
        "resolve",
        p(&fixture.path),
        "integration/dag",
        "--dag",
        "--expected-head",
        begun["receipt"]["revision"].as_str().unwrap(),
        "--conflict",
        conflict,
        "--choice",
        "theirs",
        "--transaction",
        &tx(11),
    ]);
    chosen["receipt"]["revision"].as_str().unwrap().to_owned()
}
fn archive_bytes(path: &Path) -> Vec<u8> {
    let repo = Repository::open(path).unwrap();
    let mut bytes = Vec::new();
    repo.write_backup(&mut bytes, MaintenanceLimits::default())
        .unwrap();
    bytes
}
#[test]
fn explicit_parent_quota_failure_does_not_consume_transaction_and_both_dag_positions_work() {
    for (label, refused_limits, expected_error) in [
        ("objects", ["0", "1048576", "60"], "object count"),
        ("bytes", ["1000", "0", "60"], "total bytes"),
        ("duration", ["1000", "1048576", "0"], "maintenance duration"),
    ] {
        for before_command in [true, false] {
            // Each allowance fails independently in a fresh operation. Neither
            // a prior success nor a second insufficient quota can mask wiring.
            let fixture = Fixture::new();
            let head = resolve_one(&fixture);
            let before = archive_bytes(&fixture.path);
            let witness = fs::read(fixture.path.join(".bimv-storage/witness.json")).unwrap();
            let run = |quotas: [&str; 3]| {
                let transaction = tx(12);
                let mut args = vec!["bimopen", "integrate"];
                if before_command {
                    args.push("--dag");
                }
                args.extend(["finalize", p(&fixture.path), "integration/dag"]);
                if !before_command {
                    args.push("--dag");
                }
                args.extend([
                    "--expected-head",
                    &head,
                    "--transaction",
                    &transaction,
                    "--allow-unvalidated",
                    "--max-parent-objects",
                    quotas[0],
                    "--max-parent-bytes",
                    quotas[1],
                    "--max-parent-seconds",
                    quotas[2],
                ]);
                call(&args)
            };
            let refused = run(refused_limits);
            assert!(
                !refused.status.success(),
                "{label}, DAG before command: {before_command}"
            );
            assert!(refused.stdout.is_empty());
            let diagnostic: Value = serde_json::from_slice(&refused.stderr).unwrap();
            assert_eq!(diagnostic["ok"], false);
            assert!(
                diagnostic["error"]
                    .as_str()
                    .unwrap()
                    .contains(expected_error),
                "{label}: {diagnostic}"
            );
            assert_eq!(
                archive_bytes(&fixture.path),
                before,
                "{label}: no ref, immutable row or Tx receipt may publish"
            );
            assert_eq!(
                fs::read(fixture.path.join(".bimv-storage/witness.json")).unwrap(),
                witness
            );
            let sufficient = ["1000", "1048576", "60"];
            let accepted = run(sufficient);
            assert!(
                accepted.status.success(),
                "{label}: {}",
                String::from_utf8_lossy(&accepted.stderr)
            );
            assert!(accepted.stderr.is_empty());
            let accepted: Value = serde_json::from_slice(&accepted.stdout).unwrap();
            assert_eq!(accepted["ok"], true);
            for half in ["target", "workspace"] {
                assert_eq!(
                    accepted["result"]["integration"][half]["replayed"], false,
                    "{label}: {half}"
                );
                assert!(
                    accepted["result"]["integration"][half]["revision"]
                        .as_str()
                        .is_some()
                );
            }
            let after_success = archive_bytes(&fixture.path);
            let success_witness =
                fs::read(fixture.path.join(".bimv-storage/witness.json")).unwrap();
            assert_ne!(after_success, before);
            assert_ne!(success_witness, witness);
            let retry = run(sufficient);
            assert!(
                retry.status.success(),
                "{label}: {}",
                String::from_utf8_lossy(&retry.stderr)
            );
            assert!(retry.stderr.is_empty());
            let retry: Value = serde_json::from_slice(&retry.stdout).unwrap();
            assert_eq!(retry["ok"], true);
            for half in ["target", "workspace"] {
                assert_eq!(
                    retry["result"]["integration"][half]["replayed"], true,
                    "{label}: {half}"
                );
                assert_eq!(
                    retry["result"]["integration"][half]["revision"],
                    accepted["result"]["integration"][half]["revision"],
                    "{label}: {half}"
                );
            }
            assert_eq!(
                archive_bytes(&fixture.path),
                after_success,
                "{label}: retry must preserve both refs and all rows"
            );
            assert_eq!(
                fs::read(fixture.path.join(".bimv-storage/witness.json")).unwrap(),
                success_witness
            );
        }
    }
}

#[test]
fn parent_overrides_are_refused_outside_dag_finalize_before_repository_io() {
    let directory = tempfile::tempdir().unwrap();
    let missing = directory.path().join("not-created");
    let head = "00".repeat(32);
    let transaction = tx(90);
    for flag in [
        "--max-parent-objects",
        "--max-parent-bytes",
        "--max-parent-seconds",
    ] {
        for mode in [None, Some("--incremental")] {
            let mut args = vec!["bimopen", "integrate"];
            if let Some(mode) = mode {
                args.push(mode);
            }
            args.extend([
                "finalize",
                p(&missing),
                "workspace",
                "--expected-head",
                &head,
                "--transaction",
                &transaction,
                flag,
                "1",
            ]);
            let output = call(&args);
            assert!(!output.status.success());
            assert!(output.stdout.is_empty());
            let error: Value = serde_json::from_slice(&output.stderr).unwrap();
            assert!(
                error["error"]
                    .as_str()
                    .unwrap()
                    .contains("require --dag finalize"),
                "{error}"
            );
            assert!(!missing.exists());
        }
        let output = call(&[
            "bimopen",
            "integrate",
            "--dag",
            "inspect",
            p(&missing),
            "workspace",
            flag,
            "1",
        ]);
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        let error: Value = serde_json::from_slice(&output.stderr).unwrap();
        assert!(
            error["error"]
                .as_str()
                .unwrap()
                .contains("unexpected argument"),
            "{error}"
        );
        assert!(!missing.exists());
    }
}
