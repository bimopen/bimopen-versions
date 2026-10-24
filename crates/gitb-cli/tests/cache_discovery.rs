// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Read-only cache discovery never creates, resumes, repairs or publishes state.
use gitb_core::{
    Change, CommitRequest, ContentId, ElementId, MaintenanceLimits, NodeId, ProjectId, Repository,
    TransactionId,
};
use gitb_exchange::{
    ExchangeLimits, PublishRequest, catalog_status, export, initialize, publish,
    transfer::{Limits, Manifest, Receiver},
};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};
fn tx(n: u128) -> TransactionId {
    TransactionId::from_bytes(n.to_be_bytes())
}
fn op(n: u8) -> String {
    ContentId::hash(&[n]).to_string()
}
fn p(path: &Path) -> &str {
    path.to_str().unwrap()
}
fn call(args: &[&str]) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_gitb"))
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if child.try_wait().unwrap().is_some() {
            return child.wait_with_output().unwrap();
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let out = child.wait_with_output().unwrap();
            panic!(
                "CLI deadline: {args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
        thread::sleep(Duration::from_millis(5));
    }
}
fn ok(args: &[&str]) -> Value {
    let out = call(args);
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.stderr.is_empty());
    let value: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(value["ok"], true);
    value["result"].clone()
}
fn fail(args: &[&str]) {
    let out = call(args);
    assert!(!out.status.success(), "unexpected CLI success: {args:?}");
    assert!(out.stdout.is_empty());
    let value: Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(value["ok"], false);
}
fn files(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn walk(root: &Path, at: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
        for entry in fs::read_dir(at).unwrap() {
            let path = entry.unwrap().path();
            let meta = fs::symlink_metadata(&path).unwrap();
            assert!(!meta.file_type().is_symlink());
            if meta.is_dir() {
                walk(root, &path, out)
            } else {
                out.insert(
                    path.strip_prefix(root).unwrap().to_owned(),
                    fs::read(path).unwrap(),
                );
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}
fn archive(path: &Path) -> (Vec<u8>, Vec<u8>) {
    let repo = Repository::open(path).unwrap();
    let mut bytes = Vec::new();
    repo.write_backup(&mut bytes, MaintenanceLimits::default())
        .unwrap();
    (
        bytes,
        fs::read(path.join(".gitb-storage/witness.json")).unwrap(),
    )
}
struct Fixture {
    _directory: tempfile::TempDir,
    source: PathBuf,
    cache: PathBuf,
    manifests: [Manifest; 2],
    ids: [String; 2],
}
fn fixture() -> Fixture {
    let builder = tempfile::Builder::new();
    #[cfg(unix)]
    let mut builder = builder;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    let directory = builder.tempdir().unwrap();
    let source = directory.path().join("source");
    let cache = directory.path().join("cache");
    let db = fs::DirBuilder::new();
    #[cfg(unix)]
    let mut db = db;
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        db.mode(0o700);
    }
    db.create(&cache).unwrap();
    let mut repo = Repository::create(&source, ProjectId::from_bytes([229; 16])).unwrap();
    initialize(&mut repo, tx(1), ExchangeLimits::default()).unwrap();
    let mut tip = None;
    let mut bundles = Vec::new();
    for round in 0..2u128 {
        tip = Some(
            repo.commit(&CommitRequest {
                branch: "main".into(),
                transaction: tx(2 + round * 2),
                expected_head: tip,
                changes: vec![Change {
                    element: ElementId::from_bytes((round + 1).to_be_bytes()),
                    expected: None,
                    value: Some(vec![round as u8; 257]),
                }],
                message: format!("Cache lifecycle source {round}"),
            })
            .unwrap()
            .revision,
        );
        let head = catalog_status(&repo, ExchangeLimits::default())
            .unwrap()
            .head;
        publish(
            &mut repo,
            &PublishRequest {
                branch: "main".into(),
                origin: NodeId::from_bytes([230; 16]),
                expected_head: tip,
                expected_catalog_head: head,
                transaction: tx(3 + round * 2),
            },
            ExchangeLimits::default(),
        )
        .unwrap();
        let bundle = directory.path().join(format!("source-{round}.bundle"));
        export(
            &mut repo,
            &bundle,
            directory.path(),
            ExchangeLimits::default(),
        )
        .unwrap();
        bundles.push(bundle);
    }
    drop(repo);
    let mut manifests = Vec::new();
    let mut ids = Vec::new();
    for (round, bundle) in bundles.iter().enumerate() {
        let path = directory.path().join(format!("manifest-{round}.bin"));
        let out = ok(&[
            "exchange",
            "transfer",
            "prepare",
            p(bundle),
            p(&path),
            "--staging-directory",
            p(directory.path()),
        ]);
        let manifest = Manifest::decode(&fs::read(&path).unwrap(), Limits::default()).unwrap();
        let id = out["transfer_id"].as_str().unwrap().to_owned();
        ok(&[
            "exchange",
            "transfer",
            "receive",
            p(&cache),
            p(bundle),
            p(&path),
            "--expected-manifest",
            &id,
        ]);
        manifests.push(manifest);
        ids.push(id);
    }
    Fixture {
        _directory: directory,
        source,
        cache,
        manifests: manifests.try_into().unwrap(),
        ids: ids.try_into().unwrap(),
    }
}
fn hashes(m: &Manifest) -> BTreeSet<ContentId> {
    m.chunks.iter().map(|c| c.hash).collect()
}
fn checkpoint(value: &Value) -> String {
    value["maintenance"]["checkpoint"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn list(f: &Fixture, extra: &[&str]) -> Value {
    let mut args = vec!["exchange", "transfer", "cache-list", p(&f.cache)];
    args.extend_from_slice(extra);
    ok(&args)
}
fn maintenance(f: &Fixture) -> Value {
    ok(&["exchange", "transfer", "maintenance-status", p(&f.cache)])
}
#[test]
fn complete_shared_transfers_paginate_without_modifying_cache_or_source() {
    let f = fixture();
    let source = archive(&f.source);
    let before = files(&f.cache);
    assert!(
        !hashes(&f.manifests[0])
            .intersection(&hashes(&f.manifests[1]))
            .collect::<Vec<_>>()
            .is_empty()
    );
    let all = list(&f, &[]);
    let rows = all["cache"]["transfers"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(all["cache"]["next"], Value::Null);
    assert_eq!(all["cache"]["pending_maintenance"], false);
    let mut expected = f.ids.to_vec();
    expected.sort();
    let actual: Vec<_> = rows
        .iter()
        .map(|r| r["id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(actual, expected);
    for row in rows {
        assert_eq!(row["transport_complete"], true);
        assert_eq!(row["missing_chunks"], 0);
        assert_eq!(row["assembly_present"], false);
        assert_eq!(row["assembly_verified"], false);
    }
    let first = list(&f, &["--limit", "1"]);
    assert_eq!(first["cache"]["transfers"].as_array().unwrap().len(), 1);
    let after = first["cache"]["next"].as_str().unwrap();
    assert_eq!(after, expected[0]);
    let second = list(&f, &["--limit", "1", "--after", after]);
    assert_eq!(second["cache"]["transfers"][0]["id"], expected[1]);
    assert_eq!(second["cache"]["next"], Value::Null);
    let absent = maintenance(&f);
    assert_eq!(absent["maintenance"]["published"], Value::Null);
    assert_eq!(absent["maintenance"]["unpublished"], Value::Null);
    assert_eq!(absent["maintenance"]["remaining_files_verified"], false);
    for value in [all, first, second, absent] {
        assert_eq!(value["model_branches_updated"], false);
        assert_eq!(value["verified_user_identity"], false);
    }
    assert_eq!(files(&f.cache), before);
    assert_eq!(archive(&f.source), source);
}
#[test]
fn completed_lost_response_and_synthetic_pending_status_never_resume() {
    let f = fixture();
    let source = archive(&f.source);
    let operation = op(60);
    let done = ok(&[
        "exchange",
        "transfer",
        "retire",
        p(&f.cache),
        &f.ids[0],
        "--operation",
        &operation,
        "--expected-empty",
    ]);
    let before = files(&f.cache);
    let status = maintenance(&f);
    let observed = &status["maintenance"]["published"];
    assert_eq!(observed["phase"], "completed");
    assert_eq!(observed["request"]["operation"], operation);
    assert_eq!(observed["checkpoint"], checkpoint(&done));
    assert_eq!(observed["retired_transfer"], f.ids[0]);
    assert_eq!(status["maintenance"]["remaining_files_verified"], false);
    assert_eq!(files(&f.cache), before);
    // Synthetic valid published pending plan with its removals already absent.
    // This byte fixture is not an observed process-death experiment.
    let marker = f.cache.join(".gitb-cache-maintenance.json");
    let mut bytes = fs::read(&marker).unwrap();
    assert!(bytes.ends_with(b"\"done\":1}"));
    let phase = bytes.len() - 2;
    bytes[phase] = b'0';
    fs::write(&marker, &bytes).unwrap();
    let pending = files(&f.cache);
    let status = maintenance(&f);
    assert_eq!(status["maintenance"]["published"]["phase"], "pending");
    assert_eq!(
        status["maintenance"]["published"]["checkpoint"],
        checkpoint(&done)
    );
    assert_eq!(status["maintenance"]["remaining_files_verified"], false);
    let page = list(&f, &[]);
    assert_eq!(page["cache"]["pending_maintenance"], true);
    assert_eq!(page["cache"]["omitted_pending_transfer"], f.ids[0]);
    assert_eq!(page["cache"]["transfers"].as_array().unwrap().len(), 1);
    assert_eq!(page["cache"]["transfers"][0]["id"], f.ids[1]);
    assert_eq!(files(&f.cache), pending);
    assert_eq!(archive(&f.source), source);
}
#[test]
fn output_and_scan_bounds_are_exact_and_fail_read_only() {
    let f = fixture();
    let before = files(&f.cache);
    let page = list(&f, &[]);
    let measured = call(&["exchange", "transfer", "cache-list", p(&f.cache)]);
    assert!(measured.status.success());
    let exact = measured.stdout.len();
    let bound = exact.to_string();
    assert_eq!(
        list(&f, &["--max-discovery-output-bytes", &bound])["cache"],
        page["cache"]
    );
    let below = (exact - 1).to_string();
    fail(&[
        "exchange",
        "transfer",
        "cache-list",
        p(&f.cache),
        "--max-discovery-output-bytes",
        &below,
    ]);
    for flag in [
        "--limit",
        "--max-discovery-scanned-files",
        "--max-discovery-reference-edges",
        "--max-discovery-hash-bytes",
        "--max-transfer-seconds",
    ] {
        fail(&["exchange", "transfer", "cache-list", p(&f.cache), flag, "0"]);
        assert_eq!(files(&f.cache), before);
    }
    fail(&[
        "exchange",
        "transfer",
        "maintenance-status",
        p(&f.cache),
        "--max-transfer-seconds",
        "0",
    ]);
    assert_eq!(files(&f.cache), before);
    // Find the real scan threshold without assuming private implementation counts.
    // Each probe validates this same immutable cache; all failures remain failures.
    let mut low = 0usize;
    let mut high = 200_000usize;
    while low + 1 < high {
        let mid = low + (high - low) / 2;
        let cap = mid.to_string();
        let output = call(&[
            "exchange",
            "transfer",
            "cache-list",
            p(&f.cache),
            "--max-discovery-scanned-files",
            &cap,
        ]);
        if output.status.success() {
            high = mid;
        } else {
            low = mid;
        }
        assert_eq!(files(&f.cache), before);
    }
    let exact = high.to_string();
    let below = (high - 1).to_string();
    assert_eq!(
        list(&f, &["--max-discovery-scanned-files", &exact])["cache"],
        page["cache"]
    );
    fail(&[
        "exchange",
        "transfer",
        "cache-list",
        p(&f.cache),
        "--max-discovery-scanned-files",
        &below,
    ]);
    assert_eq!(files(&f.cache), before);
}
#[test]
fn missing_root_lock_and_busy_owner_never_create_or_repair() {
    let f = fixture();
    let missing = f._directory.path().join("absent-cache");
    for command in ["cache-list", "maintenance-status"] {
        fail(&["exchange", "transfer", command, p(&missing)]);
        assert!(!missing.exists());
    }
    let owner = Receiver::open_existing(
        &f.cache,
        f.manifests[0].id(Limits::default()).unwrap(),
        Limits::default(),
    )
    .unwrap();
    let before = files(&f.cache);
    for command in ["cache-list", "maintenance-status"] {
        fail(&["exchange", "transfer", command, p(&f.cache)]);
        assert_eq!(files(&f.cache), before);
    }
    drop(owner);
    fs::remove_file(f.cache.join(".gitb-transfer.lock")).unwrap();
    let before = files(&f.cache);
    for command in ["cache-list", "maintenance-status"] {
        fail(&["exchange", "transfer", command, p(&f.cache)]);
        assert_eq!(files(&f.cache), before);
        assert!(!f.cache.join(".gitb-transfer.lock").exists());
    }
}
#[test]
fn corrupt_control_and_control_byte_caps_preserve_all_artifacts() {
    let f = fixture();
    ok(&[
        "exchange",
        "transfer",
        "retire",
        p(&f.cache),
        &f.ids[0],
        "--operation",
        &op(61),
        "--expected-empty",
    ]);
    let before = files(&f.cache);
    for command in ["cache-list", "maintenance-status"] {
        fail(&[
            "exchange",
            "transfer",
            command,
            p(&f.cache),
            "--max-control-bytes",
            "1",
        ]);
        assert_eq!(files(&f.cache), before);
    }
    let marker = f.cache.join(".gitb-cache-maintenance.json");
    fs::write(&marker, b"{malformed control").unwrap();
    let before = files(&f.cache);
    for command in ["cache-list", "maintenance-status"] {
        fail(&["exchange", "transfer", command, p(&f.cache)]);
        assert_eq!(files(&f.cache), before);
    }
}
#[cfg(unix)]
#[test]
fn unsafe_permissions_and_symlink_are_refused_without_mutation() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let f = fixture();
    let before = files(&f.cache);
    let link = f._directory.path().join("cache-link");
    symlink(&f.cache, &link).unwrap();
    for command in ["cache-list", "maintenance-status"] {
        fail(&["exchange", "transfer", command, p(&link)]);
        assert_eq!(files(&f.cache), before);
    }
    fs::set_permissions(&f.cache, fs::Permissions::from_mode(0o755)).unwrap();
    for command in ["cache-list", "maintenance-status"] {
        fail(&["exchange", "transfer", command, p(&f.cache)]);
        assert_eq!(files(&f.cache), before);
    }
    fs::set_permissions(&f.cache, fs::Permissions::from_mode(0o700)).unwrap();
}
