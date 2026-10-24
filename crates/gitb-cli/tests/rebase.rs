// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Subprocess qualification of opaque local rebase, not native semantic replay.
use gitb_core::{
    Change, CommitRequest, ContentId, ElementId, MaintenanceLimits, ProjectId, RebaseOperationId,
    Repository, TransactionId,
    rebase_data::{
        self, MAX_DECISION_BYTES, OriginalDeltaEntry, RebaseDecision, RebaseMode, RebasePhase,
        RebasePlan, RebaseState, RebaseStepContext,
    },
    ref_event::{MAX_REF_UPDATE_REQUEST_BYTES, RefGuard, RefOnto, RefState, RefUpdateRequest},
};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

fn tx(mark: u8) -> TransactionId {
    TransactionId::from_bytes([mark; 16])
}
fn key(mark: u8) -> ElementId {
    ElementId::from_bytes([mark; 16])
}
fn p(path: &Path) -> &str {
    path.to_str().unwrap()
}
fn cid(value: &Value) -> ContentId {
    serde_json::from_value(value.clone()).unwrap()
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
    assert!(output.stderr.is_empty());
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["ok"], true);
    value["result"].clone()
}
fn failure(args: &[&str]) -> Value {
    let output = call(args);
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let value: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(value["ok"], false);
    value
}
fn generic(value: &Value) {
    assert_eq!(value["generic_record_history"], true);
    assert_eq!(value["native_semantic_validity"], false);
    assert_eq!(value["verified_user_identity"], false);
    assert_eq!(value["shared_admission"], false);
}
fn json_file<T: serde::Serialize>(path: &Path, value: &T) {
    fs::write(path, serde_json::to_vec(value).unwrap()).unwrap();
}
fn temporary() -> tempfile::TempDir {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.local/tmp");
    fs::create_dir_all(&root).unwrap();
    tempfile::Builder::new()
        .prefix("rebase-cli-")
        .tempdir_in(root)
        .unwrap()
}
struct Fixture {
    repo: PathBuf,
    plan_file: PathBuf,
    plan: RebasePlan,
    onto: ContentId,
    directory: tempfile::TempDir,
}
struct Ready {
    genesis: ContentId,
    first_choice: ContentId,
    first_completion: ContentId,
    second_choice: ContentId,
    ready: ContentId,
    mapped: ContentId,
    first_decision: PathBuf,
    second_decision: PathBuf,
    model: PathBuf,
}
impl Fixture {
    fn new(enabled: bool) -> Self {
        let directory = temporary();
        let repo = directory.path().join("repository");
        let repository = Repository::create(&repo, ProjectId::from_bytes([221; 16])).unwrap();
        let boundary = repository
            .commit(&CommitRequest {
                branch: "main".into(),
                transaction: tx(1),
                expected_head: None,
                changes: vec![
                    Change {
                        element: key(7),
                        expected: None,
                        value: Some(b"base".to_vec()),
                    },
                    Change {
                        element: key(8),
                        expected: None,
                        value: Some(b"base second".to_vec()),
                    },
                ],
                message: "Boundary".into(),
            })
            .unwrap()
            .revision;
        let first = repository
            .commit(&CommitRequest {
                branch: "main".into(),
                transaction: tx(2),
                expected_head: Some(boundary),
                changes: vec![Change {
                    element: key(7),
                    expected: Some(Repository::blob_id(b"base")),
                    value: Some(b"original".to_vec()),
                }],
                message: "Selected first".into(),
            })
            .unwrap()
            .revision;
        let second = repository
            .commit(&CommitRequest {
                branch: "main".into(),
                transaction: tx(3),
                expected_head: Some(first),
                changes: vec![Change {
                    element: key(8),
                    expected: Some(Repository::blob_id(b"base second")),
                    value: Some(b"selected second".to_vec()),
                }],
                message: "Selected second".into(),
            })
            .unwrap()
            .revision;
        repository
            .create_branch("upstream", Some(boundary))
            .unwrap();
        let onto = repository
            .commit(&CommitRequest {
                branch: "upstream".into(),
                transaction: tx(4),
                expected_head: Some(boundary),
                changes: vec![
                    Change {
                        element: key(7),
                        expected: Some(Repository::blob_id(b"base")),
                        value: Some(b"upstream".to_vec()),
                    },
                    Change {
                        element: key(8),
                        expected: Some(Repository::blob_id(b"base second")),
                        value: Some(b"selected second".to_vec()),
                    },
                ],
                message: "Independent onto".into(),
            })
            .unwrap()
            .revision;
        if enabled {
            repository
                .upgrade_merge_dag(MaintenanceLimits::default())
                .unwrap();
            repository
                .upgrade_ref_events(MaintenanceLimits::default())
                .unwrap();
        }
        let project = repository.project();
        let operation = RebaseOperationId::from_bytes([222; 16]);
        let sources = vec![first, second];
        let plan = RebasePlan {
            project,
            operation,
            adapter_profile: 1,
            native_codec: 2,
            projection: 1,
            replay_mode: RebaseMode::LinearSource,
            source: "main".into(),
            original_tip: second,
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
        drop(repository);
        let plan_file = directory.path().join("plan.json");
        json_file(&plan_file, &plan);
        Self {
            repo,
            plan_file,
            plan,
            onto,
            directory,
        }
    }
    fn snapshot(&self) -> (Vec<u8>, Vec<u8>) {
        let repository = Repository::open(&self.repo).unwrap();
        let mut bytes = Vec::new();
        repository
            .write_backup(&mut bytes, MaintenanceLimits::default())
            .unwrap();
        (
            bytes,
            fs::read(self.repo.join(".gitb-storage/witness.json")).unwrap(),
        )
    }
    fn start(&self) -> ContentId {
        let value = success(&[
            "rebase",
            "start",
            p(&self.repo),
            "--plan-json",
            p(&self.plan_file),
            "--transaction",
            &tx(10).to_string(),
        ]);
        generic(&value);
        cid(&value["receipt"]["revision"])
    }
    fn status(
        &self,
        genesis: ContentId,
        checkpoint: ContentId,
        adapter: Option<ContentId>,
    ) -> Value {
        let g = genesis.to_string();
        let w = checkpoint.to_string();
        let mut args = vec![
            "rebase",
            "status",
            p(&self.repo),
            "--genesis",
            &g,
            "--checkpoint",
            &w,
        ];
        let adapter = adapter.map(|id| id.to_string());
        if let Some(adapter) = &adapter {
            args.extend(["--adapter-context", adapter]);
        }
        let value = success(&args);
        generic(&value);
        value
    }
    fn decide(
        &self,
        genesis: ContentId,
        checkpoint: ContentId,
        index: usize,
        mapped: ContentId,
    ) -> (ContentId, PathBuf) {
        let adapter = ContentId::hash(b"explicit opaque CLI decision");
        let status = self.status(genesis, checkpoint, Some(adapter));
        let context: RebaseStepContext =
            serde_json::from_value(status["step_context"].clone()).unwrap();
        let original_parent = if index == 0 {
            self.plan.boundary
        } else {
            self.plan.sources[index - 1]
        };
        let (element, old, new) = if index == 0 {
            (key(7), b"base".as_slice(), b"original".as_slice())
        } else {
            (
                key(8),
                b"base second".as_slice(),
                b"selected second".as_slice(),
            )
        };
        let expected_delta = rebase_data::original_delta_commitment(
            self.plan.project,
            original_parent,
            self.plan.sources[index],
            &[OriginalDeltaEntry {
                element,
                old: Some(Repository::blob_id(old)),
                new: Some(Repository::blob_id(new)),
            }],
            1,
        )
        .unwrap();
        assert_eq!(context.project, self.plan.project);
        assert_eq!(context.operation, self.plan.operation);
        assert_eq!(context.plan, self.plan.id().unwrap());
        assert_eq!(context.index, index as u32);
        assert_eq!(context.original, self.plan.sources[index]);
        assert_eq!(context.original_parent, original_parent);
        assert_eq!(context.mapped_parent, mapped);
        assert_eq!(context.workspace_predecessor, checkpoint);
        assert_eq!(context.old_delta_commitment, expected_delta);
        assert_eq!(context.adapter_context_commitment, adapter);
        let decision = RebaseDecision {
            context,
            decision_profile: 1,
            payload: vec![0, 128, 255, index as u8],
        };
        let file = self.directory.path().join(format!("decision-{index}.gbrd"));
        fs::write(&file, decision.canonical_bytes().unwrap()).unwrap();
        let result = success(&[
            "rebase",
            "decision",
            p(&self.repo),
            "--genesis",
            &genesis.to_string(),
            "--checkpoint",
            &checkpoint.to_string(),
            "--decision",
            p(&file),
            "--transaction",
            &tx(11 + index as u8).to_string(),
        ]);
        generic(&result);
        (cid(&result["receipt"]["revision"]), file)
    }
    fn ready(&self) -> Ready {
        let genesis = self.start();
        let (first_choice, first_decision) = self.decide(genesis, genesis, 0, self.onto);
        let model = self.directory.path().join("model.json");
        json_file(
            &model,
            &CommitRequest {
                branch: "candidate".into(),
                transaction: tx(30),
                expected_head: Some(self.onto),
                changes: vec![Change {
                    element: key(7),
                    expected: Some(Repository::blob_id(b"upstream")),
                    value: Some(b"resolved".to_vec()),
                }],
                message: "Explicit resolved opaque delta".into(),
            },
        );
        let result = success(&[
            "rebase",
            "apply",
            p(&self.repo),
            "--genesis",
            &genesis.to_string(),
            "--checkpoint",
            &first_choice.to_string(),
            "--request-json",
            p(&model),
            "--completion-transaction",
            &tx(31).to_string(),
        ]);
        generic(&result);
        let mapped = cid(&result["model"]["revision"]);
        let first_completion = cid(&result["completion"]["revision"]);
        let (second_choice, second_decision) = self.decide(genesis, first_completion, 1, mapped);
        let result = success(&[
            "rebase",
            "skip",
            p(&self.repo),
            "--genesis",
            &genesis.to_string(),
            "--checkpoint",
            &second_choice.to_string(),
            "--completion-transaction",
            &tx(32).to_string(),
        ]);
        generic(&result);
        let ready = cid(&result["receipt"]["revision"]);
        let status = self.status(genesis, ready, None);
        let state: RebaseState = serde_json::from_value(status["state"].clone()).unwrap();
        assert_eq!(state.phase, RebasePhase::Ready);
        assert_eq!(state.next_index, 2);
        assert_eq!(state.mapped_tip, mapped);
        assert!(status["step_context"].is_null());
        Ready {
            genesis,
            first_choice,
            first_completion,
            second_choice,
            ready,
            mapped,
            first_decision,
            second_decision,
            model,
        }
    }
    fn publication(&self, ready: &Ready) -> PathBuf {
        let mut guards = vec![
            RefGuard {
                branch: "archive".into(),
                state: RefState::Present(self.plan.original_tip),
            },
            RefGuard {
                branch: "candidate".into(),
                state: RefState::Present(ready.mapped),
            },
            RefGuard {
                branch: "workspace".into(),
                state: RefState::Present(ready.ready),
            },
            RefGuard {
                branch: "upstream".into(),
                state: RefState::Present(self.onto),
            },
        ];
        guards.sort_unstable_by(|a, b| a.branch.cmp(&b.branch));
        let request = RefUpdateRequest {
            project: self.plan.project,
            transaction: tx(40),
            operation: self.plan.operation,
            source: "main".into(),
            expected_source: RefState::Present(self.plan.original_tip),
            replacement_source: RefState::Present(ready.mapped),
            plan_checkpoint: ready.genesis,
            mapping_checkpoint: ready.ready,
            ownership_checkpoint: ready.genesis,
            selected_range_commitment: self.plan.selected_range_commitment,
            archive: "archive".into(),
            archive_head: self.plan.original_tip,
            onto: self.plan.onto.clone(),
            candidate: "candidate".into(),
            workspace: "workspace".into(),
            completion_transaction: tx(41),
            completion_message: "Publish exact CLI opaque replay".into(),
            read_guards: guards,
        };
        let file = self.directory.path().join("publication.gbru");
        fs::write(&file, request.canonical_bytes().unwrap()).unwrap();
        file
    }
    fn advance(&self, branch: &str, transaction: u8) -> ContentId {
        let repository = Repository::open(&self.repo).unwrap();
        repository
            .commit(&CommitRequest {
                branch: branch.into(),
                transaction: tx(transaction),
                expected_head: repository.head(branch).unwrap(),
                changes: vec![Change {
                    element: key(100 + transaction),
                    expected: None,
                    value: Some(b"later independent local work".to_vec()),
                }],
                message: "Later local head".into(),
            })
            .unwrap()
            .revision
    }
}

#[test]
fn subprocess_applied_skip_publish_and_all_exact_retries_preserve_later_heads() {
    let f = Fixture::new(true);
    let r = f.ready();
    let publication = f.publication(&r);
    let output = success(&[
        "rebase",
        "publish",
        p(&f.repo),
        "--genesis",
        &r.genesis.to_string(),
        "--checkpoint",
        &r.ready.to_string(),
        "--request",
        p(&publication),
    ]);
    generic(&output);
    let published = cid(&output["receipt"]["completion"]["revision"]);
    assert_eq!(output["receipt"]["replayed"], false);
    {
        let repo = Repository::open(&f.repo).unwrap();
        assert_eq!(repo.head("main").unwrap(), Some(r.mapped));
        assert_eq!(repo.head("workspace").unwrap(), Some(published));
        assert_eq!(repo.head("archive").unwrap(), Some(f.plan.original_tip));
        assert_eq!(repo.head("upstream").unwrap(), Some(f.onto));
        assert_eq!(
            repo.value_bounded(r.mapped, key(7), 64).unwrap(),
            Some(b"resolved".to_vec())
        );
        assert_eq!(
            repo.value_bounded(r.mapped, key(8), 64).unwrap(),
            Some(b"selected second".to_vec())
        );
        assert_eq!(
            repo.value_bounded(f.plan.original_tip, key(7), 64).unwrap(),
            Some(b"original".to_vec())
        );
    }
    let source = f.advance("main", 50);
    let candidate = f.advance("candidate", 51);
    let workspace = f.advance("workspace", 52);
    let before = f.snapshot();
    let start = success(&[
        "rebase",
        "start",
        p(&f.repo),
        "--plan-json",
        p(&f.plan_file),
        "--transaction",
        &tx(10).to_string(),
    ]);
    assert_eq!(start["receipt"]["replayed"], true);
    assert_eq!(cid(&start["receipt"]["revision"]), r.genesis);
    for (checkpoint, file, transaction, expected) in [
        (r.genesis, &r.first_decision, 11, r.first_choice),
        (r.first_completion, &r.second_decision, 12, r.second_choice),
    ] {
        let value = success(&[
            "rebase",
            "decision",
            p(&f.repo),
            "--genesis",
            &r.genesis.to_string(),
            "--checkpoint",
            &checkpoint.to_string(),
            "--decision",
            p(file),
            "--transaction",
            &tx(transaction).to_string(),
        ]);
        assert_eq!(value["receipt"]["replayed"], true);
        assert_eq!(cid(&value["receipt"]["revision"]), expected);
    }
    let applied = success(&[
        "rebase",
        "apply",
        p(&f.repo),
        "--genesis",
        &r.genesis.to_string(),
        "--checkpoint",
        &r.first_choice.to_string(),
        "--request-json",
        p(&r.model),
        "--completion-transaction",
        &tx(31).to_string(),
    ]);
    assert_eq!(applied["model"]["replayed"], true);
    assert_eq!(cid(&applied["model"]["revision"]), r.mapped);
    assert_eq!(cid(&applied["completion"]["revision"]), r.first_completion);
    let skipped = success(&[
        "rebase",
        "skip",
        p(&f.repo),
        "--genesis",
        &r.genesis.to_string(),
        "--checkpoint",
        &r.second_choice.to_string(),
        "--completion-transaction",
        &tx(32).to_string(),
    ]);
    assert_eq!(skipped["receipt"]["replayed"], true);
    assert_eq!(cid(&skipped["receipt"]["revision"]), r.ready);
    let retry = success(&[
        "rebase",
        "publish",
        p(&f.repo),
        "--genesis",
        &r.genesis.to_string(),
        "--checkpoint",
        &r.ready.to_string(),
        "--request",
        p(&publication),
    ]);
    assert_eq!(retry["receipt"]["replayed"], true);
    assert_eq!(cid(&retry["receipt"]["completion"]["revision"]), published);
    assert_eq!(f.snapshot(), before);
    let repo = Repository::open(&f.repo).unwrap();
    assert_eq!(repo.head("main").unwrap(), Some(source));
    assert_eq!(repo.head("candidate").unwrap(), Some(candidate));
    assert_eq!(repo.head("workspace").unwrap(), Some(workspace));
    assert_eq!(
        repo.verify(MaintenanceLimits::default())
            .unwrap()
            .ref_events,
        1
    );
}

#[test]
fn active_and_ready_cancel_preserve_advanced_other_refs_and_retry_without_rewind() {
    for ready_phase in [false, true] {
        let f = Fixture::new(true);
        let (genesis, checkpoint) = if ready_phase {
            let r = f.ready();
            (r.genesis, r.ready)
        } else {
            let g = f.start();
            (g, g)
        };
        let mut heads = Vec::new();
        for (index, branch) in ["main", "candidate", "archive", "upstream"]
            .into_iter()
            .enumerate()
        {
            heads.push((branch, f.advance(branch, 60 + index as u8)));
        }
        let output = success(&[
            "rebase",
            "cancel",
            p(&f.repo),
            "--genesis",
            &genesis.to_string(),
            "--checkpoint",
            &checkpoint.to_string(),
            "--transaction",
            &tx(70).to_string(),
        ]);
        generic(&output);
        let cancelled = cid(&output["receipt"]["revision"]);
        let status = f.status(genesis, cancelled, None);
        let state: RebaseState = serde_json::from_value(status["state"].clone()).unwrap();
        assert!(matches!(state.phase, RebasePhase::Cancelled { .. }));
        assert!(status["step_context"].is_null());
        {
            let repo = Repository::open(&f.repo).unwrap();
            for (branch, head) in &heads {
                assert_eq!(repo.head(branch).unwrap(), Some(*head));
            }
            assert_eq!(
                repo.verify(MaintenanceLimits::default())
                    .unwrap()
                    .ref_events,
                0
            );
        }
        let workspace = f.advance("workspace", 71);
        let before = f.snapshot();
        let retry = success(&[
            "rebase",
            "cancel",
            p(&f.repo),
            "--genesis",
            &genesis.to_string(),
            "--checkpoint",
            &checkpoint.to_string(),
            "--transaction",
            &tx(70).to_string(),
        ]);
        assert_eq!(retry["receipt"]["replayed"], true);
        assert_eq!(cid(&retry["receipt"]["revision"]), cancelled);
        assert_eq!(f.snapshot(), before);
        assert_eq!(
            Repository::open(&f.repo)
                .unwrap()
                .head("workspace")
                .unwrap(),
            Some(workspace)
        );
        let failed = failure(&[
            "rebase",
            "skip",
            p(&f.repo),
            "--genesis",
            &genesis.to_string(),
            "--checkpoint",
            &cancelled.to_string(),
            "--completion-transaction",
            &tx(72).to_string(),
        ]);
        assert_eq!(failed["ok"], false);
        assert_eq!(f.snapshot(), before);
    }
}

#[test]
fn capability_prerequisite_and_explicit_quotas_refuse_without_partial_start_or_choice() {
    let plain = Fixture::new(false);
    let before = plain.snapshot();
    failure(&[
        "rebase",
        "start",
        p(&plain.repo),
        "--plan-json",
        p(&plain.plan_file),
        "--transaction",
        &tx(10).to_string(),
    ]);
    assert_eq!(plain.snapshot(), before);
    let f = Fixture::new(true);
    let before = f.snapshot();
    for (flag, value) in [
        ("--max-rebase-seconds", "0"),
        ("--max-rebase-scratch-bytes", "0"),
        ("--max-objects", "0"),
    ] {
        failure(&[
            "rebase",
            "start",
            p(&f.repo),
            "--plan-json",
            p(&f.plan_file),
            "--transaction",
            &tx(10).to_string(),
            flag,
            value,
        ]);
        assert_eq!(f.snapshot(), before);
    }
    let genesis = f.start();
    let adapter = ContentId::hash(b"bounded decision");
    let status = f.status(genesis, genesis, Some(adapter));
    let decision = RebaseDecision {
        context: serde_json::from_value(status["step_context"].clone()).unwrap(),
        decision_profile: 1,
        payload: vec![1, 2, 3],
    };
    let file = f.directory.path().join("limited.gbrd");
    fs::write(&file, decision.canonical_bytes().unwrap()).unwrap();
    let before = f.snapshot();
    failure(&[
        "rebase",
        "decision",
        p(&f.repo),
        "--genesis",
        &genesis.to_string(),
        "--checkpoint",
        &genesis.to_string(),
        "--decision",
        p(&file),
        "--transaction",
        &tx(80).to_string(),
        "--max-rebase-decision-bytes",
        "0",
    ]);
    assert_eq!(f.snapshot(), before);
    let accepted = success(&[
        "rebase",
        "decision",
        p(&f.repo),
        "--genesis",
        &genesis.to_string(),
        "--checkpoint",
        &genesis.to_string(),
        "--decision",
        p(&file),
        "--transaction",
        &tx(80).to_string(),
        "--max-rebase-decision-bytes",
        "4096",
        "--max-rebase-seconds",
        "3600",
        "--max-seconds",
        "3600",
    ]);
    assert_eq!(accepted["receipt"]["replayed"], false);
}

#[test]
fn stale_candidate_and_unsupported_semantic_mode_never_publish_a_partial_mapping() {
    let f = Fixture::new(true);
    let genesis = f.start();
    let (choice, _) = f.decide(genesis, genesis, 0, f.onto);
    let model = f.directory.path().join("stale-model.json");
    json_file(
        &model,
        &CommitRequest {
            branch: "candidate".into(),
            transaction: tx(81),
            expected_head: Some(f.onto),
            changes: vec![Change {
                element: key(7),
                expected: Some(Repository::blob_id(b"upstream")),
                value: Some(b"resolved".to_vec()),
            }],
            message: "Stale opaque candidate".into(),
        },
    );
    f.advance("candidate", 82);
    let before = f.snapshot();
    failure(&[
        "rebase",
        "apply",
        p(&f.repo),
        "--genesis",
        &genesis.to_string(),
        "--checkpoint",
        &choice.to_string(),
        "--request-json",
        p(&model),
        "--completion-transaction",
        &tx(83).to_string(),
    ]);
    assert_eq!(f.snapshot(), before);
    let output = call(&[
        "rebase",
        "apply",
        p(&f.repo),
        "--genesis",
        &genesis.to_string(),
        "--checkpoint",
        &choice.to_string(),
        "--request-json",
        p(&model),
        "--completion-transaction",
        &tx(83).to_string(),
        "--semantic-replay",
    ]);
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert_eq!(f.snapshot(), before);
    let mut unsupported = serde_json::to_value(&f.plan).unwrap();
    unsupported["replay_mode"] = json!("preserve_merges");
    let file = f.directory.path().join("unsupported-plan.json");
    json_file(&file, &unsupported);
    failure(&[
        "rebase",
        "start",
        p(&f.repo),
        "--plan-json",
        p(&file),
        "--transaction",
        &tx(84).to_string(),
    ]);
    assert_eq!(f.snapshot(), before);
}

#[test]
fn bounded_input_families_refuse_malformed_unknown_trailing_and_oversized_files_before_repo_open() {
    let f = Fixture::new(true);
    let r = f.ready();
    let publication = f.publication(&r);
    let missing = f.directory.path().join("missing-repository");
    let before = f.snapshot();
    let inputs = [
        ("start", &f.plan_file, "--plan-json", 1u64 << 20),
        (
            "decision",
            &r.first_decision,
            "--decision",
            MAX_DECISION_BYTES as u64,
        ),
        ("apply", &r.model, "--request-json", 96u64 << 20),
        (
            "publish",
            &publication,
            "--request",
            MAX_REF_UPDATE_REQUEST_BYTES as u64,
        ),
    ];
    for (kind, valid, flag, maximum) in inputs {
        let raw = fs::read(valid).unwrap();
        let mut trailing = raw.clone();
        trailing.extend_from_slice(b" {}");
        let mut variants = vec![
            ("malformed", b"invalid rebase input".to_vec()),
            ("trailing", trailing),
        ];
        if kind == "start" || kind == "apply" {
            let mut value: Value = serde_json::from_slice(&raw).unwrap();
            value["unknown_field"] = json!(true);
            variants.push(("unknown", serde_json::to_vec(&value).unwrap()));
        }
        for (label, bytes) in variants {
            let file = f.directory.path().join(format!("{kind}-{label}.input"));
            fs::write(&file, bytes).unwrap();
            check_invalid_before_open(&f, &r, kind, flag, &file, &missing);
        }
        let oversized = f.directory.path().join(format!("{kind}-oversized.input"));
        fs::File::create(&oversized)
            .unwrap()
            .set_len(maximum + 1)
            .unwrap();
        check_invalid_before_open(&f, &r, kind, flag, &oversized, &missing);
        let directory = f.directory.path().join(format!("{kind}-directory.input"));
        fs::create_dir(&directory).unwrap();
        check_invalid_before_open(&f, &r, kind, flag, &directory, &missing);
        #[cfg(unix)]
        {
            let link = f.directory.path().join(format!("{kind}-link.input"));
            std::os::unix::fs::symlink(valid, &link).unwrap();
            check_invalid_before_open(&f, &r, kind, flag, &link, &missing);
        }
    }
    assert_eq!(f.snapshot(), before);
    assert!(!missing.exists());
}
fn check_invalid_before_open(
    f: &Fixture,
    r: &Ready,
    kind: &str,
    flag: &str,
    file: &Path,
    missing: &Path,
) {
    let genesis = r.genesis.to_string();
    let checkpoint = r.first_choice.to_string();
    let transaction = tx(90).to_string();
    let mut errors = Vec::new();
    for repository in [f.repo.as_path(), missing] {
        let mut args = vec![
            "rebase".to_owned(),
            kind.to_owned(),
            p(repository).to_owned(),
            flag.to_owned(),
            p(file).to_owned(),
        ];
        if kind != "start" {
            args.extend([
                "--genesis".to_owned(),
                genesis.clone(),
                "--checkpoint".to_owned(),
                checkpoint.clone(),
            ]);
        }
        match kind {
            "start" | "decision" => args.extend(["--transaction".to_owned(), transaction.clone()]),
            "apply" => args.extend(["--completion-transaction".to_owned(), transaction.clone()]),
            _ => {}
        }
        let refs: Vec<_> = args.iter().map(String::as_str).collect();
        errors.push(failure(&refs));
    }
    assert_eq!(
        errors[0]["error"], errors[1]["error"],
        "input must refuse before repository lookup for {kind}"
    );
    assert!(!missing.exists());
}
