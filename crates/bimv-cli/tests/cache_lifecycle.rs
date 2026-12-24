// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Explicit CLI cache retirement never publishes or rewinds model history.
use bimv_core::{
    Change, CommitRequest, ContentId, ElementId, MaintenanceLimits, NodeId, ProjectId, Repository,
    TransactionId,
};
use bimv_exchange::{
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
    let mut child = Command::new(env!("CARGO_BIN_EXE_bimv"))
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
        fs::read(path.join(".bimv-storage/witness.json")).unwrap(),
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
#[test]
fn explicit_retirement_collection_guards_and_exact_retries_preserve_shared_chunks_and_models() {
    let f = fixture();
    let source = archive(&f.source);
    let shared: Vec<_> = hashes(&f.manifests[0])
        .intersection(&hashes(&f.manifests[1]))
        .copied()
        .collect();
    assert!(!shared.is_empty());
    let first_op = op(1);
    let first = ok(&[
        "exchange",
        "transfer",
        "retire",
        p(&f.cache),
        &f.ids[0],
        "--operation",
        &first_op,
        "--expected-empty",
    ]);
    assert_eq!(first["maintenance"]["replayed"], false);
    assert_eq!(first["maintenance"]["retired_transfer"], f.ids[0]);
    assert!(!f.cache.join("transfers").join(&f.ids[0]).exists());
    assert!(f.cache.join("transfers").join(&f.ids[1]).exists());
    for hash in &shared {
        assert!(f.cache.join("chunks").join(hash.to_string()).exists());
    }
    let after = files(&f.cache);
    let status = ok(&["exchange", "transfer", "status", p(&f.cache), &f.ids[1]]);
    assert_eq!(status["transfer_id"], f.ids[1]);
    assert_eq!(status["transport_complete"], true);
    assert_eq!(files(&f.cache), after);
    let retry = ok(&[
        "exchange",
        "transfer",
        "retire",
        p(&f.cache),
        &f.ids[0],
        "--operation",
        &first_op,
        "--expected-empty",
    ]);
    assert_eq!(retry["maintenance"]["replayed"], true);
    assert_eq!(checkpoint(&retry), checkpoint(&first));
    assert_eq!(files(&f.cache), after);
    let collect_op = op(2);
    let previous = checkpoint(&first);
    let collected = ok(&[
        "exchange",
        "transfer",
        "collect",
        p(&f.cache),
        "--operation",
        &collect_op,
        "--expected-previous",
        &previous,
    ]);
    for hash in &shared {
        assert!(f.cache.join("chunks").join(hash.to_string()).exists());
    }
    let previous = checkpoint(&collected);
    let last = ok(&[
        "exchange",
        "transfer",
        "retire",
        p(&f.cache),
        &f.ids[1],
        "--operation",
        &op(3),
        "--expected-previous",
        &previous,
        "--collect-unreferenced",
    ]);
    assert_eq!(last["maintenance"]["retired_transfer"], f.ids[1]);
    assert_eq!(fs::read_dir(f.cache.join("chunks")).unwrap().count(), 0);
    assert_eq!(archive(&f.source), source);
}
#[test]
fn wrong_transfer_checkpoint_operation_and_budget_refuse_without_partial_cleanup() {
    let f = fixture();
    let before = files(&f.cache);
    let source = archive(&f.source);
    let unknown = ContentId::hash(b"unknown transfer").to_string();
    fail(&[
        "exchange",
        "transfer",
        "retire",
        p(&f.cache),
        &unknown,
        "--operation",
        &op(10),
        "--expected-empty",
    ]);
    assert_eq!(files(&f.cache), before);
    fail(&[
        "exchange",
        "transfer",
        "retire",
        p(&f.cache),
        &f.ids[0],
        "--operation",
        &op(11),
        "--expected-previous",
        &unknown,
    ]);
    assert_eq!(files(&f.cache), before);
    for budget in [
        "--max-maintenance-plan-bytes",
        "--max-removed-files",
        "--max-removed-bytes",
        "--max-scanned-files",
        "--max-reference-edges",
        "--max-hash-bytes",
    ] {
        fail(&[
            "exchange",
            "transfer",
            "retire",
            p(&f.cache),
            &f.ids[0],
            "--operation",
            &op(12),
            "--expected-empty",
            budget,
            "0",
        ]);
        assert_eq!(files(&f.cache), before);
    }
    // Exactly one guard is required; parsing must reject absent or ambiguous guards.
    fail(&[
        "exchange",
        "transfer",
        "collect",
        p(&f.cache),
        "--operation",
        &op(40),
    ]);
    assert_eq!(files(&f.cache), before);
    fail(&[
        "exchange",
        "transfer",
        "collect",
        p(&f.cache),
        "--operation",
        &op(41),
        "--expected-empty",
        "--expected-previous",
        &unknown,
    ]);
    assert_eq!(files(&f.cache), before);
    let operation = op(13);
    let first = ok(&[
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
    fail(&[
        "exchange",
        "transfer",
        "retire",
        p(&f.cache),
        &f.ids[1],
        "--operation",
        &operation,
        "--expected-empty",
    ]);
    assert_eq!(files(&f.cache), before);
    fail(&[
        "exchange",
        "transfer",
        "collect",
        p(&f.cache),
        "--operation",
        &op(14),
        "--expected-empty",
    ]);
    assert_eq!(files(&f.cache), before);
    assert!(!checkpoint(&first).is_empty());
    assert_eq!(archive(&f.source), source);
}
#[test]
fn active_receiver_owner_blocks_cleanup_without_mutation() {
    let f = fixture();
    let owner = Receiver::open_existing(
        &f.cache,
        f.manifests[0].id(Limits::default()).unwrap(),
        Limits::default(),
    )
    .unwrap();
    let before = files(&f.cache);
    fail(&[
        "exchange",
        "transfer",
        "retire",
        p(&f.cache),
        &f.ids[0],
        "--operation",
        &op(20),
        "--expected-empty",
    ]);
    assert_eq!(files(&f.cache), before);
    drop(owner);
}
#[cfg(unix)]
#[test]
fn unsafe_cache_mode_and_symlink_refuse_without_mutation() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let f = fixture();
    let before = files(&f.cache);
    let link = f._directory.path().join("cache-link");
    symlink(&f.cache, &link).unwrap();
    fail(&[
        "exchange",
        "transfer",
        "collect",
        p(&link),
        "--operation",
        &op(30),
        "--expected-empty",
    ]);
    assert_eq!(files(&f.cache), before);
    fs::set_permissions(&f.cache, fs::Permissions::from_mode(0o755)).unwrap();
    fail(&[
        "exchange",
        "transfer",
        "collect",
        p(&f.cache),
        "--operation",
        &op(31),
        "--expected-empty",
    ]);
    assert_eq!(files(&f.cache), before);
    fs::set_permissions(&f.cache, fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn explicit_cli_pending_checkpoint_refuses_status_and_unknown_files_then_resumes_exactly() {
    use std::io::{Seek, SeekFrom, Write};
    let f = fixture();
    let source = archive(&f.source);
    let operation = op(50);
    let request = [
        "exchange",
        "transfer",
        "retire",
        p(&f.cache),
        &f.ids[0],
        "--operation",
        &operation,
        "--expected-empty",
    ];
    let first = ok(&request);
    assert_eq!(first["maintenance"]["replayed"], false);
    assert!(!f.cache.join("transfers").join(&f.ids[0]).exists());
    assert!(f.cache.join("transfers").join(&f.ids[1]).exists());
    let marker = f.cache.join(".bimv-cache-maintenance.json");
    let complete = fs::read(&marker).unwrap();
    assert!(complete.ends_with(b"\"done\":1}"));
    let phase = complete.len() - 2;
    // Synthetic canonical pending state with all planned removals already
    // absent. This is not an observed process-death experiment; private worker
    // tests exercise the actual interruption phases independently.
    let mut file = fs::OpenOptions::new().write(true).open(&marker).unwrap();
    file.seek(SeekFrom::Start(u64::try_from(phase).unwrap()))
        .unwrap();
    file.write_all(b"0").unwrap();
    file.sync_all().unwrap();
    drop(file);
    let pending = files(&f.cache);
    fail(&["exchange", "transfer", "status", p(&f.cache), &f.ids[1]]);
    assert_eq!(files(&f.cache), pending);
    let unknown = f.cache.join("unrecognized-operator-fixture");
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&unknown).unwrap();
    file.write_all(b"unknown state must be preserved").unwrap();
    file.sync_all().unwrap();
    drop(file);
    let unexpected = files(&f.cache);
    fail(&request);
    assert_eq!(files(&f.cache), unexpected);
    assert_eq!(
        fs::read(&unknown).unwrap(),
        b"unknown state must be preserved"
    );
    // Explicit fixture/operator action removes only its own injected file.
    // The lifecycle implementation must never repair unknown contents itself.
    fs::remove_file(&unknown).unwrap();
    assert_eq!(files(&f.cache), pending);
    let resumed = ok(&request);
    assert_eq!(resumed["maintenance"]["replayed"], false);
    assert_eq!(checkpoint(&resumed), checkpoint(&first));
    assert!(f.cache.join("transfers").join(&f.ids[1]).exists());
    let after = files(&f.cache);
    let retried = ok(&request);
    assert_eq!(retried["maintenance"]["replayed"], true);
    assert_eq!(checkpoint(&retried), checkpoint(&first));
    assert_eq!(files(&f.cache), after);
    assert_eq!(archive(&f.source), source);
}
