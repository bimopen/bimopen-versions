// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Explicit DAG workflow selection, complete-parent display and legacy refusal.
use gitb_bimopen::{
    AdapterLimits, NativeSnapshot, RecordKey,
    repository::{ImportRequest, import_snapshot},
};
use gitb_core::{MaintenanceLimits, ProjectId, Repository, TransactionId};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};
fn call(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_gitb"))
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
    let witness = fs::read(fixture.path.join(".gitb-storage/witness.json")).unwrap();
    fail(&[
        "bimopen",
        "history",
        p(&fixture.path),
        "--dag",
        "--max-graph-revisions",
        "1",
    ]);
    assert_eq!(
        fs::read(fixture.path.join(".gitb-storage/witness.json")).unwrap(),
        witness
    );
    let output = fixture.directory.path().join("result.bimopen");
    ok(&["bimopen", "export", p(&fixture.path), model, p(&output)]);
    assert_eq!(
        gitb_bimopen::native::read_exported_copy(output, AdapterLimits::default()).unwrap(),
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
