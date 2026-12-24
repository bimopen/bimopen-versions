// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Native rebase subprocesses retain exact decisions and require explicit structural-only acceptance.
use bimv_bimopen::{
    AdapterLimits, NativeSnapshot, RecordKey,
    rebase::NATIVE_REBASE_ADAPTER_PROFILE,
    repository::{ImportRequest, import_snapshot, load_snapshot},
};
use bimv_core::{
    ContentId, MaintenanceLimits, ProjectId, RebaseOperationId, Repository, TransactionId,
    rebase_data::{self, RebaseMode, RebasePhase, RebasePlan},
    ref_event::RefOnto,
};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

fn tx(n: u8) -> TransactionId {
    TransactionId::from_bytes([n; 16])
}
fn path(p: &Path) -> &str {
    p.to_str().unwrap()
}
fn cid(value: &Value) -> ContentId {
    serde_json::from_value(value.clone()).unwrap()
}
fn call(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_bimv"))
        .args(args)
        .output()
        .unwrap()
}
fn success(args: &[&str]) -> Value {
    let out = call(args);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.stderr.is_empty());
    let parsed: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(parsed["ok"], true);
    parsed["result"].clone()
}
fn failure(args: &[&str], expected: &str) {
    let out = call(args);
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
    let message = String::from_utf8_lossy(&out.stderr);
    assert!(message.contains(expected), "{message}");
}
fn element(marker: u8) -> Vec<u8> {
    let mut bytes = vec![1, 0x83, 0xa2, b'i', b'd', 0xcf];
    bytes.extend(7u64.to_be_bytes());
    bytes.extend([
        0xa7, b'e', b'l', b'e', b'm', b'e', b'n', b't', 0xa4, b'W', b'a', b'l', b'l', 0xa1, b'x',
        marker,
    ]);
    bytes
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
            (RecordKey::Meta("unknown-λ".into()), vec![0, 255, 0xc1]),
            (RecordKey::Element(7), element(marker)),
            (RecordKey::Blob(vec![0, 255]), Vec::new()),
        ]
        .into(),
    }
}
fn import(
    repo: &mut Repository,
    snapshot: &NativeSnapshot,
    branch: &str,
    head: Option<ContentId>,
    transaction: u8,
) -> ContentId {
    import_snapshot(
        repo,
        snapshot,
        &ImportRequest {
            branch: branch.into(),
            transaction: tx(transaction),
            expected_head: head,
            message: "Native rebase subprocess fixture".into(),
        },
        AdapterLimits::default(),
    )
    .unwrap()
    .revision
    .unwrap()
}
struct Fixture {
    repository: PathBuf,
    genesis: ContentId,
    original: ContentId,
    onto: ContentId,
    directory: tempfile::TempDir,
}
impl Fixture {
    fn new() -> Self {
        let parent = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.local/tmp");
        fs::create_dir_all(&parent).unwrap();
        let mut builder = tempfile::Builder::new();
        builder.prefix("native-rebase-cli-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(fs::Permissions::from_mode(0o700));
        }
        let directory = builder.tempdir_in(parent).unwrap();
        let repository = directory.path().join("repository");
        let mut repo = Repository::create(&repository, ProjectId::from_bytes([201; 16])).unwrap();
        let boundary = import(&mut repo, &snapshot(0), "main", None, 1);
        repo.create_branch("upstream", Some(boundary)).unwrap();
        let original = import(&mut repo, &snapshot(1), "main", Some(boundary), 2);
        let onto = import(&mut repo, &snapshot(2), "upstream", Some(boundary), 3);
        repo.upgrade_merge_dag(MaintenanceLimits::default())
            .unwrap();
        repo.upgrade_ref_events(MaintenanceLimits::default())
            .unwrap();
        let project = repo.project();
        let operation = RebaseOperationId::from_bytes([202; 16]);
        let sources = vec![original];
        let plan = RebasePlan {
            project,
            operation,
            adapter_profile: NATIVE_REBASE_ADAPTER_PROFILE,
            native_codec: 2,
            projection: 1,
            replay_mode: RebaseMode::LinearSource,
            source: "main".into(),
            original_tip: original,
            boundary,
            onto: RefOnto::ObservedHead {
                branch: "upstream".into(),
                revision: onto,
            },
            candidate: "candidate".into(),
            archive: "archive".into(),
            workspace: "workspace".into(),
            selected_range_commitment: rebase_data::range_commitment(
                project, operation, boundary, &sources,
            )
            .unwrap(),
            sources,
        };
        let plan_path = directory.path().join("plan.json");
        fs::write(&plan_path, serde_json::to_vec(&plan).unwrap()).unwrap();
        drop(repo);
        let started = success(&[
            "rebase",
            "start",
            path(&repository),
            "--plan-json",
            path(&plan_path),
            "--transaction",
            &tx(10).to_string(),
        ]);
        let genesis = cid(&started["receipt"]["revision"]);
        Self {
            repository,
            genesis,
            original,
            onto,
            directory,
        }
    }
    fn command(&self, operation: &str, checkpoint: ContentId, extra: &[&str]) -> Vec<String> {
        let mut args: Vec<String> = [
            "bimopen",
            "rebase",
            operation,
            path(&self.repository),
            "--genesis",
            &self.genesis.to_string(),
            "--checkpoint",
            &checkpoint.to_string(),
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        args.extend(extra.iter().map(|arg| (*arg).to_owned()));
        args
    }
    fn ok(&self, operation: &str, checkpoint: ContentId, extra: &[&str]) -> Value {
        let args = self.command(operation, checkpoint, extra);
        success(&args.iter().map(String::as_str).collect::<Vec<_>>())
    }
    fn fail(&self, operation: &str, checkpoint: ContentId, extra: &[&str], expected: &str) {
        let args = self.command(operation, checkpoint, extra);
        failure(
            &args.iter().map(String::as_str).collect::<Vec<_>>(),
            expected,
        );
    }
    fn resolutions(&self, name: &str, input: Value) -> PathBuf {
        let p = self.directory.path().join(name);
        fs::write(&p, serde_json::to_vec(&input).unwrap()).unwrap();
        p
    }
    fn inspect(&self) -> Value {
        self.ok("inspect", self.genesis, &[])
    }
    fn decide(&self, checkpoint: ContentId, file: &Path, transaction: u8) -> Value {
        self.ok(
            "decide",
            checkpoint,
            &[
                "--resolutions-json",
                path(file),
                "--transaction",
                &tx(transaction).to_string(),
            ],
        )
    }
    fn apply(&self, checkpoint: ContentId) -> Value {
        self.ok(
            "apply",
            checkpoint,
            &[
                "--model-transaction",
                &tx(30).to_string(),
                "--completion-transaction",
                &tx(31).to_string(),
                "--allow-unvalidated",
            ],
        )
    }
    fn unchanged(&self) -> (Vec<u8>, Vec<u8>) {
        let repo = Repository::open(&self.repository).unwrap();
        let mut backup = Vec::new();
        repo.write_backup(&mut backup, MaintenanceLimits::default())
            .unwrap();
        (
            backup,
            fs::read(self.repository.join(".bimv-storage/witness.json")).unwrap(),
        )
    }
}

#[test]
fn inspect_decide_apply_and_old_retries_preserve_later_candidate_head() {
    let f = Fixture::new();
    let before = f.unchanged();
    let inspected = f.inspect();
    assert_eq!(f.unchanged(), before);
    assert_eq!(inspected["conflict_count"], 1);
    assert_eq!(inspected["context"]["original"], json!(f.original));
    assert_eq!(inspected["context"]["mapped_parent"], json!(f.onto));
    assert_eq!(inspected["semantically_validated"], false);
    assert_eq!(inspected["verified_user_identity"], false);
    assert_eq!(inspected["decision_recorded"], false);
    assert_eq!(inspected["unresolved"], 1);
    let choices = f.resolutions(
        "choices.json",
        json!([{"conflict":inspected["conflicts"][0]["id"],"choice":"theirs"}]),
    );
    let decision = f.decide(f.genesis, &choices, 20);
    let chosen = cid(&decision["checkpoint"]);
    assert_eq!(decision["receipt"]["replayed"], false);
    let retained = f.ok("inspect", chosen, &[]);
    assert_eq!(retained["plan"], inspected["plan"]);
    assert_eq!(retained["decision_recorded"], true);
    assert_eq!(retained["resolution_count"], 1);
    assert_eq!(retained["unresolved"], 0);
    assert_eq!(retained["resolutions"][0]["choice"], "theirs");
    assert_eq!(
        retained["resolutions"][0]["conflict"],
        inspected["conflicts"][0]["id"]
    );
    let bounded = f.ok("inspect", chosen, &["--limit", "0"]);
    assert_eq!(bounded["resolution_count"], 1);
    assert_eq!(bounded["unresolved"], 0);
    assert_eq!(bounded["resolutions"], json!([]));
    assert_eq!(bounded["resolutions_truncated"], true);
    let applied = f.apply(chosen);
    assert_eq!(applied["replay"]["disposition"], "applied");
    assert_eq!(applied["replay"]["semantically_validated"], false);
    let model = cid(&applied["replay"]["model"]["revision"]);
    let checkpoint = cid(&applied["replay"]["checkpoint"]);
    let later = {
        let mut repo = Repository::open(&f.repository).unwrap();
        assert_eq!(
            load_snapshot(&repo, model, AdapterLimits::default()).unwrap(),
            snapshot(1)
        );
        let mut current = snapshot(1);
        current
            .records
            .insert(RecordKey::Meta("later".into()), vec![255, 0]);
        import(&mut repo, &current, "candidate", Some(model), 40)
    };
    let before_retry = f.unchanged();
    let historical = |checkpoint: ContentId| {
        success(&[
            "workflow",
            "status",
            path(&f.repository),
            "--genesis",
            &f.genesis.to_string(),
            "--checkpoint",
            &checkpoint.to_string(),
        ])
    };
    let active = historical(chosen);
    assert_eq!(active["history_profile"], 1);
    assert_eq!(active["kind"], "linear-replay");
    assert_eq!(
        active["workflow_summary"],
        json!({
            "summary_version": 1,
            "format": "bimopen-replay",
            "schema_version": null,
            "adapter_profile": 1,
            "kind": "linear-replay",
            "phase": "active",
            "checkpoint": chosen,
            "workspace_branch": "workspace",
            "model_branch": "candidate"
        })
    );
    assert_eq!(active["step"]["original_revision"], json!(f.original));
    assert_eq!(active["step"]["mapped_parent"], json!(f.onto));
    assert_eq!(active["retained_choices"], 1);
    let ready = historical(checkpoint);
    let recovered = |checkpoint: ContentId| {
        success(&[
            "workflow",
            "status",
            path(&f.repository),
            "--checkpoint",
            &checkpoint.to_string(),
        ])
    };
    assert_eq!(recovered(chosen), active);
    assert_eq!(recovered(checkpoint), ready);
    failure(
        &[
            "workflow",
            "status",
            path(&f.repository),
            "--checkpoint",
            &checkpoint.to_string(),
            "--max-rebase-workspace-revisions",
            "1",
        ],
        "rebase audit workspace revisions",
    );
    assert_eq!(ready["state"]["phase"], "ready");
    assert_eq!(ready["state"]["mapped_tip"], json!(model));
    assert!(ready["retained_choices"].is_null());
    let old_decision = f.decide(f.genesis, &choices, 20);
    assert_eq!(old_decision["checkpoint"], decision["checkpoint"]);
    assert_eq!(old_decision["receipt"]["replayed"], true);
    let retried = f.apply(chosen);
    assert_eq!(retried["replay"]["model"]["revision"], json!(model));
    assert_eq!(retried["replay"]["checkpoint"], json!(checkpoint));
    assert_eq!(retried["replay"]["model"]["replayed"], true);
    assert_eq!(retried["replay"]["completion"]["replayed"], true);
    assert_eq!(f.unchanged(), before_retry);
    let repo = Repository::open(&f.repository).unwrap();
    assert_eq!(repo.head("candidate").unwrap(), Some(later));
    assert_eq!(repo.head("workspace").unwrap(), Some(checkpoint));
    assert_eq!(repo.head("main").unwrap(), Some(f.original));
    assert_eq!(repo.head("archive").unwrap(), Some(f.original));
}

#[test]
fn unvalidated_opt_in_and_invalid_worker_count_fail_without_publication() {
    let f = Fixture::new();
    let inspected = f.inspect();
    let choices = f.resolutions(
        "choices.json",
        json!([{"conflict":inspected["conflicts"][0]["id"],"choice":"theirs"}]),
    );
    let decision = f.decide(f.genesis, &choices, 20);
    let checkpoint = cid(&decision["checkpoint"]);
    let before = f.unchanged();
    f.fail(
        "apply",
        checkpoint,
        &[
            "--model-transaction",
            &tx(30).to_string(),
            "--completion-transaction",
            &tx(31).to_string(),
        ],
        "--allow-unvalidated",
    );
    f.fail(
        "apply",
        checkpoint,
        &[
            "--model-transaction",
            &tx(30).to_string(),
            "--completion-transaction",
            &tx(31).to_string(),
            "--allow-unvalidated",
            "--hash-workers",
            "0",
        ],
        "hash-workers",
    );
    assert_eq!(f.unchanged(), before);
    assert_eq!(f.apply(checkpoint)["replay"]["disposition"], "applied");
}

#[test]
fn choice_json_unknown_fields_trailing_data_and_count_are_checked_before_open() {
    let parent = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.local/tmp");
    fs::create_dir_all(&parent).unwrap();
    let directory = tempfile::Builder::new()
        .prefix("native-choice-input-")
        .tempdir_in(parent)
        .unwrap();
    let missing = directory.path().join("not-a-repository");
    let input = directory.path().join("choices.json");
    let id = ContentId::from_bytes([9; 32]).to_string();
    let invoke = |cap: &str, expected: &str| {
        failure(
            &[
                "bimopen",
                "rebase",
                "decide",
                path(&missing),
                "--genesis",
                &id,
                "--checkpoint",
                &id,
                "--resolutions-json",
                path(&input),
                "--transaction",
                &tx(20).to_string(),
                "--max-decision-choices",
                cap,
            ],
            expected,
        )
    };
    fs::write(
        &input,
        format!(r#"[{{"conflict":"{id}","choice":"theirs","unknown":true}}]"#),
    )
    .unwrap();
    invoke("1", "invalid native resolution JSON");
    fs::write(&input, "[] []").unwrap();
    invoke("1", "invalid native resolution JSON");
    fs::write(
        &input,
        format!(r#"[{{"conflict":"{id}","choice":"theirs"}}]"#),
    )
    .unwrap();
    invoke("0", "invalid native resolution JSON");
    assert!(!missing.exists());
}

#[test]
fn exact_choice_count_cap_failure_does_not_consume_transaction() {
    let f = Fixture::new();
    let inspected = f.inspect();
    let choices = f.resolutions(
        "choices.json",
        json!([{"conflict":inspected["conflicts"][0]["id"],"choice":"theirs"}]),
    );
    let before = f.unchanged();
    f.fail(
        "decide",
        f.genesis,
        &[
            "--resolutions-json",
            path(&choices),
            "--transaction",
            &tx(20).to_string(),
            "--max-decision-choices",
            "0",
        ],
        "invalid native resolution JSON",
    );
    assert_eq!(f.unchanged(), before);
    let decision = f.ok(
        "decide",
        f.genesis,
        &[
            "--resolutions-json",
            path(&choices),
            "--transaction",
            &tx(20).to_string(),
            "--max-decision-choices",
            "1",
        ],
    );
    assert_eq!(decision["receipt"]["replayed"], false);
    assert_eq!(
        f.apply(cid(&decision["checkpoint"]))["replay"]["disposition"],
        "applied"
    );
}

#[test]
fn partial_choice_requires_replacement_and_ours_records_only_a_skip() {
    let f = Fixture::new();
    let inspected = f.inspect();
    let empty = f.resolutions("partial.json", json!([]));
    let partial = f.decide(f.genesis, &empty, 20);
    let partial_head = cid(&partial["checkpoint"]);
    let unresolved = f.ok("inspect", partial_head, &[]);
    assert_eq!(unresolved["decision_recorded"], true);
    assert_eq!(unresolved["resolution_count"], 0);
    assert_eq!(unresolved["unresolved"], 1);
    let before = f.unchanged();
    f.fail(
        "apply",
        partial_head,
        &[
            "--model-transaction",
            &tx(30).to_string(),
            "--completion-transaction",
            &tx(31).to_string(),
            "--allow-unvalidated",
        ],
        "unresolved",
    );
    assert_eq!(f.unchanged(), before);
    let ours = f.resolutions(
        "ours.json",
        json!([{"conflict":inspected["conflicts"][0]["id"],"choice":"ours"}]),
    );
    let complete = f.decide(partial_head, &ours, 21);
    let replay = f.apply(cid(&complete["checkpoint"]));
    assert_eq!(replay["replay"]["disposition"], "skipped");
    assert!(replay["replay"]["model"].is_null());
    let repo = Repository::open(&f.repository).unwrap();
    assert_eq!(repo.head("candidate").unwrap(), Some(f.onto));
    let ready = repo
        .prepare_rebase_workspace(
            f.genesis,
            cid(&replay["replay"]["checkpoint"]),
            MaintenanceLimits::default(),
        )
        .unwrap();
    assert_eq!(ready.state().phase, RebasePhase::Ready);
    repo.verify(MaintenanceLimits::default()).unwrap();
}
