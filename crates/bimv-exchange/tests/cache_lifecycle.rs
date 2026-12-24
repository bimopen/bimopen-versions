// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
#![cfg(all(feature = "native", not(target_family = "wasm")))]
//! Cache retirement acceptance over actual protected exchange archives.
use bimv_core::{
    Change, CommitRequest, ContentId, ElementId, MaintenanceLimits, NodeId, ProjectId, Repository,
    TransactionId,
};
use bimv_exchange::{
    ExchangeLimits, PublishRequest, catalog_status, export, initialize, publish,
    transfer::{Limits, Manifest, Receiver, Sender, build_manifest},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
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
const PROJECT: ProjectId = ProjectId::from_bytes([214; 16]);
fn tx(n: u128) -> TransactionId {
    TransactionId::from_bytes(n.to_be_bytes())
}
fn key(n: u128) -> ElementId {
    ElementId::from_bytes(n.to_be_bytes())
}
fn value(n: u8) -> Vec<u8> {
    let mut v = vec![n; 512];
    v.extend_from_slice(&[0, 255, 193, n]);
    v
}
fn commit(
    repo: &Repository,
    branch: &str,
    parent: Option<ContentId>,
    n: u128,
    changes: Vec<Change>,
) -> ContentId {
    repo.commit(&CommitRequest {
        branch: branch.into(),
        transaction: tx(n),
        expected_head: parent,
        changes,
        message: format!("Independent transfer fixture {n}"),
    })
    .unwrap()
    .revision
}
fn create(path: &Path, project: ProjectId, n: u128) -> Repository {
    let mut repo = Repository::create(path, project).unwrap();
    initialize(&mut repo, tx(n), ExchangeLimits::default()).unwrap();
    repo
}
fn advertise(repo: &mut Repository, n: u128) -> bimv_exchange::Advertisement {
    let request = PublishRequest {
        branch: "main".into(),
        origin: NodeId::from_bytes([215; 16]),
        expected_head: repo.head("main").unwrap(),
        expected_catalog_head: catalog_status(repo, ExchangeLimits::default())
            .unwrap()
            .head,
        transaction: tx(n),
    };
    publish(repo, &request, ExchangeLimits::default())
        .unwrap()
        .advertisement
}
fn evidence(repo: &Repository, path: &Path) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let mut archive = Vec::new();
    repo.write_backup(&mut archive, MaintenanceLimits::default())
        .unwrap();
    (
        archive,
        fs::read(path.join("repository.redb")).unwrap(),
        fs::read(path.join(".bimv-storage/witness.json")).unwrap(),
    )
}
fn files(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn walk(root: &Path, at: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
        for e in fs::read_dir(at).unwrap() {
            let p = e.unwrap().path();
            let m = fs::symlink_metadata(&p).unwrap();
            assert!(!m.file_type().is_symlink());
            if m.is_dir() {
                walk(root, &p, out)
            } else {
                out.insert(
                    p.strip_prefix(root).unwrap().to_owned(),
                    fs::read(p).unwrap(),
                );
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}
#[allow(dead_code)]
struct Fixture {
    repo: Repository,
    path: PathBuf,
    bundle: PathBuf,
    manifest: Manifest,
    tip: ContentId,
    advertisement: bimv_exchange::Advertisement,
    directory: tempfile::TempDir,
}
fn fixture() -> Fixture {
    let directory = private_tempdir();
    let path = directory.path().join("source");
    let mut repo = create(&path, PROJECT, 1);
    let tip = commit(
        &repo,
        "main",
        None,
        2,
        (0..24)
            .map(|n| Change {
                element: key(n),
                expected: None,
                value: Some(value(n as u8)),
            })
            .collect(),
    );
    repo.create_branch("unadvertised", Some(tip)).unwrap();
    commit(
        &repo,
        "unadvertised",
        Some(tip),
        3,
        vec![Change {
            element: key(999),
            expected: None,
            value: Some(vec![255, 193, 0]),
        }],
    );
    let advertisement = advertise(&mut repo, 4);
    let bundle = directory.path().join("source.bundle");
    export(
        &mut repo,
        &bundle,
        directory.path(),
        ExchangeLimits::default(),
    )
    .unwrap();
    let manifest = build_manifest(
        &bundle,
        directory.path(),
        Limits::default(),
        ExchangeLimits::default(),
    )
    .unwrap();
    Fixture {
        repo,
        path,
        bundle,
        manifest,
        tip,
        advertisement,
        directory,
    }
}
fn cache(at: &Path, name: &str) -> PathBuf {
    let p = at.join(name);
    {
        let builder = fs::DirBuilder::new();
        #[cfg(unix)]
        let mut builder = builder;
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&p).unwrap();
    }
    p
}

fn operation(n: u8) -> ContentId {
    ContentId::hash(&[n; 17])
}
fn maintenance_limits() -> bimv_exchange::transfer::MaintenanceLimits {
    bimv_exchange::transfer::MaintenanceLimits::default()
}
fn retire(
    transfer: ContentId,
    n: u8,
    previous: Option<ContentId>,
) -> bimv_exchange::transfer::MaintenanceRequest {
    bimv_exchange::transfer::MaintenanceRequest {
        operation: operation(n),
        expected_previous: previous,
        action: bimv_exchange::transfer::MaintenanceAction::Retire {
            transfer,
            collect_unreferenced: true,
        },
    }
}
fn maintain(
    root: &Path,
    request: &bimv_exchange::transfer::MaintenanceRequest,
    limits: bimv_exchange::transfer::MaintenanceLimits,
) -> bimv_core::Result<bimv_exchange::transfer::MaintenanceReport> {
    bimv_exchange::transfer::maintenance(root, request, Limits::default(), limits)
}
fn second_export(f: &mut Fixture) -> (PathBuf, Manifest) {
    commit(
        &f.repo,
        "main",
        Some(f.tip),
        700,
        vec![Change {
            element: key(70_000),
            expected: None,
            value: Some(vec![0x76; 513]),
        }],
    );
    advertise(&mut f.repo, 701);
    let path = f.directory.path().join("second.bundle");
    export(
        &mut f.repo,
        &path,
        f.directory.path(),
        ExchangeLimits::default(),
    )
    .unwrap();
    let manifest = build_manifest(
        &path,
        f.directory.path(),
        Limits::default(),
        ExchangeLimits::default(),
    )
    .unwrap();
    (path, manifest)
}
fn chunk_ids(m: &Manifest) -> BTreeSet<ContentId> {
    m.chunks.iter().map(|c| c.hash).collect()
}
fn retain(root: &Path, bundle: &Path, m: &Manifest) {
    let mut receiver = Receiver::open(root, m.clone(), Limits::default()).unwrap();
    let mut sender = Sender::open(bundle, m.clone(), Limits::default()).unwrap();
    for i in receiver.missing().unwrap() {
        let bytes = sender.read_chunk(i).unwrap();
        receiver.receive_chunk(i, &bytes).unwrap();
    }
    receiver.reconstruct().unwrap();
}
#[test]
fn retiring_one_real_archive_preserves_shared_chunks_and_other_resumability() {
    let mut f = fixture();
    let (second, m2) = second_export(&mut f);
    let m1 = f.manifest.clone();
    let id1 = m1.id(Limits::default()).unwrap();
    let id2 = m2.id(Limits::default()).unwrap();
    assert_ne!(id1, id2);
    let shared = chunk_ids(&m1)
        .intersection(&chunk_ids(&m2))
        .copied()
        .collect::<BTreeSet<_>>();
    assert!(!shared.is_empty());
    let unique = chunk_ids(&m1)
        .difference(&chunk_ids(&m2))
        .copied()
        .collect::<BTreeSet<_>>();
    assert!(!unique.is_empty());
    let root = cache(f.directory.path(), "retirement");
    retain(&root, &f.bundle, &m1);
    retain(&root, &second, &m2);
    let source = evidence(&f.repo, &f.path);
    let req = retire(id1, 1, None);
    let report = maintain(&root, &req, maintenance_limits()).unwrap();
    assert!(!report.replayed);
    assert_eq!(report.retired_transfer, Some(id1));
    assert_eq!(report.operation, req.operation);
    assert!(!root.join("transfers").join(id1.to_string()).exists());
    for hash in shared {
        assert!(root.join("chunks").join(hash.to_string()).is_file());
    }
    for hash in unique {
        assert!(!root.join("chunks").join(hash.to_string()).exists());
    }
    {
        let mut receiver = Receiver::open_existing(&root, id2, Limits::default()).unwrap();
        assert!(receiver.missing().unwrap().is_empty());
        assert_eq!(
            fs::read(receiver.reconstruct().unwrap()).unwrap(),
            fs::read(second).unwrap()
        );
    }
    assert_eq!(evidence(&f.repo, &f.path), source);
    let after = files(&root);
    let retried = maintain(&root, &req, maintenance_limits()).unwrap();
    assert!(retried.replayed);
    assert_eq!(retried.checkpoint, report.checkpoint);
    assert_eq!(retried.removed_files, report.removed_files);
    assert_eq!(files(&root), after);
}
#[test]
fn wrong_transfer_and_checkpoint_cannot_delete_retained_bytes() {
    let f = fixture();
    let id = f.manifest.id(Limits::default()).unwrap();
    let root = cache(f.directory.path(), "wrong-context");
    retain(&root, &f.bundle, &f.manifest);
    let before = files(&root);
    assert!(maintain(&root, &retire(operation(99), 2, None), maintenance_limits()).is_err());
    assert_eq!(files(&root), before);
    assert!(
        maintain(
            &root,
            &retire(id, 3, Some(operation(100))),
            maintenance_limits()
        )
        .is_err()
    );
    assert_eq!(files(&root), before);
}
#[test]
fn every_planning_cap_refuses_before_any_file_deletion() {
    let f = fixture();
    let id = f.manifest.id(Limits::default()).unwrap();
    for cap in 0..6 {
        let root = cache(f.directory.path(), &format!("planning-{cap}"));
        retain(&root, &f.bundle, &f.manifest);
        let before = files(&root);
        let mut limits = maintenance_limits();
        match cap {
            0 => limits.max_plan_bytes = 0,
            1 => limits.max_removed_files = 0,
            2 => limits.max_removed_bytes = 0,
            3 => limits.max_scanned_files = 0,
            4 => limits.max_reference_edges = 0,
            _ => limits.max_hash_bytes = 0,
        };
        assert!(maintain(&root, &retire(id, 10 + cap, None), limits).is_err());
        assert_eq!(files(&root), before, "cap {cap}");
    }
}
#[test]
fn unknown_entries_and_active_owner_are_preserved_and_refused() {
    let f = fixture();
    let id = f.manifest.id(Limits::default()).unwrap();
    let root = cache(f.directory.path(), "unknown-entry");
    retain(&root, &f.bundle, &f.manifest);
    let receiver = Receiver::open_existing(&root, id, Limits::default()).unwrap();
    let before = files(&root);
    assert!(maintain(&root, &retire(id, 20, None), maintenance_limits()).is_err());
    assert_eq!(files(&root), before);
    drop(receiver);
    let extra = root.join("operator-notes");
    fs::write(&extra, b"Never delete unknown cache files").unwrap();
    let before = files(&root);
    assert!(maintain(&root, &retire(id, 21, None), maintenance_limits()).is_err());
    assert_eq!(files(&root), before);
}
#[test]
fn completed_checkpoint_guards_the_next_operation_and_exact_retry() {
    let mut f = fixture();
    let (second, m2) = second_export(&mut f);
    let id1 = f.manifest.id(Limits::default()).unwrap();
    let id2 = m2.id(Limits::default()).unwrap();
    let root = cache(f.directory.path(), "checkpoint-chain");
    retain(&root, &f.bundle, &f.manifest);
    retain(&root, &second, &m2);
    let first = maintain(&root, &retire(id1, 30, None), maintenance_limits()).unwrap();
    let before = files(&root);
    assert!(maintain(&root, &retire(id2, 31, None), maintenance_limits()).is_err());
    assert_eq!(files(&root), before);
    let req = retire(id2, 31, Some(first.checkpoint));
    let next = maintain(&root, &req, maintenance_limits()).unwrap();
    assert_ne!(next.checkpoint, first.checkpoint);
    assert!(!next.replayed);
    let before = files(&root);
    let repeated = maintain(&root, &req, maintenance_limits()).unwrap();
    assert!(repeated.replayed);
    assert_eq!(repeated.checkpoint, next.checkpoint);
    assert_eq!(files(&root), before);
    assert!(fs::read_dir(root.join("chunks")).unwrap().next().is_none());
    assert!(
        fs::read_dir(root.join("transfers"))
            .unwrap()
            .next()
            .is_none()
    );
}

#[test]
fn corrupt_cached_payloads_and_unknown_transfer_files_are_never_deleted() {
    let f = fixture();
    let id = f.manifest.id(Limits::default()).unwrap();
    for fault in 0..4 {
        let root = cache(f.directory.path(), &format!("corrupt-{fault}"));
        retain(&root, &f.bundle, &f.manifest);
        let dir = root.join("transfers").join(id.to_string());
        let path = match fault {
            0 => root
                .join("chunks")
                .join(f.manifest.chunks[0].hash.to_string()),
            1 => dir.join("manifest.bin"),
            2 => dir.join("assembled.bundle"),
            _ => dir.join("unrecognized-data"),
        };
        if fault == 3 {
            fs::write(path, b"Preserve unknown transfer files").unwrap();
        } else {
            let mut bytes = fs::read(&path).unwrap();
            bytes[0] ^= 0x55;
            fs::write(path, bytes).unwrap();
        }
        let before = files(&root);
        assert!(maintain(&root, &retire(id, 40 + fault, None), maintenance_limits()).is_err());
        assert_eq!(files(&root), before, "fault {fault}");
    }
}
#[test]
fn retirement_without_collection_then_explicit_collection_preserves_survivors() {
    let mut f = fixture();
    let (second, m2) = second_export(&mut f);
    let id1 = f.manifest.id(Limits::default()).unwrap();
    let id2 = m2.id(Limits::default()).unwrap();
    let root = cache(f.directory.path(), "separate-collection");
    retain(&root, &f.bundle, &f.manifest);
    retain(&root, &second, &m2);
    let before_chunks = fs::read_dir(root.join("chunks"))
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect::<BTreeSet<_>>();
    let mut req = retire(id1, 50, None);
    req.action = bimv_exchange::transfer::MaintenanceAction::Retire {
        transfer: id1,
        collect_unreferenced: false,
    };
    let first = maintain(&root, &req, maintenance_limits()).unwrap();
    assert_eq!(first.removed_files, 2);
    assert!(!root.join("transfers").join(id1.to_string()).exists());
    let after_chunks = fs::read_dir(root.join("chunks"))
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect::<BTreeSet<_>>();
    assert_eq!(before_chunks, after_chunks);
    let collect = bimv_exchange::transfer::MaintenanceRequest {
        operation: operation(51),
        expected_previous: Some(first.checkpoint),
        action: bimv_exchange::transfer::MaintenanceAction::CollectUnreferenced,
    };
    let collected = maintain(&root, &collect, maintenance_limits()).unwrap();
    assert_eq!(collected.retired_transfer, None);
    assert!(collected.removed_files > 0);
    let expected = chunk_ids(&m2)
        .into_iter()
        .map(|id| std::ffi::OsString::from(id.to_string()))
        .collect::<BTreeSet<_>>();
    let remaining = fs::read_dir(root.join("chunks"))
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect::<BTreeSet<_>>();
    assert_eq!(remaining, expected);
    let mut receiver = Receiver::open_existing(&root, id2, Limits::default()).unwrap();
    assert!(receiver.missing().unwrap().is_empty());
    assert_eq!(
        fs::read(receiver.reconstruct().unwrap()).unwrap(),
        fs::read(second).unwrap()
    );
}
#[test]
fn pending_plan_honors_lowered_transfer_caps_before_mutation() {
    let f = fixture();
    for cap in 0..7 {
        let root = cache(f.directory.path(), &format!("pending-cap-{cap}"));
        retain(&root, &f.bundle, &f.manifest);
        let req = bimv_exchange::transfer::MaintenanceRequest {
            operation: operation(60 + cap),
            expected_previous: None,
            action: bimv_exchange::transfer::MaintenanceAction::CollectUnreferenced,
        };
        let report = maintain(&root, &req, maintenance_limits()).unwrap();
        assert_eq!(report.removed_files, 0);
        // Exact valid plan and identity, at its pre-mutation checkpoint phase.
        // This deterministic state fixture is not a process-death experiment.
        let marker = root.join(".bimv-cache-maintenance.json");
        let mut checkpoint = fs::read(&marker).unwrap();
        assert!(checkpoint.ends_with(b"\"done\":1}"));
        let phase = checkpoint.len() - 2;
        checkpoint[phase] = b'0';
        fs::write(&marker, &checkpoint).unwrap();
        let before = files(&root);
        let mut limits = Limits::default();
        match cap {
            0 => limits.max_manifest_bytes = 0,
            1 => limits.max_bundle_bytes = 0,
            2 => limits.max_chunks = 0,
            3 => limits.max_chunk_bytes = 0,
            4 => limits.max_cache_bytes = 0,
            5 => limits.max_objects = 0,
            _ => limits.max_transactions = 0,
        };
        assert!(
            bimv_exchange::transfer::maintenance(&root, &req, limits, maintenance_limits())
                .is_err(),
            "lowered cap {cap}"
        );
        assert_eq!(files(&root), before, "lowered cap {cap}");
        // Prove this was a valid pending plan rather than vacuous rejection
        // of malformed checkpoint bytes: the original limits must resume it.
        let resumed = maintain(&root, &req, maintenance_limits()).unwrap();
        assert!(!resumed.replayed);
        assert_eq!(resumed.checkpoint, report.checkpoint);
        assert_eq!(resumed.removed_files, 0);
        let completed = maintain(&root, &req, maintenance_limits()).unwrap();
        assert!(completed.replayed);
        assert_eq!(completed.checkpoint, report.checkpoint);
    }
}
