// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use serde_json::{Value, json};
use std::process::{Command, Output};
fn call(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_bimv"))
        .args(args)
        .output()
        .unwrap()
}
fn result(output: &Output) -> Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn capabilities_are_honest_and_require_no_repository() {
    let o = call(&["capabilities"]);
    let v = result(&o);
    assert_eq!(v["api_version"], 1);
    assert_eq!(v["result"]["verified_user_identity"], false);
    assert_eq!(v["result"]["shared_admission"], false);
    assert_eq!(v["result"]["production_qualified"], false);
    assert_eq!(v["result"]["local_web_ui"]["read_only"], true);
    assert_eq!(v["result"]["local_web_ui"]["loopback_only"], true);
    assert_eq!(v["result"]["local_web_ui"]["shared_sync"], false);
}
#[test]
fn cli_end_to_end_draft_retry_and_error_channels() {
    let t = tempfile::TempDir::new().unwrap();
    let repo = t.path().join("repo");
    let path = repo.to_str().unwrap();
    result(&call(&[
        "init",
        path,
        "--project",
        "ffffffffffffffffffffffffffffffff",
    ]));
    let request = t.path().join("request.json");
    std::fs::write(&request,serde_json::to_vec(&json!({"branch":"main","transaction":"ffffffffffffffffffffffffffffffff","expected_head":null,"message":"Draft","changes":[{"element":"ffffffffffffffffffffffffffffffff","expected":null,"value":[0,128,255]}]})).unwrap()).unwrap();
    let a = result(&call(&[
        "commit",
        path,
        "--request",
        request.to_str().unwrap(),
    ]));
    assert_eq!(a["result"]["attribution"], "unattributed-draft");
    assert_eq!(a["result"]["durability"], "local-durable");
    let revision = a["result"]["revision"].as_str().unwrap();
    let value = result(&call(&[
        "get",
        path,
        revision,
        "ffffffffffffffffffffffffffffffff",
    ]));
    assert_eq!(value["result"]["value"], json!([0, 128, 255]));
    let retry = result(&call(&[
        "commit",
        path,
        "--request",
        request.to_str().unwrap(),
    ]));
    assert_eq!(retry["result"]["replayed"], true);
    let error = call(&["head", path, "--branch", "missing"]);
    assert!(!error.status.success());
    assert!(error.stdout.is_empty());
    let error: Value = serde_json::from_slice(&error.stderr).unwrap();
    assert_eq!(error["ok"], false);
    assert_eq!(error["code"], "missing_branch");
}

#[cfg(unix)]
#[test]
fn web_workspace_releases_all_repositories_on_interrupt_and_termination() {
    use bimv_core::Repository;
    use std::{
        fs::{self, File},
        io::Write,
        net::TcpStream,
        process::{Child, Stdio},
        time::{Duration, Instant},
    };

    struct WebProcess(Child);

    impl Drop for WebProcess {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    let directory = tempfile::TempDir::new().unwrap();
    let mut repositories = Vec::new();
    let mut entries = Vec::new();
    let request = directory.path().join("request.json");
    fs::write(
        &request,
        serde_json::to_vec(&json!({
            "branch": "main",
            "transaction": "00000000000000000000000000000003",
            "expected_head": null,
            "message": "Retain a wall",
            "changes": [{
                "element": "00000000000000000000000000000004",
                "expected": null,
                "value": [1, 2, 3]
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    for (name, project) in [
        ("model-a", "00000000000000000000000000000001"),
        ("model-b", "00000000000000000000000000000002"),
    ] {
        let path = directory.path().join(name);
        let path_text = path.to_str().unwrap();
        result(&call(&["init", path_text, "--project", project]));
        let revision = result(&call(&[
            "commit",
            path_text,
            "--request",
            request.to_str().unwrap(),
        ]))["result"]["revision"]
            .as_str()
            .unwrap()
            .parse::<bimv_core::ContentId>()
            .unwrap();
        repositories.push((path, revision));
        entries.push(json!({"slug": name, "path": name, "project": project, "title": name}));
    }
    let manifest = directory.path().join("workspace.json");
    fs::write(
        &manifest,
        serde_json::to_vec(&json!({
            "profile": {"name": "Local designer", "handle": "designer"},
            "repositories": entries,
        }))
        .unwrap(),
    )
    .unwrap();

    for signal in ["INT", "TERM", "HUP"] {
        let log = directory.path().join("web.log");
        let mut server = WebProcess(
            Command::new(env!("CARGO_BIN_EXE_bimv"))
                .args(["web", "--workspace"])
                .arg(&manifest)
                .stdout(Stdio::null())
                .stderr(File::create(&log).unwrap())
                .spawn()
                .unwrap(),
        );
        let startup_deadline = Instant::now() + Duration::from_secs(10);
        let address = loop {
            let log = fs::read_to_string(&log).unwrap();
            if let Some((address, _)) = log
                .strip_prefix("BIMopen Versions local web view: http://")
                .and_then(|line| line.split_once("/#"))
            {
                break address.parse::<std::net::SocketAddr>().unwrap();
            }
            assert!(server.0.try_wait().unwrap().is_none(), "{log}");
            assert!(Instant::now() < startup_deadline, "web startup timed out");
            std::thread::sleep(Duration::from_millis(10));
        };
        let mut stream = TcpStream::connect_timeout(&address, Duration::from_secs(2)).unwrap();
        stream.write_all(b"GET / HTTP/1.1\r\n").unwrap();

        assert!(
            Command::new("kill")
                .args(["-s", signal, &server.0.id().to_string()])
                .status()
                .unwrap()
                .success()
        );
        let stop_deadline = Instant::now() + Duration::from_secs(5);
        let status = loop {
            if let Some(status) = server.0.try_wait().unwrap() {
                break status;
            }
            assert!(Instant::now() < stop_deadline, "web shutdown timed out");
            std::thread::sleep(Duration::from_millis(10));
        };
        assert!(status.success(), "web exited on SIG{signal} with {status}");

        for (path, revision) in &repositories {
            let repository = Repository::open(path).unwrap();
            repository.check_storage_health().unwrap();
            assert_eq!(repository.head("main").unwrap(), Some(*revision));
        }
    }
}

#[test]
fn branch_delete_uses_exact_head_and_keeps_history_readable() {
    let t = tempfile::TempDir::new().unwrap();
    let repo = t.path().join("repo");
    let path = repo.to_str().unwrap();
    result(&call(&[
        "init",
        path,
        "--project",
        "00000000000000000000000000000001",
    ]));
    let request = t.path().join("request.json");
    std::fs::write(
        &request,
        serde_json::to_vec(&json!({
            "branch":"main",
            "transaction":"00000000000000000000000000000002",
            "expected_head":null,
            "message":"Create retained wall",
            "changes":[{"element":"00000000000000000000000000000003","expected":null,"value":[119,97,108,108]}]
        }))
        .unwrap(),
    )
    .unwrap();
    let revision = result(&call(&[
        "commit",
        path,
        "--request",
        request.to_str().unwrap(),
    ]))["result"]["revision"]
        .as_str()
        .unwrap()
        .to_owned();
    result(&call(&["branch", path, "proposal", "--from", &revision]));

    let stale = call(&[
        "branch-delete",
        path,
        "proposal",
        "--expected-head",
        "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff",
    ]);
    assert!(!stale.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&stale.stderr).unwrap()["error"],
        "branch head changed; no changes were applied"
    );
    assert_eq!(
        result(&call(&["head", path, "--branch", "proposal"]))["result"]["head"],
        revision
    );

    let deleted = result(&call(&[
        "branch-delete",
        path,
        "proposal",
        "--expected-head",
        &revision,
    ]));
    assert_eq!(deleted["result"]["history_retained"], true);
    assert_eq!(deleted["result"]["objects_deleted"], false);
    assert!(
        !result(&call(&["branches", path]))["result"]["branches"]
            .as_array()
            .unwrap()
            .iter()
            .any(|branch| branch["name"] == "proposal")
    );
    assert_eq!(
        result(&call(&[
            "get",
            path,
            &revision,
            "00000000000000000000000000000003",
        ]))["result"]["value"],
        json!([119, 97, 108, 108])
    );

    result(&call(&["branch", path, "empty"]));
    result(&call(&["branch-delete", path, "empty", "--expected-empty"]));

    result(&call(&["branch", path, "integrated", "--from", &revision]));
    let guarded = result(&call(&[
        "branch-delete",
        path,
        "integrated",
        "--expected-head",
        &revision,
        "--merged-into",
        "main",
    ]));
    assert_eq!(guarded["result"]["merged_into"]["branch"], "main");
    assert_eq!(guarded["result"]["merged_into"]["head"], revision);
    let distance = result(&call(&["history-distance", path, &revision, &revision]));
    assert_eq!(distance["result"]["left"], revision);
    assert_eq!(distance["result"]["right"], revision);
    assert_eq!(
        distance["result"]["distance"],
        json!({"left_only":0,"right_only":0,"shared":1})
    );
    assert_eq!(result(&call(&["head", path]))["result"]["head"], revision);
}
#[test]
fn malformed_or_unknown_request_fields_do_not_advance_a_branch() {
    let t = tempfile::TempDir::new().unwrap();
    let repo = t.path().join("repo");
    let path = repo.to_str().unwrap();
    result(&call(&[
        "init",
        path,
        "--project",
        "00000000000000000000000000000001",
    ]));
    let q = t.path().join("bad.json");
    for bytes in [b"{broken".as_slice(),b"{\"branch\":\"main\",\"transaction\":\"00000000000000000000000000000001\",\"expected_head\":null,\"message\":\"x\",\"changes\":[],\"unexpected\":true}".as_slice()] {
        std::fs::write(&q,bytes).unwrap(); assert!(!call(&["commit",path,"--request",q.to_str().unwrap()]).status.success());
    }
    assert!(result(&call(&["head", path]))["result"]["head"].is_null());
}

#[test]
fn invalid_arguments_are_structured_errors() {
    let output = call(&["init", "unused", "--project", "not-an-id"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    let error: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(error["code"], "invalid_arguments");
}

#[test]
fn command_line_backup_restore_and_inspection_use_explicit_budgets() {
    let t = tempfile::TempDir::new().unwrap();
    let source = t.path().join("source");
    let source = source.to_str().unwrap();
    result(&call(&[
        "init",
        source,
        "--project",
        "ffffffffffffffffffffffffffffffff",
    ]));
    assert_eq!(result(&call(&["verify", source]))["result"]["objects"], 0);
    assert_eq!(
        result(&call(&[
            "verify",
            source,
            "--verification-cache-mib",
            "256"
        ]))["result"]["objects"],
        0
    );
    for invalid in ["15", "257"] {
        let output = call(&["verify", source, "--verification-cache-mib", invalid]);
        assert_eq!(output.status.code(), Some(2));
        let error: Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(error["code"], "invalid_arguments");
    }
    // No signed structural replay is needed for an empty local repository.
    assert_eq!(
        result(&call(&["verify", source, "--max-shape-reads", "0"]))["result"]["objects"],
        0
    );
    for invalid in ["-1", "184467440737095516160"] {
        let output = call(&["verify", source, "--max-shape-reads", invalid]);
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
        let error: Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(error["code"], "invalid_arguments");
    }
    let file = t.path().join("backup");
    let file = file.to_str().unwrap();
    let backup = result(&call(&["backup", source, file, "--max-shape-reads", "0"]));
    let snapshot = backup["result"]["snapshot"].as_str().unwrap();
    let destination = t.path().join("restored");
    let destination = destination.to_str().unwrap();
    let restored = result(&call(&[
        "restore",
        file,
        destination,
        "--expected-snapshot",
        snapshot,
        "--max-shape-reads",
        "0",
    ]));
    assert_eq!(restored["result"]["snapshot"], snapshot);
    assert!(result(&call(&["head", destination]))["result"]["head"].is_null());
    let limited = call(&["verify", destination, "--max-seconds", "0"]);
    assert!(!limited.status.success());
    assert!(limited.stdout.is_empty());
    assert_eq!(
        serde_json::from_slice::<Value>(&limited.stderr).unwrap()["ok"],
        false
    );
}
