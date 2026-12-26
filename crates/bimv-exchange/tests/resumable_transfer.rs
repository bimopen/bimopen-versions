// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
#![cfg(all(feature = "native", not(target_family = "wasm")))]
//! Public transfer behavior over real protected histories and independent processes.
use bimv_core::{
    Change, CommitRequest, ContentId, ElementId, MaintenanceLimits, MergeCommitRequest,
    MergeParentLimits, NodeId, ProjectId, Repository, TransactionId,
};
use bimv_exchange::{
    ExchangeLimits, ImportRequest, PublishRequest, catalog_status, export, initialize, publish,
    tracking_ref,
    transfer::{ChunkKind, Limits, Manifest, Receiver, Sender, build_manifest},
};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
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
fn receive_all(receiver: &mut Receiver, bundle: &Path) {
    let mut sender = Sender::open(bundle, receiver.manifest().clone(), Limits::default()).unwrap();
    for i in receiver.missing().unwrap().into_iter().rev() {
        let bytes = sender.read_chunk(i).unwrap();
        assert!(receiver.receive_chunk(i, &bytes).unwrap());
        assert!(!receiver.receive_chunk(i, &bytes).unwrap());
    }
}
fn input(repo: &Repository, m: &Manifest, n: u128) -> ImportRequest {
    ImportRequest {
        transaction: tx(n),
        expected_catalog_head: catalog_status(repo, ExchangeLimits::default())
            .unwrap()
            .head,
        expected_bundle: Some(m.checksum),
    }
}

#[test]
fn independent_owners_resume_exact_missing_chunks_and_readonly_observations_preserve_every_file() {
    let f = fixture();
    let root = cache(f.directory.path(), "cache");
    let mut receiver = Receiver::open(&root, f.manifest.clone(), Limits::default()).unwrap();
    let id = receiver.id();
    let mut sender = Sender::open(&f.bundle, f.manifest.clone(), Limits::default()).unwrap();
    let selected: Vec<_> = (0..f.manifest.chunks.len())
        .filter(|i| i.is_multiple_of(2))
        .collect();
    for &i in selected.iter().rev() {
        let bytes = sender.read_chunk(i).unwrap();
        assert!(receiver.receive_chunk(i, &bytes).unwrap());
    }
    drop(receiver);
    drop(sender);
    let snapshot = files(&root);
    let source = evidence(&f.repo, &f.path);
    let mut receiver = Receiver::open_existing(&root, id, Limits::default()).unwrap();
    let expected: Vec<_> = (0..f.manifest.chunks.len())
        .filter(|i| !selected.contains(i))
        .collect();
    assert_eq!(receiver.missing().unwrap(), expected);
    assert_eq!(receiver.id(), id);
    assert_eq!(receiver.manifest(), &f.manifest);
    assert_eq!(files(&root), snapshot);
    assert_eq!(evidence(&f.repo, &f.path), source);
    assert!(receiver.reconstruct().is_err());
    assert_eq!(files(&root), snapshot);
    receive_all(&mut receiver, &f.bundle);
    assert_eq!(
        fs::read(receiver.reconstruct().unwrap()).unwrap(),
        fs::read(&f.bundle).unwrap()
    );
    let report = receiver
        .verify(f.directory.path(), ExchangeLimits::default())
        .unwrap();
    assert_eq!(report.checksum, f.manifest.checksum);
    drop(receiver);
    let complete = files(&root);
    let receiver = Receiver::open_existing(&root, id, Limits::default()).unwrap();
    assert!(receiver.missing().unwrap().is_empty());
    assert_eq!(files(&root), complete);
}

#[test]
fn reconstruction_rejects_a_same_length_corrupt_cache_chunk_before_publication() {
    let f = fixture();
    let root = cache(f.directory.path(), "cache");
    let mut receiver = Receiver::open(&root, f.manifest.clone(), Limits::default()).unwrap();
    receive_all(&mut receiver, &f.bundle);
    let chunk = f.manifest.chunks.last().unwrap();
    let path = root.join("chunks").join(chunk.hash.to_string());
    let original = fs::read(&path).unwrap();
    let mut corrupt = original.clone();
    corrupt[0] ^= 1;
    fs::write(&path, corrupt).unwrap();

    let damaged_cache = files(&root);
    assert!(matches!(
        receiver.reconstruct(),
        Err(bimv_core::Error::Integrity(_))
    ));
    assert_eq!(files(&root), damaged_cache);

    fs::write(path, original).unwrap();
    assert_eq!(
        fs::read(receiver.reconstruct().unwrap()).unwrap(),
        fs::read(&f.bundle).unwrap()
    );
}

#[test]
fn source_restart_keeps_old_snapshot_and_modified_original_chunk_never_enters_cache() {
    let mut f = fixture();
    let original = fs::read(&f.bundle).unwrap();
    let next = commit(
        &f.repo,
        "main",
        Some(f.tip),
        5,
        vec![Change {
            element: key(7),
            expected: Some(Repository::blob_id(&value(7))),
            value: Some(vec![42]),
        }],
    );
    advertise(&mut f.repo, 6);
    let newer = f.directory.path().join("newer.bundle");
    export(
        &mut f.repo,
        &newer,
        f.directory.path(),
        ExchangeLimits::default(),
    )
    .unwrap();
    let newer_manifest = build_manifest(
        &newer,
        f.directory.path(),
        Limits::default(),
        ExchangeLimits::default(),
    )
    .unwrap();
    assert_ne!(
        f.manifest.id(Limits::default()).unwrap(),
        newer_manifest.id(Limits::default()).unwrap()
    );
    assert_eq!(f.repo.value(f.tip, key(7)).unwrap(), Some(value(7)));
    assert_eq!(f.repo.value(next, key(7)).unwrap(), Some(vec![42]));
    let Fixture {
        repo,
        path,
        bundle,
        manifest,
        tip: _,
        advertisement: _,
        directory,
    } = f;
    drop(repo);
    fs::remove_dir_all(path).unwrap();
    // Both exported snapshots survive complete loss of the original native store.
    let root = cache(directory.path(), "cache");
    let mut receiver = Receiver::open(&root, manifest.clone(), Limits::default()).unwrap();
    receive_all(&mut receiver, &bundle);
    assert_eq!(fs::read(receiver.reconstruct().unwrap()).unwrap(), original);
    drop(receiver);
    let mut newer_receiver =
        Receiver::open(&root, newer_manifest.clone(), Limits::default()).unwrap();
    let missing = newer_receiver.missing().unwrap();
    assert!(missing.len() < newer_manifest.chunks.len());
    receive_all(&mut newer_receiver, &newer);
    drop(newer_receiver);
    let changed = directory.path().join("changed.bundle");
    let mut bytes = original;
    let index = manifest
        .chunks
        .iter()
        .position(|c| c.kind == ChunkKind::Object)
        .unwrap();
    let chunk = &manifest.chunks[index];
    bytes[(chunk.offset + chunk.length - 1) as usize] ^= 1;
    fs::write(&changed, bytes).unwrap();
    let mut sender = Sender::open(&changed, manifest, Limits::default()).unwrap();
    let snapshot = files(&root);
    assert!(sender.read_chunk(index).is_err());
    assert_eq!(files(&root), snapshot);
}

#[test]
fn final_import_has_exact_catalog_and_checksum_guards_and_never_executes_remote_heads() {
    let f = fixture();
    let root = cache(f.directory.path(), "cache");
    let mut receiver = Receiver::open(&root, f.manifest.clone(), Limits::default()).unwrap();
    receive_all(&mut receiver, &f.bundle);
    let target_path = f.directory.path().join("target");
    let mut target = create(&target_path, PROJECT, 100);
    let local = commit(
        &target,
        "main",
        None,
        101,
        vec![Change {
            element: key(777),
            expected: None,
            value: Some(b"local".to_vec()),
        }],
    );
    let old = input(&target, &f.manifest, 102);
    let before = evidence(&target, &target_path);
    let absent = ImportRequest {
        expected_bundle: None,
        ..old
    };
    assert!(
        receiver
            .publish(
                &mut target,
                f.directory.path(),
                &absent,
                ExchangeLimits::default()
            )
            .is_err()
    );
    assert_eq!(evidence(&target, &target_path), before);
    advertise(&mut target, 103);
    let stable = evidence(&target, &target_path);
    assert!(
        receiver
            .publish(
                &mut target,
                f.directory.path(),
                &old,
                ExchangeLimits::default()
            )
            .is_err()
    );
    assert_eq!(evidence(&target, &target_path), stable);
    assert_eq!(target.head("main").unwrap(), Some(local));
    let request = input(&target, &f.manifest, 104);
    let joined = receiver
        .publish(
            &mut target,
            f.directory.path(),
            &request,
            ExchangeLimits::default(),
        )
        .unwrap();
    assert!(joined.import.intake.objects_inserted > 0);
    assert_eq!(target.head("main").unwrap(), Some(local));
    assert_eq!(
        target.head(&tracking_ref(f.advertisement.id())).unwrap(),
        Some(f.tip)
    );
    assert!(target.head("unadvertised").is_err());
    for n in 0..24 {
        assert_eq!(target.value(f.tip, key(n)).unwrap(), Some(value(n as u8)));
    }
    advertise(&mut target, 105);
    let later = evidence(&target, &target_path);
    receiver
        .publish(
            &mut target,
            f.directory.path(),
            &request,
            ExchangeLimits::default(),
        )
        .unwrap();
    assert_eq!(evidence(&target, &target_path), later);
    assert_eq!(target.head("main").unwrap(), Some(local));
}

struct Worker(Child);
impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
#[test]
#[ignore = "invoked by exclusive_cache_lock_survives_process_exit_and_prevents_quota_races"]
fn receiver_lock_worker() {
    let root = PathBuf::from(
        std::env::var_os("BIMV_TRANSFER_WORKER_CACHE").expect("parent invokes worker"),
    );
    let manifest_file = PathBuf::from(std::env::var_os("BIMV_TRANSFER_WORKER_MANIFEST").unwrap());
    let ready = PathBuf::from(std::env::var_os("BIMV_TRANSFER_WORKER_READY").unwrap());
    let manifest = Manifest::decode(&fs::read(manifest_file).unwrap(), Limits::default()).unwrap();
    let _receiver = Receiver::open(&root, manifest, Limits::default()).unwrap();
    fs::write(ready, b"locked").unwrap();
    loop {
        thread::sleep(Duration::from_secs(1));
    }
}
#[test]
fn exclusive_cache_lock_survives_process_exit_and_prevents_quota_races() {
    let f = fixture();
    let root = cache(f.directory.path(), "cache");
    let path = f.directory.path().join("manifest.bin");
    fs::write(&path, f.manifest.encode(Limits::default()).unwrap()).unwrap();
    let ready = f.directory.path().join("ready");
    let mut worker = Worker(
        Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "receiver_lock_worker",
                "--ignored",
                "--nocapture",
            ])
            .env("BIMV_TRANSFER_WORKER_CACHE", &root)
            .env("BIMV_TRANSFER_WORKER_MANIFEST", &path)
            .env("BIMV_TRANSFER_WORKER_READY", &ready)
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(15);
    while !ready.exists() {
        assert!(
            worker.0.try_wait().unwrap().is_none(),
            "worker exited before lock marker"
        );
        assert!(Instant::now() < deadline, "worker lock timed out");
        thread::sleep(Duration::from_millis(10));
    }
    let held = files(&root);
    assert!(Receiver::open(&root, f.manifest.clone(), Limits::default()).is_err());
    assert!(
        Receiver::open_existing(
            &root,
            f.manifest.id(Limits::default()).unwrap(),
            Limits::default()
        )
        .is_err()
    );
    assert_eq!(files(&root), held);
    worker.0.kill().unwrap();
    worker.0.wait().unwrap();
    drop(worker);
    let mut receiver = Receiver::open_existing(
        &root,
        f.manifest.id(Limits::default()).unwrap(),
        Limits::default(),
    )
    .unwrap();
    assert_eq!(receiver.missing().unwrap().len(), f.manifest.chunks.len());
    receive_all(&mut receiver, &f.bundle);
    assert!(receiver.missing().unwrap().is_empty());
}

#[test]
fn receiver_cache_quota_counts_shared_content_and_rejects_next_chunk_atomically() {
    let f = fixture();
    let root = cache(f.directory.path(), "cache");
    let first = f.manifest.chunks[0].length;
    let limits = Limits {
        max_cache_bytes: first,
        max_cache_entries: 1,
        ..Limits::default()
    };
    let mut receiver = Receiver::open(&root, f.manifest.clone(), limits).unwrap();
    let mut sender = Sender::open(&f.bundle, f.manifest.clone(), Limits::default()).unwrap();
    let bytes = sender.read_chunk(0).unwrap();
    assert!(receiver.receive_chunk(0, &bytes).unwrap());
    assert!(!receiver.receive_chunk(0, &bytes).unwrap());
    let before = files(&root);
    assert!(
        receiver
            .receive_chunk(1, &sender.read_chunk(1).unwrap())
            .is_err()
    );
    assert_eq!(files(&root), before);
    drop(receiver);
    let receiver = Receiver::open_existing(&root, f.manifest.id(limits).unwrap(), limits).unwrap();
    let missing = receiver.missing().unwrap();
    assert!(!missing.contains(&0));
    assert!(missing.contains(&1));
    assert_eq!(files(&root), before);
}

#[test]
fn whole_record_chunk_limit_and_preflight_reject_before_checkpoint_or_native_publication() {
    let f = fixture();
    let root = cache(f.directory.path(), "cache");
    let max = f.manifest.chunks.iter().map(|c| c.length).max().unwrap() as usize;
    let exact = Limits {
        max_chunk_bytes: max,
        ..Limits::default()
    };
    let encoded = f.manifest.encode(exact).unwrap();
    assert_eq!(Manifest::decode(&encoded, exact).unwrap(), f.manifest);
    let low = Limits {
        max_chunk_bytes: max - 1,
        ..exact
    };
    let before = files(&root);
    assert!(Receiver::open(&root, f.manifest.clone(), low).is_err());
    assert_eq!(files(&root), before);
    let closed = Limits {
        max_bundle_bytes: f.manifest.total_bytes - 1,
        ..Limits::default()
    };
    assert!(
        build_manifest(
            &f.bundle,
            f.directory.path(),
            closed,
            ExchangeLimits::default()
        )
        .is_err()
    );
    assert_eq!(files(&root), before);
    let source = evidence(&f.repo, &f.path);
    assert!(Sender::open(&f.bundle, f.manifest.clone(), low).is_err());
    assert_eq!(evidence(&f.repo, &f.path), source);
}

#[test]
fn all_parent_dag_closure_survives_transfer_without_local_branch_adoption() {
    let f = fixture();
    let Fixture {
        repo: mut source,
        path: _,
        bundle: _,
        manifest: _,
        tip,
        advertisement: _,
        directory,
    } = f;
    source.create_branch("side", Some(tip)).unwrap();
    source
        .upgrade_merge_dag(MaintenanceLimits::default())
        .unwrap();
    let theirs = commit(
        &source,
        "side",
        Some(tip),
        20,
        vec![Change {
            element: key(501),
            expected: None,
            value: Some(b"second-parent-only".to_vec()),
        }],
    );
    let ours = commit(
        &source,
        "main",
        Some(tip),
        21,
        vec![Change {
            element: key(502),
            expected: None,
            value: Some(b"ours".to_vec()),
        }],
    );
    let req = MergeCommitRequest {
        branch: "main".into(),
        transaction: tx(22),
        expected_head: ours,
        additional_parents: vec![theirs],
        changes: vec![],
        message: "Retain both actual parents".into(),
    };
    let proof = source
        .prepare_merge_parents(ours, &[theirs], MergeParentLimits::default())
        .unwrap();
    let merged = source.commit_merge(&req, &proof).unwrap().revision;
    drop(proof);
    let ad = advertise(&mut source, 23);
    let bundle = directory.path().join("dag.bundle");
    export(
        &mut source,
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
    assert_eq!((manifest.exchange_profile, manifest.backup_profile), (2, 5));
    let root = cache(directory.path(), "cache");
    let mut receiver = Receiver::open(&root, manifest.clone(), Limits::default()).unwrap();
    receive_all(&mut receiver, &bundle);
    let path = directory.path().join("target");
    let mut target = create(&path, PROJECT, 100);
    target
        .upgrade_merge_dag(MaintenanceLimits::default())
        .unwrap();
    let request = input(&target, &manifest, 101);
    receiver
        .publish(
            &mut target,
            directory.path(),
            &request,
            ExchangeLimits::default(),
        )
        .unwrap();
    assert_eq!(
        target.bounded_revision_envelope(merged).unwrap().parents(),
        &[ours, theirs]
    );
    assert_eq!(
        target.value(theirs, key(501)).unwrap(),
        Some(b"second-parent-only".to_vec())
    );
    assert_eq!(target.value(merged, key(501)).unwrap(), None);
    assert_eq!(target.head("main").unwrap(), None);
    assert!(target.head("side").is_err());
    assert_eq!(target.head(&tracking_ref(ad.id())).unwrap(), Some(merged));
    target.verify(MaintenanceLimits::default()).unwrap();
    drop(target);
    drop(source);
}

mod event_fixture {
    // SPDX-License-Identifier: AGPL-3.0-or-later
    //! Real retained-event fixture adapted from BIMopen Versions's exchange regression suite.
    use bimv_core::{
        Change, CommitRequest, ElementId, MaintenanceLimits, ProjectId, Repository, TransactionId,
    };
    use std::path::PathBuf;

    fn transaction(n: u8) -> TransactionId {
        TransactionId::from_bytes([n; 16])
    }

    pub(super) struct Published {
        // Close native storage before removing its temporary parent on Windows.
        pub(super) repository: Repository,
        pub(super) path: PathBuf,
        pub(super) event: bimv_core::ref_event::RefUpdateEvent,
        pub(super) original: bimv_core::ContentId,
        pub(super) boundary: bimv_core::ContentId,
        pub(super) completion: bimv_core::ContentId,
        pub(super) directory: tempfile::TempDir,
    }

    pub(super) fn published() -> Published {
        use bimv_core::rebase_data::{
            self, OriginalDeltaEntry, RebaseDecision, RebaseMode, RebasePlan, RebaseStepContext,
        };
        use bimv_core::ref_event::{RefGuard, RefOnto, RefState, RefUpdateEvent, RefUpdateRequest};
        use bimv_core::{ContentId, RebaseOperationId};
        let directory = super::private_tempdir();
        let path = directory.path().join("source");
        let repository = Repository::create(&path, ProjectId::from_bytes([180; 16])).unwrap();
        let element = ElementId::from_bytes([7; 16]);
        let boundary = repository
            .commit(&CommitRequest {
                branch: "main".into(),
                transaction: transaction(1),
                expected_head: None,
                changes: vec![Change {
                    element,
                    expected: None,
                    value: Some(b"boundary".to_vec()),
                }],
                message: "Retained boundary".into(),
            })
            .unwrap()
            .revision;
        let original = repository
            .commit(&CommitRequest {
                branch: "main".into(),
                transaction: transaction(2),
                expected_head: Some(boundary),
                changes: vec![Change {
                    element,
                    expected: Some(Repository::blob_id(b"boundary")),
                    value: Some(b"original".to_vec()),
                }],
                message: "Selected original change".into(),
            })
            .unwrap()
            .revision;
        repository.create_branch("onto", Some(boundary)).unwrap();
        repository
            .upgrade_merge_dag(MaintenanceLimits::default())
            .unwrap();
        repository
            .upgrade_ref_events(MaintenanceLimits::default())
            .unwrap();
        let project = repository.project();
        let operation = RebaseOperationId::from_bytes([190; 16]);
        let sources = vec![original];
        let selected_range_commitment =
            rebase_data::range_commitment(project, operation, boundary, &sources).unwrap();
        let plan = RebasePlan {
            project,
            operation,
            adapter_profile: 1,
            native_codec: 2,
            projection: 1,
            replay_mode: RebaseMode::LinearSource,
            source: "main".into(),
            original_tip: original,
            boundary,
            onto: RefOnto::ObservedHead {
                branch: "onto".into(),
                revision: boundary,
            },
            candidate: "candidate".into(),
            archive: "archive".into(),
            workspace: "workspace".into(),
            sources,
            selected_range_commitment,
        };
        let genesis = {
            let prepared = repository
                .prepare_rebase_start(&plan, MaintenanceLimits::default())
                .unwrap();
            repository
                .start_rebase(&prepared, transaction(10))
                .unwrap()
                .revision
        };
        let old_delta_commitment = rebase_data::original_delta_commitment(
            project,
            boundary,
            original,
            &[OriginalDeltaEntry {
                element,
                old: Some(Repository::blob_id(b"boundary")),
                new: Some(Repository::blob_id(b"original")),
            }],
            1,
        )
        .unwrap();
        let decision = RebaseDecision {
            context: RebaseStepContext {
                project,
                operation,
                plan: plan.id().unwrap(),
                selected_range_commitment,
                index: 0,
                original,
                original_parent: boundary,
                mapped_parent: boundary,
                workspace_predecessor: genesis,
                old_delta_commitment,
                adapter_context_commitment: ContentId::hash(b"explicit opaque declared skip"),
            },
            decision_profile: 1,
            payload: b"Declared generic choice; no native semantic proof".to_vec(),
        };
        let chosen = {
            let prepared = repository
                .prepare_rebase_workspace(genesis, genesis, MaintenanceLimits::default())
                .unwrap();
            repository
                .record_rebase_decision(&prepared, &decision, transaction(11))
                .unwrap()
                .revision
        };
        let ready = {
            let prepared = repository
                .prepare_rebase_workspace(genesis, chosen, MaintenanceLimits::default())
                .unwrap();
            repository
                .skip_rebase_step(&prepared, transaction(12))
                .unwrap()
                .revision
        };
        let mut guards = vec![
            RefGuard {
                branch: "archive".into(),
                state: RefState::Present(original),
            },
            RefGuard {
                branch: "candidate".into(),
                state: RefState::Present(boundary),
            },
            RefGuard {
                branch: "onto".into(),
                state: RefState::Present(boundary),
            },
            RefGuard {
                branch: "workspace".into(),
                state: RefState::Present(ready),
            },
        ];
        guards.sort_by(|a, b| a.branch.cmp(&b.branch));
        let event = RefUpdateEvent::new(RefUpdateRequest {
            project,
            transaction: transaction(90),
            operation,
            source: "main".into(),
            expected_source: RefState::Present(original),
            replacement_source: RefState::Present(boundary),
            plan_checkpoint: genesis,
            mapping_checkpoint: ready,
            ownership_checkpoint: genesis,
            selected_range_commitment,
            archive: "archive".into(),
            archive_head: original,
            onto: plan.onto.clone(),
            candidate: "candidate".into(),
            workspace: "workspace".into(),
            completion_transaction: transaction(91),
            completion_message: "Complete explicit declared publication".into(),
            read_guards: guards,
        })
        .unwrap();
        let receipt = {
            let prepared = repository
                .prepare_rebase_workspace(genesis, ready, MaintenanceLimits::default())
                .unwrap();
            repository
                .publish_rebase(&prepared, &event.request)
                .unwrap()
        };
        assert!(!receipt.replayed);
        assert!(!receipt.completion.replayed);
        assert_eq!(receipt.event_id, event.id().unwrap());
        assert_eq!(repository.head("main").unwrap(), Some(boundary));
        assert_eq!(repository.head("archive").unwrap(), Some(original));
        assert_eq!(
            repository.head("workspace").unwrap(),
            Some(receipt.completion.revision)
        );
        Published {
            repository,
            path,
            event,
            original,
            boundary,
            completion: receipt.completion.revision,
            directory,
        }
    }
}

#[test]
fn explicit_model_transfer_from_a_published_rebase_preserves_event_scope() {
    use bimv_core::{DeltaBase, DeltaExportRequest, ModelTransferScope};
    use bimv_exchange::transfer::build_delta_manifest;

    let mut fixture = event_fixture::published();
    let source = &fixture.repository;
    let limits = MaintenanceLimits::default();
    let scope = ModelTransferScope::ModelOnly;
    let mut target = Repository::create(
        fixture.directory.path().join("model-target"),
        source.project(),
    )
    .unwrap();
    let local = commit(
        &target,
        "main",
        None,
        500,
        vec![Change {
            element: key(500),
            expected: None,
            value: Some(b"local work".to_vec()),
        }],
    );
    target.upgrade_merge_dag(limits).unwrap();
    target.upgrade_ref_events(limits).unwrap();

    assert_eq!(source.verify(limits).unwrap().ref_events, 1);
    assert!(source.head("archive").unwrap().is_some());
    assert!(
        target
            .pull_local_draft(source, "onto", fixture.boundary, limits)
            .is_err()
    );
    let baseline = target
        .pull_local_draft_scoped(source, "onto", fixture.boundary, limits, scope)
        .unwrap();
    assert_eq!(baseline.verification.ref_events, 0);
    let head = commit(
        source,
        "main",
        Some(fixture.boundary),
        501,
        vec![Change {
            element: key(501),
            expected: None,
            value: Some(b"edit after published rebase".to_vec()),
        }],
    );
    let offer = target
        .offer_delta_bases(&baseline.received_ref, 1, Default::default())
        .unwrap();
    let mut bytes = Vec::new();
    assert!(
        source
            .export_local_delta_for_offer("main", &offer.value, head, &mut bytes, limits)
            .is_err()
    );
    assert!(bytes.is_empty());
    let (delta, search) = source
        .export_local_delta_scoped(
            DeltaExportRequest {
                branch: "main",
                base: DeltaBase::Offered(&offer.value),
                expected_head: head,
                scope,
            },
            &mut bytes,
            limits,
        )
        .unwrap();
    assert_eq!(delta.selection.base, fixture.boundary);
    assert_eq!(search.unwrap().revisions, 2);
    let path = fixture.directory.path().join("model-delta");
    fs::write(&path, bytes).unwrap();
    let exchange = ExchangeLimits::default();
    let (manifest, inspected) = build_delta_manifest(&path, Limits::default(), exchange).unwrap();
    assert_eq!(inspected.checksum, delta.checksum);
    let mut receiver = Receiver::open(
        &cache(fixture.directory.path(), "model-cache"),
        manifest,
        Limits::default(),
    )
    .unwrap();
    receive_all(&mut receiver, &path);
    fs::remove_file(path).unwrap();
    struct CancelAfter(std::cell::Cell<usize>);
    impl bimv_core::adapter::Cancellation for CancelAfter {
        fn is_cancelled(&self) -> bool {
            let checkpoints = self.0.get().saturating_sub(1);
            self.0.set(checkpoints);
            checkpoints == 0
        }
    }
    let root = fixture.directory.path().join("model-cache");
    let before_cancel = files(&root);
    let cancel = CancelAfter(std::cell::Cell::new(receiver.manifest().chunks.len() + 5));
    assert!(matches!(
        receiver.prepare_delta_cancellable(target.project(), delta.checksum, exchange, &cancel),
        Err(bimv_core::Error::Io(error)) if error.kind() == std::io::ErrorKind::Interrupted
    ));
    assert_eq!(files(&root), before_cancel);
    assert!(target.bounded_revision_envelope(head).is_err());
    let prepared = receiver
        .prepare_delta(target.project(), delta.checksum, exchange)
        .unwrap();
    assert_eq!(prepared.head(), head);
    assert!(target.bounded_revision_envelope(head).is_err());
    let transfer = receiver.id();
    drop(receiver);
    let reopened = Receiver::resume_existing(
        &fixture.directory.path().join("model-cache"),
        transfer,
        Limits::default(),
    )
    .unwrap();
    drop(reopened);
    let received = prepared.publish(&target).unwrap();
    assert_eq!(target.head(&received.received_ref).unwrap(), Some(head));
    assert_eq!(target.head("main").unwrap(), Some(local));
    assert_eq!(
        target.value(head, key(501)).unwrap(),
        Some(b"edit after published rebase".to_vec())
    );
    assert!(target.bounded_revision_envelope(fixture.original).is_err());
    assert!(
        target
            .bounded_revision_envelope(fixture.completion)
            .is_err()
    );
    assert_eq!(target.verify(limits).unwrap().ref_events, 0);
    assert_eq!(source.verify(limits).unwrap().ref_events, 1);
    assert_eq!(source.head("archive").unwrap(), Some(fixture.original));

    initialize(&mut fixture.repository, tx(502), exchange).unwrap();
    initialize(&mut target, tx(503), exchange).unwrap();
    advertise(&mut fixture.repository, 504);
    let bundle = fixture.directory.path().join("full-history");
    let full = export(
        &mut fixture.repository,
        &bundle,
        fixture.directory.path(),
        exchange,
    )
    .unwrap();
    let request = ImportRequest {
        transaction: tx(505),
        expected_catalog_head: catalog_status(&target, exchange).unwrap().head,
        expected_bundle: Some(full.checksum),
    };
    bimv_exchange::import(
        &mut target,
        &bundle,
        fixture.directory.path(),
        &request,
        exchange,
    )
    .unwrap();
    assert_eq!(target.verify(limits).unwrap().ref_events, 1);
    assert!(target.bounded_revision_envelope(fixture.original).is_ok());
    assert!(target.bounded_revision_envelope(fixture.completion).is_ok());
    assert_eq!(target.head("main").unwrap(), Some(local));
    assert_eq!(target.head(&received.received_ref).unwrap(), Some(head));
}

#[test]
fn event_capsule_is_exact_selective_and_atomic_on_a_partly_shared_replica() {
    use bimv_core::{DeltaBaseOffer, Error, ModelTransferScope};

    let fixture = event_fixture::published();
    let source = &fixture.repository;
    let staging = fixture.directory.path();
    let limits = MaintenanceLimits::default();
    source.create_branch("unrelated", None).unwrap();
    let unrelated = commit(
        source,
        "unrelated",
        None,
        511,
        vec![Change {
            element: key(511),
            expected: None,
            value: Some(vec![19; 256 << 10]),
        }],
    );
    let path = staging.join("event.gbback");
    let transaction = fixture.event.request.transaction;
    let capsule = source
        .export_ref_event_capsule(&path, staging, transaction, limits)
        .unwrap();
    let exchange = ExchangeLimits::default();
    let (event_manifest, artifact) =
        bimv_exchange::transfer::build_event_manifest(&path, Limits::default(), exchange).unwrap();
    assert_eq!(artifact.kind, bimv_core::RefEventArtifactKind::Complete);
    assert_eq!(artifact.checksum, capsule.snapshot);
    assert_eq!(artifact.event, capsule.event);
    assert_eq!(event_manifest.backup_snapshot, capsule.event);
    assert!(
        bimv_exchange::transfer::build_event_manifest(
            &path,
            Limits {
                max_chunks: 2,
                ..Limits::default()
            },
            exchange,
        )
        .is_err()
    );

    let fresh = Repository::create(staging.join("event-cache-target"), source.project()).unwrap();
    fresh.upgrade_merge_dag(limits).unwrap();
    fresh.upgrade_ref_events(limits).unwrap();
    let event_cache = cache(staging, "complete-event-cache");
    let mut receiver = Receiver::open(
        &event_cache,
        event_manifest.clone(),
        Limits {
            max_scratch_bytes: 0,
            ..Limits::default()
        },
    )
    .unwrap();
    receive_all(&mut receiver, &path);
    assert!(matches!(
        receiver.publish_event(&fresh, staging, capsule.snapshot, capsule.event, exchange),
        Err(Error::Limit(label)) if label.contains("scratch")
    ));
    assert_eq!(fresh.verify(limits).unwrap().ref_events, 0);
    drop(receiver);
    let mut receiver = Receiver::open(&event_cache, event_manifest, Limits::default()).unwrap();
    let retained = receiver
        .publish_event(&fresh, staging, capsule.snapshot, capsule.event, exchange)
        .unwrap();
    assert!(!retained.replayed);
    assert_eq!(fresh.verify(limits).unwrap().ref_events, 1);
    assert_eq!(fresh.head("main").unwrap(), None);

    let mut full_bytes = Vec::new();
    let full = source.write_backup(&mut full_bytes, limits).unwrap();
    assert!(capsule.bytes + (256 << 10) < full.bytes);
    let delta = staging.join("event.delta");
    let thin = source
        .export_ref_event_delta(&delta, staging, transaction, fixture.boundary, limits)
        .unwrap();
    let (_, thin_artifact) =
        bimv_exchange::transfer::build_event_manifest(&delta, Limits::default(), exchange).unwrap();
    assert_eq!(thin_artifact.kind, bimv_core::RefEventArtifactKind::Thin);
    assert_eq!(thin_artifact.checksum, thin.snapshot);
    assert_eq!(thin.complete_snapshot, capsule.snapshot);
    assert_eq!(thin.event, capsule.event);
    assert!(thin.objects < capsule.objects && thin.receipts < capsule.receipts);
    let wrong_base = staging.join("unrelated-base.delta");
    assert!(
        source
            .export_ref_event_delta(&wrong_base, staging, transaction, unrelated, limits)
            .is_err()
    );
    assert!(!wrong_base.exists());
    let offered = staging.join("offered.delta");
    let mut offer = DeltaBaseOffer {
        version: 1,
        project: source.project(),
        dag: true,
        candidates: vec![unrelated, Repository::blob_id(b"boundary")],
    };
    assert!(matches!(
        source.export_ref_event_delta_for_offer(&offered, staging, transaction, &offer, limits),
        Err(Error::Invalid(message)) if message.contains("no offered delta base")
    ));
    assert!(!offered.exists());
    offer
        .candidates
        .extend([fixture.boundary, fixture.original]);
    let chosen = source
        .export_ref_event_delta_for_offer(&offered, staging, transaction, &offer, limits)
        .unwrap();
    assert_eq!(chosen.base, fixture.boundary);
    assert_eq!(chosen.snapshot, thin.snapshot);
    assert_eq!(fs::read(&offered).unwrap(), fs::read(&delta).unwrap());
    let repeated = staging.join("event-again.gbback");
    let same = source
        .export_ref_event_capsule(&repeated, staging, transaction, limits)
        .unwrap();
    assert_eq!(same.snapshot, capsule.snapshot);
    assert_eq!(fs::read(&repeated).unwrap(), fs::read(&path).unwrap());
    assert!(
        source
            .export_ref_event_capsule(&path, staging, transaction, limits)
            .is_err()
    );

    let target_path = staging.join("selected-target");
    let target = Repository::create(&target_path, source.project()).unwrap();
    let local = commit(
        &target,
        "main",
        None,
        512,
        vec![Change {
            element: key(512),
            expected: None,
            value: Some(b"Independent local change".to_vec()),
        }],
    );
    target.upgrade_merge_dag(limits).unwrap();
    target.upgrade_ref_events(limits).unwrap();
    target
        .pull_local_draft_scoped(
            source,
            "onto",
            fixture.boundary,
            limits,
            ModelTransferScope::ModelOnly,
        )
        .unwrap();
    let witness = target_path.join(".bimv-storage/witness.json");
    let before = fs::read(&witness).unwrap();
    let bad = ContentId::hash(b"wrong expected identity");
    assert!(
        target
            .import_ref_event_capsule(&path, staging, bad, capsule.event, limits)
            .is_err()
    );
    assert!(
        target
            .import_ref_event_capsule(&path, staging, capsule.snapshot, bad, limits)
            .is_err()
    );
    assert_eq!(fs::read(&witness).unwrap(), before);
    // Remove every branch from a valid full v6 archive and rehash it.
    // The unrelated object is still valid but is outside this event's closure.
    assert_eq!(&full_bytes[..9], b"BVBACK\x06\0\x01");
    let number = |offset: usize| -> usize {
        u64::from_be_bytes(full_bytes[offset..offset + 8].try_into().unwrap()) as usize
    };
    let mut offset = 57;
    for _ in 0..number(25) {
        offset += 40 + number(offset + 32);
    }
    let refs_start = offset;
    for _ in 0..number(33) {
        offset += 8 + number(offset);
        offset += if full_bytes[offset] == 0 { 1 } else { 33 };
    }
    full_bytes.drain(refs_start..offset);
    full_bytes[33..41].fill(0);
    full_bytes.truncate(full_bytes.len() - 32);
    let unrelated_snapshot = ContentId::hash(&full_bytes);
    full_bytes.extend_from_slice(unrelated_snapshot.as_bytes());
    let expanded = staging.join("expanded.gbback");
    fs::write(&expanded, full_bytes).unwrap();
    assert!(matches!(
        target.import_ref_event_capsule(&expanded, staging, unrelated_snapshot, capsule.event, limits),
        Err(Error::Integrity(message)) if message.contains("unrelated immutable rows")
    ));
    assert_eq!(fs::read(&witness).unwrap(), before);
    assert!(matches!(
        target.import_ref_event_delta(&delta, staging, bad, thin.event, limits),
        Err(Error::Integrity(message)) if message.contains("thin reference event checksum mismatch")
    ));
    let wrong_commitment = staging.join("wrong-complete.delta");
    let mut bytes = fs::read(&delta).unwrap();
    bytes[56] ^= 1;
    bytes.truncate(bytes.len() - 32);
    let wrong_hash = ContentId::hash(&bytes);
    bytes.extend_from_slice(wrong_hash.as_bytes());
    fs::write(&wrong_commitment, bytes).unwrap();
    assert!(matches!(
        target.import_ref_event_delta(&wrong_commitment, staging, wrong_hash, thin.event, limits),
        Err(Error::Integrity(message)) if message.contains("reconstructed capsule checksum mismatch")
    ));
    assert_eq!(fs::read(&witness).unwrap(), before);
    let (_, imported) = target
        .import_ref_event_delta(&delta, staging, thin.snapshot, thin.event, limits)
        .unwrap();
    assert_eq!(imported.capsule.snapshot, capsule.snapshot);
    assert!(!imported.replayed);
    assert!(imported.objects_inserted > 0 && imported.objects_inserted < capsule.objects);
    assert_eq!(target.verify(limits).unwrap().ref_events, 1);
    assert!(target.bounded_revision_envelope(unrelated).is_err());
    assert!(target.bounded_revision_envelope(fixture.completion).is_ok());
    assert_eq!(target.head("main").unwrap(), Some(local));
    assert!(target.head("archive").is_err());
    let after = fs::read(&witness).unwrap();
    let retry = target
        .import_ref_event_capsule(&path, staging, capsule.snapshot, capsule.event, limits)
        .unwrap();
    assert!(retry.replayed);
    assert_eq!((retry.objects_inserted, retry.receipts_inserted), (0, 0));
    assert_eq!(fs::read(&witness).unwrap(), after);

    let multiple = staging.join("event-multiple.delta");
    let bases = [fixture.original, fixture.completion];
    let multi = source
        .export_ref_event_delta_for_bases(&multiple, staging, transaction, &bases, limits)
        .unwrap();
    assert_eq!(multi.complete_snapshot, capsule.snapshot);
    assert!(multi.objects < thin.objects);
    let ancestor_only = staging.join("event-selected-frontier-one.delta");
    let one = source
        .export_ref_event_delta_for_all_offered_bases(
            &ancestor_only,
            staging,
            transaction,
            &offer,
            limits,
        )
        .unwrap();
    assert_eq!(one.base, fixture.original);
    assert!(one.bases.is_empty());
    offer.candidates.push(fixture.completion);
    let automatic = staging.join("event-selected-frontier.delta");
    let all = source
        .export_ref_event_delta_for_all_offered_bases(
            &automatic,
            staging,
            transaction,
            &offer,
            limits,
        )
        .unwrap();
    assert_eq!(all.bases, multi.bases);
    assert_eq!(all.snapshot, multi.snapshot);
    assert_eq!(fs::read(&automatic).unwrap(), fs::read(&multiple).unwrap());
    let duplicated = staging.join("duplicate-base.delta");
    assert!(
        source
            .export_ref_event_delta_for_bases(
                &duplicated,
                staging,
                transaction,
                &[fixture.original, fixture.original],
                limits
            )
            .is_err()
    );
    assert!(!duplicated.exists());
    let mut malformed = fs::read(&multiple).unwrap();
    assert_eq!(&malformed[..8], b"GBEVTD02");
    malformed.copy_within(26..58, 58);
    malformed.truncate(malformed.len() - 32);
    let checksum = ContentId::hash(&malformed);
    malformed.extend_from_slice(checksum.as_bytes());
    fs::write(&duplicated, malformed).unwrap();
    assert!(matches!(
        target.import_ref_event_delta(&duplicated, staging, checksum, multi.event, limits),
        Err(Error::Integrity(message)) if message.contains("bases are not strictly ordered")
    ));
    let (_, multi_retry) = target
        .import_ref_event_delta(&multiple, staging, multi.snapshot, multi.event, limits)
        .unwrap();
    assert!(multi_retry.replayed);
    assert_eq!(fs::read(&witness).unwrap(), after);

    let other = Repository::create(staging.join("collision"), source.project()).unwrap();
    let collided = other
        .commit(&CommitRequest {
            branch: "main".into(),
            transaction,
            expected_head: None,
            changes: vec![Change {
                element: key(513),
                expected: None,
                value: Some(vec![1]),
            }],
            message: "Use the incoming event transaction for a local model".into(),
        })
        .unwrap()
        .revision;
    other.upgrade_merge_dag(limits).unwrap();
    other.upgrade_ref_events(limits).unwrap();
    assert!(matches!(
        other.import_ref_event_capsule(&path, staging, capsule.snapshot, capsule.event, limits),
        Err(Error::TransactionReused)
    ));
    assert_eq!(other.head("main").unwrap(), Some(collided));
    assert!(other.bounded_revision_envelope(fixture.completion).is_err());
}

fn audit_counts(report: bimv_core::RebaseAuditReport) -> [u64; 6] {
    [
        report.immutable_fetches,
        report.immutable_bytes,
        report.workspace_revisions,
        report.row_work,
        report.delta_work,
        report.model_edges,
    ]
}
fn audit_limit(limits: &mut bimv_core::RebaseAuditLimits, axis: usize, cap: u64) {
    match axis {
        0 => limits.max_immutable_fetches = cap,
        1 => limits.max_immutable_bytes = cap,
        2 => limits.max_workspace_revisions = cap,
        3 => limits.max_row_work = cap,
        4 => limits.max_delta_work = cap,
        5 => limits.max_model_edges = cap,
        _ => unreachable!(),
    }
}
#[test]
fn nonempty_event_transfer_preserves_immutable_history_and_cumulative_publication_audit_caps() {
    let mut f = event_fixture::published();
    let project = f.repository.project();
    let catalog = initialize(&mut f.repository, tx(1000), ExchangeLimits::default()).unwrap();
    let publication = publish(
        &mut f.repository,
        &PublishRequest {
            branch: "main".into(),
            origin: NodeId::from_bytes([216; 16]),
            expected_head: Some(f.boundary),
            expected_catalog_head: catalog.head,
            transaction: tx(1001),
        },
        ExchangeLimits::default(),
    )
    .unwrap();
    let bundle = f.directory.path().join("events.bundle");
    export(
        &mut f.repository,
        &bundle,
        f.directory.path(),
        ExchangeLimits::default(),
    )
    .unwrap();
    let manifest = build_manifest(
        &bundle,
        f.directory.path(),
        Limits::default(),
        ExchangeLimits::default(),
    )
    .unwrap();
    assert_eq!((manifest.exchange_profile, manifest.backup_profile), (3, 6));
    let root = cache(f.directory.path(), "cache");
    let mut receiver = Receiver::open(&root, manifest.clone(), Limits::default()).unwrap();
    let event_index = manifest
        .chunks
        .iter()
        .position(|c| c.kind == ChunkKind::RefEvent)
        .unwrap();
    let mut sender = Sender::open(&bundle, manifest.clone(), Limits::default()).unwrap();
    let raw = sender.read_chunk(event_index).unwrap();
    assert_eq!(&raw[..16], f.event.request.transaction.as_bytes());
    assert_eq!(
        &raw[16..24],
        &(f.event.canonical_bytes().unwrap().len() as u64).to_be_bytes()
    );
    assert_eq!(&raw[24..], f.event.canonical_bytes().unwrap());
    drop(sender);
    receive_all(&mut receiver, &bundle);
    let source_before = evidence(&f.repository, &f.path);
    let preverified = receiver
        .verify(f.directory.path(), ExchangeLimits::default())
        .unwrap();
    assert_eq!(preverified.verification.ref_events, 1);
    let first = audit_counts(preverified.ref_event_audit);
    assert!(first.iter().all(|&v| v > 0));
    let path = f.directory.path().join("calibration");
    let mut target = create(&path, project, 1100);
    target
        .upgrade_merge_dag(MaintenanceLimits::default())
        .unwrap();
    target
        .upgrade_ref_events(MaintenanceLimits::default())
        .unwrap();
    let local = commit(
        &target,
        "main",
        None,
        1101,
        vec![Change {
            element: key(700),
            expected: None,
            value: Some(b"independent local result".to_vec()),
        }],
    );
    let request = input(&target, &manifest, 1102);
    let joined = receiver
        .publish(
            &mut target,
            f.directory.path(),
            &request,
            ExchangeLimits::default(),
        )
        .unwrap();
    assert_eq!(audit_counts(joined.verification.ref_event_audit), first);
    assert_eq!(joined.import.intake.ref_events_inserted, 1);
    assert_eq!(target.head("main").unwrap(), Some(local));
    assert_eq!(
        target
            .head(&tracking_ref(publication.advertisement.id()))
            .unwrap(),
        Some(f.boundary)
    );
    assert!(target.head("workspace").is_err());
    assert!(target.head("archive").is_err());
    assert_eq!(
        target.bounded_revision(f.original).unwrap(),
        f.repository.bounded_revision(f.original).unwrap()
    );
    assert_eq!(
        target.bounded_revision(f.completion).unwrap(),
        f.repository.bounded_revision(f.completion).unwrap()
    );
    assert_eq!(
        target
            .verify(MaintenanceLimits::default())
            .unwrap()
            .ref_events,
        1
    );
    // Build one coherent event-bearing target, then restore its exact retained
    // baseline for each independent boundary probe. Its event is shared content;
    // the incoming advertisement is still absent and needs fresh publication.
    let mut seed = event_fixture::published();
    assert_eq!(seed.repository.project(), project);
    assert_eq!(seed.event.id().unwrap(), f.event.id().unwrap());
    initialize(&mut seed.repository, tx(1200), ExchangeLimits::default()).unwrap();
    let seed_local = commit(
        &seed.repository,
        "main",
        Some(seed.boundary),
        1201,
        vec![Change {
            element: key(700),
            expected: None,
            value: Some(b"independent event-bearing target".to_vec()),
        }],
    );
    let owned_workspace = seed.repository.head("workspace").unwrap();
    let owned_archive = seed.repository.head("archive").unwrap();
    let seed_request = input(&seed.repository, &manifest, 1202);
    let seed_path = f.directory.path().join("target-seed.backup");
    let mut file = fs::File::create(&seed_path).unwrap();
    let backup = seed
        .repository
        .write_backup(&mut file, MaintenanceLimits::default())
        .unwrap();
    drop(file);
    drop(seed);
    let path = f.directory.path().join("nonzero-calibration");
    let (mut calibration, _) = Repository::restore_backup(
        &seed_path,
        &path,
        Some(backup.snapshot),
        MaintenanceLimits::default(),
    )
    .unwrap();
    let complete = receiver
        .publish(
            &mut calibration,
            f.directory.path(),
            &seed_request,
            ExchangeLimits::default(),
        )
        .unwrap();
    assert_eq!(complete.import.intake.ref_events_inserted, 0);
    assert_eq!(complete.import.intake.ref_events_deduplicated, 1);
    assert!(!complete.import.intake.catalog.as_ref().unwrap().replayed);
    assert_eq!(calibration.head("main").unwrap(), Some(seed_local));
    assert_eq!(calibration.head("workspace").unwrap(), owned_workspace);
    assert_eq!(calibration.head("archive").unwrap(), owned_archive);
    let passes = [
        audit_counts(complete.verification.ref_event_audit),
        audit_counts(complete.import.bundle.ref_event_audit),
        audit_counts(complete.import.intake.source.ref_event_audit),
        audit_counts(complete.import.intake.target_before.ref_event_audit),
    ];
    let mut total = [0u64; 6];
    for counts in passes {
        assert!(
            counts.iter().all(|&value| value > 0),
            "each complete audit pass must do real work: {counts:?}"
        );
        for axis in 0..6 {
            total[axis] = total[axis].checked_add(counts[axis]).unwrap();
        }
    }
    drop(calibration);
    // Identical logical baselines keep accepted work deterministic while each
    // attempt has a fresh physical database and independently guarded writer.
    for (axis, &maximum) in total.iter().enumerate() {
        for below in [false, true] {
            let path = f.directory.path().join(format!("bounded-{axis}-{below}"));
            let (mut bounded, _) = Repository::restore_backup(
                &seed_path,
                &path,
                Some(backup.snapshot),
                MaintenanceLimits::default(),
            )
            .unwrap();
            assert_eq!(bounded.head("main").unwrap(), Some(seed_local));
            let before = evidence(&bounded, &path);
            let mut limits = ExchangeLimits::default();
            audit_limit(
                &mut limits.maintenance.rebase_audit,
                axis,
                maximum - u64::from(below),
            );
            let result = receiver.publish(&mut bounded, f.directory.path(), &seed_request, limits);
            if below {
                assert!(
                    matches!(result, Err(bimv_core::Error::Limit(_))),
                    "axis {axis}: {result:?}"
                );
                let after = evidence(&bounded, &path);
                // A failed bounded transaction may cause redb to extend its
                // physical file. The portable backup captures the exact logical
                // project state; that and the integrity witness must stay fixed.
                assert_eq!(
                    after.0, before.0,
                    "axis {axis}: rejected publish changed project state"
                );
                assert_eq!(
                    after.2, before.2,
                    "axis {axis}: rejected publish changed integrity witness"
                );
            } else {
                let result = result.unwrap();
                assert_eq!(result.import.intake.ref_events_inserted, 0);
                assert_eq!(result.import.intake.ref_events_deduplicated, 1);
                assert!(!result.import.intake.catalog.as_ref().unwrap().replayed);
                assert_eq!(bounded.head("main").unwrap(), Some(seed_local));
                assert_eq!(bounded.head("workspace").unwrap(), owned_workspace);
                assert_eq!(bounded.head("archive").unwrap(), owned_archive);
            }
        }
    }
    assert_eq!(evidence(&f.repository, &f.path), source_before);
}

#[cfg(unix)]
#[test]
fn source_sender_refuses_symlinks_and_fifos_before_opening_them() {
    use std::os::unix::fs::symlink;
    let f = fixture();
    let symlink_path = f.directory.path().join("source-link");
    symlink(&f.bundle, &symlink_path).unwrap();
    assert!(Sender::open(&symlink_path, f.manifest.clone(), Limits::default()).is_err());
    let fifo = f.directory.path().join("source-pipe");
    let status = Command::new("mkfifo").arg(&fifo).status().unwrap();
    assert!(status.success());
    // No writer ever opens this FIFO. A regular-file admission check must refuse
    // before attempting a blocking File::open.
    assert!(Sender::open(&fifo, f.manifest.clone(), Limits::default()).is_err());
    assert_eq!(f.repo.head("main").unwrap(), Some(f.tip));
}

#[test]
fn transfer_stream_reuses_verified_chunks_after_truncated_payload() {
    use bimv_exchange::transfer::stream::{Download, serve};
    use std::io::Cursor;

    let fixture = fixture();
    let limits = Limits::default();
    let id = fixture.manifest.id(limits).unwrap();
    let cache = private_tempdir();
    let remote_response = |first: usize| {
        let mut request = b"GBXGET01".to_vec();
        request.extend_from_slice(id.as_bytes());
        let count = fixture.manifest.chunks.len() - first;
        request.extend_from_slice(&u16::try_from(count).unwrap().to_be_bytes());
        for index in first..fixture.manifest.chunks.len() {
            request.extend_from_slice(&u32::try_from(index).unwrap().to_be_bytes());
        }
        request.extend_from_slice(&0u16.to_be_bytes());
        let sender = Sender::open(&fixture.bundle, fixture.manifest.clone(), limits).unwrap();
        let mut response = Vec::new();
        serve(Cursor::new(request), &mut response, sender, limits).unwrap();
        response
    };
    let encoded = fixture.manifest.encode(limits).unwrap();
    let first_chunk_end = 4 + encoded.len() + fixture.manifest.chunks[0].length as usize;
    let full_response = remote_response(0);
    let mut requests = Vec::new();
    let download = Download::connect(
        Cursor::new(&full_response[..first_chunk_end + 1]),
        &mut requests,
        id,
        limits,
    )
    .unwrap();
    assert!(download.receive(cache.path(), usize::MAX).is_err());
    let retained = Receiver::open_existing(cache.path(), id, limits).unwrap();
    assert_eq!(retained.missing().unwrap()[0], 1);
    drop(retained);

    requests.clear();
    let report = Download::connect(Cursor::new(remote_response(1)), &mut requests, id, limits)
        .unwrap()
        .receive(cache.path(), usize::MAX)
        .unwrap();
    assert_eq!(
        &requests[40..46],
        &[0, (report.total_chunks - 1) as u8, 0, 0, 0, 1]
    );
    assert!(report.transport_complete);
    assert!(report.native_verification_required);
    assert_eq!(report.received_chunks, report.total_chunks - 1);
    let mut receiver = Receiver::open_existing(cache.path(), id, limits).unwrap();
    assert_eq!(
        fs::read(receiver.reconstruct().unwrap()).unwrap(),
        fs::read(&fixture.bundle).unwrap()
    );

    drop(receiver);
    let mut trailing = remote_response(fixture.manifest.chunks.len());
    trailing.push(b'!');
    let result = Download::connect(Cursor::new(trailing), Vec::new(), id, limits)
        .unwrap()
        .receive(cache.path(), usize::MAX);
    assert!(result.unwrap_err().to_string().contains("trailing bytes"));
}

#[test]
fn scene_carrier_reopens_verified_blocks_without_an_assembled_file() {
    use bimv_exchange::transfer::{REPLICA_BLOCK_BYTES, build_scene_set_manifest};
    use std::io::Read;

    let source = private_tempdir();
    let carrier = source.path().join("derived-artifact");
    // Opaque transport bytes. Scene framing is exercised separately by the CLI.
    let mut bytes = vec![3; REPLICA_BLOCK_BYTES];
    bytes.extend_from_slice(b"trailing block");
    fs::write(&carrier, &bytes).unwrap();
    let limits = Limits::default();
    let index = ContentId::hash(b"scene index");
    let manifest = build_scene_set_manifest(&carrier, PROJECT, index, limits).unwrap();
    assert!(manifest.is_scene_set());
    assert!(!manifest.is_replica());
    assert_eq!(manifest.chunks.len(), 2);
    let mut wrong = manifest.clone();
    wrong.chunks[0].length -= 1;
    assert!(wrong.validate(limits).is_err());
    let id = manifest.id(limits).unwrap();
    let mut sender = Sender::open(&carrier, manifest.clone(), limits).unwrap();
    let cache = private_tempdir();
    let mut receiver = Receiver::open(cache.path(), manifest, limits).unwrap();
    assert!(
        receiver
            .receive_chunk(0, &sender.read_chunk(0).unwrap())
            .unwrap()
    );
    assert!(
        receiver
            .scene_blocks()
            .unwrap()
            .read_to_end(&mut Vec::new())
            .is_err()
    );
    drop(receiver);

    let mut receiver = Receiver::resume_existing(cache.path(), id, limits).unwrap();
    assert_eq!(receiver.missing().unwrap(), vec![1]);
    assert!(
        receiver
            .receive_chunk(1, &sender.read_chunk(1).unwrap())
            .unwrap()
    );
    let mut received = Vec::new();
    receiver
        .scene_blocks()
        .unwrap()
        .read_to_end(&mut received)
        .unwrap();
    assert_eq!(received, bytes);
    let corrupt = cache
        .path()
        .join("chunks")
        .join(receiver.manifest().chunks[1].hash.to_string());
    fs::write(corrupt, b"wrong bytes!!!").unwrap();
    assert!(
        receiver
            .scene_blocks()
            .unwrap()
            .read_to_end(&mut Vec::new())
            .is_err()
    );
    assert!(
        !cache
            .path()
            .join("transfers")
            .join(id.to_string())
            .join("assembled.bundle")
            .exists()
    );
}

#[test]
fn transfer_stream_refuses_mismatched_manifest_and_unbounded_or_repeated_requests() {
    use bimv_exchange::transfer::stream::{Download, serve};
    use std::io::Cursor;

    let fixture = fixture();
    let limits = Limits::default();
    let id = fixture.manifest.id(limits).unwrap();
    let send = |id: ContentId, body: &[u8]| {
        let mut request = b"GBXGET01".to_vec();
        request.extend_from_slice(id.as_bytes());
        request.extend_from_slice(body);
        let sender = Sender::open(&fixture.bundle, fixture.manifest.clone(), limits).unwrap();
        let mut response = Vec::new();
        let error = serve(Cursor::new(request), &mut response, sender, limits).unwrap_err();
        (error, response)
    };
    let unexpected = ContentId::hash(b"other transfer");
    let (error, response) = send(unexpected, &[]);
    assert!(error.to_string().contains("manifest identity"));
    assert!(response.is_empty());
    let (error, response) = send(id, &1025u16.to_be_bytes());
    assert!(error.to_string().contains("batch indexes"));
    let manifest_end = response.len();
    let (error, response) = send(id, &[0, 2, 0, 0, 0, 0, 0, 0, 0, 0]);
    assert!(error.to_string().contains("out-of-order"));
    assert_eq!(response.len(), manifest_end);
    let oversized = u32::try_from(limits.max_manifest_bytes + 1)
        .unwrap()
        .to_be_bytes();
    assert!(Download::connect(Cursor::new(oversized), Vec::new(), id, limits).is_err());
    assert!(Download::connect(Cursor::new(response), Vec::new(), unexpected, limits).is_err());
}

#[test]
fn negotiated_delta_resumes_after_branch_advance_and_refuses_other_branches() {
    use bimv_core::{DeltaBaseOffer, ModelTransferScope};
    use bimv_exchange::transfer::stream::{DeltaDownload, DeltaRequest, DeltaSource, serve_delta};
    use std::io::Cursor;

    let directory = private_tempdir();
    let path = directory.path().join("source");
    let source = Repository::create(&path, PROJECT).unwrap();
    let append = |repo: &Repository, branch: &str, parent, n| {
        commit(
            repo,
            branch,
            parent,
            n,
            vec![Change {
                element: key(n),
                expected: None,
                value: Some(value(n as u8)),
            }],
        )
    };
    let base = append(&source, "main", None, 1);
    let selected = append(&source, "main", Some(base), 2);
    source.create_branch("private", Some(base)).unwrap();
    let private = append(&source, "private", Some(base), 3);
    drop(source);

    let limits = Limits::default();
    let request = |head, expected_manifest, candidates| DeltaRequest {
        offer: DeltaBaseOffer {
            version: 1,
            project: PROJECT,
            dag: false,
            candidates,
        },
        head,
        expected_manifest,
    };
    let serve = |request: &DeltaRequest, count: usize, bytes: &mut Vec<u8>| {
        let mut input = Vec::new();
        // The client writes the exact bounded negotiation before reading its response.
        assert!(DeltaDownload::connect(Cursor::new([]), &mut input, request, limits).is_err());
        if count != 0 {
            input.extend_from_slice(&(count as u16).to_be_bytes());
            for index in 1..=count {
                input.extend_from_slice(&(index as u32).to_be_bytes());
            }
        }
        input.extend_from_slice(&[0, 0]);
        serve_delta(
            Cursor::new(input),
            bytes,
            DeltaSource {
                path: &path,
                branch: "main",
                scope: ModelTransferScope::Standard,
                staging: Some(directory.path()),
            },
            limits,
            ExchangeLimits::default(),
        )
    };
    let initial = request(None, None, vec![ContentId::hash(b"unrelated offer"), base]);
    let source_before = files(&path);
    let mut response = Vec::new();
    serve(&initial, 1, &mut response).unwrap();
    assert_eq!(files(&path), source_before);
    let manifest_end = 4 + u32::from_be_bytes(response[..4].try_into().unwrap()) as usize;
    let manifest = Manifest::decode(&response[4..manifest_end], limits).unwrap();
    let id = manifest.id(limits).unwrap();
    let cache = private_tempdir();
    let truncated = manifest_end + bimv_core::DELTA_HEADER_BYTES + 1;
    let download = DeltaDownload::connect(
        Cursor::new(&response[..truncated]),
        Vec::new(),
        &initial,
        limits,
    )
    .unwrap();
    let mut checkpoint = None;
    assert!(
        download
            .receive_checkpointed(cache.path(), 1, |id| checkpoint = Some(id))
            .is_err()
    );
    assert_eq!(checkpoint, Some(id));
    let receiver = Receiver::open_existing(cache.path(), id, limits).unwrap();
    let selection = receiver.retained_delta_selection().unwrap();
    assert_eq!((selection.base, selection.head), (base, selected));
    assert_eq!(receiver.missing().unwrap()[0], 1);
    drop(receiver);

    let source = Repository::open(&path).unwrap();
    let advanced = append(&source, "main", Some(selected), 4);
    drop(source);
    assert_ne!(advanced, selected);
    let source_before = files(&path);
    let mut refused = Vec::new();
    assert!(
        serve(&request(Some(private), None, vec![base]), 0, &mut refused)
            .unwrap_err()
            .to_string()
            .contains("outside the served branch ancestry")
    );
    assert!(refused.is_empty());
    assert!(
        serve(
            &request(Some(selected), Some(advanced), vec![base]),
            0,
            &mut refused
        )
        .unwrap_err()
        .to_string()
        .contains("resume identity")
    );
    assert!(refused.is_empty());
    let resume = request(Some(selected), Some(id), vec![base]);
    let mut response = Vec::new();
    serve(&resume, manifest.chunks.len() - 1, &mut response).unwrap();
    let result = DeltaDownload::connect(Cursor::new(response), Vec::new(), &resume, limits)
        .unwrap()
        .receive(cache.path(), usize::MAX)
        .unwrap();
    assert_eq!(result.transfer.transfer_id, id);
    assert!(result.transfer.transport_complete);
    assert_eq!(result.selection.head, selected);
    assert_eq!(result.transfer.received_chunks, manifest.chunks.len() - 1);
    assert_eq!(files(&path), source_before);
}

#[test]
fn complete_checkpoint_resumes_and_restores_offline_with_project_guard() {
    use bimv_exchange::transfer::{
        REPLICA_BLOCK_BYTES, build_replica_manifest,
        stream::{Download, ReplicaRequest, serve_replica},
    };
    use std::io::Cursor;

    let dir = private_tempdir();
    let source = Repository::create(dir.path().join("source"), PROJECT).unwrap();
    let native = ExchangeLimits::default();
    let limits = Limits::default();
    source.upgrade_merge_dag(native.maintenance).unwrap();
    source.upgrade_ref_events(native.maintenance).unwrap();
    let base = commit(
        &source,
        "main",
        None,
        1,
        (1..=4)
            .map(|n| Change {
                element: key(n),
                expected: None,
                value: Some(vec![n as u8; 600_000]),
            })
            .collect(),
    );
    source.create_branch("structures", Some(base)).unwrap();
    let other = commit(
        &source,
        "structures",
        Some(base),
        2,
        vec![Change {
            element: key(7),
            expected: None,
            value: Some(value(7)),
        }],
    );
    let archive = dir.path().join("checkpoint");
    let report = source.export_backup(&archive, native.maintenance).unwrap();
    let manifest = build_replica_manifest(&archive, limits, native).unwrap();
    assert!(manifest.is_replica());
    assert_eq!(manifest.backup_snapshot, report.snapshot);
    assert_eq!(manifest.chunks.len(), 3);
    assert_eq!(manifest.chunks[0].length, REPLICA_BLOCK_BYTES as u64);
    let id = manifest.id(limits).unwrap();
    let request = ReplicaRequest {
        project: PROJECT,
        expected_snapshot: Some(report.snapshot),
        expected_manifest: Some(id),
    };
    let response = |request, indexes: &[u32], output: &mut Vec<u8>| {
        let mut input = Vec::new();
        assert!(Download::connect_replica(Cursor::new([]), &mut input, request, limits).is_err());
        input.extend_from_slice(&(indexes.len() as u16).to_be_bytes());
        for index in indexes {
            input.extend_from_slice(&index.to_be_bytes());
        }
        input.extend_from_slice(&[0, 0]);
        serve_replica(
            Cursor::new(input),
            output,
            Sender::open(&archive, manifest.clone(), limits).unwrap(),
            limits,
        )
    };
    let cache = private_tempdir();
    let mut wire = Vec::new();
    let wrong_project = ProjectId::from_bytes([17; 16]);
    assert!(
        response(
            ReplicaRequest {
                project: wrong_project,
                ..request
            },
            &[],
            &mut wire
        )
        .is_err()
    );
    assert!(wire.is_empty());
    assert!(
        response(
            ReplicaRequest {
                expected_manifest: Some(ContentId::hash(b"wrong")),
                ..request
            },
            &[],
            &mut wire
        )
        .is_err()
    );
    assert!(wire.is_empty());
    response(request, &[0, 1, 2], &mut wire).unwrap();
    let header_bytes = 4 + manifest.encode(limits).unwrap().len();
    let cut = header_bytes + REPLICA_BLOCK_BYTES + 1;
    let download =
        Download::connect_replica(Cursor::new(&wire[..cut]), Vec::new(), request, limits).unwrap();
    assert!(download.receive(cache.path(), usize::MAX).is_err());
    let mut retained = Receiver::open_existing(cache.path(), id, limits).unwrap();
    assert_eq!(retained.missing().unwrap(), [1, 2]);
    let destination = dir.path().join("destination");
    assert!(
        retained
            .restore_replica(&destination, PROJECT, None, native)
            .is_err()
    );
    assert!(!destination.exists());
    drop(retained);

    wire.clear();
    response(request, &[1, 2], &mut wire).unwrap();
    let download =
        Download::connect_replica(Cursor::new(wire), Vec::new(), request, limits).unwrap();
    assert_eq!(
        download
            .receive(cache.path(), usize::MAX)
            .unwrap()
            .received_chunks,
        2
    );

    // A syntactically valid manifest can still make a false project claim.
    // The native restore must reject the real archive header before publication.
    let mut forged = manifest.clone();
    forged.project = wrong_project;
    let mut receiver = Receiver::open(cache.path(), forged, limits).unwrap();
    assert!(
        receiver
            .restore_replica(&destination, wrong_project, None, native)
            .is_err()
    );
    assert!(!destination.exists());
    drop(receiver);

    fs::remove_file(&archive).unwrap();
    let mut receiver = Receiver::resume_existing(cache.path(), id, limits).unwrap();
    assert_eq!(
        receiver
            .restore_replica(&destination, PROJECT, Some(report.snapshot), native)
            .unwrap()
            .snapshot,
        report.snapshot
    );
    assert!(
        receiver
            .restore_replica(&destination, PROJECT, None, native)
            .is_err()
    );
    let restored = Repository::open(&destination).unwrap();
    assert_eq!(restored.head("main").unwrap(), Some(base));
    assert_eq!(restored.head("structures").unwrap(), Some(other));
    assert!(restored.supports_ref_events().unwrap());
    let mut canonical = Vec::new();
    assert_eq!(
        restored
            .write_backup(&mut canonical, native.maintenance)
            .unwrap()
            .snapshot,
        report.snapshot
    );
}

#[test]
fn branch_sync_observation_can_finish_without_staging_and_reuse_received_history() {
    use bimv_core::ModelTransferScope;
    use bimv_exchange::transfer::stream::{DeltaSession, DeltaSource, DeltaSync, serve_delta};
    use std::io::Cursor;

    let dir = private_tempdir();
    let path = dir.path().join("source");
    let source = Repository::create(&path, PROJECT).unwrap();
    let target = Repository::create(dir.path().join("target"), PROJECT).unwrap();
    let native = ExchangeLimits::default();
    let limits = Limits::default();
    let change = |n| Change {
        element: key(n),
        expected: None,
        value: Some(value(n as u8)),
    };
    let base = commit(&source, "main", None, 1, vec![change(1)]);
    assert_eq!(commit(&target, "main", None, 1, vec![change(1)]), base);
    let local = commit(&target, "main", Some(base), 2, vec![change(2)]);
    let previous = commit(&source, "main", Some(base), 3, vec![change(3)]);
    let mut old = Vec::new();
    let report = source
        .export_local_delta("main", base, previous, &mut old, native.maintenance)
        .unwrap();
    target
        .import_local_delta(
            &mut old.as_slice(),
            Some(report.checksum),
            native.maintenance,
        )
        .unwrap();
    let head = commit(&source, "main", Some(previous), 4, vec![change(4)]);
    drop(source);

    let mut hello = Vec::new();
    assert!(DeltaSync::connect(Cursor::new([]), &mut hello, PROJECT, false, 3, limits).is_err());
    let mut observed = Vec::new();
    let serve = |input, output: &mut Vec<u8>, staging| {
        serve_delta(
            Cursor::new(input),
            output,
            DeltaSource {
                path: &path,
                branch: "main",
                scope: ModelTransferScope::Standard,
                staging: Some(staging),
            },
            limits,
            native,
        )
    };
    let mut finish = hello.clone();
    finish.push(0);
    let impossible = dir.path().join("missing-staging-directory");
    serve(finish, &mut observed, &impossible).unwrap();
    let mut commands = Vec::new();
    let sync = DeltaSync::connect(
        Cursor::new(&observed),
        &mut commands,
        PROJECT,
        false,
        3,
        limits,
    )
    .unwrap();
    assert_eq!(sync.offer().candidates, [head, previous, base]);
    assert_eq!(
        target
            .first_received_delta(&sync.offer().candidates)
            .unwrap(),
        Some(previous)
    );
    sync.finish().unwrap();
    assert_eq!(commands, [hello.as_slice(), &[0]].concat());

    let mut offer = target
        .offer_delta_bases("main", 4, Default::default())
        .unwrap()
        .value;
    offer.candidates.insert(0, previous);
    let mut request = Vec::new();
    let sync = DeltaSync::connect(
        Cursor::new(&observed),
        &mut request,
        PROJECT,
        false,
        3,
        limits,
    )
    .unwrap();
    assert!(sync.download(offer).is_err()); // Only the metadata response is present.
    request.extend_from_slice(&0u16.to_be_bytes());
    let mut transfer = Vec::new();
    serve(request.clone(), &mut transfer, dir.path()).unwrap();
    let metadata_end = observed.len() - b"GBXDONE1".len();
    let manifest_size =
        u32::from_be_bytes(transfer[metadata_end..metadata_end + 4].try_into().unwrap()) as usize;
    let prefix = metadata_end + 4 + manifest_size;
    let header: &[u8; bimv_core::DELTA_HEADER_BYTES] = transfer
        [prefix..prefix + bimv_core::DELTA_HEADER_BYTES]
        .try_into()
        .unwrap();
    let selection = bimv_core::inspect_local_delta_header(header).unwrap();
    assert_eq!((selection.base, selection.head), (previous, head));
    assert_eq!(target.head("main").unwrap(), Some(local));

    let mut session_input = b"GBXSES01".to_vec();
    session_input.push(2);
    session_input.extend_from_slice(&hello);
    session_input.push(0);
    session_input.extend_from_slice(&request);
    let mut over_limit = session_input.clone();
    over_limit.extend_from_slice(&hello);
    let failure = serve(over_limit, &mut Vec::new(), dir.path()).unwrap_err();
    assert!(failure.to_string().contains("session rounds"));
    session_input.extend_from_slice(b"GBXEND01");
    let mut session_response = Vec::new();
    serve(session_input.clone(), &mut session_response, dir.path()).unwrap();
    let mut actual = Vec::new();
    let mut session =
        DeltaSession::connect(Cursor::new(session_response), &mut actual, 2, limits).unwrap();
    let sync = session.sync(PROJECT, false, 3, limits).unwrap();
    assert_eq!(sync.offer().candidates, [head, previous, base]);
    sync.finish().unwrap();
    let mut offer = target
        .offer_delta_bases("main", 4, Default::default())
        .unwrap()
        .value;
    offer.candidates.insert(0, previous);
    let cache = private_tempdir();
    let report = session
        .sync(PROJECT, false, 3, limits)
        .unwrap()
        .download(offer)
        .unwrap()
        .receive(cache.path(), 0)
        .unwrap();
    assert_eq!(
        (report.selection.base, report.selection.head),
        (previous, head)
    );
    assert!(!report.transfer.transport_complete);
    assert!(!session.can_round_after(Duration::ZERO));
    session.finish().unwrap();
    assert_eq!(actual, session_input);
}

#[test]
fn received_delta_retirement_preserves_shared_chunks_and_unrelated_orphans() {
    use bimv_exchange::transfer::{
        MaintenanceAction, MaintenanceRequest, ReceivedDeltaRetirement, build_delta_manifest,
        maintenance,
    };
    use std::collections::BTreeSet;

    let f = fixture();
    let limits = Limits::default();
    let native = ExchangeLimits::default();
    let root = cache(f.directory.path(), "retirement-cache");
    let mut archive = Receiver::open(&root, f.manifest.clone(), limits).unwrap();
    receive_all(&mut archive, &f.bundle);
    let orphaned = archive.id();
    drop(archive);
    let prior = maintenance(
        &root,
        &MaintenanceRequest {
            operation: ContentId::hash(b"retain offline orphan chunks"),
            expected_previous: None,
            action: MaintenanceAction::Retire {
                transfer: orphaned,
                collect_unreferenced: false,
            },
        },
        limits,
        Default::default(),
    )
    .unwrap();

    let export = |parent, n, name| {
        let head = commit(
            &f.repo,
            "main",
            Some(parent),
            n,
            vec![Change {
                element: key(n),
                expected: None,
                value: Some(value(n as u8)),
            }],
        );
        let path = f.directory.path().join(name);
        let mut file = fs::File::create(&path).unwrap();
        f.repo
            .export_local_delta("main", f.tip, head, &mut file, native.maintenance)
            .unwrap();
        drop(file);
        let (manifest, _) = build_delta_manifest(&path, limits, native).unwrap();
        let mut receiver = Receiver::open(&root, manifest.clone(), limits).unwrap();
        receive_all(&mut receiver, &path);
        (head, manifest)
    };
    let (head, first) = export(f.tip, 1001, "selected.delta");
    let (_, survivor) = export(head, 1002, "survivor.delta");
    let hashes = |manifest: &Manifest| {
        manifest
            .chunks
            .iter()
            .map(|chunk| chunk.hash)
            .collect::<BTreeSet<_>>()
    };
    let selected = hashes(&first);
    let retained = hashes(&survivor);
    let orphans = hashes(&f.manifest);
    let orphan = *orphans.difference(&selected).next().unwrap();
    let shared = *selected.intersection(&retained).next().unwrap();
    let removed = *selected.difference(&retained).next().unwrap();
    let selection = ReceivedDeltaRetirement {
        transfer: first.id(limits).unwrap(),
        project: PROJECT,
        replica: f.repo.physical_replica_id().unwrap(),
        head,
        checksum: first.checksum,
    };
    let request = MaintenanceRequest {
        operation: ContentId::hash(b"exact selected retirement"),
        expected_previous: Some(prior.checkpoint),
        action: MaintenanceAction::RetireReceivedDelta(selection),
    };
    let before = files(&root);
    let wrong = MaintenanceRequest {
        action: MaintenanceAction::RetireReceivedDelta(ReceivedDeltaRetirement {
            checksum: survivor.checksum,
            ..selection
        }),
        ..request.clone()
    };
    assert!(maintenance(&root, &wrong, limits, Default::default()).is_err());
    assert_eq!(files(&root), before);
    let report = maintenance(&root, &request, limits, Default::default()).unwrap();
    assert_eq!(report.retired_transfer, Some(selection.transfer));
    assert!(
        !root
            .join("transfers")
            .join(selection.transfer.to_string())
            .exists()
    );
    assert!(!root.join("chunks").join(removed.to_string()).exists());
    assert!(root.join("chunks").join(orphan.to_string()).exists());
    assert!(root.join("chunks").join(shared.to_string()).exists());
    let survivor = Receiver::open_existing(&root, survivor.id(limits).unwrap(), limits).unwrap();
    assert!(survivor.missing().unwrap().is_empty());
    drop(survivor);
    assert!(
        maintenance(&root, &request, limits, Default::default())
            .unwrap()
            .replayed
    );
}
