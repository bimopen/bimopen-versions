// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use bimv_bimopen::{AdapterLimits, NativeSnapshot, RecordKey, native};
use serde_json::{Value, json};
use std::{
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
    serde_json::from_slice::<Value>(&output.stdout).unwrap()["result"].clone()
}
fn fail(args: &[&str]) -> Value {
    let output = call(args);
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
fn element(id: u64, value: u8) -> Vec<u8> {
    let mut bytes = vec![1, 0x82, 0xa2, b'i', b'd', 0xcf];
    bytes.extend(id.to_be_bytes());
    bytes.extend([0xa1, b'x', 0xcc, value]);
    bytes
}
fn base_snapshot() -> NativeSnapshot {
    let mut snapshot = NativeSnapshot::default();
    snapshot
        .records
        .insert(RecordKey::Meta("format".into()), b"bimopen".to_vec());
    snapshot.records.insert(
        RecordKey::Meta("version".into()),
        2_u32.to_le_bytes().to_vec(),
    );
    snapshot
        .records
        .insert(RecordKey::Meta("header".into()), vec![0x80]);
    snapshot
        .records
        .insert(RecordKey::Element(1), element(1, 1));
    snapshot
        .records
        .insert(RecordKey::Element(2), element(2, 1));
    snapshot
}
struct Fixture {
    _temp: tempfile::TempDir,
    repo: PathBuf,
    base: String,
    ours: String,
    theirs: String,
}
impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        ok(&[
            "init",
            p(&repo),
            "--project",
            "11111111111111111111111111111111",
        ]);
        let source = temp.path().join("base");
        native::write_new(&base_snapshot(), &source, AdapterLimits::default()).unwrap();
        let base = ok(&["bimopen", "import", p(&repo), p(&source)])["import"]["revision"]
            .as_str()
            .unwrap()
            .to_owned();
        ok(&["branch", p(&repo), "feature", "--from", &base]);
        let mut ours = base_snapshot();
        ours.records.insert(RecordKey::Element(1), element(1, 2));
        ours.records.insert(RecordKey::Element(2), element(2, 2));
        let source = temp.path().join("ours");
        native::write_new(&ours, &source, AdapterLimits::default()).unwrap();
        let ours = ok(&["bimopen", "import", p(&repo), p(&source)])["import"]["revision"]
            .as_str()
            .unwrap()
            .to_owned();
        let mut theirs = base_snapshot();
        theirs.records.insert(RecordKey::Element(1), element(1, 3));
        theirs.records.insert(RecordKey::Element(3), element(3, 1));
        let source = temp.path().join("theirs");
        native::write_new(&theirs, &source, AdapterLimits::default()).unwrap();
        let theirs = ok(&[
            "bimopen",
            "import",
            p(&repo),
            p(&source),
            "--branch",
            "feature",
        ])["import"]["revision"]
            .as_str()
            .unwrap()
            .to_owned();
        Self {
            _temp: temp,
            repo,
            base,
            ours,
            theirs,
        }
    }
    fn start(&self) -> Value {
        ok(&[
            "bimopen",
            "integrate",
            "start",
            p(&self.repo),
            "review",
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
            &tx(10),
        ])
    }
    fn inspect(&self) -> Value {
        ok(&["bimopen", "integrate", "inspect", p(&self.repo), "review"])
    }
    fn assert_ours(&self) {
        assert_eq!(ok(&["head", p(&self.repo)])["head"], self.ours);
    }
}
#[test]
fn persistent_workspace_choices_change_target_only_after_explicit_finalization() {
    for (choice, value) in [
        ("ours", Some(2)),
        ("theirs", Some(3)),
        ("base", Some(1)),
        ("delete", None),
    ] {
        let f = Fixture::new();
        let start = f.start();
        f.assert_ours();
        assert_eq!(start["target_advanced"], false);
        let inspection = f.inspect();
        assert_eq!(inspection["conflict_count"], 1);
        assert_eq!(inspection["inspection"]["unresolved"], 1);
        let conflict = inspection["inspection"]["plan"]["conflicts"][0]["id"]
            .as_str()
            .unwrap();
        let initial = inspection["inspection"]["workspace_head"].as_str().unwrap();
        fail(&[
            "bimopen",
            "integrate",
            "finalize",
            p(&f.repo),
            "review",
            "--expected-head",
            initial,
            "--transaction",
            &tx(12),
            "--allow-unvalidated",
        ]);
        f.assert_ours();
        let resolution = ok(&[
            "bimopen",
            "integrate",
            "resolve",
            p(&f.repo),
            "review",
            "--expected-head",
            initial,
            "--conflict",
            conflict,
            "--choice",
            choice,
            "--transaction",
            &tx(11),
        ]);
        f.assert_ours();
        let resolved = resolution["receipt"]["revision"].as_str().unwrap();
        let inspection = f.inspect();
        assert_eq!(inspection["inspection"]["unresolved"], 0);
        assert_eq!(inspection["resolution_count"], 1);
        fail(&[
            "bimopen",
            "integrate",
            "finalize",
            p(&f.repo),
            "review",
            "--expected-head",
            resolved,
            "--transaction",
            &tx(12),
        ]);
        f.assert_ours();
        let finalized = ok(&[
            "bimopen",
            "integrate",
            "finalize",
            p(&f.repo),
            "review",
            "--expected-head",
            resolved,
            "--transaction",
            &tx(12),
            "--allow-unvalidated",
        ]);
        assert_eq!(finalized["integration"]["semantically_validated"], false);
        assert_eq!(finalized["validation"], "native-envelope-only");
        let revision = finalized["integration"]["target"]["revision"]
            .as_str()
            .unwrap();
        let historical = |checkpoint| {
            ok(&[
                "workflow",
                "status",
                p(&f.repo),
                "--workspace-branch",
                "review",
                "--checkpoint",
                checkpoint,
            ])
        };
        let active = historical(initial);
        assert_eq!(
            ok(&["workflow", "status", p(&f.repo), "--checkpoint", initial]),
            active
        );
        assert_eq!(active["history_profile"], 1);
        assert_eq!(active["kind"], "integration");
        assert_eq!(active["state"]["phase"], "active");
        assert_eq!(active["retained_choices"], 0);
        assert_eq!(active["checkpoint"], initial);
        assert_eq!(
            active["workflow_summary"],
            json!({
                "summary_version": 1,
                "format": "bimopen-integration",
                "schema_version": null,
                "adapter_profile": 1,
                "kind": "integration",
                "phase": "active",
                "checkpoint": initial,
                "workspace_branch": "review",
                "model_branch": "main"
            })
        );
        assert!(active.get("declaration").is_none());
        let done = historical(
            finalized["integration"]["workspace"]["revision"]
                .as_str()
                .unwrap(),
        );
        assert_eq!(done["state"]["phase"], "finalized");
        assert_eq!(done["state"]["completion"]["result"], revision);
        assert_eq!(done["retained_choices"], 1);
        let ordinary = fail(&["workflow", "status", p(&f.repo), "--checkpoint", revision]);
        assert!(
            ordinary["error"]
                .as_str()
                .unwrap()
                .contains("unsupported legacy integration workspace")
        );
        fail(&[
            "workflow",
            "status",
            p(&f.repo),
            "--workspace-branch",
            "wrong",
            "--checkpoint",
            initial,
        ]);
        assert_eq!(ok(&["head", p(&f.repo)])["head"], revision);
        let output = f._temp.path().join("candidate");
        ok(&["bimopen", "export", p(&f.repo), revision, p(&output)]);
        let snapshot = native::read_exported_copy(output, AdapterLimits::default()).unwrap();
        let mut expected = base_snapshot();
        expected
            .records
            .insert(RecordKey::Element(2), element(2, 2));
        expected
            .records
            .insert(RecordKey::Element(3), element(3, 1));
        if let Some(value) = value {
            expected
                .records
                .insert(RecordKey::Element(1), element(1, value));
        } else {
            expected.records.remove(&RecordKey::Element(1));
        }
        assert_eq!(snapshot, expected);
        // Every acknowledged request remains an exact historical retry after finalization.
        assert_eq!(f.start()["receipt"]["replayed"], true);
        let retry = ok(&[
            "bimopen",
            "integrate",
            "resolve",
            p(&f.repo),
            "review",
            "--expected-head",
            initial,
            "--conflict",
            conflict,
            "--choice",
            choice,
            "--transaction",
            &tx(11),
        ]);
        assert_eq!(retry["receipt"]["replayed"], true);
        let retry = ok(&[
            "bimopen",
            "integrate",
            "finalize",
            p(&f.repo),
            "review",
            "--expected-head",
            resolved,
            "--transaction",
            &tx(12),
            "--allow-unvalidated",
        ]);
        assert_eq!(retry["integration"]["target"]["replayed"], true);
        assert_eq!(retry["integration"]["workspace"]["replayed"], true);
        assert_eq!(ok(&["head", p(&f.repo)])["head"], revision);
        ok(&["verify", p(&f.repo)]);
    }
}
#[test]
fn workspace_summaries_are_bounded_and_stale_heads_do_not_apply_choices() {
    let f = Fixture::new();
    f.start();
    let summary = ok(&[
        "bimopen",
        "integrate",
        "inspect",
        p(&f.repo),
        "review",
        "--limit",
        "0",
    ]);
    assert_eq!(summary["conflict_count"], 1);
    assert_eq!(summary["conflicts_truncated"], true);
    assert_eq!(
        summary["inspection"]["plan"]["conflicts"],
        serde_json::json!([])
    );
    fail(&[
        "bimopen",
        "integrate",
        "inspect",
        p(&f.repo),
        "review",
        "--limit",
        "1001",
    ]);
    let inspection = f.inspect();
    let initial = inspection["inspection"]["workspace_head"].as_str().unwrap();
    let conflict = inspection["inspection"]["plan"]["conflicts"][0]["id"]
        .as_str()
        .unwrap();
    let resolved = ok(&[
        "bimopen",
        "integrate",
        "resolve",
        p(&f.repo),
        "review",
        "--expected-head",
        initial,
        "--conflict",
        conflict,
        "--choice",
        "ours",
        "--transaction",
        &tx(11),
    ]);
    fail(&[
        "bimopen",
        "integrate",
        "resolve",
        p(&f.repo),
        "review",
        "--expected-head",
        initial,
        "--conflict",
        conflict,
        "--choice",
        "theirs",
        "--transaction",
        &tx(12),
    ]);
    assert_eq!(
        f.inspect()["inspection"]["workspace_head"],
        resolved["receipt"]["revision"]
    );
    f.assert_ours();
}
#[test]
fn copied_workspace_backup_can_continue_review_without_touching_original() {
    let f = Fixture::new();
    f.start();
    let inspection = f.inspect();
    let initial = inspection["inspection"]["workspace_head"].as_str().unwrap();
    let conflict = inspection["inspection"]["plan"]["conflicts"][0]["id"]
        .as_str()
        .unwrap();
    let backup = f._temp.path().join("backup");
    let restored = f._temp.path().join("restored");
    ok(&["backup", p(&f.repo), p(&backup)]);
    ok(&["restore", p(&backup), p(&restored)]);
    assert_eq!(
        ok(&["bimopen", "integrate", "inspect", p(&restored), "review"]),
        inspection
    );
    let resolution = ok(&[
        "bimopen",
        "integrate",
        "resolve",
        p(&restored),
        "review",
        "--expected-head",
        initial,
        "--conflict",
        conflict,
        "--choice",
        "ours",
        "--transaction",
        &tx(11),
    ]);
    let resolved = resolution["receipt"]["revision"].as_str().unwrap();
    ok(&[
        "bimopen",
        "integrate",
        "finalize",
        p(&restored),
        "review",
        "--expected-head",
        resolved,
        "--transaction",
        &tx(12),
        "--allow-unvalidated",
    ]);
    assert_eq!(f.inspect(), inspection);
    f.assert_ours();
}
#[test]
fn dirty_saved_inputs_and_moved_target_cannot_be_finalized() {
    let f = Fixture::new();
    let mut dirty = base_snapshot();
    dirty
        .records
        .insert(RecordKey::Meta("journal_header".into()), vec![0x80]);
    let source = f._temp.path().join("dirty");
    native::write_new(&dirty, &source, AdapterLimits::default()).unwrap();
    ok(&["branch", p(&f.repo), "dirty", "--from", &f.base]);
    let dirty = ok(&[
        "bimopen",
        "import",
        p(&f.repo),
        p(&source),
        "--branch",
        "dirty",
    ])["import"]["revision"]
        .as_str()
        .unwrap()
        .to_owned();
    fail(&[
        "bimopen",
        "integrate",
        "start",
        p(&f.repo),
        "bad",
        "--base",
        &f.base,
        "--ours",
        &f.ours,
        "--theirs",
        &dirty,
        "--expected-target-head",
        &f.ours,
        "--transaction",
        &tx(10),
    ]);
    f.assert_ours();
    f.start();
    let inspection = f.inspect();
    let initial = inspection["inspection"]["workspace_head"].as_str().unwrap();
    let conflict = inspection["inspection"]["plan"]["conflicts"][0]["id"]
        .as_str()
        .unwrap();
    let resolution = ok(&[
        "bimopen",
        "integrate",
        "resolve",
        p(&f.repo),
        "review",
        "--expected-head",
        initial,
        "--conflict",
        conflict,
        "--choice",
        "ours",
        "--transaction",
        &tx(11),
    ]);
    let resolved = resolution["receipt"]["revision"].as_str().unwrap();
    let mut later = base_snapshot();
    later.records.insert(RecordKey::Element(1), element(1, 9));
    let source = f._temp.path().join("later");
    native::write_new(&later, &source, AdapterLimits::default()).unwrap();
    let moved = ok(&["bimopen", "import", p(&f.repo), p(&source)])["import"]["revision"]
        .as_str()
        .unwrap()
        .to_owned();
    fail(&[
        "bimopen",
        "integrate",
        "finalize",
        p(&f.repo),
        "review",
        "--expected-head",
        resolved,
        "--transaction",
        &tx(12),
        "--allow-unvalidated",
    ]);
    assert_eq!(ok(&["head", p(&f.repo)])["head"], moved);
    assert_eq!(f.inspect()["inspection"]["workspace_head"], resolved);
}
#[test]
fn unchanged_candidate_keeps_explicit_history_and_retry_does_not_rewind_later_edits() {
    let f = Fixture::new();
    ok(&[
        "bimopen",
        "integrate",
        "start",
        p(&f.repo),
        "review",
        "--base",
        &f.base,
        "--ours",
        &f.ours,
        "--theirs",
        &f.ours,
        "--expected-target-head",
        &f.ours,
        "--transaction",
        &tx(10),
    ]);
    let inspection = f.inspect();
    assert_eq!(inspection["conflict_count"], 0);
    assert_eq!(inspection["inspection"]["unresolved"], 0);
    let workspace = inspection["inspection"]["workspace_head"].as_str().unwrap();
    let finalized = ok(&[
        "bimopen",
        "integrate",
        "finalize",
        p(&f.repo),
        "review",
        "--expected-head",
        workspace,
        "--transaction",
        &tx(12),
        "--allow-unvalidated",
    ]);
    let revision = finalized["integration"]["target"]["revision"]
        .as_str()
        .unwrap();
    assert_ne!(revision, f.ours);
    let comparison = ok(&["bimopen", "diff", p(&f.repo), &f.ours, revision]);
    assert_eq!(comparison["changed_records"], 0);
    let mut later = base_snapshot();
    later.records.insert(RecordKey::Element(1), element(1, 9));
    let source = f._temp.path().join("later");
    native::write_new(&later, &source, AdapterLimits::default()).unwrap();
    let later = ok(&["bimopen", "import", p(&f.repo), p(&source)])["import"]["revision"]
        .as_str()
        .unwrap()
        .to_owned();
    let retry = ok(&[
        "bimopen",
        "integrate",
        "finalize",
        p(&f.repo),
        "review",
        "--expected-head",
        workspace,
        "--transaction",
        &tx(12),
        "--allow-unvalidated",
    ]);
    assert_eq!(retry["integration"]["target"]["revision"], revision);
    assert_eq!(retry["integration"]["target"]["replayed"], true);
    assert_eq!(retry["integration"]["workspace"]["replayed"], true);
    assert_eq!(ok(&["head", p(&f.repo)])["head"], later);
}
