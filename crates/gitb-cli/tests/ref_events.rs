// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Explicit reference-event capability and typed maintenance budgets.
use gitb_core::{
    Change, CommitRequest, ElementId, MaintenanceLimits, ProjectId, Repository, TransactionId,
};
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
fn path(path: &Path) -> &str {
    path.to_str().unwrap()
}
fn create(path: &Path) {
    let repository = Repository::create(path, ProjectId::from_bytes([211; 16])).unwrap();
    repository
        .commit(&CommitRequest {
            branch: "main".into(),
            transaction: TransactionId::from_bytes([212; 16]),
            expected_head: None,
            changes: vec![Change {
                element: ElementId::from_bytes([213; 16]),
                expected: None,
                value: Some(b"preserved draft".to_vec()),
            }],
            message: "Maintenance fixture".into(),
        })
        .unwrap();
}
fn snapshot(path: &Path) -> (Vec<u8>, Vec<u8>) {
    let repository = Repository::open(path).unwrap();
    let mut bytes = Vec::new();
    repository
        .write_backup(&mut bytes, MaintenanceLimits::default())
        .unwrap();
    (
        bytes,
        fs::read(path.join(".gitb-storage/witness.json")).unwrap(),
    )
}

#[test]
fn explicit_event_upgrade_requires_prior_dag_and_status_observes_exact_capability() {
    let directory = tempfile::tempdir().unwrap();
    let repo = directory.path().join("repository");
    create(&repo);
    let before = snapshot(&repo);
    let refused = call(&["storage", "enable-ref-events", path(&repo)]);
    assert!(!refused.status.success());
    assert!(refused.stdout.is_empty());
    let error: Value = serde_json::from_slice(&refused.stderr).unwrap();
    assert_eq!(error["ok"], false);
    assert_eq!(snapshot(&repo), before);
    let status = ok(&["storage", "status", path(&repo)]);
    assert_eq!(status["storage"]["supports_ref_events"], false);
    assert_eq!(status["read_only"], true);
    ok(&["storage", "enable-merge-dag", path(&repo)]);
    let enabled = ok(&["storage", "enable-ref-events", path(&repo)]);
    assert_eq!(enabled["supports_ref_events"], true);
    assert_eq!(enabled["supports_merge_dag"], true);
    assert_eq!(enabled["shared_admission"], false);
    let before = snapshot(&repo);
    assert_eq!(
        ok(&["storage", "status", path(&repo)])["storage"]["supports_ref_events"],
        true
    );
    assert_eq!(
        ok(&["storage", "enable-ref-events", path(&repo)])["supports_ref_events"],
        true
    );
    assert_eq!(snapshot(&repo), before);
}

#[test]
fn zero_typed_deadline_is_unused_for_legacy_but_refuses_event_verification_without_mutation() {
    let directory = tempfile::tempdir().unwrap();
    let legacy = directory.path().join("legacy");
    let events = directory.path().join("events");
    create(&legacy);
    create(&events);
    let before = snapshot(&legacy);
    assert_eq!(
        ok(&["verify", path(&legacy), "--max-rebase-seconds", "0"])["ref_events"],
        0
    );
    assert_eq!(snapshot(&legacy), before);
    ok(&["storage", "enable-merge-dag", path(&events)]);
    ok(&["storage", "enable-ref-events", path(&events)]);
    let before = snapshot(&events);
    let output = call(&[
        "verify",
        path(&events),
        "--max-seconds",
        "3600",
        "--max-rebase-seconds",
        "0",
    ]);
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let error: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert!(
        error["error"]
            .as_str()
            .unwrap()
            .contains("rebase audit duration")
    );
    assert_eq!(snapshot(&events), before);
    let verified = ok(&[
        "verify",
        path(&events),
        "--max-seconds",
        "3600",
        "--max-rebase-seconds",
        "3600",
    ]);
    assert_eq!(verified["ref_events"], 0);
    assert_eq!(snapshot(&events), before);
}

#[test]
fn malformed_typed_limits_refuse_before_repository_io_across_flattened_commands() {
    let directory = tempfile::tempdir().unwrap();
    let missing = directory.path().join("missing");
    for value in ["-1", "18446744073709551616"] {
        for command in [
            vec!["verify", path(&missing)],
            vec!["storage", "enable-ref-events", path(&missing)],
            vec!["exchange", "export", path(&missing), "unused-output"],
        ] {
            let mut args = command;
            args.extend(["--max-rebase-row-work", value]);
            let output = call(&args);
            assert_eq!(output.status.code(), Some(2));
            assert!(output.stdout.is_empty());
            let error: Value = serde_json::from_slice(&output.stderr).unwrap();
            assert_eq!(error["code"], "invalid_arguments");
            assert!(!missing.exists());
        }
    }
}
