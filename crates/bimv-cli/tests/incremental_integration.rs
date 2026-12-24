// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Explicit profile-2 CLI integration, bounded summaries and retained retries.
use bimv_bimopen::{AdapterLimits, NativeSnapshot, RecordKey, native};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

fn call(arguments: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_bimv"))
        .args(arguments)
        .output()
        .unwrap()
}
fn ok(arguments: &[&str]) -> Value {
    let output = call(arguments);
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
fn fail(arguments: &[&str]) -> Value {
    let output = call(arguments);
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let value: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(value["ok"], false);
    value
}
fn p(path: &Path) -> &str {
    path.to_str().unwrap()
}
fn tx(value: u128) -> String {
    format!("{value:032x}")
}
fn element(id: u64, marker: u8) -> Vec<u8> {
    let mut bytes = vec![1, 0x82, 0xa2, b'i', b'd', 0xcf];
    bytes.extend(id.to_be_bytes());
    bytes.extend([0xa1, b'x', marker]);
    bytes
}
fn snapshot() -> NativeSnapshot {
    NativeSnapshot {
        records: [
            (RecordKey::Meta("format".into()), b"bimopen".to_vec()),
            (
                RecordKey::Meta("version".into()),
                2u32.to_le_bytes().to_vec(),
            ),
            (
                RecordKey::Meta("header".into()),
                vec![0x81, 0xa1, b'u', 0xc4, 3, 0, 255, 0xc1],
            ),
            (RecordKey::Meta("unknown".into()), vec![0xc1, 255, 0]),
            (RecordKey::Element(7), element(7, 0)),
            (RecordKey::Element(8), element(8, 0)),
            (RecordKey::Blob(vec![255, 0, 128]), vec![0, 255, 0xc1]),
            (RecordKey::Family(u64::MAX), Vec::new()),
        ]
        .into(),
    }
}
struct Fixture {
    directory: tempfile::TempDir,
    repo: PathBuf,
    base: String,
    ours: String,
    theirs: String,
    expected: NativeSnapshot,
}
impl Fixture {
    fn new() -> Self {
        let mut builder = tempfile::Builder::new();
        builder.prefix("incremental-integration-cli-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(fs::Permissions::from_mode(0o700));
        }
        let directory = builder.tempdir().unwrap();
        let repo = directory.path().join("repository");
        ok(&[
            "init",
            p(&repo),
            "--project",
            "91919191919191919191919191919191",
        ]);
        let source = directory.path().join("base.bimopen");
        native::write_new(&snapshot(), &source, AdapterLimits::default()).unwrap();
        let base = ok(&[
            "bimopen",
            "import",
            p(&repo),
            p(&source),
            "--transaction",
            &tx(1),
        ])["import"]["revision"]
            .as_str()
            .unwrap()
            .to_owned();
        ok(&["branch", p(&repo), "feature", "--from", &base]);
        let mut ours = snapshot();
        ours.records.insert(RecordKey::Element(7), element(7, 1));
        ours.records.insert(RecordKey::Element(8), element(8, 1));
        ours.records
            .insert(RecordKey::Meta("unknown".into()), vec![1]);
        let source = directory.path().join("ours.bimopen");
        native::write_new(&ours, &source, AdapterLimits::default()).unwrap();
        let ours_id = ok(&[
            "bimopen",
            "import",
            p(&repo),
            p(&source),
            "--transaction",
            &tx(2),
        ])["import"]["revision"]
            .as_str()
            .unwrap()
            .to_owned();
        let mut theirs = snapshot();
        theirs.records.insert(RecordKey::Element(7), element(7, 2));
        theirs
            .records
            .insert(RecordKey::Meta("unknown".into()), vec![2]);
        theirs
            .records
            .insert(RecordKey::Blob(vec![255, 0, 128]), Vec::new());
        let source = directory.path().join("theirs.bimopen");
        native::write_new(&theirs, &source, AdapterLimits::default()).unwrap();
        let theirs_id = ok(&[
            "bimopen",
            "import",
            p(&repo),
            p(&source),
            "--branch",
            "feature",
            "--transaction",
            &tx(3),
        ])["import"]["revision"]
            .as_str()
            .unwrap()
            .to_owned();
        theirs.records.insert(RecordKey::Element(8), element(8, 1));
        Self {
            directory,
            repo,
            base,
            ours: ours_id,
            theirs: theirs_id,
            expected: theirs,
        }
    }
    fn start(&self, workspace: &str, incremental: bool) -> Value {
        let mut arguments = vec!["bimopen", "integrate"];
        if incremental {
            arguments.push("--incremental");
        }
        let transaction = tx(if incremental { 10 } else { 40 });
        arguments.extend([
            "start",
            p(&self.repo),
            workspace,
            "--target",
            "main",
            "--base",
            &self.base,
            "--ours",
            &self.ours,
            "--theirs",
            &self.theirs,
            "--expected-target-head",
            &self.ours,
            "--transaction",
            &transaction,
        ]);
        ok(&arguments)
    }
    fn inspect(&self) -> Value {
        ok(&[
            "bimopen",
            "integrate",
            "--incremental",
            "inspect",
            p(&self.repo),
            "review",
        ])
    }
    fn witness(&self) -> Vec<u8> {
        fs::read(self.repo.join(".bimv-storage/witness.json")).unwrap()
    }
    fn main(&self) -> Value {
        ok(&["head", p(&self.repo)])["head"].clone()
    }
}

#[test]
fn cli_profile_two_choices_finalize_export_and_exact_historical_retries() {
    let fixture = Fixture::new();
    let begun = fixture.start("review", true);
    assert_eq!(begun["target_advanced"], false);
    let inspection = fixture.inspect();
    assert_eq!(inspection["inspection"]["metadata"]["profile"], 2);
    assert_eq!(inspection["conflict_count"], 2);
    let conflicts = inspection["inspection"]["plan"]["conflicts"]
        .as_array()
        .unwrap();
    let mut head = begun["receipt"]["revision"].as_str().unwrap().to_owned();
    let mut original_resolutions = Vec::new();
    for (index, conflict) in conflicts.iter().enumerate() {
        let conflict = conflict["id"].as_str().unwrap().to_owned();
        let transaction = tx(11 + index as u128);
        let output = ok(&[
            "bimopen",
            "integrate",
            "--incremental",
            "resolve",
            p(&fixture.repo),
            "review",
            "--expected-head",
            &head,
            "--conflict",
            &conflict,
            "--choice",
            "theirs",
            "--transaction",
            &transaction,
        ]);
        original_resolutions.push((head, conflict, transaction));
        head = output["receipt"]["revision"].as_str().unwrap().to_owned();
        assert_eq!(fixture.main(), fixture.ours);
    }
    assert_eq!(fixture.inspect()["inspection"]["unresolved"], 0);
    fail(&[
        "bimopen",
        "integrate",
        "--incremental",
        "finalize",
        p(&fixture.repo),
        "review",
        "--expected-head",
        &head,
        "--transaction",
        &tx(20),
    ]);
    assert_eq!(fixture.main(), fixture.ours);
    let finalized = ok(&[
        "bimopen",
        "integrate",
        "--incremental",
        "finalize",
        p(&fixture.repo),
        "review",
        "--expected-head",
        &head,
        "--transaction",
        &tx(20),
        "--allow-unvalidated",
    ]);
    assert_eq!(finalized["validation"], "native-envelope-only");
    assert_eq!(finalized["integration"]["semantically_validated"], false);
    let selected = ok(&[
        "workflow",
        "status",
        p(&fixture.repo),
        "--workspace-branch",
        "review",
        "--checkpoint",
        &head,
    ]);
    assert_eq!(
        ok(&[
            "workflow",
            "status",
            p(&fixture.repo),
            "--checkpoint",
            &head
        ]),
        selected
    );
    assert_eq!(selected["history_profile"], 2);
    assert_eq!(selected["retained_choices"], 2);
    assert_eq!(selected["state"]["phase"], "active");
    assert_eq!(selected["checkpoint"], head);
    assert_eq!(
        selected["workflow_summary"],
        json!({
            "summary_version": 1,
            "format": "bimopen-integration",
            "schema_version": null,
            "adapter_profile": 2,
            "kind": "integration",
            "phase": "active",
            "checkpoint": head,
            "workspace_branch": "review",
            "model_branch": "main"
        })
    );
    let revision = finalized["integration"]["target"]["revision"]
        .as_str()
        .unwrap();
    assert_eq!(fixture.main(), revision);
    let exported = fixture.directory.path().join("integrated.bimopen");
    ok(&[
        "bimopen",
        "export",
        p(&fixture.repo),
        revision,
        p(&exported),
    ]);
    assert_eq!(
        native::read_exported_copy(&exported, AdapterLimits::default()).unwrap(),
        fixture.expected
    );
    let stable = fixture.witness();
    assert_eq!(fixture.start("review", true)["receipt"]["replayed"], true);
    for (prior, conflict, transaction) in original_resolutions {
        assert_eq!(
            ok(&[
                "bimopen",
                "integrate",
                "--incremental",
                "resolve",
                p(&fixture.repo),
                "review",
                "--expected-head",
                &prior,
                "--conflict",
                &conflict,
                "--choice",
                "theirs",
                "--transaction",
                &transaction
            ])["receipt"]["replayed"],
            true
        );
    }
    let replay = ok(&[
        "bimopen",
        "integrate",
        "--incremental",
        "finalize",
        p(&fixture.repo),
        "review",
        "--expected-head",
        &head,
        "--transaction",
        &tx(20),
        "--allow-unvalidated",
    ]);
    assert_eq!(replay["integration"]["target"]["replayed"], true);
    assert_eq!(replay["integration"]["workspace"]["replayed"], true);
    assert_eq!(replay["integration"]["target"]["revision"], revision);
    assert_eq!(fixture.main(), revision);
    assert_eq!(fixture.witness(), stable);
    ok(&["verify", p(&fixture.repo)]);
}

#[test]
fn profile_selection_is_explicit_and_default_workspaces_retain_profile_one() {
    let fixture = Fixture::new();
    fixture.start("legacy", false);
    let old = ok(&[
        "bimopen",
        "integrate",
        "inspect",
        p(&fixture.repo),
        "legacy",
    ]);
    assert_eq!(old["inspection"]["metadata"]["profile"], 1);
    let stable = fixture.witness();
    let mismatch = fail(&[
        "bimopen",
        "integrate",
        "--incremental",
        "inspect",
        p(&fixture.repo),
        "legacy",
    ]);
    assert!(mismatch.to_string().contains("unsupported workflow record"));
    assert_eq!(fixture.witness(), stable);
    fixture.start("review", true);
    let stable = fixture.witness();
    let mismatch = fail(&[
        "bimopen",
        "integrate",
        "inspect",
        p(&fixture.repo),
        "review",
    ]);
    assert!(mismatch.to_string().contains("unsupported workflow record"));
    // A global flag is also accepted after the selected integration subcommand.
    let current = ok(&[
        "bimopen",
        "integrate",
        "inspect",
        p(&fixture.repo),
        "review",
        "--incremental",
    ]);
    assert_eq!(current["inspection"]["metadata"]["profile"], 2);
    assert_eq!(fixture.main(), fixture.ours);
    assert_eq!(fixture.witness(), stable);
}

#[test]
fn counts_only_inspection_preserves_complete_choices_and_budget_refusal_preserves_witness() {
    let fixture = Fixture::new();
    fixture.start("review", true);
    let stable = fixture.witness();
    let summary = ok(&[
        "bimopen",
        "integrate",
        "--incremental",
        "inspect",
        p(&fixture.repo),
        "review",
        "--limit",
        "0",
    ]);
    assert_eq!(summary["conflict_count"], 2);
    assert_eq!(summary["inspection"]["unresolved"], 2);
    assert_eq!(summary["conflicts_truncated"], true);
    assert!(
        summary["inspection"]["plan"]["conflicts"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(summary["resolution_count"], 0);
    assert_eq!(fixture.witness(), stable);
    let wrong_profile = fail(&[
        "bimopen",
        "integrate",
        "inspect",
        p(&fixture.repo),
        "review",
        "--max-history-bytes",
        "1024",
    ]);
    let error = wrong_profile["error"].as_str().unwrap();
    assert!(error.contains("--max-history-bytes") && error.contains("--incremental"));
    assert_eq!(fixture.main(), fixture.ours);
    assert_eq!(fixture.witness(), stable);
    let limited = fail(&[
        "bimopen",
        "integrate",
        "--incremental",
        "inspect",
        p(&fixture.repo),
        "review",
        "--max-history-bytes",
        "1",
    ]);
    assert!(
        limited["error"]
            .as_str()
            .unwrap()
            .contains("limit exceeded"),
        "expected a resource-budget refusal, got {limited}"
    );
    assert_eq!(fixture.main(), fixture.ours);
    assert_eq!(fixture.witness(), stable);
    let full = fixture.inspect();
    assert_eq!(full["conflict_count"], 2);
    assert_eq!(
        full["inspection"]["plan"]["conflicts"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let initial = full["inspection"]["workspace_head"].as_str().unwrap();
    let conflict = full["inspection"]["plan"]["conflicts"][0]["id"]
        .as_str()
        .unwrap();
    let resolved = ok(&[
        "bimopen",
        "integrate",
        "--incremental",
        "resolve",
        p(&fixture.repo),
        "review",
        "--expected-head",
        initial,
        "--conflict",
        conflict,
        "--choice",
        "ours",
        "--transaction",
        &tx(30),
    ]);
    let summary = ok(&[
        "bimopen",
        "integrate",
        "--incremental",
        "inspect",
        p(&fixture.repo),
        "review",
        "--limit",
        "0",
    ]);
    assert_eq!(summary["conflict_count"], 2);
    assert_eq!(summary["resolution_count"], 1);
    assert_eq!(summary["inspection"]["unresolved"], 1);
    assert_eq!(summary["resolutions_truncated"], true);
    assert!(
        summary["inspection"]["resolutions"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        summary["inspection"]["workspace_head"],
        resolved["receipt"]["revision"]
    );
    assert_eq!(fixture.main(), fixture.ours);
}
