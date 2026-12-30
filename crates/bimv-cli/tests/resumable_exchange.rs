// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Real subprocess boundaries for explicit resumable, unauthenticated exchange.
use bimv_core::{
    Change, CommitRequest, ContentId, ElementId, MaintenanceLimits, NodeId, ProjectId, Repository,
    TransactionId,
};
use bimv_exchange::{
    ExchangeLimits, PublishRequest, catalog_status, export, initialize, publish, tracking_ref,
    transfer::{Limits, Manifest, Receiver},
};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};
fn private_tempdir() -> tempfile::TempDir {
    let builder = tempfile::Builder::new();
    #[cfg(unix)]
    let mut builder = builder;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    builder.tempdir().unwrap()
}
const PROJECT: ProjectId = ProjectId::from_bytes([217; 16]);
fn tx(n: u128) -> TransactionId {
    TransactionId::from_bytes(n.to_be_bytes())
}
fn key(n: u128) -> ElementId {
    ElementId::from_bytes(n.to_be_bytes())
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
    let until = Instant::now() + Duration::from_secs(20);
    loop {
        if child.try_wait().unwrap().is_some() {
            return child.wait_with_output().unwrap();
        }
        if Instant::now() >= until {
            let _ = child.kill();
            let output = child.wait_with_output().unwrap();
            panic!(
                "CLI timed out: {args:?}; stderr={}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        thread::sleep(Duration::from_millis(5));
    }
}
fn ok(args: &[&str]) -> Value {
    let output = call(args);
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());
    let json: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["ok"], true);
    json["result"].clone()
}
fn fail(args: &[&str]) -> Value {
    let output = call(args);
    assert!(!output.status.success(), "unexpected success: {args:?}");
    assert!(output.stdout.is_empty());
    let json: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(json["ok"], false);
    json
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
    if root.exists() {
        walk(root, root, &mut out);
    }
    out
}
fn create_cache(path: &Path) {
    let builder = fs::DirBuilder::new();
    #[cfg(unix)]
    let mut builder = builder;
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path).unwrap();
}
// Reopening redb may update physical bookkeeping. Only canonical history and
// its independent protected witness are compared across CLI owner lifetimes.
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
fn catalog(path: &Path) -> ContentId {
    let repo = Repository::open(path).unwrap();
    catalog_status(&repo, ExchangeLimits::default())
        .unwrap()
        .head
}
struct Fixture {
    source: PathBuf,
    target: PathBuf,
    bundle: PathBuf,
    manifest: PathBuf,
    cache: PathBuf,
    tip: ContentId,
    local: ContentId,
    ad: ContentId,
    directory: tempfile::TempDir,
}
fn fixture() -> Fixture {
    let directory = private_tempdir();
    let source = directory.path().join("source");
    let target = directory.path().join("target");
    let mut a = Repository::create(&source, PROJECT).unwrap();
    let mut b = Repository::create(&target, PROJECT).unwrap();
    initialize(&mut a, tx(1), ExchangeLimits::default()).unwrap();
    initialize(&mut b, tx(2), ExchangeLimits::default()).unwrap();
    let tip = a
        .commit(&CommitRequest {
            branch: "main".into(),
            transaction: tx(3),
            expected_head: None,
            changes: (0..16)
                .map(|n| Change {
                    element: key(n),
                    expected: None,
                    value: Some(vec![n as u8; 257]),
                })
                .collect(),
            message: "Transfer CLI source".into(),
        })
        .unwrap()
        .revision;
    a.create_branch("private-source-name", Some(tip)).unwrap();
    let local = b
        .commit(&CommitRequest {
            branch: "main".into(),
            transaction: tx(4),
            expected_head: None,
            changes: vec![Change {
                element: key(900),
                expected: None,
                value: Some(b"local branch stays".to_vec()),
            }],
            message: "Independent target".into(),
        })
        .unwrap()
        .revision;
    let source_catalog = catalog_status(&a, ExchangeLimits::default()).unwrap().head;
    let ad = publish(
        &mut a,
        &PublishRequest {
            branch: "main".into(),
            origin: NodeId::from_bytes([218; 16]),
            expected_head: Some(tip),
            expected_catalog_head: source_catalog,
            transaction: tx(5),
        },
        ExchangeLimits::default(),
    )
    .unwrap()
    .advertisement
    .id();
    let bundle = directory.path().join("source.bundle");
    export(&mut a, &bundle, directory.path(), ExchangeLimits::default()).unwrap();
    drop(a);
    drop(b);
    let manifest = directory.path().join("manifest.bin");
    let cache = directory.path().join("cache");
    create_cache(&cache);
    Fixture {
        source,
        target,
        bundle,
        manifest,
        cache,
        tip,
        local,
        ad,
        directory,
    }
}
fn prepare(f: &Fixture) -> (Manifest, String) {
    let result = ok(&[
        "exchange",
        "transfer",
        "prepare",
        p(&f.bundle),
        p(&f.manifest),
    ]);
    let manifest = Manifest::decode(&fs::read(&f.manifest).unwrap(), Limits::default()).unwrap();
    let id = manifest.id(Limits::default()).unwrap().to_string();
    assert_eq!(result["transfer_id"], id);
    (manifest, id)
}
fn receive(f: &Fixture, id: &str, extra: &[&str]) -> Value {
    let mut args = vec![
        "exchange",
        "transfer",
        "receive",
        p(&f.cache),
        p(&f.bundle),
        p(&f.manifest),
        "--expected-manifest",
        id,
    ];
    args.extend_from_slice(extra);
    ok(&args)
}
fn import_args<'a>(
    f: &'a Fixture,
    id: &'a str,
    bundle: &'a str,
    catalog: &'a str,
    transaction: &'a str,
) -> Vec<&'a str> {
    vec![
        "exchange",
        "transfer",
        "import",
        p(&f.target),
        p(&f.cache),
        id,
        "--expected-manifest",
        id,
        "--expected-bundle",
        bundle,
        "--expected-catalog-head",
        catalog,
        "--transaction",
        transaction,
    ]
}

#[test]
fn separate_receive_processes_resume_exact_remainder_and_guarded_import_preserves_local_heads() {
    let f = fixture();
    let source_before = archive(&f.source);
    let target_before = archive(&f.target);
    let (manifest, id) = prepare(&f);
    let partial = receive(&f, &id, &["--max-chunks-per-run", "3"]);
    assert_eq!(partial["received_chunks"], 3);
    assert_eq!(partial["transport_complete"], false);
    assert_eq!(archive(&f.target), target_before);
    let cache_before = files(&f.cache);
    let status = ok(&["exchange", "transfer", "status", p(&f.cache), &id]);
    assert_eq!(status["transfer_id"], id);
    assert_eq!(status["transport_complete"], false);
    let missing = ok(&[
        "exchange",
        "transfer",
        "missing",
        p(&f.cache),
        &id,
        "--limit",
        "1000",
    ]);
    assert_eq!(
        missing["indices"].as_array().unwrap().len(),
        manifest.chunks.len() - 3
    );
    let first_page = ok(&[
        "exchange",
        "transfer",
        "missing",
        p(&f.cache),
        &id,
        "--limit",
        "2",
    ]);
    assert_eq!(first_page["indices"], serde_json::json!([3, 4]));
    assert_eq!(first_page["next"], 4);
    let second_page = ok(&[
        "exchange",
        "transfer",
        "missing",
        p(&f.cache),
        &id,
        "--limit",
        "2",
        "--after",
        "4",
    ]);
    assert_eq!(second_page["indices"], serde_json::json!([5, 6]));
    assert_eq!(second_page["missing_chunks"], first_page["missing_chunks"]);
    assert_eq!(files(&f.cache), cache_before);

    // Advance the receiving branch while the transfer is incomplete.
    let target = Repository::open(&f.target).unwrap();
    let later = target
        .commit(&CommitRequest {
            branch: "main".into(),
            transaction: tx(90),
            expected_head: Some(f.local),
            changes: vec![Change {
                element: key(900),
                expected: Some(Repository::blob_id(b"local branch stays")),
                value: Some(b"local edit during transfer".to_vec()),
            }],
            message: "Local work while awaiting the remaining chunks".into(),
        })
        .unwrap()
        .revision;
    drop(target);
    let while_pending = archive(&f.target);
    let complete = receive(&f, &id, &[]);
    assert_eq!(archive(&f.target), while_pending);
    assert_eq!(
        complete["received_chunks"].as_u64().unwrap(),
        (manifest.chunks.len() - 3) as u64
    );
    assert_eq!(complete["transport_complete"], true);
    let again = receive(&f, &id, &[]);
    assert_eq!(again["received_chunks"], 0);
    assert_eq!(again["transport_complete"], true);
    fs::remove_file(&f.bundle).unwrap();
    fs::remove_file(&f.manifest).unwrap();
    let expected = catalog(&f.target).to_string();
    let bundle = manifest.checksum.to_string();
    let transaction = tx(100).to_string();
    let joined = ok(&import_args(&f, &id, &bundle, &expected, &transaction));
    assert_eq!(joined["model_branches_updated"], false);
    let target = Repository::open(&f.target).unwrap();
    assert_eq!(target.head("main").unwrap(), Some(later));
    assert_eq!(
        target.value(later, key(900)).unwrap(),
        Some(b"local edit during transfer".to_vec())
    );
    assert_eq!(target.head(&tracking_ref(f.ad)).unwrap(), Some(f.tip));
    assert!(target.head("private-source-name").is_err());
    for n in 0..16 {
        assert_eq!(
            target.value(f.tip, key(n)).unwrap(),
            Some(vec![n as u8; 257])
        );
    }
    target.verify(MaintenanceLimits::default()).unwrap();
    drop(target);
    let after = archive(&f.target);
    ok(&import_args(&f, &id, &bundle, &expected, &transaction));
    assert_eq!(archive(&f.target), after);
    assert_eq!(archive(&f.source), source_before);
}

#[test]
fn readonly_status_and_missing_never_create_a_missing_cache_or_repair_an_unknown_transfer() {
    let f = fixture();
    let (_, id) = prepare(&f);
    let absent = f.directory.path().join("absent");
    fail(&["exchange", "transfer", "status", p(&absent), &id]);
    assert!(!absent.exists());
    fail(&["exchange", "transfer", "missing", p(&absent), &id]);
    assert!(!absent.exists());
    receive(&f, &id, &["--max-chunks-per-run", "1"]);
    let before = files(&f.cache);
    let wrong = ContentId::hash(b"unretained transfer").to_string();
    fail(&["exchange", "transfer", "status", p(&f.cache), &wrong]);
    fail(&["exchange", "transfer", "missing", p(&f.cache), &wrong]);
    assert_eq!(files(&f.cache), before);
    let manifest_before = fs::read(&f.manifest).unwrap();
    fail(&[
        "exchange",
        "transfer",
        "prepare",
        p(&f.bundle),
        p(&f.manifest),
    ]);
    assert_eq!(fs::read(&f.manifest).unwrap(), manifest_before);
}

#[test]
fn manifest_and_source_binding_refuse_malformed_or_changed_inputs_without_model_effects() {
    let f = fixture();
    let (manifest, id) = prepare(&f);
    let before = archive(&f.target);
    let empty = files(&f.cache);
    let wrong = ContentId::hash(b"other manifest").to_string();
    fail(&[
        "exchange",
        "transfer",
        "receive",
        p(&f.cache),
        p(&f.bundle),
        p(&f.manifest),
        "--expected-manifest",
        &wrong,
    ]);
    assert_eq!(files(&f.cache), empty);
    let original = fs::read(&f.manifest).unwrap();
    let corrupt = f.directory.path().join("corrupt.manifest");
    for data in [
        &original[..original.len() - 1],
        &[original.as_slice(), b"trailing"].concat(),
    ] {
        fs::write(&corrupt, data).unwrap();
        fail(&[
            "exchange",
            "transfer",
            "receive",
            p(&f.cache),
            p(&f.bundle),
            p(&corrupt),
            "--expected-manifest",
            &id,
        ]);
        assert_eq!(files(&f.cache), empty);
    }
    let mut source = fs::read(&f.bundle).unwrap();
    source[0] ^= 1;
    fs::write(&f.bundle, &source).unwrap();
    fail(&[
        "exchange",
        "transfer",
        "receive",
        p(&f.cache),
        p(&f.bundle),
        p(&f.manifest),
        "--expected-manifest",
        &id,
    ]);
    assert_eq!(archive(&f.target), before);
    assert_eq!(fs::read(&f.bundle).unwrap(), source);
    // The manifest remains a transport descriptor, not a native validity token.
    assert_eq!(manifest.project, PROJECT);
}

#[test]
fn import_stale_catalog_wrong_checksum_and_transaction_collision_publish_no_partial_refs() {
    let f = fixture();
    let (manifest, id) = prepare(&f);
    receive(&f, &id, &[]);
    let old = catalog(&f.target);
    let mut repo = Repository::open(&f.target).unwrap();
    publish(
        &mut repo,
        &PublishRequest {
            branch: "main".into(),
            origin: NodeId::from_bytes([219; 16]),
            expected_head: Some(f.local),
            expected_catalog_head: old,
            transaction: tx(200),
        },
        ExchangeLimits::default(),
    )
    .unwrap();
    drop(repo);
    let before = archive(&f.target);
    let transaction = tx(201).to_string();
    let old = old.to_string();
    let bundle = manifest.checksum.to_string();
    fail(&import_args(&f, &id, &bundle, &old, &transaction));
    assert_eq!(archive(&f.target), before);
    let current = catalog(&f.target).to_string();
    let wrong = ContentId::hash(b"wrong bundle").to_string();
    fail(&import_args(&f, &id, &wrong, &current, &transaction));
    assert_eq!(archive(&f.target), before);
    let occupied = tx(4).to_string();
    fail(&import_args(&f, &id, &bundle, &current, &occupied));
    assert_eq!(archive(&f.target), before);
    let target = Repository::open(&f.target).unwrap();
    assert!(target.head(&tracking_ref(f.ad)).is_err());
    assert_eq!(target.head("main").unwrap(), Some(f.local));
}

#[test]
fn exclusive_live_cache_owner_blocks_other_cli_processes_and_drop_allows_readonly_resume() {
    let f = fixture();
    let (manifest, id) = prepare(&f);
    let receiver = Receiver::open(&f.cache, manifest, Limits::default()).unwrap();
    let before = files(&f.cache);
    fail(&["exchange", "transfer", "status", p(&f.cache), &id]);
    fail(&[
        "exchange",
        "transfer",
        "receive",
        p(&f.cache),
        p(&f.bundle),
        p(&f.manifest),
        "--expected-manifest",
        &id,
    ]);
    assert_eq!(files(&f.cache), before);
    drop(receiver);
    let status = ok(&["exchange", "transfer", "status", p(&f.cache), &id]);
    assert_eq!(status["transport_complete"], false);
    assert_eq!(files(&f.cache), before);
}

#[test]
fn explicit_transfer_caps_refuse_before_payload_retention_and_can_be_raised_without_widening_native_limits()
 {
    let f = fixture();
    let (_, id) = prepare(&f);
    let before = archive(&f.target);
    fail(&[
        "exchange",
        "transfer",
        "receive",
        p(&f.cache),
        p(&f.bundle),
        p(&f.manifest),
        "--expected-manifest",
        &id,
        "--max-transfer-cache-entries",
        "0",
    ]);
    assert_eq!(archive(&f.target), before);
    let partial = receive(
        &f,
        &id,
        &[
            "--max-transfer-cache-entries",
            "1000",
            "--max-chunks-per-run",
            "1",
        ],
    );
    assert_eq!(partial["received_chunks"], 1);
    let cache_before = files(&f.cache);
    fail(&[
        "exchange",
        "transfer",
        "status",
        p(&f.cache),
        &id,
        "--max-transfer-seconds",
        "0",
    ]);
    assert_eq!(files(&f.cache), cache_before);
    let oversized = f.directory.path().join("large.manifest");
    let file = fs::File::create(&oversized).unwrap();
    file.set_len((16 << 20) + 1).unwrap();
    drop(file);
    fail(&[
        "exchange",
        "transfer",
        "receive",
        p(&f.cache),
        p(&f.bundle),
        p(&oversized),
        "--expected-manifest",
        &id,
    ]);
    assert_eq!(files(&f.cache), cache_before);
    assert_eq!(archive(&f.target), before);
}

#[cfg(unix)]
#[test]
fn symlink_fifo_and_directory_inputs_refuse_before_blocking_or_mutating_target() {
    use std::os::unix::fs::symlink;
    let f = fixture();
    let (_, id) = prepare(&f);
    let before = archive(&f.target);
    let cache_before = files(&f.cache);
    let link = f.directory.path().join("manifest-link");
    symlink(&f.manifest, &link).unwrap();
    fail(&[
        "exchange",
        "transfer",
        "receive",
        p(&f.cache),
        p(&f.bundle),
        p(&link),
        "--expected-manifest",
        &id,
    ]);
    let fifo = f.directory.path().join("manifest-pipe");
    assert!(
        Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    fail(&[
        "exchange",
        "transfer",
        "receive",
        p(&f.cache),
        p(&f.bundle),
        p(&fifo),
        "--expected-manifest",
        &id,
    ]);
    fail(&[
        "exchange",
        "transfer",
        "receive",
        p(&f.cache),
        p(&f.bundle),
        p(f.directory.path()),
        "--expected-manifest",
        &id,
    ]);
    assert_eq!(files(&f.cache), cache_before);
    assert_eq!(archive(&f.target), before);
}

#[cfg(unix)]
#[test]
fn single_shot_ssh_interruption_uses_the_watcher_error_code() {
    use std::os::unix::fs::PermissionsExt;

    let directory = private_tempdir();
    let ssh = directory.path().join("ssh");
    fs::write(&ssh, "#!/bin/sh\nexit 1\n").unwrap();
    fs::set_permissions(&ssh, fs::Permissions::from_mode(0o700)).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_bimv"))
        .args(["exchange", "transfer", "fetch-ssh", "test-peer"])
        .arg(directory.path().join("cache"))
        .args([
            "--expected-manifest",
            &ContentId::from_bytes([61; 32]).to_string(),
        ])
        .env("PATH", directory.path())
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let reply: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(reply["code"], "ssh_interrupted");
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires BIMV_TEST_SSHD and an OpenSSH server usable by the current account"]
fn loopback_openssh_resumes_model_delta() {
    use std::{io::Read, net::TcpListener, process::Child};

    struct Daemon(Child);
    impl Drop for Daemon {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    let daemon =
        fs::canonicalize(std::env::var_os("BIMV_TEST_SSHD").expect("select a test sshd")).unwrap();
    let directory = private_tempdir();
    let root = directory.path();
    let path = |name| root.join(name);
    let account = Command::new("id").arg("-un").output().unwrap();
    assert!(account.status.success());
    let account = str::from_utf8(&account.stdout).unwrap().trim();

    let host = path("host");
    let client = path("client");
    let relay_host = path("relay-host");
    let relay_client = path("relay-client");
    for key in [&host, &client, &relay_host, &relay_client] {
        assert!(
            Command::new("ssh-keygen")
                .args(["-q", "-t", "ed25519", "-N", "", "-f"])
                .arg(key)
                .status()
                .unwrap()
                .success()
        );
    }

    let source = path("source");
    let target = path("target");
    let baseline = path("base.bin");
    let updated = path("updated.bin");
    fs::write(&baseline, b"baseline").unwrap();
    let updated_bytes: Vec<_> = (0_u32..262_144).flat_map(u32::to_be_bytes).collect();
    fs::write(&updated, &updated_bytes).unwrap();
    let project = PROJECT.to_string();
    for repo in [&source, &target] {
        ok(&["init", p(repo), "--project", &project]);
    }
    let save_base = |repo: &Path| {
        ok(&[
            "opaque",
            "save",
            p(repo),
            p(&baseline),
            "--transaction",
            &tx(1).to_string(),
        ])["receipt"]["revision"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let base = save_base(&source);
    assert_eq!(save_base(&target), base);
    let revision = ok(&[
        "opaque",
        "save",
        p(&source),
        p(&updated),
        "--expected-head",
        &base,
        "--transaction",
        &tx(2).to_string(),
    ]);
    let revision = revision["receipt"]["revision"].as_str().unwrap();
    let artifact = path("artifact");
    let manifest = path("manifest");
    ok(&[
        "exchange",
        "export-delta",
        p(&source),
        p(&artifact),
        "--base",
        &base,
        "--expected-head",
        revision,
    ]);
    let prepared = ok(&[
        "exchange",
        "transfer",
        "prepare-delta",
        p(&artifact),
        p(&manifest),
    ]);
    let id = prepared["transfer_id"].as_str().unwrap();
    let checksum = prepared["bundle_checksum"].as_str().unwrap();

    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let known_hosts = path("known_hosts");
    let host_public_key = fs::read_to_string(host.with_extension("pub")).unwrap();
    fs::write(
        &known_hosts,
        format!("[127.0.0.1]:{port} {host_public_key}"),
    )
    .unwrap();
    let ssh_config = path("ssh_config");
    fs::write(&ssh_config, format!(
        "Host qualification\n HostName 127.0.0.1\n Port {port}\n User {account}\n IdentityFile {:?}\n UserKnownHostsFile {:?}\n GlobalKnownHostsFile /dev/null\n IdentitiesOnly yes\n IdentityAgent none\n",
        client, known_hosts,
    )).unwrap();

    let sshd_config = path("sshd_config");
    let shell_quote = |value: &str| format!("'{}'", value.replace('\'', "'\\''"));
    fs::write(&sshd_config, format!(
        "Port {port}\nListenAddress 127.0.0.1\nHostKey {:?}\nPidFile {:?}\nAuthorizedKeysFile {:?}\nAllowUsers {account}\nStrictModes yes\nUsePAM no\nPasswordAuthentication no\nKbdInteractiveAuthentication no\nDisableForwarding yes\nPermitTTY no\nPermitUserRC no\nSubsystem bimv-transfer {} exchange transfer serve {} {}\n",
        host, path("sshd.pid"), client.with_extension("pub"),
        shell_quote(env!("CARGO_BIN_EXE_bimv")), shell_quote(p(&artifact)), shell_quote(p(&manifest)),
    )).unwrap();
    let start_server = |config: &Path, log_path: &Path| {
        let log = fs::File::create(log_path).unwrap();
        let mut server = Daemon(
            Command::new(&daemon)
                .args(["-D", "-e", "-f"])
                .arg(config)
                .stderr(log)
                .stdout(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let mut contents = String::new();
            fs::File::open(log_path)
                .unwrap()
                .read_to_string(&mut contents)
                .unwrap();
            if contents.contains("Server listening on 127.0.0.1") {
                break;
            }
            assert!(
                server.0.try_wait().unwrap().is_none() && Instant::now() < deadline,
                "{contents}"
            );
            thread::sleep(Duration::from_millis(10));
        }
        server
    };
    let _source_server = start_server(&sshd_config, &path("sshd.log"));

    let cache = path("cache");
    let fetch = [
        "exchange",
        "transfer",
        "fetch-ssh",
        "qualification",
        p(&cache),
        "--expected-manifest",
        id,
        "--ssh-config",
        p(&ssh_config),
    ];
    let download = |args: &[&str]| {
        let output = call(args);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let reply: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(reply["ok"], true);
        reply["result"].clone()
    };
    let partial = download(&[fetch.as_slice(), &["--max-chunks-per-run", "1"]].concat());
    assert_eq!(partial["received_chunks"], 1);
    assert_eq!(partial["transport_complete"], false);
    let retained = files(&cache);
    let refused = call(
        &[
            fetch.as_slice(),
            &["--subsystem", "unavailable-test-subsystem"],
        ]
        .concat(),
    );
    assert!(!refused.status.success());
    assert!(refused.stdout.is_empty());
    let diagnostics = String::from_utf8(refused.stderr).unwrap();
    let error: Value = serde_json::from_str(diagnostics.lines().last().unwrap()).unwrap();
    assert_eq!(error["code"], "ssh_interrupted", "{diagnostics}");
    assert_eq!(files(&cache), retained);
    let relay_port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let relay_config = path("relayd_config");
    fs::write(&relay_config, format!(
        "Port {relay_port}\nListenAddress 127.0.0.1\nHostKey {:?}\nPidFile {:?}\nAuthorizedKeysFile {:?}\nAllowUsers {account}\nStrictModes yes\nUsePAM no\nPasswordAuthentication no\nKbdInteractiveAuthentication no\nAllowTcpForwarding local\nPermitOpen 127.0.0.1:{port}\nAllowAgentForwarding no\nAllowStreamLocalForwarding no\nX11Forwarding no\nPermitTTY no\nMaxSessions 0\n",
        relay_host, path("relayd.pid"), relay_client.with_extension("pub"),
    )).unwrap();
    let relay_log = path("relayd.log");
    let _relay_server = start_server(&relay_config, &relay_log);
    let relay_known_hosts = path("relay_known_hosts");
    fs::write(
        &relay_known_hosts,
        format!(
            "[127.0.0.1]:{relay_port} {}",
            fs::read_to_string(relay_host.with_extension("pub")).unwrap(),
        ),
    )
    .unwrap();

    let mut through_relay = fs::read_to_string(&ssh_config).unwrap();
    through_relay.push_str(&format!(
        " ProxyJump qualification-relay\nHost qualification-relay\n HostName 127.0.0.1\n Port {relay_port}\n User {account}\n IdentityFile {:?}\n UserKnownHostsFile {:?}\n GlobalKnownHostsFile /dev/null\n IdentitiesOnly yes\n IdentityAgent none\n StrictHostKeyChecking yes\n BatchMode yes\n",
        relay_client, relay_known_hosts,
    ));
    fs::write(&ssh_config, through_relay).unwrap();
    let complete = download(&fetch);
    assert!(
        fs::read_to_string(&relay_log)
            .unwrap()
            .contains("Accepted publickey")
    );
    assert_eq!(complete["transport_complete"], true);
    assert_eq!(complete["received_chunks"], partial["missing_chunks"]);
    let admitted = ok(&[
        "exchange",
        "transfer",
        "import-delta",
        p(&target),
        p(&cache),
        id,
        "--expected-manifest",
        id,
        "--expected-bundle",
        checksum,
    ]);
    assert_eq!(admitted["delta"]["head"], revision);
    assert_eq!(ok(&["head", p(&target)])["head"], base);
    let restored = path("restored.bin");
    ok(&["opaque", "export", p(&target), revision, p(&restored)]);
    assert_eq!(fs::read(restored).unwrap(), updated_bytes);
}
