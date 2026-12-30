// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use bimv_core::{
    Change, CommitRequest, ContentId, ElementId, Error, ProjectId, Repository, Result,
    TransactionId, WorkflowOperationId,
    adapter::{
        AdapterDeclaration, AdapterDescriptor, Clock, IdentityKind, NeverCancelled,
        OperationContext, OperationLimits, ReconstructionKind, RecordAddressRef, RecordRef,
        RecordSink, RecordSource, ReferenceCoverage, ReferenceSchema, codec,
        native::{ImportModel, NativeRecordSnapshot, StagedRecordSave, import_new_model},
    },
};
use serde_json::{Value, json};
use std::{
    cell::Cell,
    fs::{self, File},
    io::{self, Read, Write},
    path::PathBuf,
    process::{Child, ChildStdout, Command, Output, Stdio},
    rc::Rc,
    time::{Duration, Instant},
};

#[path = "support/empty_scene.rs"]
mod scene_fixture;

struct DisconnectReader {
    input: ChildStdout,
    disconnect: Rc<Cell<bool>>,
}

impl Read for DisconnectReader {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        if self.disconnect.get() {
            return Err(io::Error::from(io::ErrorKind::ConnectionReset));
        }
        self.input.read(bytes)
    }
}

struct TestClock;
impl Clock for TestClock {
    fn now(&self) -> Duration {
        Duration::ZERO
    }
}
fn context() -> OperationContext<'static> {
    OperationContext::new(OperationLimits::default(), &TestClock, &NeverCancelled).unwrap()
}

fn address(key: &[u8]) -> RecordAddressRef<'_> {
    RecordAddressRef {
        namespace: b"elements",
        key,
    }
}

fn declaration(project: ProjectId, incremental: bool) -> AdapterDeclaration {
    AdapterDeclaration {
        project,
        lineage: b"editor-fixture".to_vec(),
        descriptor: AdapterDescriptor {
            adapter_id: "it.bimopen.versions.test.editor".into(),
            implementation_version: "1".into(),
            contract_version: 1,
            projection_version: 1,
            payload_read_version: 1,
            payload_write_version: 1,
            identity: IdentityKind::PermanentBirth,
            identity_scheme: "fixture-permanent-id".into(),
            identity_version: 1,
            reconstruction: ReconstructionKind::ExactRecords,
            reference_schema: None,
            references: ReferenceCoverage::NotInspected,
            descriptions: false,
            incremental,
            candidate_validation: false,
            incremental_validation: false,
            field_merge_proposals: false,
        },
    }
}

struct Initial;
impl RecordSource for Initial {
    fn visit(&self, out: &mut dyn RecordSink, cx: &mut OperationContext<'_>) -> Result<()> {
        out.record(
            RecordRef {
                address: address(b"base"),
                value: b"original",
            },
            cx,
        )
    }

    fn read(
        &self,
        requested: RecordAddressRef<'_>,
        out: &mut dyn RecordSink,
        cx: &mut OperationContext<'_>,
    ) -> Result<bool> {
        if requested != address(b"base") {
            return Ok(false);
        }
        self.visit(out, cx)?;
        Ok(true)
    }
}

struct Fixture {
    _directory: tempfile::TempDir,
    path: PathBuf,
    project: ProjectId,
    base: ContentId,
}
impl Fixture {
    fn new(incremental: bool) -> Self {
        let builder = tempfile::Builder::new();
        #[cfg(unix)]
        let mut builder = builder;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(fs::Permissions::from_mode(0o700));
        }
        let directory = builder.tempdir().unwrap();
        let path = directory.path().join("model");
        let project = ProjectId::from_bytes([41; 16]);
        let repository = Repository::create(&path, project).unwrap();
        let declaration = declaration(project, incremental);
        let base = import_new_model(
            &repository,
            &ImportModel {
                branch: "main",
                transaction: TransactionId::from_bytes([1; 16]),
                declaration: &declaration,
                message: "Create baseline",
            },
            &Initial,
            &mut context(),
        )
        .unwrap()
        .revision;
        Self {
            _directory: directory,
            path,
            project,
            base,
        }
    }

    fn command(&self, project: ProjectId) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_bimv"));
        command
            .arg("serve-stdio")
            .arg(&self.path)
            .args(["--project", &project.to_string()]);
        command
    }
}

struct Editor {
    child: Child,
    output: ChildStdout,
    id: u64,
    replica: Value,
    local_branch_integration: bool,
    structured_replay: bool,
    branch_delete: bool,
    preview_url: Option<String>,
}
impl Editor {
    fn start(fixture: &Fixture, extra: &[&str]) -> Self {
        let mut child = fixture
            .command(fixture.project)
            .args(extra)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut output = child.stdout.take().unwrap();
        let ready = receive(&mut output);
        assert_eq!(ready["version"], 1);
        assert_eq!(ready["event"], "ready");
        assert_eq!(ready["project"], json!(fixture.project));
        assert_eq!(ready["shared_admission"], false);
        assert_eq!(ready["revision_declarations"], true);
        assert_eq!(ready["guarded_overlay_comparison"], true);
        assert!(ready["replica"].is_string());
        Self {
            child,
            output,
            id: 0,
            replica: ready["replica"].clone(),
            local_branch_integration: ready["local_branch_integration"].as_bool().unwrap(),
            structured_replay: ready["structured_replay"].as_bool().unwrap(),
            branch_delete: ready["branch_delete"].as_bool().unwrap(),
            preview_url: ready["web_preview_url"].as_str().map(str::to_owned),
        }
    }

    fn send(&mut self, request: Value) {
        self.id += 1;
        let bytes = serde_json::to_vec(&json!({
            "version":1, "id":self.id, "request":request
        }))
        .unwrap();
        let input = self.child.stdin.as_mut().unwrap();
        input
            .write_all(&(bytes.len() as u32).to_be_bytes())
            .unwrap();
        input.write_all(&bytes).unwrap();
        input.flush().unwrap();
    }

    fn call(&mut self, request: Value) -> Value {
        self.send(request);
        let response = receive(&mut self.output);
        assert_eq!(response["version"], 1);
        assert_eq!(response["id"], self.id);
        response
    }

    fn ok(&mut self, request: Value) -> Value {
        let response = self.call(request);
        assert_eq!(response["ok"], true, "{response}");
        response["result"].clone()
    }

    fn refuse(&mut self, request: Value, code: &str) {
        let response = self.call(request);
        assert_eq!(response["ok"], false, "{response}");
        assert_eq!(response["terminal"], false, "{response}");
        assert_eq!(response["code"], code, "{response}");
    }

    fn shutdown(mut self) {
        self.ok(json!({"op":"shutdown"}));
        assert!(self.child.wait().unwrap().success());
        assert_eq!(self.output.read(&mut [0]).unwrap(), 0);
    }
}

fn receive(input: &mut impl Read) -> Value {
    let mut header = [0; 4];
    input.read_exact(&mut header).unwrap();
    let len = u32::from_be_bytes(header) as usize;
    assert!((1..=8 << 20).contains(&len));
    let mut body = vec![0; len];
    input.read_exact(&mut body).unwrap();
    serde_json::from_slice(&body).unwrap()
}

fn batch(base: Value, declaration: &Value, key: &[u8], transaction: u8) -> Value {
    json!({
        "base":base, "declaration":declaration,
        "transaction":TransactionId::from_bytes([transaction;16]), "message":"Save editor batch",
        "changes":[{"namespace":b"elements","key":key,"expected_blob":null,"value":[7, 8]}]
    })
}

fn projection_stream(declaration: &AdapterDeclaration, records: &[&[u8]]) -> Vec<u8> {
    let declaration = codec::encode_declaration(declaration, &mut context()).unwrap();
    let mut stream = b"BIMVPRJ1".to_vec();
    stream.extend_from_slice(&u32::try_from(declaration.len()).unwrap().to_be_bytes());
    stream.extend_from_slice(&declaration);
    stream.extend_from_slice(&u64::try_from(records.len()).unwrap().to_be_bytes());
    for record in records {
        stream.extend_from_slice(&u32::try_from(record.len()).unwrap().to_be_bytes());
        stream.extend_from_slice(record);
    }
    stream
}

#[test]
fn editor_web_preview_reads_new_commits_and_closes_with_the_editor() {
    use std::net::{SocketAddr, TcpStream};

    let fixture = Fixture::new(true);
    let editor = Editor::start(&fixture, &["--edit-branch", "main"]);
    assert!(editor.preview_url.is_none());
    editor.shutdown();

    let mut editor = Editor::start(&fixture, &["--edit-branch", "main", "--web-preview"]);
    let url = editor.preview_url.take().unwrap();
    let (host, token) = url
        .strip_prefix("http://")
        .unwrap()
        .split_once("/#")
        .unwrap();
    let address = host.parse::<SocketAddr>().unwrap();
    assert_eq!(address.ip(), std::net::Ipv4Addr::LOCALHOST);
    let connect = || {
        let stream = TcpStream::connect_timeout(&address, Duration::from_secs(2)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(4)))
            .unwrap();
        stream
    };
    let get = |target: &str, headers: &str| {
        let mut stream = connect();
        write!(
            stream,
            "GET {target} HTTP/1.1\r\nHost: {host}\r\n{headers}\r\n"
        )
        .unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        response
    };
    assert!(get("/api/project", "").starts_with("HTTP/1.1 403"));
    let auth = format!("Authorization: Bearer {token}\r\n");
    let get_json = |target: &str| {
        let response = get(target, &auth);
        assert!(response.starts_with("HTTP/1.1 200"));
        serde_json::from_str::<Value>(response.split_once("\r\n\r\n").unwrap().1).unwrap()
    };
    let project = get_json("/api/project");
    assert_eq!(project["project"], json!(fixture.project));
    assert_eq!(project["write_comments"], false);
    assert_eq!(
        get_json("/api/branches")["branches"][0]["head"],
        json!(fixture.base)
    );

    let mut stream = connect();
    write!(
        stream,
        "POST /api/review-comment HTTP/1.1\r\nHost: {host}\r\n{auth}Origin: http://{host}\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{{}}"
    ).unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    assert!(response.starts_with("HTTP/1.1 405"));

    let session = editor.ok(json!({"op":"open_edit","revision":fixture.base}));
    let draft = batch(
        json!(fixture.base),
        &session["session"]["declaration"],
        b"new",
        99,
    );
    let prepared = editor.ok(json!({"op":"prepare_edit","batch":draft}));
    let revision =
        editor.ok(json!({"op":"commit_edit","token":prepared["token"]}))["receipt"]["revision"]
            .clone();
    assert_eq!(get_json("/api/branches")["branches"][0]["head"], revision);
    let history = get_json("/api/history?branch=main");
    assert_eq!(history["revisions"][0]["revision"], revision);
    assert_eq!(history["revisions"][1]["revision"], json!(fixture.base));

    let mut stalled = connect();
    stalled.write_all(b"GET / HTTP/1.1\r\n").unwrap();
    editor.shutdown();
    drop(stalled);
    assert!(TcpStream::connect_timeout(&address, Duration::from_millis(100)).is_err());

    let repo = Repository::open(&fixture.path).unwrap();
    assert_eq!(json!(repo.head("main").unwrap()), revision);
}

#[test]
fn import_projected_records_from_stdin_then_edit_and_compare() {
    let fixture = Fixture::new(true);
    let repo = Repository::open(&fixture.path).unwrap();
    repo.create_branch("projected", None).unwrap();
    drop(repo);

    let project = fixture.project.to_string();
    let run = |input: &[u8], transaction: u8, extra: &[&str]| -> Output {
        let mut child = Command::new(env!("CARGO_BIN_EXE_bimv"))
            .arg("import-records")
            .arg(&fixture.path)
            .args([
                "--project",
                &project,
                "--branch",
                "projected",
                "--transaction",
                &TransactionId::from_bytes([transaction; 16]).to_string(),
                "--message",
                "Import host projection",
            ])
            .args(extra)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let written = child.stdin.take().unwrap().write_all(input);
        let output = child.wait_with_output().unwrap();
        if let Err(error) = written {
            assert!(!output.status.success() && error.kind() == std::io::ErrorKind::BrokenPipe);
        }
        output
    };
    let success = |output: Output| {
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let response: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(response["ok"], true);
        response["result"]["receipt"].clone()
    };
    let reject = |output: Output| {
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        let response: Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(response["ok"], false);
    };
    let declaration = declaration(fixture.project, true);
    let record = codec::encode_record(
        RecordRef {
            address: address(b"imported"),
            value: b"host payload",
        },
        &mut context(),
    )
    .unwrap();
    let binary_record = codec::encode_record(
        RecordRef {
            address: RecordAddressRef {
                namespace: &[255],
                key: &[],
            },
            value: &[],
        },
        &mut context(),
    )
    .unwrap();
    let stream = projection_stream(&declaration, &[&record, &binary_record]);
    let mut trailing = stream.clone();
    trailing.push(0);
    reject(run(&stream[..stream.len() - 1], 2, &[]));
    reject(run(&trailing, 2, &[]));
    let mut foreign = declaration.clone();
    foreign.project = ProjectId::from_bytes([42; 16]);
    reject(run(&projection_stream(&foreign, &[&record]), 2, &[]));
    reject(run(
        &projection_stream(&declaration, &[&record, &record]),
        2,
        &[],
    ));
    let repo = Repository::open(&fixture.path).unwrap();
    assert_eq!(repo.head("projected").unwrap(), None);
    drop(repo);

    let resource_address = RecordAddressRef {
        namespace: b"resources",
        key: b"large-resource",
    };
    let resource = codec::encode_record(
        RecordRef {
            address: resource_address,
            value: &vec![0xA7; (1 << 20) + 1],
        },
        &mut context(),
    )
    .unwrap();
    let large_stream = projection_stream(&declaration, &[&record, &binary_record, &resource]);
    let default_refusal = run(&large_stream, 2, &[]);
    assert!(String::from_utf8_lossy(&default_refusal.stderr).contains("projection envelope bytes"));
    reject(default_refusal);
    let allowed = ["--max-envelope-bytes", "2097152"];
    let imported = success(run(&large_stream, 2, &allowed));
    assert_eq!(imported["replayed"], false);
    let revision = &imported["revision"];
    reject(run(&large_stream, 3, &allowed));
    reject(run(&projection_stream(&declaration, &[&record]), 2, &[]));

    let mut editor = Editor::start(&fixture, &["--edit-branch", "projected"]);
    let imported_element = codec::record_id(address(b"imported"), &mut context()).unwrap();
    let read = editor.ok(json!({"op":"read_value","revision":revision,"element":imported_element}));
    assert_eq!(read["value"], json!(record));
    let opened = editor.ok(json!({"op":"open_edit","revision":revision}));
    let draft = batch(
        revision.clone(),
        &opened["session"]["declaration"],
        b"local",
        4,
    );
    let token = editor.ok(json!({"op":"prepare_edit","batch":draft}))["token"].clone();
    let saved = editor.ok(json!({"op":"commit_edit","token":token}));
    let head = &saved["receipt"]["revision"];
    let diff = editor.ok(json!({"op":"compare","before":revision,"after":head}));
    assert_eq!(diff["report"]["added"], 1);
    assert_eq!(diff["report"]["changes"], 1);
    let local = codec::record_id(address(b"local"), &mut context()).unwrap();
    assert_eq!(diff["changes"][0]["element"], json!(local));
    editor.shutdown();

    let replayed = success(run(
        &projection_stream(&declaration, &[&binary_record, &resource, &record]),
        2,
        &allowed,
    ));
    assert_eq!(replayed["replayed"], true);
    assert_eq!(replayed["revision"], *revision);
    let repo = Repository::open(&fixture.path).unwrap();
    let current = repo.head("projected").unwrap().unwrap();
    assert_eq!(json!(current), *head);
    let resource_id = codec::record_id(resource_address, &mut context()).unwrap();
    assert_eq!(repo.value(current, resource_id).unwrap(), Some(resource));
    assert_eq!(repo.head("main").unwrap(), Some(fixture.base));
}

#[test]
fn editor_imports_a_large_batch_file_and_recovers_the_exact_receipt() {
    let fixture = Fixture::new(true);
    let builder = tempfile::Builder::new();
    #[cfg(unix)]
    let builder = {
        use std::os::unix::fs::PermissionsExt;
        let mut builder = builder;
        builder.permissions(fs::Permissions::from_mode(0o700));
        builder
    };
    let inbox = builder.tempdir_in(fixture._directory.path()).unwrap();
    let options = [
        "--edit-branch",
        "main",
        "--edit-batch-inbox",
        inbox.path().to_str().unwrap(),
        "--edit-batch-max-envelope-bytes",
        "4194304",
    ];
    use bimv_editor_client::{EditRecovery, EditTarget, EditorClient, Error as ClientError};
    let repo = Repository::open(&fixture.path).unwrap();
    let target = EditTarget {
        project: fixture.project,
        replica: repo.physical_replica_id().unwrap(),
        branch: "main".into(),
    };
    drop(repo);
    let spawn = || {
        fixture
            .command(fixture.project)
            .args(options)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap()
    };
    let mut child = spawn();
    let disconnect = Rc::new(Cell::new(false));
    let input = DisconnectReader {
        input: child.stdout.take().unwrap(),
        disconnect: Rc::clone(&disconnect),
    };
    let mut client =
        EditorClient::connect(input, child.stdin.take().unwrap(), target.clone()).unwrap();
    assert_eq!(
        client.edit_batch_file_limits().unwrap().max_envelope_bytes,
        4 << 20
    );
    let session = client.open_edit(fixture.base).unwrap();
    let payload = vec![0xA7u8; 3 << 20];
    let mut change = bimv_core::adapter::RecordBatch {
        project: fixture.project,
        branch: target.branch.clone(),
        base: fixture.base,
        declaration: session.declaration,
        transaction: TransactionId::from_bytes([55; 16]),
        changes: vec![bimv_core::adapter::RecordChange {
            address: bimv_core::adapter::RecordAddress {
                namespace: b"elements".to_vec(),
                key: b"large-resource".to_vec(),
            },
            expected_blob: None,
            value: Some(payload.clone()),
        }],
        message: "Save large resource".into(),
    };
    let row = &mut change.changes[0];
    let overhead = bimv_core::adapter::codec::record_envelope_len(
        row.address.namespace.len(),
        row.address.key.len(),
        0,
    )
    .unwrap();
    row.value
        .as_mut()
        .unwrap()
        .resize((4 << 20) - overhead + 1, 0xA7);
    let mut rejected = Vec::new();
    assert!(matches!(
        client.write_edit_batch_file(&change, &mut rejected),
        Err(bimv_editor_client::Error::Input(
            "editor record exceeds envelope size"
        ))
    ));
    assert!(rejected.is_empty());
    change.changes[0]
        .value
        .as_mut()
        .unwrap()
        .truncate(payload.len());

    let mut temporary = tempfile::NamedTempFile::new_in(inbox.path()).unwrap();
    let file = client
        .write_edit_batch_file(&change, temporary.as_file_mut())
        .unwrap();
    let bytes = fs::read(temporary.path()).unwrap();
    assert!(bytes.len() > 8 << 20);
    assert_eq!(file.digest(), ContentId::hash(&bytes));
    let (buffered_file, buffered_bytes) = client.encode_edit_batch_file(&change).unwrap();
    assert_eq!(buffered_file, file);
    assert_eq!(buffered_bytes, bytes);
    let path = inbox.path().join(file.filename());
    assert!(matches!(
        client.prepare_edit_file(&file),
        Err(bimv_editor_client::Error::Remote {
            terminal: false,
            ..
        })
    ));
    fs::write(&path, b"wrong bytes").unwrap();
    assert!(matches!(
        client.prepare_edit_file(&file),
        Err(bimv_editor_client::Error::Remote {
            terminal: false,
            ..
        })
    ));
    // A valid but differently encoded batch still fails the exact-byte check.
    let mut different = bytes.clone();
    different.push(b' ');
    fs::write(&path, different).unwrap();
    assert!(matches!(
        client.prepare_edit_file(&file),
        Err(ClientError::Remote { message, terminal: false, .. })
            if message.contains("digest mismatch")
    ));
    fs::remove_file(&path).unwrap();
    temporary.persist_noclobber(&path).unwrap();
    client.prepare_edit_file(&file).unwrap();
    disconnect.set(true);
    assert!(matches!(
        client.commit_edit(),
        Err(ClientError::Transport(_))
    ));
    assert!(matches!(client.head(), Err(ClientError::Closed)));
    drop(client);
    child.wait().unwrap();
    let repo = Repository::open(&fixture.path).unwrap();
    let revision = repo.head("main").unwrap().unwrap();
    assert_ne!(revision, fixture.base);
    drop(repo);

    let mut child = spawn();
    let mut client = EditorClient::connect(
        child.stdout.take().unwrap(),
        child.stdin.take().unwrap(),
        target,
    )
    .unwrap();
    assert!(client.background_recover_edit_file_available());
    assert!(client.try_head_available());
    assert!(client.try_received_branches_available());
    assert!(
        client
            .try_received_branches(None, 1)
            .unwrap()
            .branches
            .is_empty()
    );
    assert_eq!(client.try_head().unwrap(), Some(revision));
    let job = client.start_recover_edit_file(&file).unwrap();
    assert_eq!(client.head().unwrap(), Some(revision));
    let started = Instant::now();
    loop {
        match client.poll_recover_edit(job).unwrap().state {
            EditRecovery::Running => {
                assert!(started.elapsed() < Duration::from_secs(30));
                std::thread::sleep(Duration::from_millis(5));
            }
            EditRecovery::Recovered(recovered) => {
                let receipt = recovered.receipt.unwrap();
                assert_eq!(receipt.revision, revision);
                assert!(receipt.replayed);
                break;
            }
            other => panic!("unexpected batch file recovery state: {other:?}"),
        }
    }
    assert_eq!(
        client
            .recover_edit_file(&file)
            .unwrap()
            .receipt
            .unwrap()
            .revision,
        revision,
    );
    client.shutdown().unwrap();
    assert!(child.wait().unwrap().success());
    assert_eq!(fs::read(path).unwrap(), bytes);
    let repo = Repository::open(&fixture.path).unwrap();
    let id = codec::record_id(address(b"large-resource"), &mut context()).unwrap();
    let expected = codec::encode_record(
        RecordRef {
            address: address(b"large-resource"),
            value: &payload,
        },
        &mut context(),
    )
    .unwrap();
    assert_eq!(repo.value(revision, id).unwrap(), Some(expected));
}

#[test]
fn staged_initial_import_flushes_multiple_disk_index_batches() {
    let fixture = Fixture::new(true);
    let repo = Repository::open(&fixture.path).unwrap();
    repo.create_branch("bulk", None).unwrap();
    drop(repo);

    let declaration = declaration(fixture.project, true);
    let records: Vec<Vec<u8>> = (0..4100u32)
        .map(|index| {
            codec::encode_record(
                RecordRef {
                    address: RecordAddressRef {
                        namespace: b"elements",
                        key: &index.to_be_bytes(),
                    },
                    value: &index.to_be_bytes(),
                },
                &mut context(),
            )
            .unwrap()
        })
        .collect();
    let references: Vec<&[u8]> = records.iter().map(Vec::as_slice).collect();
    let input = projection_stream(&declaration, &references);
    let mut child = Command::new(env!("CARGO_BIN_EXE_bimv"))
        .arg("import-records")
        .arg(&fixture.path)
        .args([
            "--project",
            &fixture.project.to_string(),
            "--branch",
            "bulk",
            "--transaction",
            &TransactionId::from_bytes([61; 16]).to_string(),
            "--message",
            "Import staged batch fixture",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(&input).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let response: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(response["ok"], true);
    let revision: ContentId =
        serde_json::from_value(response["result"]["receipt"]["revision"].clone()).unwrap();
    let repo = Repository::open(&fixture.path).unwrap();
    for index in [0u32, 4095, 4096, 4099] {
        let address = RecordAddressRef {
            namespace: b"elements",
            key: &index.to_be_bytes(),
        };
        let element = codec::record_id(address, &mut context()).unwrap();
        assert_eq!(
            repo.value(revision, element).unwrap(),
            Some(records[index as usize].clone())
        );
    }

    let snapshot = NativeRecordSnapshot::open(&repo, revision, &mut context()).unwrap();
    let mut cx = context();
    let mut replacement = StagedRecordSave::new(&fixture.path, 1 << 20, 4100, &cx).unwrap();
    for index in 0..4100u32 {
        replacement
            .record(
                RecordRef {
                    address: RecordAddressRef {
                        namespace: b"elements",
                        key: &index.to_be_bytes(),
                    },
                    value: &(index + 1).to_be_bytes(),
                },
                &mut cx,
            )
            .unwrap();
    }
    let replaced = replacement
        .replace(
            &snapshot,
            "bulk",
            TransactionId::from_bytes([65; 16]),
            "Replace all staged records",
            &mut cx,
        )
        .unwrap()
        .unwrap();
    for index in [0u32, 4095, 4096, 4099] {
        let address = RecordAddressRef {
            namespace: b"elements",
            key: &index.to_be_bytes(),
        };
        let element = codec::record_id(address, &mut context()).unwrap();
        let value = codec::encode_record(
            RecordRef {
                address,
                value: &(index + 1).to_be_bytes(),
            },
            &mut context(),
        )
        .unwrap();
        assert_eq!(repo.value(replaced.revision, element).unwrap(), Some(value));
    }
}

#[test]
fn staged_initial_import_releases_owned_staging_on_success_and_refusal() {
    let fixture = Fixture::new(true);
    let repository = Repository::open(&fixture.path).unwrap();
    repository.create_branch("staged-import", None).unwrap();
    repository.create_branch("staged-refused", None).unwrap();
    let declaration = declaration(fixture.project, true);

    let mut cx = context();
    let mut staged = StagedRecordSave::new(&fixture.path, 1 << 20, 2, &cx).unwrap();
    staged
        .record(
            RecordRef {
                address: address(b"new"),
                value: b"value",
            },
            &mut cx,
        )
        .unwrap();
    staged
        .import(
            &repository,
            &ImportModel {
                branch: "staged-import",
                transaction: TransactionId::from_bytes([70; 16]),
                declaration: &declaration,
                message: "Staged import",
            },
            &mut cx,
        )
        .unwrap();
    assert_eq!(cx.work().staging_bytes, 0);

    let mut cx = context();
    let mut staged = StagedRecordSave::new(&fixture.path, 1 << 20, 2, &cx).unwrap();
    let record = RecordRef {
        address: address(b"duplicate"),
        value: b"value",
    };
    staged.record(record, &mut cx).unwrap();
    assert!(staged.record(record, &mut cx).is_err());
    assert!(
        staged
            .import(
                &repository,
                &ImportModel {
                    branch: "staged-refused",
                    transaction: TransactionId::from_bytes([71; 16]),
                    declaration: &declaration,
                    message: "Refused staged import",
                },
                &mut cx,
            )
            .is_err()
    );
    assert_eq!(cx.work().staging_bytes, 0);
}

#[test]
fn staged_replace_builds_a_sparse_disk_delta_and_replays_it_exactly() {
    let fixture = Fixture::new(true);
    let repository = Repository::open(&fixture.path).unwrap();
    let removed = codec::record_id(address(b"remove"), &mut context()).unwrap();
    let base = repository
        .commit(&CommitRequest {
            branch: "main".into(),
            transaction: TransactionId::from_bytes([62; 16]),
            expected_head: Some(fixture.base),
            changes: vec![Change {
                element: removed,
                expected: None,
                value: Some(
                    codec::encode_record(
                        RecordRef {
                            address: address(b"remove"),
                            value: b"remove me",
                        },
                        &mut context(),
                    )
                    .unwrap(),
                ),
            }],
            message: "Add a replace fixture record".into(),
        })
        .unwrap()
        .revision;
    let snapshot = NativeRecordSnapshot::open(&repository, base, &mut context()).unwrap();

    let mut cx = context();
    let mut unchanged = StagedRecordSave::new(&fixture.path, 1 << 20, 2, &cx).unwrap();
    unchanged
        .record(
            RecordRef {
                address: address(b"base"),
                value: b"original",
            },
            &mut cx,
        )
        .unwrap();
    unchanged
        .record(
            RecordRef {
                address: address(b"remove"),
                value: b"remove me",
            },
            &mut cx,
        )
        .unwrap();
    assert!(
        unchanged
            .replace(
                &snapshot,
                "main",
                TransactionId::from_bytes([64; 16]),
                "No-op replacement",
                &mut cx,
            )
            .unwrap()
            .is_none()
    );
    assert_eq!(cx.work().staging_bytes, 0);

    let mut cx = context();
    let mut staged = StagedRecordSave::new(&fixture.path, 1 << 20, 2, &cx).unwrap();
    staged
        .record(
            RecordRef {
                address: address(b"base"),
                value: b"updated",
            },
            &mut cx,
        )
        .unwrap();
    staged
        .record(
            RecordRef {
                address: address(b"added"),
                value: b"new value",
            },
            &mut cx,
        )
        .unwrap();
    let transaction = TransactionId::from_bytes([63; 16]);
    let receipt = staged
        .replace(
            &snapshot,
            "main",
            transaction,
            "Replace the complete model projection",
            &mut cx,
        )
        .unwrap()
        .unwrap();
    assert_eq!(cx.work().staging_bytes, 0);
    let expected_head = receipt.revision;
    let new = codec::record_id(address(b"added"), &mut context()).unwrap();
    let base_id = codec::record_id(address(b"base"), &mut context()).unwrap();
    assert_eq!(
        repository.value(expected_head, base_id).unwrap(),
        Some(
            codec::encode_record(
                RecordRef {
                    address: address(b"base"),
                    value: b"updated",
                },
                &mut context(),
            )
            .unwrap()
        )
    );
    assert!(repository.value(expected_head, removed).unwrap().is_none());
    assert_eq!(
        repository.value(expected_head, new).unwrap(),
        Some(
            codec::encode_record(
                RecordRef {
                    address: address(b"added"),
                    value: b"new value",
                },
                &mut context(),
            )
            .unwrap()
        )
    );

    let mut cx = context();
    let mut replay = StagedRecordSave::new(&fixture.path, 1 << 20, 2, &cx).unwrap();
    replay
        .record(
            RecordRef {
                address: address(b"base"),
                value: b"updated",
            },
            &mut cx,
        )
        .unwrap();
    replay
        .record(
            RecordRef {
                address: address(b"added"),
                value: b"new value",
            },
            &mut cx,
        )
        .unwrap();
    let replayed = replay
        .replace(
            &snapshot,
            "main",
            transaction,
            "Replace the complete model projection",
            &mut cx,
        )
        .unwrap()
        .unwrap();
    assert!(replayed.replayed);
    assert_eq!(replayed.revision, expected_head);
    assert_eq!(cx.work().staging_bytes, 0);
}

#[test]
fn exact_revision_declarations_guard_background_overlay_comparisons() {
    let fixture = Fixture::new(true);
    let repo = Repository::open(&fixture.path).unwrap();
    let archived = declaration(fixture.project, true);
    let archived_bytes = codec::encode_declaration(&archived, &mut context()).unwrap();
    let archived_id = ContentId::hash(&archived_bytes);
    let matching = conflicting_edit(&repo, "main", fixture.base, 4);
    let mut current = archived.clone();
    current.descriptor.implementation_version = "2".into();
    current.descriptor.projection_version = 2;
    current.descriptor.references = ReferenceCoverage::Partial;
    let fingerprint = ContentId::hash(b"reference fields from the test host");
    current.descriptor.reference_schema = Some(ReferenceSchema {
        name: "test-schema".into(),
        version: 3,
        fingerprint,
        scope: "declared fields".into(),
    });
    let current_bytes = codec::encode_declaration(&current, &mut context()).unwrap();
    let current_id = ContentId::hash(&current_bytes);
    let working = repo
        .commit(&CommitRequest {
            branch: "main".into(),
            expected_head: Some(matching),
            transaction: TransactionId::from_bytes([2; 16]),
            changes: vec![Change {
                element: codec::manifest_id(),
                expected: Some(Repository::blob_id(&archived_bytes)),
                value: Some(current_bytes),
            }],
            message: "Update the host declaration".into(),
        })
        .unwrap()
        .revision;
    repo.create_branch("raw", None).unwrap();
    let raw = repo
        .commit(&CommitRequest {
            branch: "raw".into(),
            expected_head: None,
            transaction: TransactionId::from_bytes([3; 16]),
            changes: vec![Change {
                element: ElementId::from_bytes([7; 16]),
                expected: None,
                value: Some(b"raw draft data".to_vec()),
            }],
            message: "Save a draft without an adapter".into(),
        })
        .unwrap()
        .revision;
    let mut archive_only = archived.clone();
    archive_only.descriptor.identity = IdentityKind::RepresentationOnly;
    archive_only.descriptor.incremental = false;
    let archive_only_bytes = codec::encode_declaration(&archive_only, &mut context()).unwrap();
    let archive_only_id = ContentId::hash(&archive_only_bytes);
    repo.create_branch("archive", None).unwrap();
    let representation = repo
        .commit(&CommitRequest {
            branch: "archive".into(),
            expected_head: None,
            transaction: TransactionId::from_bytes([5; 16]),
            changes: vec![Change {
                element: codec::manifest_id(),
                expected: None,
                value: Some(archive_only_bytes),
            }],
            message: "Archive without object identity".into(),
        })
        .unwrap()
        .revision;
    drop(repo);

    let mut editor = Editor::start(&fixture, &[]);
    let get = |editor: &mut Editor, revision| {
        editor.ok(json!({"op":"revision_declaration","revision":revision}))
    };
    let saved = get(&mut editor, fixture.base);
    assert_eq!(saved["revision"], json!(fixture.base));
    assert_eq!(saved["declaration_id"], json!(archived_id));
    assert_eq!(saved["declaration"]["descriptor"]["projection_version"], 1);
    assert_eq!(
        saved["declaration"]["descriptor"]["references"],
        "not_inspected"
    );
    assert!(saved["declaration"]["descriptor"]["reference_schema"].is_null());
    assert_eq!(
        get(&mut editor, working),
        json!({
            "revision":working,"declaration_id":current_id,"declaration":{
                "project":fixture.project,"lineage":current.lineage,"descriptor":{
                    "adapter_id":"it.bimopen.versions.test.editor","implementation_version":"2",
                    "contract_version":1,"projection_version":2,"payload_read_version":1,
                    "payload_write_version":1,"identity":"permanent_birth",
                    "identity_scheme":"fixture-permanent-id","identity_version":1,
                    "reconstruction":"exact_records","reference_schema":{
                        "name":"test-schema","version":3,"fingerprint":fingerprint,
                        "scope":"declared fields"
                    },"references":"partial","descriptions":false,"incremental":true,
                    "candidate_validation":false,"incremental_validation":false,
                    "field_merge_proposals":false
                }
            }
        })
    );
    assert_eq!(
        get(&mut editor, raw),
        json!({"revision":raw,"declaration_id":null,"declaration":null})
    );

    let overlay = |before, after, declaration_id| json!({"op":"compare_overlay_start","before":before,"after":after,"declaration_id":declaration_id});
    editor.refuse(overlay(fixture.base, matching, current_id), "invalid");
    editor.refuse(overlay(fixture.base, raw, archived_id), "invalid");
    editor.refuse(overlay(fixture.base, working, archived_id), "invalid");
    let base_element = codec::record_id(address(b"base"), &mut context()).unwrap();
    editor.refuse(
        json!({"op":"compare_overlay_selection","before":fixture.base,"after":working,
               "declaration_id":archived_id,"elements":[base_element]}),
        "invalid",
    );
    assert_eq!(
        get(&mut editor, representation)["declaration_id"],
        json!(archive_only_id)
    );
    editor.refuse(
        overlay(representation, representation, archive_only_id),
        "invalid",
    );
    let accepted = editor.ok(overlay(fixture.base, matching, archived_id));
    let job = &accepted["job"];
    let started = Instant::now();
    let ready = loop {
        let state = editor.ok(json!({"op":"compare_poll","job":job,"offset":0,"limit":2}));
        if state["state"] != "running" {
            break state;
        }
        assert!(started.elapsed() < Duration::from_secs(10), "{state}");
        std::thread::sleep(Duration::from_millis(2));
    };
    assert_eq!(ready["state"], "ready", "{ready}");
    assert_eq!(ready["page"]["total_changes"], 2);
    assert_eq!(ready["page"]["report"]["added"], 1);
    assert_eq!(ready["page"]["report"]["modified"], 1);
    assert!(ready["page"]["next_offset"].is_null());
    editor.ok(json!({"op":"compare_discard","job":job}));
    editor.shutdown();
}

#[test]
fn overlay_selection_returns_only_changes_in_input_order() {
    let fixture = Fixture::new(true);
    let repo = Repository::open(&fixture.path).unwrap();
    let archived = declaration(fixture.project, true);
    let declaration_id =
        ContentId::hash(&codec::encode_declaration(&archived, &mut context()).unwrap());
    let encode = |key: &[u8], value: &[u8]| {
        let address = address(key);
        let element = codec::record_id(address, &mut context()).unwrap();
        let bytes = codec::encode_record(RecordRef { address, value }, &mut context()).unwrap();
        (element, bytes)
    };
    let (updated, original) = encode(b"base", b"original");
    let (_, replacement) = encode(b"base", b"changed");
    let (removed, removed_value) = encode(b"removed", b"old value");
    let (unchanged, unchanged_value) = encode(b"unchanged", b"same value");
    let (added, added_value) = encode(b"added", b"");
    let absent = codec::record_id(address(b"absent"), &mut context()).unwrap();
    let commit = |base, mark, mut changes: Vec<Change>| {
        changes.sort_unstable_by_key(|change| change.element);
        repo.commit(&CommitRequest {
            branch: "main".into(),
            expected_head: Some(base),
            transaction: TransactionId::from_bytes([mark; 16]),
            changes,
            message: "Prepare overlay selection".into(),
        })
        .unwrap()
        .revision
    };
    let before = commit(
        fixture.base,
        2,
        vec![
            Change {
                element: removed,
                expected: None,
                value: Some(removed_value.clone()),
            },
            Change {
                element: unchanged,
                expected: None,
                value: Some(unchanged_value),
            },
        ],
    );
    let original_blob = Repository::blob_id(&original);
    let replacement_blob = Repository::blob_id(&replacement);
    let removed_blob = Repository::blob_id(&removed_value);
    let added_blob = Repository::blob_id(&added_value);
    let after = commit(
        before,
        3,
        vec![
            Change {
                element: updated,
                expected: Some(original_blob),
                value: Some(replacement),
            },
            Change {
                element: removed,
                expected: Some(removed_blob),
                value: None,
            },
            Change {
                element: added,
                expected: None,
                value: Some(added_value),
            },
        ],
    );
    drop(repo);

    let mut editor = Editor::start(&fixture, &[]);
    let selection = |elements: &[ElementId]| {
        json!({"op":"compare_overlay_selection","before":before,"after":after,
               "declaration_id":declaration_id,"elements":elements})
    };
    let mut changes = [
        (added, None, Some(added_blob)),
        (removed, Some(removed_blob), None),
        (updated, Some(original_blob), Some(replacement_blob)),
    ];
    changes.sort_unstable_by_key(|change| std::cmp::Reverse(change.0));
    let elements = [absent, changes[0].0, unchanged, changes[1].0, changes[2].0];
    let rows = changes
        .map(|(element, before, after)| json!({"element":element,"before":before,"after":after}));
    assert_eq!(
        editor.ok(selection(&elements)),
        json!({"before":before,"after":after,"changes":rows})
    );
    assert_eq!(
        editor.ok(selection(&[absent])),
        json!({"before":before,"after":after,"changes":[]})
    );
    assert_eq!(
        editor.ok(selection(&[changes[0].0; 256]))["changes"],
        json!(vec![rows[0].clone(); 256])
    );
    editor.refuse(selection(&[]), "limit");
    editor.refuse(selection(&[added; 257]), "limit");
    editor.refuse(selection(&[codec::manifest_id()]), "invalid");
    editor.shutdown();
}

#[test]
fn background_compare_pages_large_results_and_keeps_the_working_branch_writable() {
    let fixture = Fixture::new(true);
    let repo = Repository::open(&fixture.path).unwrap();
    repo.create_branch("comparison", Some(fixture.base))
        .unwrap();
    let mut cx = context();
    let mut changes: Vec<_> = (0_u32..8192)
        .map(|key| {
            let key = key.to_be_bytes();
            let address = address(&key);
            let element = codec::record_id(address, &mut cx).unwrap();
            let value = codec::encode_record(
                RecordRef {
                    address,
                    value: &key,
                },
                &mut cx,
            )
            .unwrap();
            Change {
                element,
                expected: None,
                value: Some(value),
            }
        })
        .collect();
    changes.sort_unstable_by_key(|change| change.element);
    let expected: Vec<_> = changes.iter().map(|change| json!({
        "element":change.element,"before":null,"after":Repository::blob_id(change.value.as_deref().unwrap())
    })).collect();
    let after = repo
        .commit(&CommitRequest {
            branch: "comparison".into(),
            expected_head: Some(fixture.base),
            transaction: TransactionId::from_bytes([2; 16]),
            changes,
            message: "Create large comparison fixture".into(),
        })
        .unwrap()
        .revision;
    drop(repo);

    let mut editor = Editor::start(&fixture, &["--edit-branch", "main"]);
    editor.refuse(
        json!({"op":"compare","before":fixture.base,"after":after}),
        "limit",
    );
    let start = json!({"op":"compare_start","before":fixture.base,"after":after});
    let started = editor.ok(start.clone());
    let job = &started["job"];
    assert_eq!(started["state"], "running");
    assert_eq!(started["before"], json!(fixture.base));
    assert_eq!(started["after"], json!(after));
    editor.refuse(start.clone(), "invalid");
    let opened = editor.ok(json!({"op":"open_edit","revision":fixture.base}));
    let draft = batch(
        json!(fixture.base),
        &opened["session"]["declaration"],
        b"local",
        3,
    );
    let token = editor.ok(json!({"op":"prepare_edit","batch":draft}))["token"].clone();
    let local = editor.ok(json!({"op":"commit_edit","token":token}))["receipt"]["revision"].clone();
    let wait = |editor: &mut Editor, job: &Value| {
        let started = Instant::now();
        loop {
            let state = editor.ok(json!({"op":"compare_poll","job":job,"offset":0,"limit":1024}));
            if state["state"] != "running" && state["state"] != "cancelling" {
                return state;
            }
            assert!(started.elapsed() < Duration::from_secs(10), "{state}");
            std::thread::sleep(Duration::from_millis(2));
        }
    };
    let mut page = wait(&mut editor, job);
    assert_eq!(page["state"], "ready", "{page}");
    let mut changes = Vec::new();
    loop {
        assert_eq!(page["page"]["total_changes"], 8192);
        changes.extend(page["page"]["changes"].as_array().unwrap().iter().cloned());
        let next = &page["page"]["next_offset"];
        if next.is_null() {
            break;
        }
        page = editor.ok(json!({"op":"compare_poll","job":job,"offset":next,"limit":1024}));
    }
    assert_eq!(changes, expected);
    assert_eq!(
        editor.ok(json!({"op":"head","branch":"main"}))["head"],
        local
    );
    assert_eq!(
        editor.ok(json!({"op":"head","branch":"comparison"}))["head"],
        json!(after)
    );
    editor.ok(json!({"op":"compare_discard","job":job}));
    editor.refuse(
        json!({"op":"compare_poll","job":job,"offset":0,"limit":1}),
        "invalid",
    );

    let failed = editor.ok(json!({
        "op":"compare_start","before":fixture.base,"after":ContentId::hash(b"unknown")
    }));
    let failed_job = &failed["job"];
    let failed = wait(&mut editor, failed_job);
    assert_eq!(failed["state"], "failed");
    assert_eq!(failed["failure"]["code"], "missing_object");
    assert!(failed["page"].is_null());
    editor.ok(json!({"op":"compare_discard","job":failed_job}));
    editor.ok(start);
    editor.shutdown();
}

#[test]
fn comparison_values_are_read_in_bounded_pages_from_each_exact_revision() {
    let fixture = Fixture::new(true);
    let repo = Repository::open(&fixture.path).unwrap();
    let mut cx = context();
    let removed = codec::record_id(address(b"base"), &mut cx).unwrap();
    let original = repo
        .value_bounded(fixture.base, removed, 1024)
        .unwrap()
        .unwrap();
    let added = ElementId::from_bytes([1; 16]);
    let dependency = ElementId::from_bytes([2; 16]);
    let absent = ElementId::from_bytes([3; 16]);
    let large = vec![255; 600 * 1024];
    let commit = |base, mark, mut changes: Vec<Change>| {
        changes.sort_unstable_by_key(|change| change.element);
        repo.commit(&CommitRequest {
            branch: "alternate".into(),
            expected_head: Some(base),
            transaction: TransactionId::from_bytes([mark; 16]),
            message: "Prepare comparison contexts".into(),
            changes,
        })
        .unwrap()
        .revision
    };
    repo.create_branch("alternate", Some(fixture.base)).unwrap();
    let before = commit(
        fixture.base,
        2,
        vec![Change {
            element: dependency,
            expected: None,
            value: Some(large.clone()),
        }],
    );
    let after = commit(
        before,
        3,
        vec![
            Change {
                element: removed,
                expected: Some(Repository::blob_id(&original)),
                value: None,
            },
            Change {
                element: added,
                expected: None,
                value: Some(Vec::new()),
            },
        ],
    );
    drop(repo);

    let mut editor = Editor::start(&fixture, &["--edit-branch", "main"]);
    let compare = editor.ok(json!({"op":"compare","before":before,"after":after}));
    assert_eq!(compare["report"]["added"], 1);
    assert_eq!(compare["report"]["removed"], 1);
    assert_eq!(compare["report"]["changes"], 2);
    let read = |editor: &mut Editor, revision, elements: &[ElementId]| {
        let result = editor.ok(json!({"op":"read_values","revision":revision,"elements":elements}));
        assert_eq!(result["revision"], json!(revision));
        result
    };
    let old = read(&mut editor, before, &[removed, added]);
    assert_eq!(
        old["values"],
        json!([
            {"element":removed,"blob":Repository::blob_id(&original),"value":original},
            {"element":added,"blob":null,"value":null}
        ])
    );
    let requested = [removed, added, dependency, absent, dependency];
    let new = read(&mut editor, after, &requested);
    assert_eq!(new["next_index"], 4);
    assert_eq!(
        new["values"][0],
        json!({"element":removed,"blob":null,"value":null})
    );
    assert_eq!(
        new["values"][1],
        json!({
            "element":added,"blob":Repository::blob_id(&[]),"value":[]
        })
    );
    assert_eq!(new["values"][2]["element"], json!(dependency));
    assert_eq!(new["values"][2]["blob"], json!(Repository::blob_id(&large)));
    assert_eq!(
        serde_json::from_value::<Vec<u8>>(new["values"][2]["value"].clone()).unwrap(),
        large
    );
    assert_eq!(
        new["values"][3],
        json!({"element":absent,"blob":null,"value":null})
    );
    let offset = new["next_index"].as_u64().unwrap() as usize;
    let next = read(&mut editor, after, &requested[offset..]);
    assert!(next["next_index"].is_null());
    assert_eq!(next["values"][0], new["values"][2]);
    editor.refuse(
        json!({"op":"read_values","revision":after,"elements":[]}),
        "limit",
    );
    editor.refuse(
        json!({"op":"read_values","revision":after,"elements":vec![added;257]}),
        "limit",
    );
    assert_eq!(
        editor.ok(json!({"op":"head","branch":"main"}))["head"],
        json!(fixture.base)
    );
    editor.shutdown();
}

#[test]
fn rust_editor_client_previews_applies_and_retries_revert() {
    use bimv_editor_client::{
        EditTarget, EditorClient, RecordHistoryChange, RevertSelection, RevertStatus,
    };

    let fixture = Fixture::new(true);
    let repo = Repository::open(&fixture.path).unwrap();
    let revision = conflicting_edit(&repo, "main", fixture.base, 2);
    let target = EditTarget {
        project: fixture.project,
        replica: repo.physical_replica_id().unwrap(),
        branch: "main".into(),
    };
    drop(repo);
    let mut child = fixture
        .command(fixture.project)
        .args(["--edit-branch", "main"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut client = EditorClient::connect(
        child.stdout.take().unwrap(),
        child.stdin.take().unwrap(),
        target,
    )
    .unwrap();

    assert!(client.local_revert_available());
    let selection = RevertSelection {
        revision,
        expected_head: revision,
        mainline: None,
    };
    let plan = client.preview_revert(selection).unwrap();
    assert_eq!(plan.parent, Some(fixture.base));
    assert_eq!(plan.records.len(), 2);
    assert!(
        plan.records
            .iter()
            .all(|record| record.status == RevertStatus::Apply)
    );
    assert_eq!(client.head().unwrap(), Some(revision));

    let transaction = TransactionId::from_bytes([7; 16]);
    assert!(matches!(
        client.apply_revert(selection, transaction, "Compensate draft", false),
        Err(bimv_editor_client::Error::Input(_))
    ));
    assert_eq!(client.head().unwrap(), Some(revision));
    let first = client
        .apply_revert(selection, transaction, "Compensate draft", true)
        .unwrap();
    assert!(!first.receipt.replayed);
    assert_ne!(first.receipt.revision, revision);
    let replay = client
        .apply_revert(selection, transaction, "Compensate draft", true)
        .unwrap();
    assert!(replay.receipt.replayed);
    assert_eq!(replay.receipt.revision, first.receipt.revision);
    assert_eq!(client.head().unwrap(), Some(first.receipt.revision));
    let tip = first.receipt.revision;
    let element = codec::record_id(address(b"new"), &mut context()).unwrap();
    let removed = client.record_history(tip, element, 0, 1, 1).unwrap();
    assert_eq!(
        removed.scan.rows[0].edges[0].change,
        RecordHistoryChange::Removed
    );
    let added = client
        .record_history(tip, element, removed.next_offset.unwrap(), 1, 1)
        .unwrap();
    assert_eq!(added.scan.rows[0].revision, revision);
    assert_eq!(
        added.scan.rows[0].edges[0].change,
        RecordHistoryChange::Added
    );
    let root = client
        .record_history(tip, element, added.next_offset.unwrap(), 1, 1)
        .unwrap();
    assert_eq!(root.scan.scanned, 1);
    assert!(root.scan.rows.is_empty());
    assert_eq!(root.next_offset, None);
    client.shutdown().unwrap();
    assert!(child.wait().unwrap().success());
}

#[test]
fn editor_revert_preserves_later_edits_and_recovers_exact_receipts() {
    let fixture = Fixture::new(true);
    let mut editor = Editor::start(&fixture, &["--edit-branch", "main"]);
    let opened = editor.ok(json!({"op":"open_edit","revision":fixture.base}));
    let declaration = &opened["session"]["declaration"];
    let save = |editor: &mut Editor, base: Value, key: &[u8], mark: u8| {
        let batch = batch(base, declaration, key, mark);
        let token = editor.ok(json!({"op":"prepare_edit","batch":batch}))["token"].clone();
        let revision =
            editor.ok(json!({"op":"commit_edit","token":token}))["receipt"]["revision"].clone();
        editor.ok(json!({"op":"discard_edit","token":token}));
        revision
    };
    let first = save(&mut editor, json!(fixture.base), b"undo", 2);
    let stale = json!({"revision":first,"expected_head":first});
    assert_eq!(
        editor.ok(json!({"op":"revert_preview","selection":stale}))["plan"]["records"][0]["status"],
        "apply"
    );
    let later = save(&mut editor, first.clone(), b"later", 3);
    let transaction = TransactionId::from_bytes([5; 16]);
    editor.refuse(
        json!({
            "op":"revert_apply","selection":stale,"transaction":transaction,"allow_unvalidated":true
        }),
        "head_changed",
    );
    let selection = json!({"revision":first,"expected_head":later});
    let preview = editor.ok(json!({"op":"revert_preview","selection":selection}));
    let removed = codec::record_id(address(b"undo"), &mut context()).unwrap();
    let retained = codec::record_id(address(b"later"), &mut context()).unwrap();
    assert_eq!(preview["plan"]["records"].as_array().unwrap().len(), 1);
    assert_eq!(preview["plan"]["records"][0]["element"], json!(removed));
    let apply = json!({
        "op":"revert_apply","selection":selection,"transaction":transaction,
        "message":"Undo a selected edit","allow_unvalidated":true
    });
    let pending = batch(later.clone(), declaration, b"unsaved", 4);
    let token = editor.ok(json!({"op":"prepare_edit","batch":pending}))["token"].clone();
    editor.refuse(apply.clone(), "invalid");
    editor.ok(json!({"op":"discard_edit","token":token}));
    let mut unconfirmed = apply.clone();
    unconfirmed["allow_unvalidated"] = json!(false);
    editor.refuse(unconfirmed, "invalid");
    let applied = editor.ok(apply.clone());
    let compensated = applied["receipt"]["revision"].clone();
    assert_eq!(applied["edit_session_closed"], true);
    assert_eq!(applied["semantically_validated"], false);
    assert_eq!(applied["receipt"]["replayed"], false);
    assert!(
        editor.ok(json!({"op":"read_value","revision":compensated,"element":removed}))["value"]
            .is_null()
    );
    assert!(
        editor.ok(json!({"op":"read_value","revision":compensated,"element":retained}))["value"]
            .is_array()
    );
    assert!(
        editor.ok(json!({"op":"read_value","revision":first,"element":removed}))["value"]
            .is_array()
    );
    editor.ok(json!({"op":"open_edit","revision":compensated}));
    let latest = save(&mut editor, compensated.clone(), b"latest", 6);
    let page = |editor: &mut Editor, offset: u16, scan_limit: u16| {
        editor.ok(json!({
            "op":"record_history","tip":latest,"element":removed,
            "offset":offset,"scan_limit":scan_limit,"limit":1
        }))["record_history"]
            .clone()
    };
    let empty = page(&mut editor, 0, 1);
    assert_eq!(empty["scanned"], 1);
    assert_eq!(empty["next_offset"], 1);
    assert_eq!(empty["rows"], json!([]));
    let deletion = page(&mut editor, 1, 4);
    assert_eq!(deletion["scanned"], 1);
    assert_eq!(deletion["next_offset"], 2);
    assert_eq!(deletion["rows"][0]["revision"], compensated);
    assert!(deletion["rows"][0]["value"].is_null());
    assert_eq!(deletion["rows"][0]["edges"][0]["parent"], later);
    assert_eq!(deletion["rows"][0]["edges"][0]["change"], "removed");
    let addition = page(&mut editor, 2, 3);
    assert_eq!(addition["scanned"], 2);
    assert_eq!(addition["next_offset"], 4);
    assert_eq!(addition["rows"][0]["revision"], first);
    assert_eq!(addition["rows"][0]["edges"][0]["change"], "added");
    assert!(page(&mut editor, 4, 1)["next_offset"].is_null());
    editor.refuse(json!({
        "op":"record_history","tip":latest,"element":removed,"offset":0,"scan_limit":1025,"limit":1
    }), "limit");
    let replayed = editor.ok(apply.clone());
    assert_eq!(replayed["edit_session_closed"], false);
    assert_eq!(replayed["receipt"]["revision"], compensated);
    assert_eq!(replayed["receipt"]["replayed"], true);
    assert_eq!(
        editor.ok(json!({"op":"head","branch":"main"}))["head"],
        latest
    );
    editor.shutdown();

    let mut restarted = Editor::start(&fixture, &["--edit-branch", "main"]);
    assert_eq!(restarted.ok(apply)["receipt"]["revision"], compensated);
    assert_eq!(
        restarted.ok(json!({"op":"head","branch":"main"}))["head"],
        latest
    );
    restarted.shutdown();
    let repo = Repository::open(&fixture.path).unwrap();
    let id: ContentId = serde_json::from_value(compensated).unwrap();
    let parent: ContentId = serde_json::from_value(later).unwrap();
    assert_eq!(
        repo.bounded_revision_envelope(id).unwrap().parents(),
        [parent]
    );
}

#[test]
fn branch_pages_and_guarded_creation_preserve_prepared_and_advanced_work() {
    let fixture = Fixture::new(true);
    let received = format!("received/closure/{}", fixture.base);
    let repo = Repository::open(&fixture.path).unwrap();
    repo.create_branch("empty", None).unwrap();
    repo.create_branch(&received, Some(fixture.base)).unwrap();
    repo.create_branch("workflow/internal", Some(fixture.base))
        .unwrap();
    drop(repo);

    let create = json!({"op":"create_branch","name":"draft/option","from":fixture.base});
    let mut editor = Editor::start(
        &fixture,
        &["--edit-branch", "main", "--allow-branch-create"],
    );
    let state = editor.ok(json!({"op":"open_edit","revision":fixture.base}));
    let pending = batch(
        json!(fixture.base),
        &state["session"]["declaration"],
        b"main",
        2,
    );
    let token = editor.ok(json!({"op":"prepare_edit","batch":pending}))["token"].clone();
    assert_eq!(
        editor.ok(create.clone())["branch"],
        json!({"name":"draft/option","head":fixture.base,"created":true})
    );
    assert_eq!(editor.ok(create.clone())["branch"]["created"], false);
    editor.refuse(
        json!({"op":"create_branch","name":"received/forged","from":fixture.base}),
        "invalid",
    );
    editor.refuse(
        json!({"op":"create_branch","name":"missing","from":ContentId::hash(b"absent")}),
        "missing_object",
    );
    let first = editor.ok(json!({"op":"branches","after":null,"limit":2}));
    assert_eq!(
        first,
        json!({
            "branches":[{"name":"draft/option","head":fixture.base,"kind":"working"},
                        {"name":"empty","head":null,"kind":"working"}],
            "next_after":"empty"
        })
    );
    let second = editor.ok(json!({"op":"branches","after":first["next_after"],"limit":2}));
    assert_eq!(
        second,
        json!({
            "branches":[{"name":"main","head":fixture.base,"kind":"working"},
                        {"name":received,"head":fixture.base,"kind":"received"}],
            "next_after":received
        })
    );
    assert_eq!(
        editor.ok(json!({"op":"branches","after":second["next_after"],"limit":2})),
        json!({
            "branches":[{"name":"workflow/internal","head":fixture.base,"kind":"internal"}],
            "next_after":null
        })
    );
    editor.refuse(json!({"op":"branches","after":null,"limit":129}), "limit");
    let main = editor.ok(json!({"op":"commit_edit","token":token}))["receipt"]["revision"].clone();
    assert_eq!(
        editor.ok(json!({"op":"head","branch":"draft/option"}))["head"],
        json!(fixture.base)
    );
    editor.shutdown();

    let mut draft = Editor::start(&fixture, &["--edit-branch", "draft/option"]);
    draft.refuse(create.clone(), "invalid");
    let state = draft.ok(json!({"op":"open_edit","revision":fixture.base}));
    let pending = batch(
        json!(fixture.base),
        &state["session"]["declaration"],
        b"draft",
        3,
    );
    let token = draft.ok(json!({"op":"prepare_edit","batch":pending}))["token"].clone();
    let advanced =
        draft.ok(json!({"op":"commit_edit","token":token}))["receipt"]["revision"].clone();
    draft.shutdown();

    let mut restarted = Editor::start(&fixture, &["--allow-branch-create"]);
    restarted.refuse(create, "branch_exists");
    assert_eq!(
        restarted.ok(json!({"op":"head","branch":"draft/option"}))["head"],
        advanced
    );
    assert_eq!(
        restarted.ok(json!({"op":"head","branch":"main"}))["head"],
        main
    );
    restarted.shutdown();

    let output = Command::new(env!("CARGO_BIN_EXE_bimv"))
        .arg("branches")
        .arg(&fixture.path)
        .args(["--after", "empty", "--limit", "1"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let reply: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        reply["result"],
        json!({"branches":[{"name":"main","head":main}],"next_after":"main"})
    );
}

#[test]
fn guarded_branch_deletion_requires_capability_and_retains_history() {
    let fixture = Fixture::new(true);
    let repo = Repository::open(&fixture.path).unwrap();
    repo.create_branch("draft/option", Some(fixture.base))
        .unwrap();
    repo.create_branch("empty", None).unwrap();
    repo.create_branch("received/transfer", Some(fixture.base))
        .unwrap();
    drop(repo);

    let mut read_only = Editor::start(&fixture, &[]);
    assert!(!read_only.branch_delete);
    read_only.refuse(
        json!({"op":"delete_branch","name":"draft/option","expected_head":fixture.base}),
        "invalid",
    );
    read_only.shutdown();

    let mut editor = Editor::start(&fixture, &["--allow-branch-delete"]);
    assert!(editor.branch_delete);
    editor.refuse(
        json!({
            "op":"delete_branch",
            "name":"draft/option",
            "expected_head":ContentId::hash(b"stale")
        }),
        "head_changed",
    );
    let deleted = editor.ok(json!({
        "op":"delete_branch",
        "name":"draft/option",
        "expected_head":fixture.base
    }));
    assert_eq!(
        deleted["branch"],
        json!({
            "name":"draft/option", "deleted":true, "history_retained":true
        })
    );
    editor.refuse(
        json!({"op":"delete_branch","name":"draft/option","expected_head":fixture.base}),
        "missing_branch",
    );
    editor.refuse(
        json!({"op":"delete_branch","name":"empty","expected_head":fixture.base}),
        "head_changed",
    );
    assert_eq!(
        editor.ok(json!({"op":"delete_branch","name":"empty","expected_head":null}))["branch"]["history_retained"],
        true
    );
    editor.refuse(
        json!({"op":"delete_branch","name":"received/transfer","expected_head":fixture.base}),
        "invalid",
    );
    assert_eq!(
        editor.ok(json!({"op":"head","branch":"main"}))["head"],
        json!(fixture.base)
    );
    editor.shutdown();

    let repo = Repository::open(&fixture.path).unwrap();
    assert!(matches!(
        repo.head("draft/option"),
        Err(bimv_core::Error::BranchMissing(_))
    ));
    assert_eq!(
        repo.revision(fixture.base).unwrap().project,
        fixture.project
    );
    drop(repo);

    let mut owner = Editor::start(
        &fixture,
        &["--edit-branch", "main", "--allow-branch-delete"],
    );
    owner.refuse(
        json!({"op":"delete_branch","name":"main","expected_head":fixture.base}),
        "invalid",
    );
    owner.shutdown();
}

fn transfer(args: &[&str]) -> Value {
    bimv(&[&["exchange", "transfer"], args].concat())
}

fn bimv(args: &[&str]) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_bimv"))
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice::<Value>(&output.stdout).unwrap()["result"].clone()
}

fn integration(command: Value) -> Value {
    json!({"op":"integration","command":command})
}

fn replay(command: Value) -> Value {
    json!({"op":"replay","command":command})
}

fn conflicting_edit(repo: &Repository, branch: &str, base: ContentId, mark: u8) -> ContentId {
    let changes = [b"base".as_slice(), b"new"].map(|key| {
        let address = address(key);
        let element = codec::record_id(address, &mut context()).unwrap();
        let expected = repo
            .value_bounded(base, element, 1024)
            .unwrap()
            .as_deref()
            .map(Repository::blob_id);
        let value = codec::encode_record(
            RecordRef {
                address,
                value: &[mark],
            },
            &mut context(),
        )
        .unwrap();
        Change {
            element,
            expected,
            value: Some(value),
        }
    });
    repo.commit(&CommitRequest {
        branch: branch.into(),
        expected_head: Some(base),
        transaction: TransactionId::from_bytes([mark; 16]),
        changes: changes.into(),
        message: "Create conflicting model records".into(),
    })
    .unwrap()
    .revision
}

#[test]
fn editor_exports_a_projection_in_the_background_from_a_read_only_session() {
    let fixture = Fixture::new(true);
    let outbox = fixture._directory.path().join("projection-outbox");
    let builder = fs::DirBuilder::new();
    #[cfg(unix)]
    let mut builder = builder;
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(&outbox).unwrap();
    let mut editor = Editor::start(&fixture, &["--projection-outbox", outbox.to_str().unwrap()]);
    let details = editor.ok(json!({"op":"revision_declaration","revision":fixture.base}));
    let declaration = details["declaration_id"].clone();
    assert!(declaration.is_string(), "{details}");
    let request = json!({
        "op":"export_projection_start","revision":fixture.base,"declaration":declaration
    });
    let started = editor.ok(request.clone());
    let job = &started["job"];
    assert_eq!(started["state"], "running");
    editor.refuse(json!({"op":"open_edit_poll","job":job}), "invalid");
    editor.refuse(
        json!({
            "op":"export_projection","revision":fixture.base,"declaration":declaration
        }),
        "invalid",
    );
    assert_eq!(
        editor.ok(json!({"op":"head","branch":"main"}))["head"],
        json!(fixture.base)
    );
    assert_eq!(
        editor.ok(json!({"op":"export_projection_cancel","job":job}))["state"],
        "cancelling"
    );
    let poll = |editor: &mut Editor, job: &Value, waiting: &str| {
        let start = Instant::now();
        loop {
            let reply = editor.ok(json!({"op":"export_projection_poll","job":job}));
            if reply["state"] != waiting {
                return reply;
            }
            assert!(start.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    let cancelled = poll(&mut editor, job, "cancelling");
    match cancelled["state"].as_str() {
        Some("cancelled") => assert!(fs::read_dir(&outbox).unwrap().next().is_none()),
        Some("exported") => assert_eq!(cancelled["projection"]["revision"], json!(fixture.base)),
        _ => panic!("unexpected export cancellation outcome: {cancelled}"),
    }
    let started = editor.ok(request);
    let result = poll(&mut editor, &started["job"], "running");
    assert_eq!(result["state"], "exported");
    assert_eq!(result["verified_records"], result["projection"]["records"]);
    assert_eq!(result["projection"]["declaration"], declaration);
    let file = outbox.join(result["projection"]["file"].as_str().unwrap());
    assert_eq!(
        result["projection"]["checksum"],
        json!(ContentId::hash(&fs::read(file).unwrap()))
    );
    assert_eq!(fs::read_dir(&outbox).unwrap().count(), 1);
    editor.shutdown();
}

#[test]
fn editor_integrates_a_received_descendant_with_exact_records_and_retains_both_parents() {
    use bimv_editor_client::{EditTarget, EditorClient, IntegrationEndpoints, ProjectionExport};

    let local = Fixture::new(true);
    let source = Fixture::new(true);
    assert_eq!(local.base, source.base);
    let remote = Repository::open(&source.path).unwrap();
    let intermediate = conflicting_edit(&remote, "main", source.base, 3);
    let theirs = conflicting_edit(&remote, "main", intermediate, 4);
    let mut bytes = Vec::new();
    let exported = remote
        .export_local_delta("main", source.base, theirs, &mut bytes, Default::default())
        .unwrap();
    let repository = Repository::open(&local.path).unwrap();
    repository.upgrade_merge_dag(Default::default()).unwrap();
    let received = repository
        .import_local_delta(
            &mut bytes.as_slice(),
            Some(exported.checksum),
            Default::default(),
        )
        .unwrap();
    let target = EditTarget {
        project: local.project,
        replica: repository.physical_replica_id().unwrap(),
        branch: "main".into(),
    };
    drop(repository);

    let outbox = local._directory.path().join("projection-outbox");
    let builder = fs::DirBuilder::new();
    #[cfg(unix)]
    let mut builder = builder;
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(&outbox).unwrap();
    let start = || {
        let mut child = local
            .command(local.project)
            .args(["--edit-branch", "main", "--projection-outbox"])
            .arg(&outbox)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let client = EditorClient::connect(
            child.stdout.take().unwrap(),
            child.stdin.take().unwrap(),
            target.clone(),
        )
        .unwrap();
        (child, client)
    };
    let (mut child, mut client) = start();
    let preview = client.preview_received_update(local.base, theirs).unwrap();
    assert!(preview.working_is_ancestor());
    assert_eq!(preview.distance.right_only, 2);
    assert!(preview.matching_adapter_declaration && !preview.prepared_edit);
    let session = client.open_edit(local.base).unwrap();
    let draft = client
        .start_received_integration_with_base(
            WorkflowOperationId::from_bytes([61; 16]),
            IntegrationEndpoints {
                base: local.base,
                ours: local.base,
                theirs,
            },
            TransactionId::from_bytes([62; 16]),
        )
        .unwrap();
    assert_eq!(client.head().unwrap(), Some(local.base));
    let proposed = client.integration_preview(draft.workspace, 0, 100).unwrap();
    assert_eq!(proposed.counts.unresolved, 0);
    let model_tx = TransactionId::from_bytes([63; 16]);
    let workspace_tx = TransactionId::from_bytes([64; 16]);
    let message = "Integrate the received descendant";
    let confirmed = client
        .finalize_integration(draft.workspace, model_tx, workspace_tx, message, true)
        .unwrap();
    assert!(!confirmed.model_receipt.replayed);
    assert!(confirmed.edit_session_closed);
    let merged = confirmed.model_receipt.revision;
    assert!(client.projection_export_available());
    assert!(
        client
            .export_projection(merged, ContentId::hash(b"incorrect declaration"))
            .is_err()
    );
    assert!(fs::read_dir(&outbox).unwrap().next().is_none());
    assert!(client.background_projection_export_available());
    let job = client
        .start_projection_export(merged, session.declaration)
        .unwrap();
    assert_eq!(client.head().unwrap(), Some(merged));
    let deadline = Instant::now() + Duration::from_secs(5);
    let projection = loop {
        let progress = client.poll_projection_export(job).unwrap();
        match progress.state {
            ProjectionExport::Running => {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(5));
            }
            ProjectionExport::Exported { projection } => {
                assert_eq!(projection.records, progress.verified_records as u64);
                break projection;
            }
            state => panic!("unexpected projection state: {state:?}"),
        }
    };
    let path = outbox.join(&projection.file);
    let bytes = fs::read(&path).unwrap();
    assert_eq!(projection.records, 2);
    assert_eq!(projection.bytes, bytes.len());
    assert_eq!(projection.checksum, ContentId::hash(&bytes));
    struct HostStage(BTreeMap<Vec<u8>, Vec<u8>>);
    impl RecordSink for HostStage {
        fn record(&mut self, record: RecordRef<'_>, _: &mut OperationContext<'_>) -> Result<()> {
            assert!(
                self.0
                    .insert(record.address.key.to_vec(), record.value.to_vec())
                    .is_none()
            );
            Ok(())
        }
    }
    use bimv_core::adapter::projection::ProjectionReader;
    use std::collections::BTreeMap;
    let read = |input: &[u8], sink: &mut HostStage| -> Result<_> {
        let mut cx = context();
        ProjectionReader::open(
            input,
            local.project,
            10,
            1 << 20,
            Some(projection.expectation()),
            &mut cx,
        )?
        .visit(sink, &mut cx)
    };
    let mut host = HostStage(BTreeMap::new());
    let declaration = read(&bytes, &mut host).unwrap();
    assert_eq!(declaration.project, local.project);
    assert_eq!(
        host.0,
        BTreeMap::from([(b"base".to_vec(), vec![4]), (b"new".to_vec(), vec![4])])
    );
    let mut corrupt = bytes.clone();
    *corrupt.last_mut().unwrap() ^= 1;
    let mut provisional = HostStage(BTreeMap::new());
    assert!(matches!(
        read(&corrupt, &mut provisional),
        Err(Error::Invalid(_))
    ));
    assert_eq!(provisional.0.len(), 2);

    client.shutdown().unwrap();
    assert!(child.wait().unwrap().success());

    let (mut child, mut client) = start();
    assert_eq!(client.head().unwrap(), Some(merged));
    let retried = client
        .finalize_integration(draft.workspace, model_tx, workspace_tx, message, true)
        .unwrap();
    assert_eq!(retried.model_receipt.revision, merged);
    assert!(retried.model_receipt.replayed);
    assert_eq!(
        client
            .export_projection(merged, session.declaration)
            .unwrap(),
        projection
    );
    assert_eq!(fs::read_dir(&outbox).unwrap().count(), 1);
    let mut damaged = bytes.clone();
    damaged[0] ^= 1;
    fs::write(&path, &damaged).unwrap();
    assert!(
        client
            .export_projection(merged, session.declaration)
            .is_err()
    );
    assert_eq!(fs::read(&path).unwrap(), damaged);
    fs::write(&path, &bytes).unwrap();
    client.shutdown().unwrap();
    assert!(child.wait().unwrap().success());

    let repository = Repository::open(&local.path).unwrap();
    let result = repository.bounded_revision_envelope(merged).unwrap();
    let source = remote.bounded_revision_envelope(theirs).unwrap();
    assert_eq!(result.parents(), &[local.base, theirs]);
    assert_eq!(result.root(), source.root());
    assert_eq!(
        repository.head(&received.received_ref).unwrap(),
        Some(theirs)
    );
    assert_ne!(merged, theirs);
    repository.verify(Default::default()).unwrap();
    let restored_path = local._directory.path().join("restored-projection");
    Repository::create(&restored_path, local.project).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_bimv"))
        .arg("import-records")
        .arg(&restored_path)
        .args([
            "--project",
            &local.project.to_string(),
            "--branch",
            "main",
            "--transaction",
            &TransactionId::from_bytes([69; 16]).to_string(),
        ])
        .stdin(File::open(&path).unwrap())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let restored = Repository::open(&restored_path).unwrap();
    let tip = restored.head("main").unwrap().unwrap();
    assert_eq!(
        restored.bounded_revision_envelope(tip).unwrap().root(),
        result.root()
    );
}

#[test]
fn rust_client_resolves_and_finalizes_received_integration() {
    use bimv_editor_client::{EditTarget, EditorClient, IntegrationChoice};
    let fixture = Fixture::new(true);
    let source = Fixture::new(true);
    assert_eq!(source.base, fixture.base);
    let remote = Repository::open(&source.path).unwrap();
    let theirs = conflicting_edit(&remote, "main", source.base, 3);
    let mut bytes = Vec::new();
    let exported = remote
        .export_local_delta("main", source.base, theirs, &mut bytes, Default::default())
        .unwrap();
    let repo = Repository::open(&fixture.path).unwrap();
    repo.upgrade_merge_dag(Default::default()).unwrap();
    let ours = conflicting_edit(&repo, "main", fixture.base, 2);
    repo.import_local_delta(
        &mut bytes.as_slice(),
        Some(exported.checksum),
        Default::default(),
    )
    .unwrap();
    let target = EditTarget {
        project: fixture.project,
        replica: repo.physical_replica_id().unwrap(),
        branch: "main".into(),
    };
    drop(repo);

    let mut child = fixture
        .command(fixture.project)
        .args(["--edit-branch", "main"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut client = EditorClient::connect(
        child.stdout.take().unwrap(),
        child.stdin.take().unwrap(),
        target,
    )
    .unwrap();
    let start = client
        .start_received_integration_with_base(
            WorkflowOperationId::from_bytes([1; 16]),
            bimv_editor_client::IntegrationEndpoints {
                base: fixture.base,
                ours,
                theirs,
            },
            TransactionId::from_bytes([10; 16]),
        )
        .unwrap();
    let preview = client.integration_preview(start.workspace, 0, 100).unwrap();
    let mut workspace = start.workspace;
    for (index, row) in preview
        .rows
        .iter()
        .filter(|row| row.conflict.is_some())
        .enumerate()
    {
        let choice = if index == 0 {
            IntegrationChoice::Theirs
        } else {
            IntegrationChoice::Edited { value: b"" }
        };
        workspace = client
            .resolve_integration(
                workspace,
                row,
                choice,
                TransactionId::from_bytes([11 + index as u8; 16]),
            )
            .unwrap()
            .workspace;
    }
    assert_eq!(
        client
            .integration_preview(workspace, 0, 0)
            .unwrap()
            .counts
            .unresolved,
        0
    );
    let model_transaction = TransactionId::from_bytes([20; 16]);
    let workspace_transaction = TransactionId::from_bytes([21; 16]);
    let message = "Integrate received records";
    assert!(matches!(
        client.finalize_integration(
            workspace,
            model_transaction,
            workspace_transaction,
            message,
            false
        ),
        Err(bimv_editor_client::Error::Input(_))
    ));
    assert_eq!(client.head().unwrap(), Some(ours));
    let finished = client
        .finalize_integration(
            workspace,
            model_transaction,
            workspace_transaction,
            message,
            true,
        )
        .unwrap();
    assert!(!finished.model_receipt.replayed);
    assert_eq!(
        client.head().unwrap(),
        Some(finished.model_receipt.revision)
    );
    let retried = client
        .finalize_integration(
            workspace,
            model_transaction,
            workspace_transaction,
            message,
            true,
        )
        .unwrap();
    assert!(retried.model_receipt.replayed);
    assert_eq!(
        retried.model_receipt.revision,
        finished.model_receipt.revision
    );
    assert_eq!(retried.workspace, finished.workspace);
    client.shutdown().unwrap();
    assert!(child.wait().unwrap().success());
}

#[test]
fn integrate_received_conflicts_and_retry_without_replacing_a_newer_edit_session() {
    let fixture = Fixture::new(true);
    let source = Fixture::new(true);
    assert_eq!(source.base, fixture.base);
    let remote = Repository::open(&source.path).unwrap();
    let theirs = conflicting_edit(&remote, "main", source.base, 3);
    let mut bytes = Vec::new();
    let exported = remote
        .export_local_delta("main", source.base, theirs, &mut bytes, Default::default())
        .unwrap();
    let repo = Repository::open(&fixture.path).unwrap();
    repo.upgrade_merge_dag(Default::default()).unwrap();
    let ours = conflicting_edit(&repo, "main", fixture.base, 2);
    repo.create_branch("other", Some(ours)).unwrap();
    let received = repo
        .import_local_delta(
            &mut bytes.as_slice(),
            Some(exported.checksum),
            Default::default(),
        )
        .unwrap();
    let replica = repo.physical_replica_id().unwrap();
    drop(repo);

    let mut child = fixture
        .command(fixture.project)
        .args(["--edit-branch", "main"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut client = bimv_editor_client::EditorClient::connect(
        child.stdout.take().unwrap(),
        child.stdin.take().unwrap(),
        bimv_editor_client::EditTarget {
            project: fixture.project,
            replica,
            branch: "main".into(),
        },
    )
    .unwrap();
    let started = client
        .start_received_integration(
            WorkflowOperationId::from_bytes([1; 16]),
            ours,
            theirs,
            TransactionId::from_bytes([10; 16]),
        )
        .unwrap();
    assert_eq!(started.base, fixture.base);
    let preview = client.integration_preview(started.workspace, 0, 1).unwrap();
    assert_eq!(preview.counts.unresolved, 2);
    assert_eq!(preview.rows.len(), 1);
    assert_eq!(preview.rows[0].change, "unresolved");
    assert_eq!(preview.next_offset, Some(1));
    assert_eq!(client.head().unwrap(), Some(ours));
    client.shutdown().unwrap();
    assert!(child.wait().unwrap().success());

    let mut editor = Editor::start(&fixture, &["--edit-branch", "main"]);
    let state = editor.ok(json!({"op":"open_edit","revision":ours}));
    let pending_batch = batch(json!(ours), &state["session"]["declaration"], b"local", 4);
    let token = editor.ok(json!({"op":"prepare_edit","batch":pending_batch}))["token"].clone();
    let start = json!({
        "action":"start","operation":WorkflowOperationId::from_bytes([1;16]),
        "ours":ours,"theirs":theirs,"transaction":TransactionId::from_bytes([10;16])
    });
    let started = editor.ok(integration(start.clone()))["integration"].clone();
    assert_eq!(started["base"], json!(fixture.base));
    let genesis = &started["genesis"];
    let mut workspace = json!({"genesis":genesis,"checkpoint":genesis});
    let replayed = editor.ok(integration(start));
    assert_eq!(
        replayed["integration"]["workspace_receipt"]["replayed"],
        true
    );
    assert_eq!(replayed["integration"]["genesis"], *genesis);
    assert_eq!(
        editor.ok(integration(
            json!({"action":"status","workspace":workspace})
        ))["integration"]["state"]["phase"],
        "active"
    );
    let mut choices = Vec::new();
    for offset in 0..2 {
        let page = editor.ok(integration(json!({
            "action":"conflicts","workspace":workspace,"offset":offset,"limit":1
        })))["integration"]
            .clone();
        assert_eq!(page["total_conflicts"], 2);
        assert_eq!(page["unresolved_conflicts"], 2);
        assert_eq!(
            page["next_offset"],
            if offset == 0 { json!(1) } else { Value::Null }
        );
        let row = &page["conflicts"][0];
        let value =
            editor.ok(json!({"op":"read_value","revision":theirs,"element":row["element"]}));
        assert!(value["value"].is_array());
        choices.push(row.clone());
    }
    assert_ne!(choices[0]["element"], choices[1]["element"]);
    for (index, row) in choices.iter().enumerate() {
        let choice = if index == 0 {
            json!({"take":"theirs"})
        } else {
            json!({"take":"edited","value":[]})
        };
        let selected = editor.ok(integration(json!({
            "action":"resolve","workspace":workspace,"namespace_hex":row["namespace_hex"],
            "key_hex":row["key_hex"],"choice":choice,"transaction":TransactionId::from_bytes([11+index as u8;16])
        })));
        workspace["checkpoint"] = selected["integration"]["checkpoint"].clone();
    }
    for (checkpoint, unresolved) in [(genesis, 2), (&workspace["checkpoint"], 0)] {
        let counted = editor.ok(integration(json!({
            "action":"conflicts","workspace":{"genesis":genesis,"checkpoint":checkpoint},
            "offset":0,"limit":0
        })));
        assert_eq!(counted["integration"]["unresolved_conflicts"], unresolved);
    }
    let preview = editor.ok(integration(json!({
        "action":"preview","workspace":workspace,"offset":0,"limit":100
    })));
    assert_eq!(preview["edit_session_closed"], false);
    let preview = &preview["integration"];
    assert_eq!(preview["counts"]["unresolved"], 0);
    assert!(
        preview["rows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| { row["choice"] == "edited" && row["after"].is_string() })
    );
    let finish = json!({
        "action":"finish","workspace":workspace,"model_transaction":TransactionId::from_bytes([20;16]),
        "workspace_transaction":TransactionId::from_bytes([21;16]),"message":"Integrate received model",
        "allow_unvalidated":true
    });
    editor.refuse(integration(finish.clone()), "invalid");
    editor.ok(json!({"op":"discard_edit","token":token}));
    let mut unconfirmed = finish.clone();
    unconfirmed["allow_unvalidated"] = json!(false);
    editor.refuse(integration(unconfirmed), "invalid");
    assert_eq!(
        editor.ok(json!({"op":"head","branch":"main"}))["head"],
        json!(ours)
    );
    let finalized = editor.ok(integration(finish.clone()));
    assert_eq!(finalized["edit_session_closed"], true);
    assert_eq!(finalized["integration"]["semantically_validated"], false);
    let merged = &finalized["integration"]["model_receipt"]["revision"];
    let record_history = editor.ok(json!({
        "op":"record_history","tip":merged,"element":choices[0]["element"],
        "offset":0,"scan_limit":1,"limit":1
    }));
    let row = &record_history["record_history"]["rows"][0];
    assert_eq!(row["revision"], *merged);
    assert_eq!(row["value"], choices[0]["theirs"]);
    assert_eq!(
        row["edges"],
        json!([
            {"parent":ours,"before":choices[0]["ours"],"change":"modified"},
            {"parent":theirs,"before":choices[0]["theirs"],"change":"unchanged"}
        ])
    );
    let history_request = json!({"op":"history","tip":merged,"offset":0,"limit":1});
    let first = editor.ok(history_request.clone());
    assert_eq!(first["history"]["total_revisions"], 4);
    assert_eq!(first["history"]["next_offset"], 1);
    let merge_row = &first["history"]["revisions"][0];
    assert_eq!(merge_row["revision"], *merged);
    assert_eq!(merge_row["parents"], json!([ours, theirs]));
    assert_eq!(merge_row["message"], "Integrate received model");
    let value =
        editor.ok(json!({"op":"read_value","revision":merged,"element":choices[1]["element"]}));
    let value: Vec<u8> = serde_json::from_value(value["value"].clone()).unwrap();
    let element: ElementId = serde_json::from_value(choices[1]["element"].clone()).unwrap();
    assert!(
        codec::decode_record(element, &value, &mut context())
            .unwrap()
            .value
            .is_empty()
    );
    let opened = editor.ok(json!({"op":"open_edit","revision":merged}));
    let later_batch = batch(
        merged.clone(),
        &opened["session"]["declaration"],
        b"later",
        5,
    );
    let token = editor.ok(json!({"op":"prepare_edit","batch":later_batch}))["token"].clone();
    let latest =
        editor.ok(json!({"op":"commit_edit","token":token}))["receipt"]["revision"].clone();
    editor.ok(json!({"op":"discard_edit","token":token}));
    let later_pages = editor.ok(json!({"op":"history","tip":merged,"offset":1,"limit":3}));
    let mut parent_order = [ours, theirs];
    parent_order.sort_unstable();
    let order: Vec<_> = later_pages["history"]["revisions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["revision"].clone())
        .collect();
    assert_eq!(
        order,
        [
            json!(parent_order[0]),
            json!(parent_order[1]),
            json!(fixture.base)
        ]
    );
    assert!(later_pages["history"]["next_offset"].is_null());
    let new_tip = editor.ok(json!({"op":"history","tip":latest,"offset":0,"limit":1}));
    assert_eq!(new_tip["history"]["total_revisions"], 5);
    assert_eq!(new_tip["history"]["revisions"][0]["revision"], latest);
    assert_eq!(editor.ok(history_request), first);
    editor.refuse(
        json!({"op":"history","tip":merged,"offset":0,"limit":129}),
        "limit",
    );
    editor.refuse(
        json!({"op":"history","tip":merged,"offset":5,"limit":1}),
        "invalid",
    );
    let replayed = editor.ok(integration(finish));
    assert_eq!(replayed["edit_session_closed"], false);
    assert_eq!(replayed["integration"]["model_receipt"]["replayed"], true);
    assert_eq!(
        replayed["integration"]["model_receipt"]["revision"],
        *merged
    );
    let cancelled = editor.ok(integration(json!({
        "action":"start","operation":WorkflowOperationId::from_bytes([2;16]),
        "ours":latest,"theirs":theirs,"transaction":TransactionId::from_bytes([22;16])
    })));
    let cancelled_genesis = &cancelled["integration"]["genesis"];
    let cancelled_workspace = json!({"genesis":cancelled_genesis,"checkpoint":cancelled_genesis});
    let different = editor.ok(integration(json!({
        "action":"conflicts","workspace":cancelled_workspace,"offset":0,"limit":1
    })));
    assert_eq!(different["integration"]["total_conflicts"], 0);
    let advanced_batch = batch(latest, &opened["session"]["declaration"], b"advanced", 6);
    let token = editor.ok(json!({"op":"prepare_edit","batch":advanced_batch}))["token"].clone();
    let latest =
        editor.ok(json!({"op":"commit_edit","token":token}))["receipt"]["revision"].clone();
    editor.ok(json!({"op":"discard_edit","token":token}));
    editor.refuse(
        integration(json!({
            "action":"finish","workspace":cancelled_workspace,
            "model_transaction":TransactionId::from_bytes([24;16]),
            "workspace_transaction":TransactionId::from_bytes([25;16]),
            "message":"Refuse stale integration","allow_unvalidated":true
        })),
        "head_changed",
    );
    let cancelled = editor.ok(integration(json!({
        "action":"cancel","workspace":cancelled_workspace,
        "transaction":TransactionId::from_bytes([23;16])
    })));
    let status = editor.ok(integration(json!({
        "action":"status","workspace":{
            "genesis":cancelled_genesis,"checkpoint":cancelled["integration"]["checkpoint"]
        }
    })));
    assert_eq!(status["integration"]["state"]["phase"], "cancelled");
    assert_eq!(
        editor.ok(json!({"op":"head","branch":"main"}))["head"],
        latest
    );
    assert_eq!(
        editor.ok(json!({"op":"head","branch":received.received_ref}))["head"],
        json!(theirs)
    );
    editor.shutdown();

    let mut other = Editor::start(&fixture, &["--edit-branch", "other"]);
    other.refuse(
        integration(json!({"action":"status","workspace":workspace})),
        "invalid",
    );
    other.shutdown();
    let repo = Repository::open(&fixture.path).unwrap();
    let merged: ContentId = serde_json::from_value(merged.clone()).unwrap();
    assert_eq!(
        repo.bounded_revision_envelope(merged).unwrap().parents(),
        &[ours, theirs]
    );
}

#[test]
fn rust_client_rebases_onto_an_offline_received_branch_and_publishes_only_local_work() {
    use bimv_editor_client::{EditTarget, EditorClient, ReplayChoice, ReplayOutcome, ReplayPhase};
    let fixture = Fixture::new(true);
    let repo = Repository::open(&fixture.path).unwrap();
    repo.upgrade_merge_dag(Default::default()).unwrap();
    repo.upgrade_ref_events(Default::default()).unwrap();
    let source_tip = conflicting_edit(&repo, "main", fixture.base, 8);
    let source = Fixture::new(true);
    assert_eq!(source.base, fixture.base);
    let remote = Repository::open(&source.path).unwrap();
    remote.upgrade_merge_dag(Default::default()).unwrap();
    remote.upgrade_ref_events(Default::default()).unwrap();
    let remote_tip = conflicting_edit(&remote, "main", source.base, 9);
    let remote_only = address(b"remote-only");
    let remote_element = codec::record_id(remote_only, &mut context()).unwrap();
    let remote_value = codec::encode_record(
        RecordRef {
            address: remote_only,
            value: b"edit from the disconnected replica",
        },
        &mut context(),
    )
    .unwrap();
    let onto = remote
        .commit(&CommitRequest {
            branch: "main".into(),
            expected_head: Some(remote_tip),
            transaction: TransactionId::from_bytes([10; 16]),
            changes: vec![Change {
                element: remote_element,
                expected: None,
                value: Some(remote_value.clone()),
            }],
            message: "Add an independent remote record".into(),
        })
        .unwrap()
        .revision;
    assert!(repo.bounded_revision_envelope(onto).is_err());
    let artifact = fixture._directory.path().join("remote.delta");
    let manifest = fixture._directory.path().join("remote.manifest");
    let cache = fixture._directory.path().join("receive-cache");
    remote
        .export_local_delta_scoped(
            bimv_core::DeltaExportRequest {
                branch: "main",
                base: bimv_core::DeltaBase::Explicit(source.base),
                expected_head: onto,
                scope: bimv_core::ModelTransferScope::ModelOnly,
            },
            &mut File::create(&artifact).unwrap(),
            Default::default(),
        )
        .unwrap();
    drop(remote);
    drop(source);
    let (artifact, manifest, cache) = (
        artifact.to_str().unwrap(),
        manifest.to_str().unwrap(),
        cache.to_str().unwrap(),
    );
    let prepared = transfer(&["prepare-delta", artifact, manifest]);
    let transfer_id = prepared["transfer_id"].as_str().unwrap();
    let downloaded = transfer(&[
        "receive",
        cache,
        artifact,
        manifest,
        "--expected-manifest",
        transfer_id,
    ]);
    assert_eq!(downloaded["transport_complete"], true);
    fs::remove_file(artifact).unwrap();
    fs::remove_file(manifest).unwrap();
    let target = EditTarget {
        project: fixture.project,
        replica: repo.physical_replica_id().unwrap(),
        branch: "main".into(),
    };
    drop(repo);

    let mut child = fixture
        .command(fixture.project)
        .args(["--edit-branch", "main", "--receive-cache", cache])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut client = EditorClient::connect(
        child.stdout.take().unwrap(),
        child.stdin.take().unwrap(),
        target.clone(),
    )
    .unwrap();
    let transaction = |value| TransactionId::from_bytes([value; 16]);
    let cached = client.cached_deltas(None, 1).unwrap();
    assert_eq!(cached.transfers.len(), 1);
    use bimv_editor_client::DeltaPreparation;
    assert!(client.background_delta_preparation_available());
    let row = &cached.transfers[0];
    let collect = |client: &mut EditorClient<_, _>, job, expected| {
        let started = Instant::now();
        loop {
            let state = client.poll_delta_preparation(job).unwrap();
            if state == expected {
                break;
            }
            assert!(matches!(
                state,
                DeltaPreparation::Running | DeltaPreparation::Cancelling
            ));
            assert!(started.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    let cancelled = client.start_delta_preparation(row).unwrap();
    client.cancel_delta_preparation(cancelled).unwrap();
    collect(&mut client, cancelled, DeltaPreparation::Cancelled);
    let discarded = client.start_delta_preparation(row).unwrap();
    collect(&mut client, discarded, DeltaPreparation::DeltaReady);
    client.discard_prepared_delta(discarded).unwrap();
    let job = client.start_delta_preparation(row).unwrap();
    assert_eq!(client.head().unwrap(), Some(source_tip));
    collect(&mut client, job, DeltaPreparation::DeltaReady);
    assert!(
        client
            .received_branches(None, 16)
            .unwrap()
            .branches
            .is_empty()
    );
    assert!(client.background_delta_import_available());
    let importing = client.start_prepared_delta_import(job).unwrap();
    assert_ne!(job, importing);
    let observed = client
        .working_head_before_delta_import(importing)
        .unwrap()
        .unwrap();
    assert_eq!(observed.branch, "main");
    assert_eq!(observed.head, Some(source_tip));
    assert_eq!(client.head().unwrap(), Some(source_tip));
    let started_import = Instant::now();
    let received = loop {
        use bimv_editor_client::DeltaIntake;
        match client.poll_prepared_delta_import(importing).unwrap() {
            DeltaIntake::DeltaImported { delta } => break *delta,
            DeltaIntake::Running => {
                assert!(started_import.elapsed() < Duration::from_secs(10));
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    };
    let retry = client.import_cached_delta(row).unwrap();
    assert!(!retry.ref_created);
    assert_eq!(retry.objects_inserted, 0);
    assert!(received.ref_created);
    assert_eq!(received.base, fixture.base);
    assert_eq!(received.head, onto);
    let incoming = client.try_received_branches(None, 1).unwrap();
    assert_eq!(incoming.branches.len(), 1);
    assert_eq!(incoming.branches[0].name, received.received_ref);
    assert_eq!(incoming.branches[0].head, Some(onto));
    assert_eq!(client.head().unwrap(), Some(source_tip));

    let started = client
        .start_replay(
            WorkflowOperationId::from_bytes([81; 16]),
            fixture.base,
            source_tip,
            onto,
            Some(&received.received_ref),
            transaction(82),
        )
        .unwrap();
    assert_eq!(started.source_revisions, 1);
    client.open_edit(source_tip).unwrap();
    let mut workspace = started.workspace;
    let preview = client.replay_preview(workspace, 0, 100).unwrap();
    assert_eq!(preview.counts.unresolved, 2);
    let conflicts = client.replay_conflicts(workspace, 0, 100).unwrap();
    assert_eq!(conflicts.total_conflicts, 2);
    assert_eq!(conflicts.unresolved_conflicts, 2);
    assert!(client.workflow_conflict_values_available());
    let selected = &conflicts.conflicts[0];
    let exact = client.replay_conflict_values(workspace, selected).unwrap();
    assert_eq!(exact.workspace, workspace);
    assert_eq!(exact.key_hex, selected.key_hex);
    assert!(exact.theirs.unwrap().value_hex.is_some());
    for (index, row) in conflicts.conflicts.iter().enumerate() {
        workspace = client
            .resolve_replay_conflict(
                workspace,
                row,
                ReplayChoice::Theirs,
                transaction(87 + index as u8),
            )
            .unwrap()
            .workspace;
    }
    let chosen = client.replay_conflicts(workspace, 0, 100).unwrap();
    assert_eq!(chosen.unresolved_conflicts, 0);
    assert!(chosen.conflicts.iter().all(|row| row.choice_recorded));
    let advanced = client
        .advance_replay(
            workspace,
            transaction(83),
            transaction(84),
            "Replay source changes",
            true,
        )
        .unwrap();
    assert_eq!(advanced.outcome, ReplayOutcome::Applied);
    assert_eq!(
        client
            .replay_status(advanced.checkpoint.workspace)
            .unwrap()
            .phase,
        ReplayPhase::Ready
    );
    assert_eq!(client.head().unwrap(), Some(source_tip));
    client.shutdown().unwrap();
    assert!(child.wait().unwrap().success());
    let mut child = fixture
        .command(fixture.project)
        .args(["--edit-branch", "main"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut client = EditorClient::connect(
        child.stdout.take().unwrap(),
        child.stdin.take().unwrap(),
        target,
    )
    .unwrap();
    let page = client.replay_workspaces(None, 1).unwrap();
    assert_eq!(page.workspaces.len(), 1);
    assert!(page.next_after.is_none());
    let saved = &page.workspaces[0];
    assert_eq!(saved.state.phase, ReplayPhase::Ready);
    assert_eq!(saved.workspace, advanced.checkpoint.workspace);
    assert_eq!(saved.candidate_branch, started.candidate_branch);
    assert_eq!(saved.source_branch.as_deref(), Some("main"));
    let workspace = saved.workspace;
    client.open_edit(source_tip).unwrap();
    assert!(matches!(
        client.publish_replay(workspace, transaction(85), transaction(86), false),
        Err(bimv_editor_client::Error::Input(_))
    ));
    let published = client
        .publish_replay(workspace, transaction(85), transaction(86), true)
        .unwrap();
    assert!(published.edit_session_closed);
    assert_eq!(published.publication.state.phase, ReplayPhase::Published);
    assert_eq!(
        client.head().unwrap(),
        Some(published.publication.state.mapped_tip)
    );
    let retry = client
        .publish_replay(workspace, transaction(85), transaction(86), true)
        .unwrap();
    assert!(!retry.edit_session_closed);
    assert_eq!(retry.publication.event, published.publication.event);
    assert!(retry.publication.checkpoint.workspace_receipt.replayed);
    client.shutdown().unwrap();
    assert!(child.wait().unwrap().success());
    let repo = Repository::open(&fixture.path).unwrap();
    assert_eq!(repo.head(&received.received_ref).unwrap(), Some(onto));
    let mapped = published.publication.state.mapped_tip;
    assert_eq!(
        repo.value_bounded(mapped, remote_element, 1024).unwrap(),
        Some(remote_value)
    );
    assert_eq!(
        repo.bounded_revision_envelope(mapped).unwrap().parents(),
        &[onto]
    );
    for key in [b"base".as_slice(), b"new"] {
        let element = codec::record_id(address(key), &mut context()).unwrap();
        assert_eq!(
            repo.value_bounded(mapped, element, 1024).unwrap(),
            repo.value_bounded(source_tip, element, 1024).unwrap()
        );
    }
    assert_eq!(
        repo.head(&started.archive_branch).unwrap(),
        Some(source_tip)
    );
}

fn download_prepared_transfer(
    artifact: &std::path::Path,
    manifest: &std::path::Path,
    transfer: ContentId,
    cache: &std::path::Path,
    max_chunks: usize,
) -> bimv_exchange::transfer::stream::DownloadReport {
    use bimv_exchange::transfer::{Limits, stream::Download};
    let mut server = Command::new(env!("CARGO_BIN_EXE_bimv"))
        .args(["exchange", "transfer", "serve"])
        .arg(artifact)
        .arg(manifest)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let result = Download::connect(
        server.stdout.take().unwrap(),
        server.stdin.take().unwrap(),
        transfer,
        Limits::default(),
    )
    .and_then(|download| download.receive(cache, max_chunks));
    let exit = server.wait().unwrap();
    let report = result.unwrap();
    assert!(exit.success());
    report
}

#[test]
fn editor_replay_applies_selected_sequence_then_publishes_source_branch() {
    let fixture = Fixture::new(true);
    let repo = Repository::open(&fixture.path).unwrap();
    repo.upgrade_merge_dag(Default::default()).unwrap();
    repo.upgrade_ref_events(Default::default()).unwrap();
    let source_tip = conflicting_edit(&repo, "main", fixture.base, 8);
    repo.create_branch("onto", Some(fixture.base)).unwrap();
    let onto_tip = conflicting_edit(&repo, "onto", fixture.base, 9);
    drop(repo);

    let mut editor = Editor::start(&fixture, &["--edit-branch", "main"]);
    assert!(editor.structured_replay);
    editor.ok(json!({"op":"open_edit","revision":source_tip}));
    let started = editor.ok(replay(json!({
        "action":"start","operation":WorkflowOperationId::from_bytes([81;16]),
        "boundary":fixture.base,"source_tip":source_tip,"onto":onto_tip,"onto_branch":"onto",
        "transaction":TransactionId::from_bytes([82;16])
    })))["replay"]
        .clone();
    assert_eq!(started["source_revisions"], 1);
    assert_eq!(
        editor.ok(json!({"op":"head","branch":"main"}))["head"],
        json!(source_tip)
    );

    let mut workspace = json!({"genesis":started["genesis"],"checkpoint":started["checkpoint"]});
    let conflicts = editor.ok(replay(json!({
        "action":"conflicts","workspace":workspace,"offset":0,"limit":10
    })))["replay"]
        .clone();
    assert_eq!(conflicts["total_conflicts"], 2);
    for (index, row) in conflicts["conflicts"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
    {
        let resolved = editor.ok(replay(json!({
            "action":"resolve","workspace":workspace,
            "namespace_hex":row["namespace_hex"],"key_hex":row["key_hex"],
            "take":{"take":"theirs"},"transaction":TransactionId::from_bytes([87+index as u8;16])
        })));
        workspace["checkpoint"] = resolved["replay"]["checkpoint"].clone();
    }

    let finished = editor.ok(replay(json!({
        "action":"finish","workspace":workspace,
        "model_transaction":TransactionId::from_bytes([83;16]),
        "workspace_transaction":TransactionId::from_bytes([84;16]),
        "message":"Replay source changes","allow_unvalidated":true
    })));
    assert_eq!(finished["edit_session_closed"], false);
    assert_eq!(finished["replay"]["outcome"], "applied");
    assert_eq!(finished["replay"]["semantically_validated"], false);
    let ready = finished["replay"]["checkpoint"].clone();
    let status = editor.ok(replay(
        json!({"action":"status","workspace":{"genesis":started["genesis"],"checkpoint":ready}}),
    ));
    assert_eq!(status["replay"]["state"]["phase"], "ready");
    assert_eq!(
        editor.ok(json!({"op":"head","branch":"main"}))["head"],
        json!(source_tip)
    );
    assert_eq!(
        editor.ok(json!({"op":"head","branch":"onto"}))["head"],
        json!(onto_tip)
    );

    let publish = replay(json!({
        "action":"publish","workspace":{"genesis":started["genesis"],"checkpoint":ready},
        "event_transaction":TransactionId::from_bytes([85;16]),
        "workspace_transaction":TransactionId::from_bytes([86;16]),"allow_unvalidated":true
    }));
    let published = editor.ok(publish.clone());
    assert_eq!(published["edit_session_closed"], true);
    assert_eq!(published["replay"]["state"]["phase"], "published");
    let new_tip = editor.ok(json!({"op":"head","branch":"main"}))["head"].clone();
    assert_ne!(new_tip, json!(source_tip));
    let opened = editor.ok(json!({"op":"open_edit","revision":new_tip}));
    let retry = editor.ok(publish);
    assert_eq!(retry["edit_session_closed"], false);
    assert_eq!(retry["replay"]["event"], published["replay"]["event"]);
    assert_eq!(retry["replay"]["workspace_receipt"]["replayed"], true);
    let edit = batch(
        new_tip,
        &opened["session"]["declaration"],
        b"after-rebase",
        89,
    );
    editor.ok(json!({"op":"prepare_edit","batch":edit}));
    editor.shutdown();

    use bimv_exchange::{
        ExchangeLimits,
        transfer::{Limits, build_event_manifest},
    };
    let source = Repository::open(&fixture.path).unwrap();
    let target = Fixture::new(true);
    assert_eq!(target.base, fixture.base);
    let replica = Repository::open(&target.path).unwrap();
    replica.upgrade_merge_dag(Default::default()).unwrap();
    replica.upgrade_ref_events(Default::default()).unwrap();
    drop(replica);

    let staging = target._directory.path();
    let artifact = staging.join("event.gbback");
    let capsule = source
        .export_ref_event_capsule(
            &artifact,
            staging,
            TransactionId::from_bytes([85; 16]),
            Default::default(),
        )
        .unwrap();
    let thin_path = staging.join("event.gbdelta");
    let thin = source
        .export_ref_event_delta(
            &thin_path,
            staging,
            TransactionId::from_bytes([85; 16]),
            fixture.base,
            Default::default(),
        )
        .unwrap();
    drop(source);
    let limits = Limits::default();
    let (manifest, _) = build_event_manifest(&artifact, limits, ExchangeLimits::default()).unwrap();
    let transfer = manifest.id(limits).unwrap();
    let cache_path = staging.join("event-cache");
    let cache = cache_path.as_path();
    let builder = fs::DirBuilder::new();
    #[cfg(unix)]
    let mut builder = builder;
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(cache).unwrap();
    let manifest_path = staging.join("event.manifest");
    fs::write(&manifest_path, manifest.encode(limits).unwrap()).unwrap();
    let first = download_prepared_transfer(&artifact, &manifest_path, transfer, cache, 1);
    assert_eq!(first.received_chunks, 1);
    assert!(first.missing_chunks > 0);
    assert_eq!(first.bundle_checksum, capsule.snapshot);
    assert!(!first.transport_complete && first.native_verification_required);
    let mut recipient = Editor::start(
        &target,
        &[
            "--edit-branch",
            "main",
            "--receive-cache",
            cache.to_str().unwrap(),
        ],
    );
    let opened = recipient.ok(json!({"op":"open_edit","revision":target.base}));
    let edit = batch(
        json!(target.base),
        &opened["session"]["declaration"],
        b"local-after-event",
        90,
    );
    let prepared = recipient.ok(json!({"op":"prepare_edit","batch":edit}));
    let import = json!({
        "op":"import_ref_event","transfer":transfer,"checksum":capsule.snapshot,"event":capsule.event
    });
    let cached = recipient.ok(json!({"op":"cached_ref_events","after":null,"limit":1}));
    let event = &cached["cache"]["transfers"][0];
    assert_eq!(event["ref_event"], json!(capsule.event));
    assert_eq!(event["id"], json!(transfer));
    assert_eq!(event["transport_complete"], false);
    assert!(cached["cache"]["next"].is_null());
    let deltas = recipient.ok(json!({"op":"cached_deltas","after":null,"limit":1}));
    assert_eq!(deltas["cache"]["transfers"], json!([]));
    let incomplete = recipient.call(import.clone());
    assert_eq!(incomplete["ok"], false, "{incomplete}");
    assert_eq!(
        recipient.ok(json!({"op":"head","branch":"main"}))["head"],
        json!(target.base)
    );

    assert_eq!(
        event["retained_chunks"],
        json!(first.total_chunks - first.missing_chunks)
    );
    let resumed =
        download_prepared_transfer(&artifact, &manifest_path, transfer, cache, usize::MAX);
    assert_eq!(resumed.transfer_id, first.transfer_id);
    assert_eq!(resumed.received_chunks, first.missing_chunks);
    assert!(resumed.transport_complete && resumed.native_verification_required);
    let mut wrong = import.clone();
    wrong["event"] = json!(ContentId::hash(b"incorrect expected event"));
    recipient.refuse(wrong, "invalid");
    let observed = recipient.ok(json!({"op":"retained_ref_events","after":null,"limit":1}));
    assert_eq!(observed["events"], json!([]));
    let received = recipient.ok(import.clone());
    assert_eq!(
        received["received"]["capsule"]["event"],
        json!(capsule.event)
    );
    assert_eq!(received["received"]["replayed"], false);
    assert_eq!(recipient.ok(import)["received"]["replayed"], true);
    assert_eq!(
        recipient.ok(json!({"op":"head","branch":"main"}))["head"],
        json!(target.base)
    );
    let local = recipient.ok(json!({"op":"commit_edit","token":prepared["token"]}));
    recipient.shutdown();
    let replica = Repository::open(&target.path).unwrap();
    assert_eq!(replica.verify(Default::default()).unwrap().ref_events, 1);
    assert_eq!(
        json!(replica.head("main").unwrap()),
        local["receipt"]["revision"]
    );

    use bimv_editor_client::{EditTarget, EditorClient};
    let identity = EditTarget {
        project: target.project,
        replica: replica.physical_replica_id().unwrap(),
        branch: "main".into(),
    };
    let local_head = replica.head("main").unwrap();
    drop(replica);
    let (manifest, _) =
        build_event_manifest(&thin_path, limits, ExchangeLimits::default()).unwrap();
    let transfer = manifest.id(limits).unwrap();
    let thin_manifest = staging.join("thin.manifest");
    fs::write(&thin_manifest, manifest.encode(limits).unwrap()).unwrap();
    let downloaded =
        download_prepared_transfer(&thin_path, &thin_manifest, transfer, cache, usize::MAX);
    assert!(downloaded.transport_complete && downloaded.native_verification_required);
    assert_eq!(downloaded.bundle_checksum, thin.snapshot);
    let mut child = target
        .command(target.project)
        .args([
            "--edit-branch",
            "main",
            "--web-preview",
            "--receive-cache",
            cache.to_str().unwrap(),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut client = EditorClient::connect(
        child.stdout.take().unwrap(),
        child.stdin.take().unwrap(),
        identity,
    )
    .unwrap();
    assert!(client.ref_event_intake());
    assert!(client.cached_ref_event_pages_available());
    let first = client.cached_ref_events(None, 1).unwrap();
    let next = first.next.unwrap();
    let second = client.cached_ref_events(Some(next), 1).unwrap();
    assert!(second.next.is_none());
    assert_eq!(first.transfers.len(), 1);
    assert_eq!(second.transfers.len(), 1);
    assert!(first.transfers[0].id < second.transfers[0].id);
    let descriptor = first
        .transfers
        .iter()
        .chain(&second.transfers)
        .find(|row| row.id == transfer)
        .unwrap();
    assert!(descriptor.transport_complete);
    assert_eq!(descriptor.checksum, thin.snapshot);
    assert_eq!(descriptor.ref_event, thin.event);
    let imported = client
        .import_cached_ref_event(descriptor.id, descriptor.checksum, descriptor.ref_event)
        .unwrap();
    assert_eq!(imported.checksum, thin.snapshot);
    assert_ne!(imported.checksum, imported.received.capsule.snapshot);
    assert_eq!(imported.received.capsule.snapshot, capsule.snapshot);
    assert!(imported.received.replayed);
    assert!(client.retained_ref_event_pages_available());
    let retained = client.retained_ref_events(None, 1).unwrap();
    assert_eq!(retained.events.len(), 1);
    let event = &retained.events[0];
    assert_eq!(event.event, descriptor.ref_event);
    assert_eq!(event.transaction, imported.received.capsule.transaction);
    assert_eq!(event.source, "main");
    assert_eq!(
        event.expected_source,
        bimv_core::ref_event::RefState::Present(source_tip)
    );
    let mapped: ContentId =
        serde_json::from_value(published["replay"]["state"]["mapped_tip"].clone()).unwrap();
    assert_eq!(
        event.replacement_source,
        bimv_core::ref_event::RefState::Present(mapped)
    );
    assert_ne!(Some(mapped), local_head);
    assert!(retained.next.is_none());
    assert!(
        client
            .retained_ref_events(Some(event.transaction), 1)
            .unwrap()
            .events
            .is_empty()
    );
    let (host, token) = client
        .web_preview_url()
        .unwrap()
        .strip_prefix("http://")
        .unwrap()
        .split_once("/#")
        .unwrap();
    let get = |path: &str, auth: bool| {
        let address = host.parse::<std::net::SocketAddr>().unwrap();
        let mut connection =
            std::net::TcpStream::connect_timeout(&address, Duration::from_secs(2)).unwrap();
        connection
            .set_read_timeout(Some(Duration::from_secs(4)))
            .unwrap();
        write!(connection, "GET {path} HTTP/1.1\r\nHost: {host}\r\n").unwrap();
        if auth {
            write!(connection, "Authorization: Bearer {token}\r\n").unwrap();
        }
        write!(connection, "\r\n").unwrap();
        let mut response = String::new();
        connection.read_to_string(&mut response).unwrap();
        response
    };
    let get_json = |path: &str| {
        let response = get(path, true);
        assert!(response.starts_with("HTTP/1.1 200"));
        serde_json::from_str::<Value>(response.split_once("\r\n\r\n").unwrap().1).unwrap()
    };
    assert_eq!(get_json("/api/project")["reference_events"], true);
    assert!(get("/api/reference-events?limit=1", false).starts_with("HTTP/1.1 403"));
    assert!(get("/api/reference-events?limit=65", true).starts_with("HTTP/1.1 400"));
    assert!(get("/api/reference-events?limit=1&limit=2", true).starts_with("HTTP/1.1 400"));
    assert_eq!(
        get_json("/api/reference-events?limit=1")["events"],
        json!([event])
    );
    assert_eq!(
        get_json(&format!(
            "/api/reference-events?after={}&limit=1",
            event.transaction
        ))["events"],
        json!([])
    );
    assert_eq!(client.head().unwrap(), local_head);
    client.shutdown().unwrap();
    assert!(child.wait().unwrap().success());
}

#[test]
fn rust_editor_client_starts_local_branch_integration_at_exact_heads() {
    use bimv_editor_client::{EditTarget, EditorClient};

    let fixture = Fixture::new(true);
    let repo = Repository::open(&fixture.path).unwrap();
    repo.upgrade_merge_dag(Default::default()).unwrap();
    repo.create_branch("topic", Some(fixture.base)).unwrap();
    let ours = conflicting_edit(&repo, "main", fixture.base, 2);
    let theirs = conflicting_edit(&repo, "topic", fixture.base, 3);
    repo.create_branch("cleanup", Some(ours)).unwrap();
    let target = EditTarget {
        project: fixture.project,
        replica: repo.physical_replica_id().unwrap(),
        branch: "main".into(),
    };
    drop(repo);

    let mut child = fixture
        .command(fixture.project)
        .args(["--edit-branch", "main", "--allow-branch-delete"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut client = EditorClient::connect(
        child.stdout.take().unwrap(),
        child.stdin.take().unwrap(),
        target,
    )
    .unwrap();
    let distance = client.history_distance(ours, theirs).unwrap().distance;
    assert_eq!(
        (distance.left_only, distance.right_only, distance.shared),
        (1, 1, 1)
    );
    let same = client.history_distance(ours, ours).unwrap().distance;
    assert_eq!((same.left_only, same.right_only, same.shared), (0, 0, 2));
    assert!(client.merge_bases_available());
    let bases = client.merge_bases(ours, theirs, None, 1).unwrap();
    assert_eq!(bases.bases, [fixture.base]);
    assert_eq!(bases.total_bases, 1);
    assert!(bases.next_after.is_none());
    assert!(
        client
            .merge_bases(ours, theirs, Some(fixture.base), 1)
            .unwrap()
            .bases
            .is_empty()
    );
    assert!(client.local_branch_integration_available());
    assert!(client.merged_branch_deletion_available());
    assert!(matches!(
        client.delete_merged_branch("cleanup", ours, "topic", ours),
        Err(bimv_editor_client::Error::Remote { code, .. }) if code == "head_changed"
    ));
    client
        .delete_merged_branch("cleanup", ours, "main", ours)
        .unwrap();
    assert!(
        client
            .branches(None, 20)
            .unwrap()
            .branches
            .iter()
            .all(|branch| branch.name != "cleanup")
    );

    let operation = WorkflowOperationId::from_bytes([1; 16]);
    let transaction = TransactionId::from_bytes([10; 16]);
    assert!(
        client
            .start_local_integration("topic", operation, ours, fixture.base, transaction)
            .is_err()
    );
    assert!(client.explicit_integration_base_available());
    let endpoints = bimv_editor_client::IntegrationEndpoints {
        base: fixture.base,
        ours,
        theirs,
    };
    assert!(
        client
            .start_local_integration_with_base(
                "topic",
                operation,
                bimv_editor_client::IntegrationEndpoints {
                    base: ours,
                    ..endpoints
                },
                transaction,
            )
            .is_err()
    );
    let started = client
        .start_local_integration_with_base("topic", operation, endpoints, transaction)
        .unwrap();
    assert_eq!(client.head().unwrap(), Some(ours));
    let preview = client
        .integration_preview(started.workspace, 0, 10)
        .unwrap();
    assert_eq!(preview.counts.unresolved, 2);
    let counts = client
        .integration_conflicts(started.workspace, 0, 0)
        .unwrap();
    assert_eq!(counts.total_conflicts, 2);
    assert!(counts.truncated);
    assert!(counts.conflicts.is_empty());
    assert_eq!(counts.next_offset, None);
    let first = client
        .integration_conflicts(started.workspace, 0, 1)
        .unwrap();
    let second = client
        .integration_conflicts(started.workspace, first.next_offset.unwrap(), 1)
        .unwrap();
    assert_ne!(first.conflicts[0].element, second.conflicts[0].element);
    assert_eq!(second.next_offset, None);
    let selected = &first.conflicts[0];
    let exact = client
        .integration_conflict_values(started.workspace, selected)
        .unwrap();
    assert_eq!(exact.workspace, started.workspace);
    assert_eq!(exact.key_hex, selected.key_hex);
    assert!(exact.ours.unwrap().value_hex.is_some());
    let resolved = client
        .resolve_integration_conflict(
            started.workspace,
            &first.conflicts[0],
            bimv_editor_client::IntegrationChoice::Ours,
            TransactionId::from_bytes([11; 16]),
        )
        .unwrap();
    let remaining = client
        .integration_conflicts(resolved.workspace, 0, 2)
        .unwrap();
    assert_eq!(remaining.unresolved_conflicts, 1);
    assert!(remaining.conflicts[0].choice_recorded);
    let retried = client
        .start_local_integration("topic", operation, ours, theirs, transaction)
        .unwrap();
    assert_eq!(retried.workspace, started.workspace);
    assert_eq!(retried.base, fixture.base);
    client.shutdown().unwrap();
    assert!(child.wait().unwrap().success());
}

#[test]
fn integrate_an_offline_branch_and_retry_after_both_heads_move() {
    let fixture = Fixture::new(true);
    let repo = Repository::open(&fixture.path).unwrap();
    repo.upgrade_merge_dag(Default::default()).unwrap();
    repo.create_branch("topic", Some(fixture.base)).unwrap();
    repo.create_branch("other", Some(fixture.base)).unwrap();
    let ours = conflicting_edit(&repo, "main", fixture.base, 2);
    let theirs = conflicting_edit(&repo, "topic", fixture.base, 3);
    repo.create_branch("received/local", Some(theirs)).unwrap();
    drop(repo);

    let start = |source_branch, source_tip| {
        integration(json!({
            "action":"start_local","source_branch":source_branch,"ours":ours,"theirs":source_tip,
            "operation":WorkflowOperationId::from_bytes([1;16]),
            "transaction":TransactionId::from_bytes([10;16])
        }))
    };
    let mut read_only = Editor::start(&fixture, &[]);
    assert!(!read_only.local_branch_integration);
    read_only.refuse(start("topic", theirs), "invalid");
    read_only.shutdown();

    let mut editor = Editor::start(&fixture, &["--edit-branch", "main"]);
    assert!(editor.local_branch_integration);
    editor.refuse(start("received/local", theirs), "invalid");
    editor.refuse(start("main", theirs), "invalid");
    editor.refuse(start("topic", fixture.base), "head_changed");
    editor.refuse(start("other", theirs), "head_changed");

    let opened = editor.ok(json!({"op":"open_edit","revision":ours}));
    let pending = batch(
        json!(ours),
        &opened["session"]["declaration"],
        b"pending",
        4,
    );
    let token = editor.ok(json!({"op":"prepare_edit","batch":pending}))["token"].clone();
    let start = start("topic", theirs);
    let started = editor.ok(start.clone());
    assert_eq!(started["edit_session_closed"], false);
    assert_eq!(started["integration"]["base"], json!(fixture.base));
    let genesis = &started["integration"]["genesis"];
    let mut workspace = json!({"genesis":genesis,"checkpoint":genesis});
    let listed = editor.ok(integration(json!({
        "action":"conflicts","workspace":workspace,"offset":0,"limit":2
    })));
    let conflicts = listed["integration"]["conflicts"].as_array().unwrap();
    assert_eq!(conflicts.len(), 2);
    for (index, conflict) in conflicts.iter().enumerate() {
        let resolved = editor.ok(integration(json!({
            "action":"resolve","workspace":workspace,"namespace_hex":conflict["namespace_hex"],
            "key_hex":conflict["key_hex"],"choice":{"take":"theirs"},
            "transaction":TransactionId::from_bytes([11 + index as u8;16])
        })));
        workspace["checkpoint"] = resolved["integration"]["checkpoint"].clone();
    }
    let finish = integration(json!({
        "action":"finish","workspace":workspace,
        "model_transaction":TransactionId::from_bytes([20;16]),
        "workspace_transaction":TransactionId::from_bytes([21;16]),
        "message":"Merge offline branch","allow_unvalidated":true
    }));
    editor.refuse(finish.clone(), "invalid");
    editor.ok(json!({"op":"discard_edit","token":token}));
    let finished = editor.ok(finish.clone());
    assert_eq!(finished["edit_session_closed"], true);
    assert_eq!(finished["integration"]["semantically_validated"], false);
    let merged: ContentId =
        serde_json::from_value(finished["integration"]["model_receipt"]["revision"].clone())
            .unwrap();
    editor.shutdown();

    let repo = Repository::open(&fixture.path).unwrap();
    assert_eq!(repo.head("main").unwrap(), Some(merged));
    assert_eq!(repo.head("topic").unwrap(), Some(theirs));
    assert_eq!(
        repo.bounded_revision_envelope(merged).unwrap().parents(),
        &[ours, theirs]
    );
    let element = codec::record_id(address(b"base"), &mut context()).unwrap();
    let value = repo.value_bounded(merged, element, 1024).unwrap().unwrap();
    assert_eq!(
        codec::decode_record(element, &value, &mut context())
            .unwrap()
            .value,
        &[3]
    );
    let latest_topic = conflicting_edit(&repo, "topic", theirs, 4);
    drop(repo);

    let mut reopened = Editor::start(&fixture, &["--edit-branch", "main"]);
    let replayed = reopened.ok(start);
    assert_eq!(replayed["integration"]["genesis"], *genesis);
    assert_eq!(
        replayed["integration"]["workspace_receipt"]["replayed"],
        true
    );
    reopened.ok(json!({"op":"open_edit","revision":merged}));
    let replayed = reopened.ok(finish);
    assert_eq!(replayed["edit_session_closed"], false);
    let receipt = &replayed["integration"]["model_receipt"];
    assert_eq!(receipt["replayed"], true);
    assert_eq!(receipt["revision"], json!(merged));
    let page = reopened.ok(json!({"op":"integration_workspaces","after":null,"limit":1}));
    let listed = &page["workspaces"][0];
    assert_eq!(listed["genesis"], *genesis);
    assert_eq!(listed["state"]["phase"], "finalized");
    assert_eq!(
        listed["state"]["completion"]["model_revision"],
        json!(merged)
    );
    assert!(page["next_after"].is_null());
    assert_eq!(
        reopened.ok(json!({"op":"head","branch":"main"}))["head"],
        json!(merged)
    );
    assert_eq!(
        reopened.ok(json!({"op":"head","branch":"topic"}))["head"],
        json!(latest_topic)
    );
    reopened.shutdown();
}

#[test]
fn integration_workspace_pages_recover_retained_choices_and_scope_by_target() {
    let fixture = Fixture::new(true);
    let repo = Repository::open(&fixture.path).unwrap();
    repo.upgrade_merge_dag(Default::default()).unwrap();
    repo.create_branch("topic", Some(fixture.base)).unwrap();
    let main = conflicting_edit(&repo, "main", fixture.base, 2);
    let topic = conflicting_edit(&repo, "topic", fixture.base, 3);
    drop(repo);

    let start = |operation, source, ours, theirs| {
        integration(json!({
            "action":"start_local","source_branch":source,"ours":ours,"theirs":theirs,
            "operation":WorkflowOperationId::from_bytes([operation;16]),
            "transaction":TransactionId::from_bytes([operation + 10;16])
        }))
    };
    let mut editor = Editor::start(&fixture, &["--edit-branch", "main"]);
    let active = editor.ok(start(1, "topic", main, topic));
    let genesis = &active["integration"]["genesis"];
    let at = json!({"genesis":genesis,"checkpoint":genesis});
    let page = editor.ok(integration(json!({
        "action":"conflicts","workspace":at,"offset":0,"limit":1
    })));
    let conflict = &page["integration"]["conflicts"][0];
    let resolved = editor.ok(integration(json!({
        "action":"resolve","workspace":at,"namespace_hex":conflict["namespace_hex"],
        "key_hex":conflict["key_hex"],"choice":{"take":"theirs"},
        "transaction":TransactionId::from_bytes([21;16])
    })));
    assert_ne!(resolved["integration"]["checkpoint"], *genesis);

    let terminal = editor.ok(start(3, "topic", main, topic));
    let terminal_genesis = &terminal["integration"]["genesis"];
    editor.ok(integration(json!({
        "action":"cancel","workspace":{"genesis":terminal_genesis,"checkpoint":terminal_genesis},
        "transaction":TransactionId::from_bytes([22;16])
    })));
    editor.shutdown();

    let mut other = Editor::start(&fixture, &["--edit-branch", "topic"]);
    let other_workflow = other.ok(start(2, "main", topic, main));
    other.shutdown();

    let list =
        |after: Value, limit| json!({"op":"integration_workspaces","after":after,"limit":limit});
    let mut read_only = Editor::start(&fixture, &[]);
    read_only.refuse(list(Value::Null, 1), "invalid");
    read_only.shutdown();

    let repo = Repository::open(&fixture.path).unwrap();
    let latest_topic = conflicting_edit(&repo, "topic", topic, 4);
    drop(repo);

    let mut reopened = Editor::start(&fixture, &["--edit-branch", "main"]);
    let first = reopened.ok(list(Value::Null, 1));
    assert_eq!(first["workspaces"].as_array().unwrap().len(), 1);
    let restored = &first["workspaces"][0];
    assert_eq!(restored["model_branch"], "main");
    assert_eq!(restored["state"]["phase"], "active");
    assert_eq!(restored["retained_choices"], 1);
    assert_ne!(restored["genesis"], restored["checkpoint"]);
    assert_eq!(first["next_after"], restored["workspace_branch"]);

    let empty = reopened.ok(list(first["next_after"].clone(), 1));
    assert_eq!(empty["workspaces"], json!([]));
    assert_eq!(
        empty["next_after"],
        other_workflow["integration"]["workspace_branch"]
    );

    let last = reopened.ok(list(empty["next_after"].clone(), 1));
    assert_eq!(last["workspaces"].as_array().unwrap().len(), 1);
    assert_eq!(last["workspaces"][0]["state"]["phase"], "cancelled");
    assert_eq!(last["workspaces"][0]["model_branch"], "main");
    assert!(last["next_after"].is_null());

    let at = json!({"genesis":restored["genesis"],"checkpoint":restored["checkpoint"]});
    let conflicts = reopened.ok(integration(json!({
        "action":"conflicts","workspace":at,"offset":0,"limit":0
    })));
    assert_eq!(conflicts["integration"]["total_conflicts"], 2);
    assert_eq!(conflicts["integration"]["unresolved_conflicts"], 1);
    assert_eq!(
        reopened.ok(json!({"op":"head","branch":"main"}))["head"],
        json!(main)
    );
    assert_eq!(
        reopened.ok(json!({"op":"head","branch":"topic"}))["head"],
        json!(latest_topic)
    );
    reopened.refuse(list(Value::Null, 0), "limit");
    reopened.refuse(list(Value::Null, 17), "limit");
    reopened.refuse(list(json!("topic"), 1), "invalid");
    reopened.shutdown();

    let target = {
        let repo = Repository::open(&fixture.path).unwrap();
        bimv_editor_client::EditTarget {
            project: fixture.project,
            replica: repo.physical_replica_id().unwrap(),
            branch: "main".into(),
        }
    };
    let mut child = fixture
        .command(fixture.project)
        .args(["--edit-branch", "main"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut client = bimv_editor_client::EditorClient::connect(
        child.stdout.take().unwrap(),
        child.stdin.take().unwrap(),
        target,
    )
    .unwrap();
    let active = client.integration_workspaces(None, 1).unwrap();
    let saved = &active.workspaces[0];
    assert_eq!(
        saved.state.phase,
        bimv_editor_client::IntegrationPhase::Active
    );
    assert_eq!(saved.retained_choices, 1);
    assert_eq!(client.integration_status(saved.workspace).unwrap(), *saved);
    assert_eq!(
        client
            .integration_preview(saved.workspace, 0, 0)
            .unwrap()
            .counts
            .unresolved,
        1
    );
    let empty = client
        .integration_workspaces(active.next_after.as_deref(), 1)
        .unwrap();
    assert!(empty.workspaces.is_empty());
    assert!(empty.next_after.is_some());
    let last = client
        .integration_workspaces(empty.next_after.as_deref(), 1)
        .unwrap();
    assert_eq!(
        last.workspaces[0].state.phase,
        bimv_editor_client::IntegrationPhase::Cancelled
    );
    assert!(last.next_after.is_none());
    client.shutdown().unwrap();
    assert!(child.wait().unwrap().success());
}

#[cfg(unix)]
#[test]
fn offered_watch_pins_partial_transfers_across_source_and_offer_updates() {
    use std::{io::BufRead, os::unix::fs::PermissionsExt};

    let local = Fixture::new(true);
    let source = Fixture::new(true);
    assert_eq!(local.base, source.base);
    let repo = Repository::open(&source.path).unwrap();
    let remote = conflicting_edit(&repo, "main", source.base, 8);
    let staging = local._directory.path();
    // Determine a cap that leaves the last payload chunk outstanding.
    let artifact = staging.join("first-delta");
    repo.export_local_delta(
        "main",
        source.base,
        remote,
        &mut File::create(&artifact).unwrap(),
        Default::default(),
    )
    .unwrap();
    drop(repo);
    let (manifest, _) = bimv_exchange::transfer::build_delta_manifest(
        &artifact,
        Default::default(),
        Default::default(),
    )
    .unwrap();
    assert!(manifest.chunks.len() >= 3);
    let partial_cap = (manifest.chunks.len() - 2).to_string();
    let cache = staging.join("watch-cache");
    let offer_file = staging.join("offer.json");
    let offer_next = staging.join("offer.pending");
    let wrapper = staging.join("ssh");
    fs::write(&wrapper, "#!/bin/sh\nexec \"$BIMV_TEST_BIN\" exchange transfer serve-delta \"$BIMV_TEST_SOURCE\" --branch main\n").unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o700)).unwrap();
    let mut editor = Editor::start(
        &local,
        &[
            "--edit-branch",
            "main",
            "--receive-cache",
            cache.to_str().unwrap(),
        ],
    );
    let offer = editor.ok(json!({"op":"offer_delta","branches":["main"],"limit":16}));
    fs::write(&offer_file, serde_json::to_vec(&offer["offer"]).unwrap()).unwrap();

    let mut watch = Command::new(env!("CARGO_BIN_EXE_bimv"))
        .args(["exchange", "transfer", "watch-offered-ssh", "test-peer"])
        .arg(&offer_file)
        .arg(&cache)
        .args([
            "--attempts",
            "3",
            "--max-chunks-per-run",
            &partial_cap,
            "--interval-seconds",
            "3",
            "--max-transfer-seconds",
            "10",
        ])
        .env("PATH", staging)
        .env("BIMV_TEST_BIN", env!("CARGO_BIN_EXE_bimv"))
        .env("BIMV_TEST_SOURCE", &source.path)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = std::io::BufReader::new(watch.stdout.take().unwrap()).lines();
    let mut read_pass =
        || -> Value { serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap() };
    let first = read_pass();
    assert_eq!(first["result"]["state"], "partial", "{first}");
    let transfer = &first["result"]["transfer"];
    assert_eq!(transfer["selection"]["head"], json!(remote));
    assert_eq!(transfer["missing_chunks"], 1);
    let pinned = transfer["transfer_id"].clone();
    assert_eq!(first["resume"], pinned);
    let update_offer = |offer: &Value| {
        fs::write(&offer_next, serde_json::to_vec(&offer["offer"]).unwrap()).unwrap();
        fs::rename(&offer_next, &offer_file).unwrap();
    };

    let source_repo = Repository::open(&source.path).unwrap();
    let newer = conflicting_edit(&source_repo, "main", remote, 9);
    drop(source_repo);
    let opened = editor.ok(json!({"op":"open_edit","revision":local.base}));
    let edit = batch(
        json!(local.base),
        &opened["session"]["declaration"],
        b"local-during-watch",
        10,
    );
    let prepared = editor.ok(json!({"op":"prepare_edit","batch":edit}));
    let saved = editor.ok(json!({"op":"commit_edit","token":prepared["token"]}));
    let local_head = &saved["receipt"]["revision"];
    let changed_offer = editor.ok(json!({"op":"offer_delta","branches":["main"],"limit":1}));
    assert_eq!(changed_offer["offer"]["candidates"], json!([local_head]));
    update_offer(&changed_offer);

    let second = read_pass();
    assert_eq!(second["result"]["state"], "cached", "{second}");
    assert!(second["resume"].is_null());
    let transfer = &second["result"]["transfer"];
    assert_eq!(transfer["transfer_id"], pinned);
    assert_eq!(transfer["selection"]["head"], json!(remote));
    assert_eq!(transfer["received_chunks"], 1);
    let received = editor.ok(json!({
        "op":"import_delta","transfer":pinned,"checksum":transfer["bundle_checksum"]
    }));
    let alias = received["delta"]["received_ref"].as_str().unwrap();
    let offer = editor.ok(json!({"op":"offer_delta","branches":[alias],"limit":1}));
    assert_eq!(offer["offer"]["candidates"], json!([remote]));
    update_offer(&offer);

    let third = read_pass();
    let transfer = &third["result"]["transfer"];
    assert_eq!(transfer["selection"]["head"], json!(newer), "{third}");
    assert_eq!(transfer["selection"]["base"], json!(remote));
    assert_ne!(transfer["transfer_id"], pinned);
    assert!(lines.next().is_none());
    assert!(watch.wait().unwrap().success());
    assert_eq!(
        editor.ok(json!({"op":"head","branch":"main"}))["head"],
        *local_head
    );
    editor.shutdown();
}

#[test]
fn receive_a_delta_while_a_local_edit_is_prepared() {
    let fixture = Fixture::new(true);
    let earlier = "received/archive/earlier";
    let repository = Repository::open(&fixture.path).unwrap();
    repository
        .create_branch(earlier, Some(fixture.base))
        .unwrap();
    repository
        .create_branch("received-mirror/local", Some(fixture.base))
        .unwrap();
    repository
        .create_branch("workflow/internal", Some(fixture.base))
        .unwrap();
    drop(repository);
    let source = Fixture::new(true);
    assert_eq!(source.base, fixture.base);
    let repo = Repository::open(&source.path).unwrap();
    let remote_address = address(b"remote");
    let remote_element = codec::record_id(remote_address, &mut context()).unwrap();
    let remote_value = codec::encode_record(
        RecordRef {
            address: remote_address,
            value: b"received",
        },
        &mut context(),
    )
    .unwrap();
    let remote = repo
        .commit(&CommitRequest {
            branch: "main".into(),
            expected_head: Some(source.base),
            transaction: TransactionId::from_bytes([4; 16]),
            changes: vec![Change {
                element: remote_element,
                expected: None,
                value: Some(remote_value.clone()),
            }],
            message: "Remote draft".into(),
        })
        .unwrap()
        .revision;
    let directory = fixture._directory.path();
    let artifact = directory.join("artifact");
    let manifest = directory.join("manifest");
    let cache = directory.join("cache");
    repo.export_local_delta(
        "main",
        source.base,
        remote,
        &mut File::create(&artifact).unwrap(),
        Default::default(),
    )
    .unwrap();
    use bimv_core::adapter::{
        native::read_revision_declaration,
        scene::{SceneLimits, wire::write_scene},
    };
    let declaration = read_revision_declaration(&repo, remote, &mut context())
        .unwrap()
        .unwrap()
        .0;
    drop(repo);
    let scene_file = directory.join("derived.gbsc");
    let scene = scene_fixture::empty_scene(fixture.project, remote, declaration);
    write_scene(
        &scene,
        fixture.project,
        remote,
        File::create(&scene_file).unwrap(),
        SceneLimits::default(),
        &mut context(),
    )
    .unwrap();
    let source_path = source.path.to_str().unwrap();
    let remote_id = remote.to_string();
    bimv(&[
        "scene",
        "attach",
        source_path,
        &remote_id,
        scene_file.to_str().unwrap(),
    ]);
    let package = directory.join("scene-package");
    let packed = bimv(&[
        "scene",
        "pack",
        source_path,
        package.to_str().unwrap(),
        "--revision",
        &remote_id,
    ]);
    let index = packed["scene_index"].as_str().unwrap();
    let inbox = directory.join("scene-inbox");
    let mut inbox_builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        inbox_builder.mode(0o700);
    }
    inbox_builder.recursive(false).create(&inbox).unwrap();
    fs::rename(package, inbox.join(index)).unwrap();
    let inbox = inbox.to_str().unwrap();
    let import_scene = json!({"op":"import_scene_package","expected_index":index});
    let artifact = artifact.to_str().unwrap();
    let manifest = manifest.to_str().unwrap();
    let cache = cache.to_str().unwrap();
    let prepared = transfer(&["prepare-delta", artifact, manifest]);
    let id = prepared["transfer_id"].as_str().unwrap();
    let checksum = prepared["bundle_checksum"].as_str().unwrap();
    let import = json!({"op":"import_delta","transfer":id,"checksum":checksum});

    let mut editor = Editor::start(
        &fixture,
        &[
            "--edit-branch",
            "main",
            "--receive-cache",
            cache,
            "--scene-inbox",
            inbox,
        ],
    );
    let offer = editor.ok(json!({"op":"offer_delta","branches":["main"],"limit":16}));
    assert_eq!(offer["offer"]["project"], json!(fixture.project));
    assert_eq!(offer["offer"]["candidates"], json!([fixture.base]));
    let offer_file = directory.join("offer.json");
    fs::write(&offer_file, serde_json::to_vec(&offer["offer"]).unwrap()).unwrap();
    let state = editor.ok(json!({"op":"open_edit","revision":fixture.base}));
    let local = batch(
        json!(fixture.base),
        &state["session"]["declaration"],
        b"local",
        2,
    );
    let token = editor.ok(json!({"op":"prepare_edit","batch":local}))["token"].clone();
    editor.refuse(import_scene.clone(), "missing_object");
    assert!(!fixture.path.join("scenes").exists());

    let first_received_page = json!({"op":"received_branches","after":null,"limit":1});
    let earlier_row = json!({"name":earlier,"head":fixture.base,"kind":"received"});
    assert_eq!(
        editor.ok(first_received_page.clone()),
        json!({"branches":[earlier_row],"next_after":null})
    );
    let receive = [
        "receive",
        cache,
        artifact,
        manifest,
        "--expected-manifest",
        id,
    ];
    transfer(&[receive.as_slice(), &["--max-chunks-per-run", "1"]].concat());
    let cached = json!({"op":"cached_deltas","after":null,"limit":1});
    let partial = editor.ok(cached.clone());
    let background = editor.ok(json!({"op":"cached_deltas_start","after":null,"limit":1}));
    assert_eq!(background["state"], "running");
    let status = json!({"op":"cached_deltas_status","job":background["job"]});
    assert_eq!(
        editor.ok(json!({"op":"head","branch":"main"}))["head"],
        json!(fixture.base)
    );
    let started = std::time::Instant::now();
    loop {
        let reply = editor.ok(status.clone());
        if reply["state"] == "ready" {
            assert_eq!(reply["cache"], partial["cache"]);
            assert_eq!(editor.ok(status.clone()), reply);
            break;
        }
        assert_eq!(reply["state"], "running", "{reply}");
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
        std::thread::sleep(std::time::Duration::from_millis(5));
    }

    assert_eq!(
        partial["cache"]["transfers"][0]["delta_head"],
        json!(remote)
    );
    assert_eq!(
        partial["cache"]["transfers"][0]["transport_complete"],
        false
    );
    editor.refuse(import.clone(), "invalid");
    let alias = format!("received/closure/{remote}");
    editor.refuse(json!({"op":"head","branch":alias}), "missing_branch");

    transfer(&receive);
    let absent_config = directory.join("no-ssh-config");
    let resume = [
        "fetch-offered-delta-ssh",
        "offline.invalid",
        offer_file.to_str().unwrap(),
        cache,
        "--resume",
        id,
        "--ssh-config",
        absent_config.to_str().unwrap(),
        "--expected-head",
    ];
    let failed_resume = |head: &str| {
        let output = Command::new(env!("CARGO_BIN_EXE_bimv"))
            .args(["exchange", "transfer"])
            .args(resume)
            .arg(head)
            .output()
            .unwrap();
        assert!(!output.status.success());
        String::from_utf8_lossy(&output.stderr).into_owned()
    };
    assert!(
        failed_resume(&fixture.base.to_string()).contains("does not match the offer and head pin")
    );
    let resumed = transfer(&[resume.as_slice(), &[&remote_id]].concat());
    assert_eq!(resumed["transfer_id"], id);
    assert_eq!(resumed["bundle_checksum"], checksum);
    assert_eq!(resumed["received_chunks"], 0);
    assert_eq!(resumed["transport_complete"], true);
    assert_eq!(resumed["native_verification_required"], true);
    assert_eq!(resumed["selection"]["head"], json!(remote));
    let mut wrong = import.clone();
    wrong["checksum"] = json!(ContentId::hash(b"different artifact"));
    editor.refuse(wrong, "invalid");
    let manifest =
        bimv_exchange::transfer::Manifest::decode(&fs::read(manifest).unwrap(), Default::default())
            .unwrap();
    let chunk = std::path::Path::new(cache)
        .join("chunks")
        .join(manifest.chunks[1].hash.to_string());
    let bytes = fs::read(&chunk).unwrap();
    let mut damaged = bytes.clone();
    damaged[0] ^= 1;
    fs::write(&chunk, damaged).unwrap();
    assert!(failed_resume(&remote_id).contains("cached delta integrity"));
    editor.refuse(cached.clone(), "invalid");
    editor.refuse(import.clone(), "invalid");
    fs::write(&chunk, bytes).unwrap();
    let prepare = json!({
        "op":"prepare_delta_start","transfer":id,"checksum":checksum,"revision":remote
    });
    let poll = |editor: &mut Editor, job: &Value, expected: &str| {
        let started = Instant::now();
        loop {
            let state = editor.ok(json!({"op":"prepare_delta_poll","job":job}));
            if state["state"] == expected {
                assert_eq!(state["revision"], json!(remote));
                break;
            }
            assert!(matches!(
                state["state"].as_str(),
                Some("running" | "cancelling")
            ));
            assert!(started.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    let cancelled = editor.ok(prepare.clone());
    assert_eq!(
        editor.ok(json!({"op":"prepare_delta_cancel","job":cancelled["job"]}))["state"],
        "cancelling"
    );
    poll(&mut editor, &cancelled["job"], "cancelled");
    let prepared = editor.ok(prepare.clone());
    assert_eq!(prepared["state"], "running");
    assert_eq!(
        editor.ok(json!({"op":"head","branch":"main"}))["head"],
        json!(fixture.base)
    );
    poll(&mut editor, &prepared["job"], "delta_ready");
    editor.refuse(json!({"op":"head","branch":alias}), "missing_branch");
    editor.refuse(prepare, "invalid");
    let importing = editor.ok(json!({"op":"import_prepared_delta_start","job":prepared["job"]}));
    assert_eq!(importing["state"], "running");
    assert_eq!(importing["revision"], json!(remote));
    assert_ne!(importing["job"], prepared["job"]);
    assert_eq!(
        editor.ok(json!({"op":"head","branch":"main"}))["head"],
        json!(fixture.base)
    );
    editor.refuse(json!({"op":"commit_edit","token":token}), "invalid");
    let started = Instant::now();
    let delta = loop {
        let response = editor.ok(json!({"op":"import_prepared_delta_poll","job":importing["job"]}));
        if response["state"] == "delta_imported" {
            break response["delta"].clone();
        }
        assert_eq!(response["state"], "running");
        assert!(started.elapsed() < Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(5));
    };
    assert_eq!(delta["head"], json!(remote));
    assert_eq!(delta["received_ref"], alias);
    assert_eq!(delta["ref_created"], true);
    let preview = editor.ok(json!({
        "op":"preview_received_update","working_head":fixture.base,"received_head":remote
    }));
    assert_eq!(
        preview["distance"],
        json!({"left_only":0,"right_only":1,"shared":1})
    );
    assert_eq!(preview["matching_adapter_declaration"], true);
    assert_eq!(preview["prepared_edit"], true);
    let assembled = PathBuf::from(cache)
        .join("transfers")
        .join(id)
        .join("assembled.bundle");
    let intact = fs::read(&assembled).unwrap();
    let mut damaged = intact.clone();
    damaged[0] ^= 1;
    fs::write(&assembled, damaged).unwrap();
    editor.refuse(import.clone(), "invalid");
    assert_eq!(
        editor.ok(json!({"op":"head","branch":"main"}))["head"],
        json!(fixture.base)
    );
    fs::write(&assembled, intact).unwrap();
    assert_eq!(editor.ok(import.clone())["delta"]["ref_created"], false);
    let imported = editor.ok(import_scene.clone());
    assert_eq!(imported["installed"], 1);
    assert_eq!(imported["already_present"], 0);
    assert_eq!(imported["scene_index"], index);
    assert_eq!(imported["revisions"], json!([remote]));
    assert_eq!(imported["scenes"], packed["scenes"]);
    assert_eq!(editor.ok(import_scene.clone())["already_present"], 1);
    assert_eq!(
        editor.ok(json!({"op":"scene_status","revision":remote}))["available"],
        true
    );

    let first_page = editor.ok(first_received_page.clone());
    assert_eq!(
        first_page,
        json!({"branches":[earlier_row],"next_after":earlier})
    );
    let second_received_page = json!({
        "op":"received_branches","after":first_page["next_after"],"limit":1
    });
    let remote_page = json!({
        "branches":[{"name":alias,"head":remote,"kind":"received"}],"next_after":null
    });
    assert_eq!(editor.ok(second_received_page.clone()), remote_page);
    assert_eq!(
        editor.ok(json!({"op":"head","branch":alias}))["head"],
        json!(remote)
    );
    assert_eq!(
        editor.ok(json!({"op":"head","branch":"main"}))["head"],
        json!(fixture.base)
    );
    assert_eq!(
        editor.ok(json!({"op":"read_value","revision":remote,"element":remote_element}))["value"],
        json!(remote_value)
    );
    let local_revision =
        editor.ok(json!({"op":"commit_edit","token":token}))["receipt"]["revision"].clone();
    assert_ne!(local_revision, json!(remote));
    editor.shutdown();

    let mut restarted = Editor::start(
        &fixture,
        &["--receive-cache", cache, "--scene-inbox", inbox],
    );
    assert_eq!(restarted.ok(import_scene)["already_present"], 1);
    assert_eq!(restarted.ok(first_received_page), first_page);
    assert_eq!(restarted.ok(second_received_page), remote_page);
    let discovered = restarted.ok(cached);
    let download = &discovered["cache"]["transfers"][0];
    assert_eq!(download["transport_complete"], true);
    assert_eq!(download["delta_head"], json!(remote));
    assert_eq!(download["project"], json!(fixture.project));
    assert_eq!(download["id"], id);
    assert_eq!(download["checksum"], checksum);
    let replay = restarted.ok(json!({
        "op":"import_delta","transfer":download["id"],"checksum":download["checksum"]
    }));
    assert_eq!(replay["delta"]["ref_created"], false);
    assert_eq!(replay["delta"]["objects_inserted"], 0);
    assert_eq!(
        restarted.ok(json!({"op":"head","branch":"main"}))["head"],
        local_revision
    );
    let offer = restarted.ok(json!({"op":"offer_delta","branches":["main",alias],"limit":16}));
    assert_eq!(
        offer["offer"]["candidates"],
        json!([local_revision, remote, fixture.base])
    );
    restarted.shutdown();

    let target = {
        let repo = Repository::open(&fixture.path).unwrap();
        bimv_editor_client::EditTarget {
            project: fixture.project,
            replica: repo.physical_replica_id().unwrap(),
            branch: "main".into(),
        }
    };
    let mut child = fixture
        .command(fixture.project)
        .args(["--edit-branch", "main", "--receive-cache", cache])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut client = bimv_editor_client::EditorClient::connect(
        child.stdout.take().unwrap(),
        child.stdin.take().unwrap(),
        target,
    )
    .unwrap();
    assert!(client.delta_intake());
    assert!(client.cached_delta_pages_available());
    let synchronous = client.cached_deltas(None, 1).unwrap();
    assert_eq!(synchronous.transfers.len(), 1);
    let transfer = &synchronous.transfers[0];
    assert_eq!(json!(transfer.id), id);
    assert_eq!(json!(transfer.checksum), checksum);
    assert_eq!(transfer.delta_head, remote);
    assert!(transfer.transport_complete);
    assert!(synchronous.next.is_none());
    let after_last = client.cached_deltas(Some(transfer.id), 1).unwrap();
    assert!(after_last.transfers.is_empty() && after_last.next.is_none());
    let typed_offer = client.offer_delta_bases(&["main", &alias], 16).unwrap();
    assert_eq!(json!(typed_offer), offer["offer"]);
    let local_head = client.head().unwrap().unwrap();
    assert!(client.received_update_preview_available());
    assert!(
        client
            .preview_received_update(fixture.base, remote)
            .is_err()
    );
    let preview = client.preview_received_update(local_head, remote).unwrap();
    assert_eq!(preview.distance.left_only, 1);
    assert_eq!(preview.distance.right_only, 1);
    assert!(!preview.working_is_ancestor());
    assert!(preview.matching_adapter_declaration);
    assert!(!preview.prepared_edit);

    assert!(client.cached_delta_cancellation_available());
    let cancelled_job = client.start_cached_delta_page(None, 1).unwrap();
    let mut status = client.cancel_cached_delta_page(cancelled_job).unwrap();
    let started = std::time::Instant::now();
    loop {
        use bimv_editor_client::CachedDeltaStatus;
        match status {
            CachedDeltaStatus::Cancelled | CachedDeltaStatus::Ready { .. } => break,
            CachedDeltaStatus::Cancelling => {
                assert!(started.elapsed() < std::time::Duration::from_secs(10));
                std::thread::sleep(std::time::Duration::from_millis(5));
                status = client.cached_delta_status(cancelled_job).unwrap();
            }
            status => panic!("unexpected cache cancellation outcome: {status:?}"),
        }
    }

    let job = client.start_cached_delta_page(None, 1).unwrap();
    let started = std::time::Instant::now();
    let completed = loop {
        use bimv_editor_client::CachedDeltaStatus;
        match client.cached_delta_status(job).unwrap() {
            CachedDeltaStatus::Ready { cache } => break cache,
            CachedDeltaStatus::Running => {
                assert!(started.elapsed() < std::time::Duration::from_secs(10));
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            status => panic!("cache scan did not complete: {status:?}"),
        }
    };
    let observed = client.cached_delta_page(job, None, 1).unwrap();
    assert_eq!(observed, completed);
    assert_eq!(observed, synchronous);
    let after_last = client
        .cached_delta_page(job, Some(observed.transfers[0].id), 1)
        .unwrap();
    assert!(after_last.transfers.is_empty() && after_last.next.is_none());
    let delta = client.import_cached_delta(transfer).unwrap();
    assert_eq!(delta.head, remote);
    assert_eq!(delta.base, fixture.base);
    assert!(!delta.ref_created);
    assert_eq!(delta.objects_inserted, 0);
    assert_eq!(json!(client.head().unwrap()), local_revision);
    client.shutdown().unwrap();
    assert!(child.wait().unwrap().success());
}

#[test]
fn supervised_edits_reuse_one_owner_and_recover_after_a_lost_reply() {
    let mut fixture = Fixture::new(true);
    let repo = Repository::open(&fixture.path).unwrap();
    fixture.base = conflicting_edit(&repo, "main", fixture.base, 6);
    drop(repo);
    let mut editor = Editor::start(&fixture, &["--edit-branch", "main"]);
    assert!(matches!(
        Repository::open(&fixture.path),
        Err(Error::StorageBusy(_))
    ));
    assert_eq!(
        editor.ok(json!({"op":"head","branch":"main"}))["head"],
        json!(fixture.base)
    );
    editor.refuse(
        json!({"op":"open_edit","revision":ContentId::hash(b"other")}),
        "head_changed",
    );
    let state = editor.ok(json!({"op":"open_edit","revision":fixture.base}))["session"].clone();
    assert_eq!(state["records"], 2);
    let declaration = &state["declaration"];
    let first = batch(json!(fixture.base), declaration, b"first", 2);
    let mut incorrect = first.clone();
    incorrect["changes"][0]["expected_blob"] = json!(ContentId::hash(b"absent"));
    editor.refuse(
        json!({"op":"prepare_edit","batch":incorrect}),
        "precondition",
    );
    let token = editor.ok(json!({"op":"prepare_edit","batch":first}))["token"].clone();
    editor.refuse(json!({"op":"close_edit"}), "invalid");
    assert_eq!(
        editor.ok(json!({"op":"head","branch":"main"}))["head"],
        json!(fixture.base)
    );
    let committed = editor.ok(json!({"op":"commit_edit","token":token}));
    let revision = &committed["receipt"]["revision"];
    assert_eq!(committed["receipt"]["replayed"], false);
    assert_eq!(committed["semantically_validated"], false);
    assert_eq!(committed["session"]["records"], 3);
    let replayed = editor.ok(json!({"op":"commit_edit","token":token}));
    assert_eq!(replayed["receipt"]["replayed"], true);
    assert_eq!(&replayed["receipt"]["revision"], revision);
    editor.ok(json!({"op":"discard_edit","token":token}));
    editor.refuse(json!({"op":"commit_edit","token":token}), "invalid");

    let added = codec::record_id(address(b"first"), &mut context()).unwrap();
    let compare = editor.ok(json!({"op":"compare","before":fixture.base,"after":revision}));
    assert_eq!(compare["report"]["added"], 1);
    assert_eq!(compare["changes"][0]["element"], json!(added));
    assert!(compare["changes"][0]["before"].is_null());
    let expected = codec::encode_record(
        RecordRef {
            address: address(b"first"),
            value: &[7, 8],
        },
        &mut context(),
    )
    .unwrap();
    assert_eq!(
        editor.ok(json!({"op":"read_value","revision":revision,"element":added}))["value"],
        json!(expected)
    );
    assert!(
        editor.ok(json!({"op":"read_value","revision":fixture.base,"element":added}))["value"]
            .is_null()
    );

    let mut second = batch(revision.clone(), declaration, b"first", 3);
    second["changes"][0]["expected_blob"] = json!(Repository::blob_id(&expected));
    second["changes"][0]["value"] = json!([9, 10]);
    assert!(editor.ok(json!({"op":"recover_edit","batch":second}))["receipt"].is_null());
    let started = editor.ok(json!({"op":"recover_edit_start","batch":second}));
    let job = &started["job"];
    assert_eq!(&started["revision"], revision);
    editor.refuse(json!({"op":"open_edit_poll","job":job}), "invalid");
    assert_eq!(
        &editor.ok(json!({"op":"head","branch":"main"}))["head"],
        revision
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let reply = editor.ok(json!({"op":"recover_edit_poll","job":job}));
        if reply["state"] == "recovered" {
            assert!(reply["receipt"].is_null());
            assert_eq!(reply["semantically_validated"], false);
            assert!(reply["verified_records"].as_u64().unwrap() > 0);
            break;
        }
        assert_eq!(reply["state"], "running");
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let started = editor.ok(json!({"op":"recover_edit_start","batch":second}));
    let job = &started["job"];
    assert_eq!(
        editor.ok(json!({"op":"recover_edit_cancel","job":job}))["state"],
        "cancelling"
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let reply = editor.ok(json!({"op":"recover_edit_poll","job":job}));
        if reply["state"] == "cancelled" {
            break;
        }
        assert_eq!(reply["state"], "cancelling");
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let token = editor.ok(json!({"op":"prepare_edit","batch":second}))["token"].clone();
    // Close the response pipe first to guarantee that the child cannot
    // acknowledge this request, then deliver the complete commit frame.
    drop(editor.output);
    let mut child = editor.child;
    let message = serde_json::to_vec(&json!({
        "version":1, "id":editor.id+1, "request":{"op":"commit_edit","token":token}
    }))
    .unwrap();
    let mut input = child.stdin.take().unwrap();
    input
        .write_all(&(message.len() as u32).to_be_bytes())
        .unwrap();
    input.write_all(&message).unwrap();
    drop(input);
    assert!(!child.wait().unwrap().success());

    let mut restarted = Editor::start(
        &fixture,
        &["--edit-branch", "main", "--baseline-records", "1"],
    );
    assert_eq!(restarted.replica, editor.replica);
    let recovered = restarted.ok(json!({"op":"recover_edit","batch":second}));
    assert_eq!(recovered["receipt"]["replayed"], true);
    assert_eq!(recovered["semantically_validated"], false);
    let started = restarted.ok(json!({"op":"recover_edit_start","batch":second}));
    let job = &started["job"];
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let reply = restarted.ok(json!({"op":"recover_edit_poll","job":job}));
        if reply["state"] == "recovered" {
            assert_eq!(reply["receipt"], recovered["receipt"]);
            assert_eq!(reply["verified_records"], 0);
            break;
        }
        assert_eq!(reply["state"], "running");
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let head = &recovered["receipt"]["revision"];
    assert_ne!(head, revision);
    restarted.refuse(json!({"op":"open_edit","revision":head}), "limit");

    let mut miss = second.clone();
    miss["transaction"] = json!(TransactionId::from_bytes([4; 16]));
    restarted.refuse(json!({"op":"recover_edit","batch":miss}), "limit");
    miss["declaration"] = json!(ContentId::hash(b"incorrect declaration on a miss"));
    restarted.refuse(json!({"op":"recover_edit","batch":miss}), "invalid");

    let mut modified = second.clone();
    modified["message"] = json!("Changed request after lost reply");
    restarted.refuse(
        json!({"op":"recover_edit","batch":modified}),
        "transaction_reused",
    );
    let mut wrong_declaration = second.clone();
    wrong_declaration["declaration"] = json!(ContentId::hash(b"another declaration"));
    restarted.refuse(
        json!({"op":"recover_edit","batch":wrong_declaration}),
        "invalid",
    );
    let mut wrong_preimage = second.clone();
    wrong_preimage["changes"][0]["expected_blob"] = Value::Null;
    restarted.refuse(
        json!({"op":"recover_edit","batch":wrong_preimage}),
        "precondition",
    );

    let older = restarted.ok(json!({"op":"recover_edit","batch":first}));
    assert_eq!(older["receipt"]["replayed"], true);
    assert_eq!(&older["receipt"]["revision"], revision);
    assert_eq!(
        &restarted.ok(json!({"op":"head","branch":"main"}))["head"],
        head
    );
    restarted.shutdown();
}

#[test]
fn rust_client_can_cancel_background_open_and_collect_a_fresh_session() {
    use bimv_editor_client::{EditOpening, EditTarget, EditorClient, Error, RevertSelection};
    let fixture = Fixture::new(true);
    let repository = Repository::open(&fixture.path).unwrap();
    let revision = conflicting_edit(&repository, "main", fixture.base, 2);
    let target = EditTarget {
        project: fixture.project,
        replica: repository.physical_replica_id().unwrap(),
        branch: "main".into(),
    };
    drop(repository);
    let mut child = fixture
        .command(fixture.project)
        .args(["--edit-branch", "main"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut client = EditorClient::connect(
        child.stdout.take().unwrap(),
        child.stdin.take().unwrap(),
        target,
    )
    .unwrap();
    assert!(client.background_open_edit_available());

    let job = client.start_open_edit(revision).unwrap();
    assert_eq!(client.head().unwrap(), Some(revision));
    assert!(client.open_edit(revision).is_err());
    client.cancel_open_edit(job).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match client.poll_open_edit(job).unwrap() {
            EditOpening::Cancelling => {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(5));
            }
            EditOpening::Cancelled => break,
            state => panic!("unexpected opening state after cancellation: {state:?}"),
        }
    }

    let job = client.start_open_edit(revision).unwrap();
    let compensation = client
        .apply_revert(
            RevertSelection {
                revision,
                expected_head: revision,
                mainline: None,
            },
            TransactionId::from_bytes([7; 16]),
            "Advance the working branch during an opening",
            true,
        )
        .unwrap();
    let new_head = compensation.receipt.revision;
    assert_ne!(new_head, revision);
    assert!(!compensation.edit_session_closed);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match client.poll_open_edit(job) {
            Ok(EditOpening::Running) => {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(Error::Remote {
                code,
                terminal: false,
                ..
            }) if code == "head_changed" => break,
            state => panic!("unexpected opening state after the head moved: {state:?}"),
        }
    }

    let job = client.start_open_edit(new_head).unwrap();
    assert_eq!(client.head().unwrap(), Some(new_head));
    let deadline = Instant::now() + Duration::from_secs(10);
    let session = loop {
        let progress = client.poll_open_edit_progress(job).unwrap();
        let verified = progress.verified_records.expect("editor record count");
        match progress.state {
            EditOpening::Running => {
                assert!(verified <= 1);
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(5));
            }
            EditOpening::Opened { session } => {
                assert_eq!(verified, session.records);
                break session;
            }
            state => panic!("unexpected opening state: {state:?}"),
        }
    };
    assert_eq!(session.revision, new_head);
    assert_eq!(session.records, 1);
    assert!(client.start_open_edit(new_head).is_err());
    client.close_edit().unwrap();
    client.shutdown().unwrap();
    assert!(child.wait().unwrap().success());
}

#[test]
fn project_and_incremental_branch_permissions_are_explicit() {
    let fixture = Fixture::new(false);
    for (project, args) in [
        (ProjectId::from_bytes([42; 16]), vec![]),
        (fixture.project, vec!["--edit-branch", "received/copy"]),
    ] {
        let output = fixture.command(project).args(args).output().unwrap();
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
    }

    let mut editor = Editor::start(&fixture, &[]);
    editor.refuse(json!({"op":"open_edit","revision":fixture.base}), "invalid");
    assert_eq!(
        editor.ok(json!({"op":"head","branch":"main"}))["head"],
        json!(fixture.base)
    );
    editor.shutdown();

    // The full scan would exhaust this work budget before reaching any row.
    let edit_args = ["--edit-branch", "main", "--baseline-work", "1"];
    let mut editor = Editor::start(&fixture, &edit_args);
    let reply = editor.call(json!({"op":"open_edit","revision":fixture.base}));
    assert_eq!(reply["ok"], false);
    assert!(
        reply["error"]
            .as_str()
            .unwrap()
            .contains("incremental structured adapter")
    );
    editor.shutdown();

    let supported = Fixture::new(true);
    let mut editor = Editor::start(&supported, &edit_args);
    editor.refuse(json!({"op":"open_edit","revision":supported.base}), "limit");
    editor.shutdown();
}

#[test]
fn malformed_frames_close_the_connection_without_changes() {
    let fixture = Fixture::new(true);
    let incomplete_batch = json!({
        "op":"prepare_edit",
        "batch":{
            "base":fixture.base,"declaration":ContentId::hash(b"declaration"),
            "transaction":TransactionId::from_bytes([2;16]),"message":"Malformed edit",
            "changes":[{"namespace":[1],"key":[2],"value":[3]}]
        }
    });
    let request = serde_json::to_vec(&json!({
        "version":1,"id":1,"request":incomplete_batch
    }))
    .unwrap();
    let mut frame = (request.len() as u32).to_be_bytes().to_vec();
    frame.extend_from_slice(&request);
    for bytes in [vec![0, 0], (8_u32 << 20 | 1).to_be_bytes().to_vec(), frame] {
        let editor = Editor::start(&fixture, &["--edit-branch", "main"]);
        let mut child = editor.child;
        let mut input = child.stdin.take().unwrap();
        input.write_all(&bytes).unwrap();
        drop(input);
        assert!(!child.wait().unwrap().success());
        let mut output = editor.output;
        assert_eq!(output.read(&mut [0]).unwrap(), 0);
    }
    let repo = Repository::open(&fixture.path).unwrap();
    assert_eq!(repo.head("main").unwrap(), Some(fixture.base));
    assert!(
        repo.value_bounded(fixture.base, ElementId::from_bytes([0; 16]), 1)
            .unwrap()
            .is_none()
    );
}

#[test]
fn rust_host_client_recovers_an_unread_acknowledgement_and_saves_again() {
    use bimv_core::adapter::{
        ModelAdapter, RecordAddress, RecordBatch, RecordChange,
        conformance::{
            CheckResult, Fixture as RecordFixture, RecordExpectation,
            check_incremental_equivalence_case, check_source_case,
        },
    };
    use bimv_editor_client::{EditRecovery, EditTarget, EditorClient, Error as ClientError};
    struct HostFixtureAdapter(AdapterDescriptor);
    impl ModelAdapter for HostFixtureAdapter {
        fn descriptor(&self) -> &AdapterDescriptor {
            &self.0
        }
    }

    let fixture = Fixture::new(true);
    let adapter = HostFixtureAdapter(declaration(fixture.project, true).descriptor);
    let expected = |key: &'static [u8], value: &'static [u8]| RecordExpectation {
        record: RecordRef {
            address: address(key),
            value,
        },
        identity: IdentityKind::PermanentBirth,
        reference_coverage: ReferenceCoverage::NotInspected,
        references: &[],
    };
    let original_rows = [expected(b"base", b"original")];
    let first_rows = [expected(b"base", &[0, 255]), expected(b"empty", b"")];
    let final_rows = [expected(b"base", &[0, 255])];
    let oracle = |records| RecordFixture {
        descriptor: adapter.descriptor(),
        records,
    };
    let before = oracle(&original_rows);
    let saved = oracle(&first_rows);
    let final_model = oracle(&final_rows);
    let target = {
        let repository = Repository::open(&fixture.path).unwrap();
        EditTarget {
            project: fixture.project,
            replica: repository.physical_replica_id().unwrap(),
            branch: "main".into(),
        }
    };
    let start = || {
        fixture
            .command(target.project)
            .args(["--edit-branch", &target.branch, "--allow-branch-create"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    };
    let encode = |key, value| {
        codec::encode_record(
            RecordRef {
                address: address(key),
                value,
            },
            &mut context(),
        )
        .unwrap()
    };
    let change = |key: &[u8], expected_blob, value| RecordChange {
        address: RecordAddress {
            namespace: b"elements".to_vec(),
            key: key.to_vec(),
        },
        expected_blob,
        value,
    };

    let mut child = start();
    let disconnect = Rc::new(Cell::new(false));
    let input = DisconnectReader {
        input: child.stdout.take().unwrap(),
        disconnect: disconnect.clone(),
    };
    let mut client =
        EditorClient::connect(input, child.stdin.take().unwrap(), target.clone()).unwrap();
    assert_eq!(client.head().unwrap(), Some(fixture.base));
    let session = client.open_edit(fixture.base).unwrap();
    let first = RecordBatch {
        project: target.project,
        branch: target.branch.clone(),
        base: fixture.base,
        declaration: session.declaration,
        transaction: TransactionId::from_bytes([61; 16]),
        changes: vec![
            change(b"empty", None, Some(Vec::new())),
            change(
                b"base",
                Some(Repository::blob_id(&encode(b"base", b"original"))),
                Some(vec![0, 255]),
            ),
        ],
        message: "Save first host batch".into(),
    };
    assert_eq!(
        check_incremental_equivalence_case(&adapter, &before, &saved, &first, &mut context())
            .unwrap(),
        CheckResult::Passed
    );
    assert_eq!(client.recover_edit(&first).unwrap().receipt, None);
    client.prepare_edit(&first).unwrap();
    assert!(matches!(
        client.prepare_edit(&first),
        Err(ClientError::Input(_))
    ));
    disconnect.set(true);
    assert!(matches!(
        client.commit_edit(),
        Err(ClientError::Transport(_))
    ));
    assert!(matches!(client.commit_edit(), Err(ClientError::Closed)));
    drop(client);
    child.wait().unwrap();

    let mut child = start();
    let mut client = EditorClient::connect(
        child.stdout.take().unwrap(),
        child.stdin.take().unwrap(),
        target.clone(),
    )
    .unwrap();
    assert!(client.background_recover_edit_available());
    let job = client.start_recover_edit(&first).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let recovered = loop {
        let progress = client.poll_recover_edit(job).unwrap();
        assert_eq!(progress.verified_records, 0);
        match progress.state {
            EditRecovery::Recovered(receipt) => break receipt,
            EditRecovery::Running => {
                assert!(std::time::Instant::now() < deadline);
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            state => panic!("unexpected recovery state: {state:?}"),
        }
    };
    assert!(!recovered.semantically_validated);
    let first_receipt = recovered.receipt.unwrap();
    assert!(first_receipt.replayed);
    assert_eq!(first_receipt.durability, "local-durable");
    assert_eq!(first_receipt.attribution, "unattributed-draft");
    assert_eq!(client.head().unwrap(), Some(first_receipt.revision));
    let session = client.open_edit(first_receipt.revision).unwrap();
    assert_eq!(session.records, 2);
    let second = RecordBatch {
        base: first_receipt.revision,
        transaction: TransactionId::from_bytes([62; 16]),
        changes: vec![change(
            b"empty",
            Some(Repository::blob_id(&encode(b"empty", b""))),
            None,
        )],
        message: "Delete a present empty value".into(),
        ..first.clone()
    };
    assert_eq!(
        check_incremental_equivalence_case(&adapter, &saved, &final_model, &second, &mut context())
            .unwrap(),
        CheckResult::Passed
    );
    client.prepare_edit(&second).unwrap();
    assert!(
        client
            .received_branches(None, 1)
            .unwrap()
            .branches
            .is_empty()
    );
    let fork = client
        .create_branch("comparison", first_receipt.revision)
        .unwrap();
    assert!(fork.created);
    let next = client.branches(None, 1).unwrap();
    assert_eq!(next.branches[0].head, Some(first_receipt.revision));
    assert_eq!(next.next_after.as_deref(), Some("comparison"));
    let working = client.branches(next.next_after.as_deref(), 1).unwrap();
    assert_eq!(working.branches[0].name, "main");
    assert_eq!(working.next_after, None);
    let committed = client.commit_edit().unwrap();
    assert!(!committed.semantically_validated && !committed.receipt.replayed);
    assert_eq!(committed.session.revision, committed.receipt.revision);
    assert_eq!(committed.session.records, 1);
    let replayed = client.commit_edit().unwrap();
    assert!(replayed.receipt.replayed);
    assert_eq!(replayed.receipt.revision, committed.receipt.revision);
    let empty_id = codec::record_id(address(b"empty"), &mut context()).unwrap();
    let changes = client
        .compare_overlay_selection(
            first_receipt.revision,
            committed.receipt.revision,
            session.declaration,
            &[empty_id],
        )
        .unwrap();
    let history = client.history(committed.receipt.revision, 0, 1).unwrap();
    assert_eq!(history.revisions[0].parents, [first_receipt.revision]);
    let previous = client
        .history(committed.receipt.revision, history.next_offset.unwrap(), 1)
        .unwrap();
    assert_eq!(previous.revisions[0].revision, first_receipt.revision);

    let started = client
        .start_checked_overlay(
            first_receipt.revision,
            committed.receipt.revision,
            &mut context(),
        )
        .unwrap();
    assert_eq!(started.state, bimv_editor_client::ComparisonState::Running);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let background = loop {
        let status = client.poll_comparison(0, 1).unwrap();
        match status.state {
            bimv_editor_client::ComparisonState::Ready => break status.page.unwrap(),
            bimv_editor_client::ComparisonState::Running => {
                assert!(
                    std::time::Instant::now() < deadline,
                    "editor comparison timed out"
                );
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            state => panic!("unexpected editor comparison state {state:?}"),
        }
    };
    assert_eq!(background.total_changes, 1);
    assert_eq!(background.next_offset, None);
    assert_eq!(background.changes, changes);
    client.discard_comparison().unwrap();
    let removed = encode(b"empty", b"");
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].element, empty_id);
    assert_eq!(changes[0].before, Some(Repository::blob_id(&removed)));
    assert_eq!(changes[0].after, None);
    let original = client
        .read_values(first_receipt.revision, &[empty_id])
        .unwrap();
    assert_eq!(
        original.values[0].value.as_deref(),
        Some(removed.as_slice())
    );
    let final_page = client
        .read_values(committed.receipt.revision, &[empty_id])
        .unwrap();
    assert_eq!(final_page.values[0].value, None);
    client.discard_edit().unwrap();
    client.close_edit().unwrap();
    client.shutdown().unwrap();
    assert!(child.wait().unwrap().success());

    let repository = Repository::open(&fixture.path).unwrap();
    let base_id = codec::record_id(address(b"base"), &mut context()).unwrap();
    let empty_id = codec::record_id(address(b"empty"), &mut context()).unwrap();
    let revision = committed.receipt.revision;
    assert_eq!(repository.head("main").unwrap(), Some(revision));
    for (revision, expected) in [(first_receipt.revision, saved), (revision, final_model)] {
        let snapshot = NativeRecordSnapshot::open(&repository, revision, &mut context()).unwrap();
        let report = check_source_case(&adapter, &snapshot, &expected, &mut context()).unwrap();
        assert_eq!(report.records, expected.records.len());
        assert_eq!(report.repeated_import, CheckResult::Passed);
    }
    assert_eq!(
        repository.value_bounded(revision, base_id, 1024).unwrap(),
        Some(encode(b"base", &[0, 255]))
    );
    assert_eq!(
        repository.value_bounded(revision, empty_id, 1024).unwrap(),
        None
    );
}
