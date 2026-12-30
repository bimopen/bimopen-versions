// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use bimv_core::{
    Change, CommitRequest, ContentId, ProjectId, Repository, TransactionId, WorkflowOperationId,
    adapter::{
        AdapterDeclaration, AdapterDescriptor, Clock, IdentityKind, NeverCancelled,
        OperationContext, OperationLimits, ReconstructionKind, RecordAddressRef, RecordRef,
        ReferenceCoverage, codec,
    },
};
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    process::{Command, Output},
    time::Duration,
};

struct ZeroClock;
impl Clock for ZeroClock {
    fn now(&self) -> Duration {
        Duration::ZERO
    }
}
fn cx() -> OperationContext<'static> {
    OperationContext::new(OperationLimits::default(), &ZeroClock, &NeverCancelled).unwrap()
}
fn tx(mark: u8) -> TransactionId {
    TransactionId::from_bytes([mark; 16])
}
fn operation(mark: u8) -> WorkflowOperationId {
    WorkflowOperationId::from_bytes([mark; 16])
}
fn address(key: &[u8]) -> RecordAddressRef<'_> {
    RecordAddressRef {
        namespace: b"elements",
        key,
    }
}
fn record_change(key: &[u8], value: &[u8]) -> Change {
    let address = address(key);
    let element = codec::record_id(address, &mut cx()).unwrap();
    let value = codec::encode_record(RecordRef { address, value }, &mut cx()).unwrap();
    Change {
        element,
        expected: None,
        value: Some(value),
    }
}

struct Fixture {
    _directory: tempfile::TempDir,
    path: PathBuf,
    base: ContentId,
    target: ContentId,
    incoming: ContentId,
    repo: Option<Repository>,
}

impl Fixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("project");
        let project = ProjectId::from_bytes([31; 16]);
        let repo = Repository::create(&path, project).unwrap();
        repo.upgrade_merge_dag(bimv_core::MaintenanceLimits::default())
            .unwrap();
        repo.upgrade_ref_events(bimv_core::MaintenanceLimits::default())
            .unwrap();
        let declaration = AdapterDeclaration {
            project,
            lineage: b"workflow-list-fixture".to_vec(),
            descriptor: AdapterDescriptor {
                adapter_id: "it.bimopen.versions.test.workflow-list".into(),
                implementation_version: "1".into(),
                contract_version: 1,
                projection_version: 1,
                payload_read_version: 1,
                payload_write_version: 1,
                identity: IdentityKind::PermanentBirth,
                identity_scheme: "test-key-v1".into(),
                identity_version: 1,
                reconstruction: ReconstructionKind::ExactRecords,
                reference_schema: None,
                references: ReferenceCoverage::NotInspected,
                descriptions: false,
                incremental: false,
                candidate_validation: false,
                incremental_validation: false,
                field_merge_proposals: false,
            },
        };
        let mut manifest_context = cx();
        let manifest = codec::encode_declaration(&declaration, &mut manifest_context).unwrap();
        let mut initial_changes = vec![
            Change {
                element: codec::manifest_id(),
                expected: None,
                value: Some(manifest),
            },
            record_change(b"base", b"base value"),
        ];
        initial_changes.sort_unstable_by_key(|change| change.element);
        let base = repo
            .commit(&CommitRequest {
                branch: "main".into(),
                expected_head: None,
                transaction: tx(1),
                changes: initial_changes,
                message: "Initial workflow list model".into(),
            })
            .unwrap()
            .revision;
        repo.create_branch("topic", Some(base)).unwrap();
        let target = repo
            .commit(&CommitRequest {
                branch: "main".into(),
                expected_head: Some(base),
                transaction: tx(2),
                changes: vec![record_change(b"target", b"target value")],
                message: "Edit target".into(),
            })
            .unwrap()
            .revision;
        let incoming = repo
            .commit(&CommitRequest {
                branch: "topic".into(),
                expected_head: Some(base),
                transaction: tx(3),
                changes: vec![record_change(b"incoming", b"incoming value")],
                message: "Edit incoming".into(),
            })
            .unwrap()
            .revision;
        Self {
            _directory: directory,
            path,
            base,
            target,
            incoming,
            repo: Some(repo),
        }
    }

    fn repo(&self) -> &Repository {
        self.repo.as_ref().expect("fixture repository is open")
    }

    fn close(&mut self) {
        drop(self.repo.take());
    }

    fn open(&mut self) {
        self.repo = Some(Repository::open(&self.path).unwrap());
    }
}

fn call(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_bimv"))
        .args(args)
        .output()
        .unwrap()
}
fn success(args: &[&str]) -> Value {
    let output = call(args);
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["ok"], true);
    value["result"].clone()
}
fn refusal(args: &[&str], message: &str) {
    let output = call(args);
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

fn collect_pages(path: &Path, limit: &str, flags: &[&str]) -> (Vec<Value>, Vec<Value>) {
    let mut after: Option<String> = None;
    let mut pages = Vec::new();
    let mut workspaces = Vec::new();
    for _ in 0..64 {
        let mut args = vec!["workflow".to_owned(), "list".into(), p(path).into()];
        if let Some(cursor) = &after {
            args.extend(["--after".into(), cursor.clone()]);
        }
        args.extend(["--limit".into(), limit.into()]);
        args.extend(flags.iter().map(|flag| (*flag).to_owned()));
        let refs = args.iter().map(String::as_str).collect::<Vec<_>>();
        let page = success(&refs);
        workspaces.extend(page["workspaces"].as_array().unwrap().iter().cloned());
        after = page["next_after"].as_str().map(str::to_owned);
        pages.push(page);
        if after.is_none() {
            return (pages, workspaces);
        }
    }
    panic!("workflow list cursor did not terminate");
}

#[test]
fn cli_lists_active_and_terminal_canonical_workflows_across_non_target_pages_read_only() {
    let mut fixture = Fixture::new();
    fixture.close();
    let empty = success(&["workflow", "list", p(&fixture.path)]);
    assert_eq!(empty["scope"], "canonical-cli-managed-workflows");
    assert!(empty["workspaces"].as_array().unwrap().is_empty());
    assert!(empty["next_after"].is_null());

    fixture.open();
    fixture
        .repo()
        .create_branch("workflow/editor/unrelated", None)
        .unwrap();
    fixture.close();
    let integration_operation = operation(11);
    let replay_operation = operation(12);
    let started_integration = success(&[
        "workflow",
        "start-integration",
        p(&fixture.path),
        "--target",
        "main",
        "--target-tip",
        &fixture.target.to_string(),
        "--source",
        "topic",
        "--source-tip",
        &fixture.incoming.to_string(),
        "--operation",
        &integration_operation.to_string(),
        "--transaction",
        &tx(11).to_string(),
    ]);
    let started_replay = success(&[
        "workflow",
        "start-replay",
        p(&fixture.path),
        "--source",
        "topic",
        "--source-tip",
        &fixture.incoming.to_string(),
        "--boundary",
        &fixture.base.to_string(),
        "--onto",
        &fixture.target.to_string(),
        "--onto-branch",
        "main",
        "--operation",
        &replay_operation.to_string(),
        "--transaction",
        &tx(12).to_string(),
    ]);
    let integration_branch = started_integration["workspace_branch"]
        .as_str()
        .unwrap()
        .to_owned();
    let replay_branch = started_replay["workspace_branch"]
        .as_str()
        .unwrap()
        .to_owned();
    let candidate_branch = started_replay["candidate_branch"]
        .as_str()
        .unwrap()
        .to_owned();
    let archive_branch = started_replay["archive_branch"]
        .as_str()
        .unwrap()
        .to_owned();
    let genesis = started_integration["genesis"].as_str().unwrap().to_owned();
    let finalized = success(&[
        "workflow",
        "finish",
        p(&fixture.path),
        "--genesis",
        &genesis,
        "--checkpoint",
        &genesis,
        "--model-transaction",
        &tx(13).to_string(),
        "--workspace-transaction",
        &tx(14).to_string(),
        "--message",
        "Finalize workflow list fixture",
        "--allow-unvalidated",
    ]);
    let terminal_checkpoint = finalized["checkpoint"].as_str().unwrap().to_owned();

    fixture.open();
    let before = [
        "main",
        "topic",
        integration_branch.as_str(),
        replay_branch.as_str(),
        candidate_branch.as_str(),
        archive_branch.as_str(),
    ]
    .map(|branch| fixture.repo().head(branch).unwrap());
    fixture.close();
    let (pages, workspaces) = collect_pages(&fixture.path, "2", &[]);
    assert!(pages.iter().any(|page| {
        page["workspaces"].as_array().unwrap().is_empty() && page["next_after"].is_string()
    }));
    assert_eq!(workspaces.len(), 2);
    let (pending_pages, pending) = collect_pages(&fixture.path, "1", &["--pending"]);
    assert!(pending_pages.iter().any(|page| {
        page["workspaces"].as_array().unwrap().is_empty() && page["next_after"].is_string()
    }));
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0]["workspace_branch"], replay_branch);
    assert_eq!(pending[0]["checkpoint"], started_replay["checkpoint"]);
    let custom_scan = success(&["workflow", "list", p(&fixture.path), "--include-custom"]);
    assert_eq!(custom_scan["scope"], "all-w01-workspaces");
    assert_eq!(custom_scan["workspaces"].as_array().unwrap().len(), 2);
    let integration = workspaces
        .iter()
        .find(|workspace| workspace["workspace_branch"] == integration_branch)
        .unwrap();
    assert_eq!(integration["genesis"], genesis);
    assert_eq!(integration["checkpoint"], terminal_checkpoint);
    assert_eq!(integration["kind"], "integration");
    assert_eq!(integration["state"]["phase"], "finalized");
    assert_eq!(integration["model_branch"], "main");
    assert_eq!(integration["destination_branch"], "main");

    let replay = workspaces
        .iter()
        .find(|workspace| workspace["workspace_branch"] == replay_branch)
        .unwrap();
    assert_eq!(replay["genesis"], started_replay["genesis"]);
    assert_eq!(replay["checkpoint"], started_replay["checkpoint"]);
    assert_eq!(replay["kind"], "linear-replay");
    assert_eq!(replay["state"]["phase"], "active");
    assert_eq!(replay["model_branch"], candidate_branch);
    assert_eq!(replay["destination_branch"], "topic");
    fixture.open();
    assert_eq!(
        [
            "main",
            "topic",
            integration_branch.as_str(),
            replay_branch.as_str(),
            candidate_branch.as_str(),
            archive_branch.as_str(),
        ]
        .map(|branch| fixture.repo().head(branch).unwrap()),
        before
    );
    fixture.close();
}

#[test]
fn cli_replay_run_stops_for_choices_resumes_and_keeps_publish_separate() {
    let mut fixture = Fixture::new();
    let second = fixture
        .repo()
        .commit(&CommitRequest {
            branch: "topic".into(),
            expected_head: Some(fixture.incoming),
            transaction: tx(4),
            changes: vec![record_change(b"target", b"source target value")],
            message: "Conflicting second source step".into(),
        })
        .unwrap()
        .revision;
    fixture.close();
    let started = success(&[
        "workflow",
        "start-replay",
        p(&fixture.path),
        "--source",
        "topic",
        "--source-tip",
        &second.to_string(),
        "--boundary",
        &fixture.base.to_string(),
        "--onto",
        &fixture.target.to_string(),
        "--onto-branch",
        "main",
        "--operation",
        &operation(10).to_string(),
        "--transaction",
        &tx(5).to_string(),
    ]);
    let genesis = started["genesis"].as_str().unwrap();
    let first_run = success(&[
        "workflow",
        "replay-run",
        p(&fixture.path),
        "--genesis",
        genesis,
        "--checkpoint",
        genesis,
        "--model-transaction",
        &tx(11).to_string(),
        "--model-transaction",
        &tx(12).to_string(),
        "--workspace-transaction",
        &tx(13).to_string(),
        "--workspace-transaction",
        &tx(14).to_string(),
        "--message",
        "Replay the source change",
        "--allow-unvalidated",
    ]);
    assert_eq!(first_run["outcome"], "stopped");
    assert_eq!(first_run["checkpoint_confirmed"], true);
    assert_eq!(first_run["completed_steps"], 1);
    assert_eq!(first_run["applied_steps"], 1);
    assert_eq!(first_run["skipped_steps"], 0);
    assert_eq!(first_run["transaction_pair_offset"], 1);
    assert!(first_run["error"].as_str().unwrap().contains("choice"));
    assert_eq!(first_run["semantically_validated"], false);

    let checkpoint = first_run["checkpoint"].as_str().unwrap();
    let conflict = success(&[
        "workflow",
        "conflicts",
        p(&fixture.path),
        "--genesis",
        genesis,
        "--checkpoint",
        checkpoint,
    ]);
    let row = &conflict["conflicts"][0];
    let namespace = row["namespace_hex"].as_str().unwrap();
    let key = row["key_hex"].as_str().unwrap();
    let resolved = success(&[
        "workflow",
        "resolve",
        p(&fixture.path),
        "--genesis",
        genesis,
        "--checkpoint",
        checkpoint,
        "--namespace-hex",
        namespace,
        "--key-hex",
        key,
        "--take",
        "theirs",
        "--transaction",
        &tx(15).to_string(),
    ]);
    let resumed = success(&[
        "workflow",
        "replay-run",
        p(&fixture.path),
        "--checkpoint",
        resolved["checkpoint"].as_str().unwrap(),
        "--model-transaction",
        &tx(12).to_string(),
        "--workspace-transaction",
        &tx(14).to_string(),
        "--message",
        "Replay the source change",
        "--allow-unvalidated",
    ]);
    assert_eq!(resumed["outcome"], "ready");
    assert_eq!(resumed["completed_steps"], 1);
    assert_eq!(resumed["applied_steps"], 1);
    assert_eq!(resumed["state"]["phase"], "ready");

    fixture.open();
    let source_before_publish = fixture.repo().head("topic").unwrap();
    assert_eq!(source_before_publish, Some(second));
    assert_eq!(fixture.repo().head("main").unwrap(), Some(fixture.target));
    fixture.close();
    let published = success(&[
        "workflow",
        "publish",
        p(&fixture.path),
        "--genesis",
        genesis,
        "--checkpoint",
        resumed["checkpoint"].as_str().unwrap(),
        "--event-transaction",
        &tx(16).to_string(),
        "--workspace-transaction",
        &tx(17).to_string(),
        "--allow-unvalidated",
    ]);
    assert_eq!(published["state"]["phase"], "published");
    fixture.open();
    assert_ne!(fixture.repo().head("topic").unwrap(), Some(second));
    assert_eq!(fixture.repo().head("main").unwrap(), Some(fixture.target));
}

#[test]
fn cli_workflow_list_refuses_empty_canonical_target_reference() {
    let mut fixture = Fixture::new();
    let canonical_target = format!("workflow/integration/{}", operation(13));
    fixture
        .repo()
        .create_branch(&canonical_target, None)
        .unwrap();
    fixture.close();
    refusal(
        &["workflow", "list", p(&fixture.path)],
        "empty structured workflow reference",
    );
}
