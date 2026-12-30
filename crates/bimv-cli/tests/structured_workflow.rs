// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Run the same canonical local workflow across independent CLI invocations.

use bimv_core::{
    ContentId, MaintenanceLimits, MergeCommitRequest, MergeParentLimits, ProjectId, Repository,
    TransactionId, WorkflowOperationId,
    adapter::{
        AdapterDeclaration, AdapterDescriptor, Clock, IdentityKind, NeverCancelled,
        OperationContext, OperationLimits, ReconstructionKind, RecordAddress, RecordAddressRef,
        RecordBatch, RecordChange, RecordRef, RecordSink, RecordSource, ReferenceCoverage, codec,
        native::{ImportModel, RecordEditSession, import_new_model},
        session::SessionPendingLimits,
    },
    workflow::{
        self, Context, Endpoints, Inputs, Onto, Record, ReplayInputs, Roles, SourceRevisions,
    },
};
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
    time::Duration,
};

struct TestClock;
impl Clock for TestClock {
    fn now(&self) -> Duration {
        Duration::ZERO
    }
}
fn cx() -> OperationContext<'static> {
    OperationContext::new(OperationLimits::default(), &TestClock, &NeverCancelled).unwrap()
}
fn tx(mark: u8) -> TransactionId {
    TransactionId::from_bytes([mark; 16])
}

fn address(key: &[u8]) -> RecordAddressRef<'_> {
    RecordAddressRef {
        namespace: b"elements",
        key,
    }
}

struct Initial;
impl RecordSource for Initial {
    fn visit(
        &self,
        sink: &mut dyn RecordSink,
        cx: &mut OperationContext<'_>,
    ) -> bimv_core::Result<()> {
        sink.record(
            RecordRef {
                address: address(b"base"),
                value: b"unchanged",
            },
            cx,
        )
    }

    fn read(
        &self,
        requested: RecordAddressRef<'_>,
        sink: &mut dyn RecordSink,
        cx: &mut OperationContext<'_>,
    ) -> bimv_core::Result<bool> {
        if requested != address(b"base") {
            return Ok(false);
        }
        self.visit(sink, cx)?;
        Ok(true)
    }
}

fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_bimv"))
        .args(args)
        .output()
        .unwrap()
}
fn success(args: &[&str]) -> Value {
    let output = run(args);
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["ok"], true);
    value["result"].clone()
}
fn refusal(args: &[&str], message: &str) {
    let output = run(args);
    assert!(!output.status.success(), "{args:?}");
    assert!(output.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains(message),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}
fn p(path: &Path) -> &str {
    path.to_str().unwrap()
}

struct Fixture {
    dir: tempfile::TempDir,
    path: PathBuf,
    project: ProjectId,
    base: ContentId,
    declaration: ContentId,
}

impl Fixture {
    fn new(reference_events: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("project");
        let project = ProjectId::from_bytes([1; 16]);
        let repo = Repository::create(&path, project).unwrap();
        repo.upgrade_merge_dag(MaintenanceLimits::default())
            .unwrap();
        if reference_events {
            repo.upgrade_ref_events(MaintenanceLimits::default())
                .unwrap();
        }
        let declaration = AdapterDeclaration {
            project,
            lineage: b"cli-workflow-lineage".to_vec(),
            descriptor: AdapterDescriptor {
                adapter_id: "it.bimopen.versions.test.structured-cli".into(),
                implementation_version: "1".into(),
                contract_version: 1,
                projection_version: 1,
                payload_read_version: 1,
                payload_write_version: 1,
                identity: IdentityKind::PermanentBirth,
                identity_scheme: "test-permanent-key".into(),
                identity_version: 1,
                reconstruction: ReconstructionKind::ExactRecords,
                references: ReferenceCoverage::NotInspected,
                reference_schema: None,
                descriptions: false,
                incremental: false,
                candidate_validation: false,
                incremental_validation: false,
                field_merge_proposals: false,
            },
        };
        let base = import_new_model(
            &repo,
            &ImportModel {
                branch: "main",
                transaction: tx(1),
                declaration: &declaration,
                message: "Initial structured model",
            },
            &Initial,
            &mut cx(),
        )
        .unwrap()
        .revision;
        repo.create_branch("topic", Some(base)).unwrap();
        let declaration =
            ContentId::hash(&codec::encode_declaration(&declaration, &mut cx()).unwrap());
        Self {
            dir,
            path,
            project,
            base,
            declaration,
        }
    }

    fn edit(&self, branch: &str, mark: u8, values: &[(&[u8], &[u8])]) -> ContentId {
        let repo = Repository::open(&self.path).unwrap();
        let head = repo.head(branch).unwrap().unwrap();
        let mut session = RecordEditSession::open(
            &repo,
            branch.into(),
            head,
            SessionPendingLimits::default(),
            &mut cx(),
        )
        .unwrap();
        let changes = values
            .iter()
            .map(|(key, value)| {
                let id = codec::record_id(address(key), &mut cx()).unwrap();
                let expected_blob = repo
                    .value_bounded(head, id, 1024)
                    .unwrap()
                    .as_deref()
                    .map(Repository::blob_id);
                RecordChange {
                    address: RecordAddress {
                        namespace: b"elements".to_vec(),
                        key: key.to_vec(),
                    },
                    expected_blob,
                    value: Some(value.to_vec()),
                }
            })
            .collect();
        let prepared = session
            .prepare(
                &RecordBatch {
                    project: self.project,
                    branch: branch.into(),
                    base: head,
                    declaration: self.declaration,
                    transaction: tx(mark),
                    changes,
                    message: "Edit structured test model".into(),
                },
                &mut cx(),
            )
            .unwrap();
        session.commit(&prepared).unwrap().receipt.revision
    }

    fn plan(&self, inputs: Inputs<'_>, roles: Roles<'_>) -> (PathBuf, PathBuf) {
        let input = workflow::encode(Record::Inputs(inputs), &mut cx()).unwrap();
        let context = workflow::encode(
            Record::Context(Context {
                project: self.project,
                operation: WorkflowOperationId::from_bytes([11; 16]),
                declaration: self.declaration,
                inputs: ContentId::hash(&input),
                roles,
            }),
            &mut cx(),
        )
        .unwrap();
        let context_file = self.dir.path().join("context.gbwf");
        let input_file = self.dir.path().join("inputs.gbwf");
        fs::write(&context_file, context).unwrap();
        fs::write(&input_file, input).unwrap();
        (context_file, input_file)
    }

    fn integration_plan(&self, ours: ContentId, theirs: ContentId) -> (PathBuf, PathBuf) {
        self.plan(
            Inputs::Integration(Endpoints {
                base: self.base,
                ours,
                theirs,
            }),
            Roles::Integration {
                target: "main",
                source: "topic",
                workspace: "review/integration",
            },
        )
    }

    fn start(&self, files: &(PathBuf, PathBuf)) -> Value {
        success(&[
            "workflow",
            "start",
            p(&self.path),
            "--context",
            p(&files.0),
            "--inputs",
            p(&files.1),
            "--transaction",
            &tx(10).to_string(),
        ])
    }
}

fn selected<'a>(
    path: &'a Path,
    command: &'a str,
    genesis: &'a str,
    checkpoint: &'a str,
) -> Vec<&'a str> {
    vec![
        "workflow",
        command,
        p(path),
        "--genesis",
        genesis,
        "--checkpoint",
        checkpoint,
    ]
}

fn value(repo: &Repository, revision: ContentId, key: &[u8]) -> Vec<u8> {
    let element = codec::record_id(address(key), &mut cx()).unwrap();
    let bytes = repo
        .value_bounded(revision, element, 1024)
        .unwrap()
        .unwrap();
    codec::decode_record(element, &bytes, &mut cx())
        .unwrap()
        .value
        .to_vec()
}

#[test]
fn integration_resumes_choices_and_exact_retry_after_independent_restore() {
    let fixture = Fixture::new(false);
    let ours = fixture.edit(
        "main",
        2,
        &[
            (b"\x80\xff", b"ours"),
            (b"other", b"ours other"),
            (b"ours only", b"keep"),
        ],
    );
    let large_alternative = vec![b'T'; (64 << 10) + 1];
    let theirs = fixture.edit(
        "topic",
        3,
        &[
            (b"\x80\xff", b"theirs"),
            (b"other", &large_alternative),
            (b"incoming", b"new"),
        ],
    );
    let operation = WorkflowOperationId::from_bytes([11; 16]);
    let workspace = format!("workflow/integration/{operation}");
    let files = fixture.plan(
        Inputs::Integration(Endpoints {
            base: fixture.base,
            ours,
            theirs,
        }),
        Roles::Integration {
            target: "main",
            source: "topic",
            workspace: &workspace,
        },
    );
    let ours_id = ours.to_string();
    let theirs_id = theirs.to_string();
    let operation_id = operation.to_string();
    let start_tx = tx(10).to_string();
    let command = [
        "workflow",
        "start-integration",
        p(&fixture.path),
        "--target",
        "main",
        "--target-tip",
        &ours_id,
        "--source",
        "topic",
        "--operation",
        &operation_id,
        "--transaction",
        &start_tx,
        "--source-tip",
    ];
    refusal(
        &[command.as_slice(), &[ours_id.as_str()]].concat(),
        "integration requires distinct revisions",
    );
    refusal(
        &[command.as_slice(), &[fixture.base.to_string().as_str()]].concat(),
        "branch head changed",
    );
    let mut start_command = [command.as_slice(), &[theirs_id.as_str()]].concat();
    let started = success(&start_command);
    assert_eq!(started["base"], serde_json::json!(fixture.base));
    assert_eq!(started["workspace_branch"], workspace);
    assert_eq!(started["workspace_receipt"]["replayed"], false);
    let genesis = started["genesis"].as_str().unwrap();
    assert_eq!(started["schema_version"], 1);
    assert_eq!(started["semantically_validated"], false);
    let observed = success(&selected(&fixture.path, "status", genesis, genesis));
    assert_eq!(observed["schema_version"], 1);
    assert_eq!(observed["genesis"], genesis);
    assert_eq!(observed["kind"], "integration");
    assert_eq!(observed["state"]["phase"], "active");
    assert!(observed.get("history_format").is_none());
    assert_eq!(
        observed["workflow_summary"],
        serde_json::json!({
            "summary_version": 1,
            "format": "bimv-w01",
            "schema_version": 1,
            "adapter_profile": null,
            "kind": "integration",
            "phase": "active",
            "checkpoint": genesis,
            "workspace_branch": workspace,
            "model_branch": "main"
        })
    );
    let host_retry = fixture.start(&files);
    assert_eq!(host_retry["genesis"], genesis);
    assert_eq!(host_retry["workspace_receipt"]["replayed"], true);
    let listed = success(&selected(&fixture.path, "conflicts", genesis, genesis));
    assert_eq!(listed["total_conflicts"], 2);
    assert_eq!(listed["unresolved_conflicts"], 2);
    assert_eq!(listed["verification_scope"], "affected-records");
    assert_eq!(listed["workflow"]["model_branch"], "main");
    let mut page = selected(&fixture.path, "conflicts", genesis, genesis);
    page.extend(["--limit", "1", "--offset", "0"]);
    let first_page = success(&page);
    assert_eq!(first_page["next_offset"], 1);
    assert_eq!(
        first_page["conflicts"][0]["key_hex"],
        listed["conflicts"][0]["key_hex"]
    );
    assert!(first_page["conflicts"][0]["element"].is_string());
    *page.last_mut().unwrap() = "1";
    let second_page = success(&page);
    assert!(second_page["next_offset"].is_null());
    assert_eq!(
        second_page["conflicts"][0]["key_hex"],
        listed["conflicts"][1]["key_hex"]
    );
    let entry = listed["conflicts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["key_hex"] == "80ff")
        .unwrap();
    assert_eq!(entry["namespace_hex"], "656c656d656e7473");
    assert_eq!(entry["choice_recorded"], false);
    let mut values = selected(&fixture.path, "conflict-values", genesis, genesis);
    values.extend(["--namespace-hex", "656c656d656e7473", "--key-hex", "80ff"]);
    let exact = success(&values);
    assert_eq!(exact["checkpoint"], genesis);
    assert_eq!(exact["base"], Value::Null);
    assert_eq!(exact["ours"]["value_hex"], "6f757273");
    assert_eq!(exact["theirs"]["value_hex"], "746865697273");
    assert_eq!(exact["theirs"]["bytes"], 6);
    assert_eq!(exact["semantically_validated"], false);
    *values.last_mut().unwrap() = "62617365";
    refusal(&values, "requires an exact conflict address");
    let output = fixture.dir.path().join("conflict-value.bin");
    *values.last_mut().unwrap() = "6f74686572";
    let view = success(&values);
    assert_eq!(view["theirs"]["value_omitted"], true);
    assert_eq!(view["theirs"]["value_hex"], Value::Null);
    let mut absent = values.clone();
    *absent.last_mut().unwrap() = "80ff";
    absent.extend(["--export-side", "base", "--output", p(&output)]);
    refusal(&absent, "selected conflict alternative is absent");
    assert!(!output.exists());
    values.extend(["--export-side", "theirs", "--output", p(&output)]);
    let exported = success(&values);
    assert_eq!(exported["checkpoint"], genesis);
    assert_eq!(exported["bytes"], large_alternative.len());
    assert_eq!(
        exported["payload_sha256"],
        serde_json::json!(ContentId::hash(&large_alternative))
    );
    assert_eq!(fs::read(&output).unwrap(), large_alternative);
    refusal(&values, "conflict output already exists");
    assert_eq!(fs::read(&output).unwrap(), large_alternative);

    let pending = success(&selected(&fixture.path, "preview", genesis, genesis));
    assert_eq!(pending["verification_scope"], "affected-records");
    assert_eq!(pending["total_rows"], 4);
    assert_eq!(
        pending["counts"],
        serde_json::json!({
            "added": 1, "modified": 0, "removed": 0, "unchanged": 1, "unresolved": 2,
        })
    );
    let mut page_args = selected(&fixture.path, "preview", genesis, genesis);
    page_args.extend(["--limit", "1"]);
    let page = success(&page_args);
    assert_eq!(page["rows"][0], pending["rows"][0]);
    assert_eq!(page["next_offset"], 1);
    page_args.extend(["--offset", "1"]);
    assert_eq!(success(&page_args)["rows"][0], pending["rows"][1]);

    let mut resolve = selected(&fixture.path, "resolve", genesis, genesis);
    let first_tx = tx(11).to_string();
    resolve.extend([
        "--namespace-hex",
        "656c656d656e7473",
        "--key-hex",
        "80ff",
        "--take",
        "theirs",
        "--transaction",
        &first_tx,
    ]);
    let first = success(&resolve);
    assert_eq!(success(&resolve)["workspace_receipt"]["replayed"], true);
    let first_checkpoint = first["checkpoint"].as_str().unwrap();
    let listed = success(&selected(
        &fixture.path,
        "conflicts",
        genesis,
        first_checkpoint,
    ));
    assert_eq!(listed["unresolved_conflicts"], 1);
    assert_eq!(listed["workflow"]["retained_choices"], 1);
    assert!(
        listed["conflicts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["key_hex"] == "80ff" && row["choice_recorded"] == true)
    );
    let mut count_only = selected(&fixture.path, "conflicts", genesis, first_checkpoint);
    count_only.extend(["--limit", "0"]);
    let counts = success(&count_only);
    assert_eq!(counts["unresolved_conflicts"], 1);
    assert!(counts["conflicts"].as_array().unwrap().is_empty());
    assert_eq!(counts["truncated"], true);

    let edited = fixture.dir.path().join("empty-record");
    fs::write(&edited, []).unwrap();
    let mut resolve = selected(&fixture.path, "resolve", genesis, first_checkpoint);
    resolve.drain(3..5);
    let second_tx = tx(12).to_string();
    resolve.extend([
        "--namespace-hex",
        "656c656d656e7473",
        "--key-hex",
        "6f74686572",
        "--edited-file",
        p(&edited),
        "--transaction",
        &second_tx,
    ]);
    let second = success(&resolve);
    let checkpoint = second["checkpoint"].as_str().unwrap();
    let predicted = success(&selected(&fixture.path, "preview", genesis, checkpoint));
    assert_eq!(
        success(&[
            "workflow",
            "preview",
            p(&fixture.path),
            "--checkpoint",
            checkpoint
        ]),
        predicted
    );
    assert_eq!(
        predicted["counts"],
        serde_json::json!({
            "added": 1, "modified": 2, "removed": 0, "unchanged": 1, "unresolved": 0,
        })
    );
    assert!(
        predicted["rows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["choice"] == "edited")
    );

    let mut finish = selected(&fixture.path, "finish", genesis, checkpoint);
    finish.drain(3..5);
    let model_tx = tx(20).to_string();
    let workspace_tx = tx(21).to_string();
    finish.extend([
        "--model-transaction",
        &model_tx,
        "--workspace-transaction",
        &workspace_tx,
        "--message",
        "Resolve exact workflow",
    ]);
    refusal(&finish, "--allow-unvalidated");
    finish.push("--allow-unvalidated");
    let completed = success(&finish);
    assert_eq!(completed["outcome"], "finalized");
    assert_eq!(completed["semantically_validated"], false);
    let revision = completed["model_receipt"]["revision"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let workspace_tip = completed["checkpoint"].as_str().unwrap();
    let terminal = success(&selected(&fixture.path, "status", genesis, workspace_tip));
    let by_checkpoint =
        |path, checkpoint| success(&["workflow", "status", path, "--checkpoint", checkpoint]);
    assert_eq!(by_checkpoint(p(&fixture.path), workspace_tip), terminal);
    assert_eq!(by_checkpoint(p(&fixture.path), genesis), observed);
    refusal(
        &[
            "workflow",
            "status",
            p(&fixture.path),
            "--checkpoint",
            workspace_tip,
            "--max-rebase-workspace-revisions",
            "1",
        ],
        "rebase audit workspace revisions",
    );
    assert_eq!(terminal["state"]["phase"], "finalized");
    let repo = Repository::open(&fixture.path).unwrap();
    assert_eq!(
        repo.bounded_revision_envelope(revision).unwrap().parents(),
        [ours, theirs]
    );
    assert!(matches!(
        repo.workflow_replay_sources(ours, revision, &mut cx()),
        Err(bimv_core::Error::Invalid(message)) if message.contains("contains a merge revision")
    ));
    assert_eq!(value(&repo, revision, b"\x80\xff"), b"theirs");
    assert_eq!(value(&repo, revision, b"other"), b"");
    assert_eq!(value(&repo, revision, b"base"), b"unchanged");
    for row in predicted["rows"].as_array().unwrap() {
        let id = serde_json::from_value(row["element"].clone()).unwrap();
        let blob = repo
            .value_bounded(revision, id, 1024)
            .unwrap()
            .as_deref()
            .map(Repository::blob_id);
        assert_eq!(row["after"], serde_json::json!(blob));
    }
    drop(repo);

    let later = fixture.edit("main", 22, &[(b"later", b"keep")]);
    {
        let repo = Repository::open(&fixture.path).unwrap();
        assert_eq!(
            repo.workflow_replay_sources(revision, later, &mut cx())
                .unwrap(),
            [later]
        );
    }
    assert_eq!(success(&finish)["workspace_receipt"]["replayed"], true);
    let backup = fixture.dir.path().join("workflow.backup");
    let restored = fixture.dir.path().join("restored");
    success(&["backup", p(&fixture.path), p(&backup)]);
    fs::remove_dir_all(&fixture.path).unwrap();
    success(&["restore", p(&backup), p(&restored)]);
    assert_eq!(
        success(&selected(&restored, "status", genesis, workspace_tip)),
        terminal
    );
    assert_eq!(by_checkpoint(p(&restored), workspace_tip), terminal);
    finish[2] = p(&restored);
    assert_eq!(success(&finish)["model_receipt"]["replayed"], true);
    start_command[2] = p(&restored);
    let start_retry = success(&start_command);
    assert_eq!(start_retry["genesis"], genesis);
    assert_eq!(start_retry["workspace_receipt"]["replayed"], true);
    assert_eq!(
        Repository::open(restored).unwrap().head("main").unwrap(),
        Some(later)
    );
}

#[test]
fn integration_retry_falls_back_when_the_affected_record_walk_reaches_its_fetch_limit() {
    let fixture = Fixture::new(false);
    let keys: Vec<_> = (0..1024_u16).map(u16::to_be_bytes).collect();
    let edits: Vec<(&[u8], &[u8])> = keys
        .iter()
        .map(|key| (key.as_slice(), b"target-only".as_slice()))
        .collect();
    let ours = fixture.edit("main", 2, &edits);
    let theirs = fixture.edit("topic", 3, &[(b"base", b"incoming")]);
    let files = fixture.integration_plan(ours, theirs);
    let started = fixture.start(&files);
    let genesis = started["genesis"].as_str().unwrap();
    let model_tx = tx(20).to_string();
    let workspace_tx = tx(21).to_string();
    let mut finish = selected(&fixture.path, "finish", genesis, genesis);
    finish.extend([
        "--model-transaction",
        &model_tx,
        "--workspace-transaction",
        &workspace_tx,
        "--message",
        "Integrate one incoming edit",
        "--allow-unvalidated",
        "--max-operation-work",
        "500000000",
    ]);
    let completed = success(&finish);
    let later = fixture.edit("main", 22, &[(b"later", b"keep")]);
    let witness_path = fixture.path.join(".bimv-storage/witness.json");
    let witness = fs::read(&witness_path).unwrap();
    let fetch_limit = ["--max-rebase-immutable-fetches", "512"];
    let mut preview = selected(&fixture.path, "preview", genesis, genesis);
    preview.extend(fetch_limit);
    refusal(&preview, "rebase audit immutable fetches");

    finish.extend(fetch_limit);
    let retried = success(&finish);
    for field in ["model_receipt", "workspace_receipt"] {
        assert_eq!(retried[field]["replayed"], true);
        assert_eq!(retried[field]["revision"], completed[field]["revision"]);
    }
    assert_eq!(retried["choices"], completed["choices"]);
    assert_eq!(fs::read(witness_path).unwrap(), witness);
    let repo = Repository::open(&fixture.path).unwrap();
    assert_eq!(repo.head("main").unwrap(), Some(later));
}

#[test]
fn linear_replay_status_exposes_w01_summary_without_legacy_profile() {
    let fixture = Fixture::new(true);
    let onto = fixture.edit("main", 2, &[(b"k", b"onto")]);
    let original = fixture.edit("topic", 3, &[(b"k", b"source")]);
    let original_tip = fixture.edit("topic", 4, &[(b"k", b"updated")]);
    let operation = WorkflowOperationId::from_bytes([11; 16]);
    let candidate = format!("workflow/candidate/{operation}");
    let archive = format!("workflow/archive/{operation}");
    let workspace = format!("workflow/replay/{operation}");
    let files = fixture.plan(
        Inputs::LinearReplay(ReplayInputs {
            boundary: fixture.base,
            original_tip,
            onto: Onto::Observed {
                branch: "main",
                revision: onto,
            },
            sources: SourceRevisions::new(&[original, original_tip]),
        }),
        Roles::LinearReplay {
            source: "topic",
            candidate: &candidate,
            archive: &archive,
            workspace: &workspace,
        },
    );
    let started = fixture.start(&files);
    let genesis = started["genesis"].as_str().unwrap();
    let observed = success(&selected(&fixture.path, "status", genesis, genesis));
    assert_eq!(
        observed["workflow_summary"],
        serde_json::json!({
            "summary_version": 1,
            "format": "bimv-w01",
            "schema_version": 1,
            "adapter_profile": null,
            "kind": "linear-replay",
            "phase": "active",
            "checkpoint": genesis,
            "workspace_branch": workspace,
            "model_branch": candidate
        })
    );
    assert!(observed.get("history_format").is_none());
}

#[test]
fn replay_skips_applies_and_publishes_from_separate_commands() {
    let fixture = Fixture::new(true);
    let onto = fixture.edit("main", 2, &[(b"k", b"onto")]);
    let original = fixture.edit("topic", 3, &[(b"k", b"source")]);
    let original_tip = fixture.edit("topic", 4, &[(b"k", b"updated")]);
    let operation = WorkflowOperationId::from_bytes([11; 16]);
    let candidate = format!("workflow/candidate/{operation}");
    let archive = format!("workflow/archive/{operation}");
    let workspace = format!("workflow/replay/{operation}");
    let files = fixture.plan(
        Inputs::LinearReplay(ReplayInputs {
            boundary: fixture.base,
            original_tip,
            onto: Onto::Observed {
                branch: "main",
                revision: onto,
            },
            sources: SourceRevisions::new(&[original, original_tip]),
        }),
        Roles::LinearReplay {
            source: "topic",
            candidate: &candidate,
            archive: &archive,
            workspace: &workspace,
        },
    );
    let base = fixture.base.to_string();
    let tip = original_tip.to_string();
    let onto_id = onto.to_string();
    let operation_id = operation.to_string();
    let transaction = tx(10).to_string();
    let replay = [
        "workflow",
        "start-replay",
        p(&fixture.path),
        "--source",
        "topic",
        "--source-tip",
        &tip,
        "--operation",
        &operation_id,
        "--transaction",
        &transaction,
        "--onto-branch",
        "main",
    ];
    refusal(
        &[
            replay.as_slice(),
            &["--boundary", &onto_id, "--onto", &onto_id],
        ]
        .concat(),
        "boundary is outside",
    );
    refusal(
        &[replay.as_slice(), &["--boundary", &base, "--onto", &base]].concat(),
        "branch head changed",
    );
    let replay = [
        replay.as_slice(),
        &["--boundary", &base, "--onto", &onto_id],
    ]
    .concat();
    let start = success(&replay);
    assert_eq!(start["source_revisions"], 2);
    assert_eq!(start["candidate_branch"], candidate);
    assert_eq!(start["archive_branch"], archive);
    assert_eq!(start["workspace_branch"], workspace);
    assert_eq!(start["workspace_receipt"]["replayed"], false);
    let host_retry = fixture.start(&files);
    assert_eq!(host_retry["genesis"], start["genesis"]);
    assert_eq!(host_retry["workspace_receipt"]["replayed"], true);
    let genesis = start["genesis"].as_str().unwrap();
    let mut checkpoint = genesis.to_owned();
    for (index, take) in ["ours", "theirs"].into_iter().enumerate() {
        let mut resolve = selected(&fixture.path, "resolve", genesis, &checkpoint);
        let choice_tx = tx(11 + index as u8).to_string();
        resolve.extend([
            "--namespace-hex",
            "656c656d656e7473",
            "--key-hex",
            "6b",
            "--take",
            take,
            "--transaction",
            &choice_tx,
        ]);
        let chosen = success(&resolve);
        let predicted = success(&selected(
            &fixture.path,
            "preview",
            genesis,
            chosen["checkpoint"].as_str().unwrap(),
        ));
        assert_eq!(predicted["workflow"]["kind"], "linear-replay");
        assert_eq!(predicted["workflow"]["step"]["source_index"], index);
        assert_eq!(predicted["rows"][0]["choice"], take);
        assert_eq!(
            predicted["rows"][0]["change"],
            if index == 0 { "unchanged" } else { "modified" }
        );
        let mut finish = selected(
            &fixture.path,
            "finish",
            genesis,
            chosen["checkpoint"].as_str().unwrap(),
        );
        let model_tx = tx(20 + 2 * index as u8).to_string();
        let workspace_tx = tx(21 + 2 * index as u8).to_string();
        finish.extend([
            "--model-transaction",
            &model_tx,
            "--workspace-transaction",
            &workspace_tx,
            "--message",
            "Advance replay",
            "--allow-unvalidated",
        ]);
        let advanced = success(&finish);
        assert_eq!(advanced["model_receipt"].is_null(), index == 0);
        assert_eq!(
            advanced["outcome"],
            if index == 0 { "skipped" } else { "applied" }
        );
        assert_eq!(advanced["state"]["next_index"], index + 1);
        assert_eq!(success(&finish)["workspace_receipt"]["replayed"], true);
        checkpoint = advanced["checkpoint"].as_str().unwrap().to_owned();
    }
    let ready = success(&selected(&fixture.path, "status", genesis, &checkpoint));
    assert_eq!(ready["state"]["phase"], "ready");
    assert_eq!(
        ready["workflow_summary"],
        serde_json::json!({
            "summary_version": 1,
            "format": "bimv-w01",
            "schema_version": 1,
            "adapter_profile": null,
            "kind": "linear-replay",
            "phase": "ready",
            "checkpoint": checkpoint,
            "workspace_branch": workspace,
            "model_branch": candidate
        })
    );
    let mapped = ready["state"]["mapped_tip"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let mut publish = selected(&fixture.path, "publish", genesis, &checkpoint);
    publish.drain(3..5);
    let event_tx = tx(30).to_string();
    let workspace_tx = tx(31).to_string();
    publish.extend([
        "--event-transaction",
        &event_tx,
        "--workspace-transaction",
        &workspace_tx,
        "--allow-unvalidated",
    ]);
    let published = success(&publish);
    assert_eq!(published["state"]["phase"], "published");
    let published_tip = published["checkpoint"].as_str().unwrap();
    assert_eq!(
        success(&[
            "workflow",
            "status",
            p(&fixture.path),
            "--checkpoint",
            published_tip
        ]),
        success(&selected(&fixture.path, "status", genesis, published_tip)),
    );
    assert_eq!(success(&publish)["workspace_receipt"]["replayed"], true);
    let retry = success(&replay);
    assert_eq!(retry["genesis"], start["genesis"]);
    assert_eq!(retry["workspace_receipt"]["replayed"], true);
    let repo = Repository::open(&fixture.path).unwrap();
    assert_eq!(repo.head("topic").unwrap(), Some(mapped));
    assert_eq!(repo.head(&archive).unwrap(), Some(original_tip));
    assert_eq!(repo.head("main").unwrap(), Some(onto));
    assert_eq!(value(&repo, mapped, b"k"), b"updated");
    assert_eq!(
        repo.verify(MaintenanceLimits::default())
            .unwrap()
            .ref_events,
        1
    );
    drop(repo);
    let capsule_path = fixture.dir.path().join("publication.gbback");
    let received_path = fixture.dir.path().join("received");
    let receiver = Repository::create(&received_path, fixture.project).unwrap();
    receiver.upgrade_merge_dag(Default::default()).unwrap();
    receiver.upgrade_ref_events(Default::default()).unwrap();
    drop(receiver);

    let exported = success(&[
        "exchange",
        "export-event",
        p(&fixture.path),
        p(&capsule_path),
        "--transaction",
        &event_tx,
    ]);
    let capsule = &exported["capsule"];
    let args = [
        "exchange",
        "import-event",
        p(&received_path),
        p(&capsule_path),
        "--expected-snapshot",
        capsule["snapshot"].as_str().unwrap(),
        "--expected-event",
        capsule["event"].as_str().unwrap(),
    ];
    let thin_path = fixture.dir.path().join("publication.delta");
    let thin = success(&[
        "exchange",
        "export-event",
        p(&fixture.path),
        p(&thin_path),
        "--transaction",
        &event_tx,
        "--base",
        &onto.to_string(),
    ]);
    let thin = &thin["capsule"];
    assert_eq!(thin["complete_snapshot"], capsule["snapshot"]);
    assert_eq!(thin["event"], capsule["event"]);
    let import_thin = [
        "exchange",
        "import-event",
        p(&received_path),
        p(&thin_path),
        "--thin",
        "--expected-snapshot",
        thin["snapshot"].as_str().unwrap(),
        "--expected-event",
        capsule["event"].as_str().unwrap(),
    ];
    refusal(&import_thin, "missing object");
    success(&[
        "exchange",
        "pull",
        p(&fixture.path),
        p(&received_path),
        "--model-only",
        "--expected-head",
        &onto.to_string(),
    ]);
    let offer = fixture.dir.path().join("recipient.json");
    let offered = fixture.dir.path().join("publication-from-offer.delta");
    let alias = format!("received/closure/{onto}");
    let offer_report = success(&[
        "exchange",
        "offer-delta",
        p(&received_path),
        p(&offer),
        "--branch",
        &alias,
        "--limit",
        "2",
    ]);
    assert_eq!(offer_report["candidates"], 2);
    let from_offer = success(&[
        "exchange",
        "export-event",
        p(&fixture.path),
        p(&offered),
        "--transaction",
        &event_tx,
        "--offer",
        p(&offer),
    ]);
    assert_eq!(from_offer["capsule"], *thin);
    assert_eq!(fs::read(&offered).unwrap(), fs::read(&thin_path).unwrap());
    let mut import_from_offer = import_thin;
    import_from_offer[3] = p(&offered);
    let multiple = fixture.dir.path().join("publication-two-bases.delta");
    let reversed = fixture.dir.path().join("publication-reversed-bases.delta");
    let export_multiple = |path: &Path, first: ContentId, second: ContentId| {
        success(&[
            "exchange",
            "export-event",
            p(&fixture.path),
            p(path),
            "--transaction",
            &event_tx,
            "--base",
            &first.to_string(),
            "--base",
            &second.to_string(),
        ])
    };
    let multi = export_multiple(&multiple, onto, original_tip);
    assert_eq!(multi, export_multiple(&reversed, original_tip, onto));
    assert_eq!(fs::read(&multiple).unwrap(), fs::read(&reversed).unwrap());
    let multi = &multi["capsule"];
    let mut bases = [onto, original_tip];
    bases.sort_unstable();
    assert_eq!(multi["bases"], serde_json::json!(bases));
    assert_eq!(multi["complete_snapshot"], capsule["snapshot"]);
    assert!(multi["objects"].as_u64().unwrap() < thin["objects"].as_u64().unwrap());
    let import_multiple = [
        "exchange",
        "import-event",
        p(&received_path),
        p(&multiple),
        "--thin",
        "--expected-snapshot",
        multi["snapshot"].as_str().unwrap(),
        "--expected-event",
        capsule["event"].as_str().unwrap(),
    ];
    refusal(&import_multiple, "missing object");
    success(&[
        "exchange",
        "pull",
        p(&fixture.path),
        p(&received_path),
        "--model-only",
        "--branch",
        &archive,
        "--expected-head",
        &original_tip.to_string(),
    ]);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(fixture.dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    }
    let multi_offer = fixture.dir.path().join("two-branches.json");
    let automatic = fixture.dir.path().join("automatic-bases.delta");
    let archive_alias = format!("received/closure/{original_tip}");
    let offer_command = [
        "exchange",
        "offer-delta",
        p(&received_path),
        p(&multi_offer),
        "--branch",
        &alias,
        "--branch",
        &archive_alias,
        "--limit",
    ];
    refusal(
        &[offer_command.as_slice(), &["1"]].concat(),
        "room for every distinct head",
    );
    assert!(!multi_offer.exists());
    assert_eq!(
        success(&[offer_command.as_slice(), &["4"]].concat())["candidates"],
        4
    );
    let offered: serde_json::Value =
        serde_json::from_slice(&fs::read(&multi_offer).unwrap()).unwrap();
    assert_eq!(
        offered["candidates"],
        serde_json::json!([onto, original_tip, fixture.base, original])
    );
    let selected = success(&[
        "exchange",
        "export-event",
        p(&fixture.path),
        p(&automatic),
        "--transaction",
        &event_tx,
        "--offer",
        p(&multi_offer),
        "--all-offered-bases",
    ]);
    assert_eq!(selected["capsule"], *multi);
    assert_eq!(fs::read(&automatic).unwrap(), fs::read(&multiple).unwrap());
    let manifest = fixture.dir.path().join("event.manifest");
    let cache = fixture.dir.path().join("transfer-cache");
    let prepared = success(&[
        "exchange",
        "transfer",
        "prepare-event",
        p(&automatic),
        p(&manifest),
    ]);
    assert_eq!(prepared["artifact_kind"], "thin");
    assert_eq!(prepared["bundle_checksum"], multi["snapshot"]);
    assert_eq!(prepared["event"], capsule["event"]);
    let transfer_id = prepared["transfer_id"].as_str().unwrap();
    let receive = [
        "exchange",
        "transfer",
        "receive",
        p(&cache),
        p(&automatic),
        p(&manifest),
        "--expected-manifest",
        transfer_id,
    ];
    let partial = success(&[receive.as_slice(), &["--max-chunks-per-run", "1"]].concat());
    assert_eq!(partial["received_chunks"], 1);
    assert_eq!(partial["transport_complete"], false);
    let import = [
        "exchange",
        "transfer",
        "import-event",
        p(&received_path),
        p(&cache),
        transfer_id,
        "--expected-manifest",
        transfer_id,
        "--expected-bundle",
        multi["snapshot"].as_str().unwrap(),
        "--expected-event",
        capsule["event"].as_str().unwrap(),
    ];
    refusal(&import, "incomplete");
    assert_eq!(success(&receive)["transport_complete"], true);
    fs::remove_file(automatic).unwrap();
    fs::remove_file(manifest).unwrap();
    let mut wrong_event = import;
    let wrong = ContentId::hash(b"different expected event").to_string();
    *wrong_event.last_mut().unwrap() = &wrong;
    refusal(&wrong_event, "exact reference event manifest");
    let imported = success(&import);
    assert_eq!(imported["model_branches_updated"], false);
    assert_eq!(imported["received"]["replayed"], false);
    assert_eq!(
        imported["received"]["capsule"]["snapshot"],
        capsule["snapshot"]
    );
    assert_eq!(success(&import)["received"]["replayed"], true);
    assert_eq!(success(&import_from_offer)["received"]["replayed"], true);
    let retry = success(&args);
    assert_eq!(retry["received"]["replayed"], true);
    assert_eq!(retry["received"]["objects_inserted"], 0);
    let receiver = Repository::open(&received_path).unwrap();
    assert_eq!(receiver.head("main").unwrap(), None);
    assert!(receiver.head("topic").is_err());
    assert_eq!(value(&receiver, mapped, b"k"), b"updated");
    assert_eq!(
        receiver
            .verify(MaintenanceLimits::default())
            .unwrap()
            .ref_events,
        1
    );
}

#[test]
fn linear_replay_resumes_from_restored_active_checkpoint_without_moving_original_refs() {
    let fixture = Fixture::new(true);
    let onto = fixture.edit("main", 2, &[(b"k", b"onto")]);
    let original = fixture.edit("topic", 3, &[(b"k", b"source")]);
    let original_tip = fixture.edit("topic", 4, &[(b"k", b"updated")]);
    let operation = WorkflowOperationId::from_bytes([11; 16]);
    let candidate = format!("workflow/candidate/{operation}");
    let archive = format!("workflow/archive/{operation}");
    let workspace = format!("workflow/replay/{operation}");
    let files = fixture.plan(
        Inputs::LinearReplay(ReplayInputs {
            boundary: fixture.base,
            original_tip,
            onto: Onto::Observed {
                branch: "main",
                revision: onto,
            },
            sources: SourceRevisions::new(&[original, original_tip]),
        }),
        Roles::LinearReplay {
            source: "topic",
            candidate: &candidate,
            archive: &archive,
            workspace: &workspace,
        },
    );
    let boundary = fixture.base.to_string();
    let source_tip = original_tip.to_string();
    let onto_id = onto.to_string();
    let operation_id = operation.to_string();
    let start_transaction = tx(10).to_string();
    let mut replay = vec![
        "workflow",
        "start-replay",
        p(&fixture.path),
        "--source",
        "topic",
        "--source-tip",
        &source_tip,
        "--operation",
        &operation_id,
        "--transaction",
        &start_transaction,
        "--onto-branch",
        "main",
        "--boundary",
        &boundary,
        "--onto",
        &onto_id,
    ];
    let started = success(&replay);
    let genesis = started["genesis"].as_str().unwrap().to_owned();
    assert_eq!(started["workspace_receipt"]["replayed"], false);
    assert_eq!(fixture.start(&files)["genesis"], genesis);

    let mut resolve = selected(&fixture.path, "resolve", &genesis, &genesis);
    let first_choice_transaction = tx(11).to_string();
    resolve.extend([
        "--namespace-hex",
        "656c656d656e7473",
        "--key-hex",
        "6b",
        "--take",
        "ours",
        "--transaction",
        &first_choice_transaction,
    ]);
    let first_choice = success(&resolve);
    let first_checkpoint = first_choice["checkpoint"].as_str().unwrap().to_owned();
    let mut skip = selected(&fixture.path, "finish", &genesis, &first_checkpoint);
    let first_model_transaction = tx(20).to_string();
    let first_workspace_transaction = tx(21).to_string();
    skip.extend([
        "--model-transaction",
        &first_model_transaction,
        "--workspace-transaction",
        &first_workspace_transaction,
        "--message",
        "Resume replay after restore",
        "--allow-unvalidated",
    ]);
    let skipped = success(&skip);
    assert_eq!(skipped["outcome"], "skipped");
    assert_eq!(skipped["state"]["next_index"], 1);
    let skipped_checkpoint = skipped["checkpoint"].as_str().unwrap().to_owned();
    assert_ne!(skipped_checkpoint, first_checkpoint);

    let backup = fixture.dir.path().join("active-replay.backup");
    let restored = fixture.dir.path().join("restored-replay");
    success(&["backup", p(&fixture.path), p(&backup)]);
    success(&["restore", p(&backup), p(&restored)]);

    let original_repo = Repository::open(&fixture.path).unwrap();
    assert_eq!(original_repo.head("main").unwrap(), Some(onto));
    assert_eq!(original_repo.head("topic").unwrap(), Some(original_tip));
    assert_eq!(original_repo.head(&candidate).unwrap(), Some(onto));
    assert_eq!(original_repo.head(&archive).unwrap(), Some(original_tip));
    let restored_repo = Repository::open(&restored).unwrap();
    assert_eq!(restored_repo.head("main").unwrap(), Some(onto));
    assert_eq!(restored_repo.head("topic").unwrap(), Some(original_tip));
    assert_eq!(restored_repo.head(&candidate).unwrap(), Some(onto));
    assert_eq!(restored_repo.head(&archive).unwrap(), Some(original_tip));
    drop((original_repo, restored_repo));
    fs::remove_dir_all(&fixture.path).unwrap();
    assert!(!fixture.path.exists());

    let restored_status = success(&selected(
        &restored,
        "status",
        &genesis,
        &skipped_checkpoint,
    ));
    assert_eq!(restored_status["state"]["phase"], "active");
    assert_eq!(restored_status["state"]["next_index"], 1);
    assert_eq!(restored_status["checkpoint"], skipped_checkpoint);

    replay[2] = p(&restored);
    let start_retry = success(&replay);
    assert_eq!(start_retry["genesis"], genesis);
    assert_eq!(start_retry["workspace_receipt"]["replayed"], true);
    skip[2] = p(&restored);
    let skip_retry = success(&skip);
    assert_eq!(skip_retry["workspace_receipt"]["replayed"], true);
    assert_eq!(skip_retry["checkpoint"], skipped_checkpoint);

    let mut resolve_next = selected(&restored, "resolve", &genesis, &skipped_checkpoint);
    let second_choice_transaction = tx(12).to_string();
    resolve_next.extend([
        "--namespace-hex",
        "656c656d656e7473",
        "--key-hex",
        "6b",
        "--take",
        "theirs",
        "--transaction",
        &second_choice_transaction,
    ]);
    let second_choice = success(&resolve_next);
    let second_checkpoint = second_choice["checkpoint"].as_str().unwrap().to_owned();
    let mut apply = selected(&restored, "finish", &genesis, &second_checkpoint);
    let second_model_transaction = tx(22).to_string();
    let second_workspace_transaction = tx(23).to_string();
    apply.extend([
        "--model-transaction",
        &second_model_transaction,
        "--workspace-transaction",
        &second_workspace_transaction,
        "--message",
        "Resume replay after restore",
        "--allow-unvalidated",
    ]);
    let applied = success(&apply);
    assert_eq!(applied["outcome"], "applied");
    assert_eq!(applied["state"]["next_index"], 2);
    assert_eq!(success(&apply)["workspace_receipt"]["replayed"], true);

    let ready = success(&selected(
        &restored,
        "status",
        &genesis,
        applied["checkpoint"].as_str().unwrap(),
    ));
    assert_eq!(ready["state"]["phase"], "ready");
    let mapped = ready["state"]["mapped_tip"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let mut publish = selected(
        &restored,
        "publish",
        &genesis,
        applied["checkpoint"].as_str().unwrap(),
    );
    let event_transaction = tx(30).to_string();
    let publish_workspace_transaction = tx(31).to_string();
    publish.extend([
        "--event-transaction",
        &event_transaction,
        "--workspace-transaction",
        &publish_workspace_transaction,
        "--allow-unvalidated",
    ]);
    assert_eq!(success(&publish)["state"]["phase"], "published");
    assert_eq!(success(&publish)["workspace_receipt"]["replayed"], true);

    let restored_repo = Repository::open(&restored).unwrap();
    assert_eq!(restored_repo.head("main").unwrap(), Some(onto));
    assert_eq!(restored_repo.head("topic").unwrap(), Some(mapped));
    assert_eq!(restored_repo.head(&candidate).unwrap(), Some(mapped));
    assert_eq!(restored_repo.head(&archive).unwrap(), Some(original_tip));
    assert_eq!(value(&restored_repo, mapped, b"k"), b"updated");
    assert!(!fixture.path.exists());
}

#[test]
fn rejects_oversized_input_and_allows_exact_cancellation() {
    let fixture = Fixture::new(false);
    let ours = fixture.edit("main", 2, &[(b"left", b"ours")]);
    let theirs = fixture.edit("topic", 3, &[(b"right", b"theirs")]);
    let files = fixture.integration_plan(ours, theirs);
    let excessive = fixture.dir.path().join("excessive");
    fs::write(&excessive, vec![0; 1025]).unwrap();
    refusal(
        &[
            "workflow",
            "start",
            p(&fixture.path),
            "--context",
            p(&excessive),
            "--inputs",
            p(&files.1),
            "--transaction",
            &tx(10).to_string(),
        ],
        "workflow input bytes",
    );
    let started = fixture.start(&files);
    let genesis = started["genesis"].as_str().unwrap();
    let mut cancel = selected(&fixture.path, "cancel", genesis, genesis);
    cancel.drain(3..5);
    let transaction = tx(29).to_string();
    cancel.extend(["--transaction", &transaction]);
    let receipt = success(&cancel);
    assert_eq!(success(&cancel)["workspace_receipt"]["replayed"], true);
    let status = success(&selected(
        &fixture.path,
        "status",
        genesis,
        receipt["checkpoint"].as_str().unwrap(),
    ));
    assert_eq!(status["state"]["phase"], "cancelled");
    let repo = Repository::open(&fixture.path).unwrap();
    assert_eq!(repo.head("main").unwrap(), Some(ours));
    assert_eq!(repo.head("topic").unwrap(), Some(theirs));
}

#[test]
fn explicit_integration_base_resolves_crossed_history_without_guessing() {
    let fixture = Fixture::new(false);
    let left = fixture.edit("main", 2, &[(b"left", b"left")]);
    let right = fixture.edit("topic", 3, &[(b"right", b"right")]);
    let repo = Repository::open(&fixture.path).unwrap();
    let merge = |branch: &str, first, second, mark| {
        let proof = repo
            .prepare_merge_parents(first, &[second], MergeParentLimits::default())
            .unwrap();
        repo.commit_merge(
            &MergeCommitRequest {
                branch: branch.into(),
                transaction: tx(mark),
                expected_head: first,
                additional_parents: vec![second],
                changes: Vec::new(),
                message: "Retain the other branch history".into(),
            },
            &proof,
        )
        .unwrap()
        .revision
    };
    let ours = merge("main", left, right, 4);
    let theirs = merge("topic", right, left, 5);
    drop(repo);

    let operation = WorkflowOperationId::from_bytes([61; 16]).to_string();
    let transaction = tx(6).to_string();
    let ours_id = ours.to_string();
    let theirs_id = theirs.to_string();
    let mut expected = [left, right];
    expected.sort_unstable();
    let query = [
        "merge-bases",
        p(&fixture.path),
        &ours_id,
        &theirs_id,
        "--limit",
        "1",
    ];
    let first = success(&query);
    assert_eq!(first["total_bases"], 2);
    assert_eq!(first["bases"], serde_json::json!([expected[0]]));
    assert_eq!(first["next_after"], serde_json::json!(expected[0]));
    let after = expected[0].to_string();
    let second = success(&[query.as_slice(), &["--after", &after]].concat());
    assert_eq!(second["bases"], serde_json::json!([expected[1]]));
    assert!(second["next_after"].is_null());
    let common = left.to_string();
    let command = [
        "workflow",
        "start-integration",
        p(&fixture.path),
        "--target",
        "main",
        "--target-tip",
        &ours_id,
        "--source",
        "topic",
        "--source-tip",
        &theirs_id,
        "--operation",
        &operation,
        "--transaction",
        &transaction,
    ];
    refusal(&command, "requires one common merge base");
    let ambiguous = run(&command);
    let diagnostic = String::from_utf8_lossy(&ambiguous.stderr);
    assert!(diagnostic.contains(&left.to_string()));
    assert!(diagnostic.contains(&right.to_string()));
    refusal(
        &[command.as_slice(), &["--base", &ours_id]].concat(),
        "outside the shared ancestry",
    );
    let explicit = [command.as_slice(), &["--base", &common]].concat();
    let started = success(&explicit);
    assert_eq!(started["base"], common);
    assert_eq!(started["workspace_receipt"]["replayed"], false);
    assert_eq!(success(&explicit)["workspace_receipt"]["replayed"], true);
    refusal(
        &[command.as_slice(), &["--base", &right.to_string()]].concat(),
        "transaction",
    );
    let repo = Repository::open(&fixture.path).unwrap();
    assert_eq!(repo.head("main").unwrap(), Some(ours));
    assert_eq!(repo.head("topic").unwrap(), Some(theirs));
}
