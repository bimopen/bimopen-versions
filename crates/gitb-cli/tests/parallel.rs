// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! CLI execution selection must preserve persistent model identities.
use gitb_core::{Change, CommitRequest, ElementId, ProjectId, Repository, TransactionId};
use serde_json::Value;
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};
fn call(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_gitb"))
        .args(args)
        .output()
        .unwrap()
}
fn p(path: &Path) -> &str {
    path.to_str().unwrap()
}
#[test]
fn commit_workers_preserve_revision_identity_and_exact_retry_uses_no_workers() {
    let root = tempfile::tempdir().unwrap();
    let request = CommitRequest {
        branch: "main".into(),
        transaction: TransactionId::from_bytes([204; 16]),
        expected_head: None,
        message: "CLI CPU scheduling equivalence".into(),
        changes: (0..2u8)
            .map(|n| Change {
                element: ElementId::from_bytes([n; 16]),
                expected: None,
                value: Some(vec![n; 512 << 10]),
            })
            .collect(),
    };
    let input = root.path().join("request.json");
    fs::write(&input, serde_json::to_vec(&request).unwrap()).unwrap();
    let mut revision = None;
    for workers in [None, Some("2"), Some("auto")] {
        let destination = root.path().join(workers.unwrap_or("default"));
        drop(Repository::create(&destination, ProjectId::from_bytes([203; 16])).unwrap());
        let mut args = vec!["commit", p(&destination), "--request", p(&input)];
        if let Some(workers) = workers {
            args.extend(["--hash-workers", workers]);
        }
        let output = call(&args);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(output.stderr.is_empty());
        let body: Value = serde_json::from_slice(&output.stdout).unwrap();
        let result = &body["result"];
        assert_eq!(body["ok"], true);
        let id = result["revision"].clone();
        assert_eq!(*revision.get_or_insert(id.clone()), id);
        let stats = &result["stats"]["cpu_hashing"];
        if workers.is_none() {
            assert_eq!(stats["batches"], 0);
        }
        if workers == Some("2") {
            assert_eq!(stats["parallel_values"], 2);
            assert_eq!(stats["parallel_bytes"], 1 << 20);
            assert_eq!(stats["max_workers"], 2);
        }
        let before = fs::read(destination.join(".gitb-storage/witness.json")).unwrap();
        let retry = call(&args);
        assert!(retry.status.success());
        let body: Value = serde_json::from_slice(&retry.stdout).unwrap();
        assert_eq!(body["result"]["revision"], id);
        assert_eq!(body["result"]["replayed"], true);
        assert_eq!(body["result"]["stats"]["cpu_hashing"]["batches"], 0);
        assert_eq!(body["result"]["stats"]["cpu_hashing"]["max_workers"], 0);
        assert_eq!(
            fs::read(destination.join(".gitb-storage/witness.json")).unwrap(),
            before
        );
    }
}
#[test]
fn unsupported_cpu_selection_refuses_before_any_requested_file_or_repository_open() {
    let zero_id = "0000000000000000000000000000000000000000000000000000000000000000";
    for value in [
        "0",
        "33",
        "-1",
        "not-workers",
        "999999999999999999999999999999",
    ] {
        for mut args in [
            vec![
                "commit",
                "missing-repository",
                "--request",
                "missing-request",
            ],
            vec!["bimopen", "import", "missing-repository", "missing-source"],
            vec![
                "rebase",
                "apply",
                "missing-repository",
                "--genesis",
                zero_id,
                "--checkpoint",
                zero_id,
                "--request-json",
                "missing-request",
                "--completion-transaction",
                "00000000000000000000000000000001",
            ],
        ] {
            args.extend(["--hash-workers", value]);
            let output = call(&args);
            assert_eq!(output.status.code(), Some(2));
            assert!(output.stdout.is_empty());
            let error: Value = serde_json::from_slice(&output.stderr).unwrap();
            assert_eq!(error["ok"], false);
            assert_eq!(error["code"], "invalid_arguments");
        }
    }
}
