// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
#![cfg(all(feature = "native", not(target_family = "wasm")))]
//! Cache discovery acceptance over actual protected exchange archives.
use gitb_core::{
    Change, CommitRequest, ContentId, ElementId, MaintenanceLimits, NodeId, ProjectId, Repository,
    TransactionId,
};
use gitb_exchange::{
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
fn advertise(repo: &mut Repository, n: u128) -> gitb_exchange::Advertisement {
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
        fs::read(path.join(".gitb-storage/witness.json")).unwrap(),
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
    advertisement: gitb_exchange::Advertisement,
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
fn maintenance_limits() -> gitb_exchange::transfer::MaintenanceLimits {
    gitb_exchange::transfer::MaintenanceLimits::default()
}
fn retire(
    transfer: ContentId,
    n: u8,
    previous: Option<ContentId>,
) -> gitb_exchange::transfer::MaintenanceRequest {
    gitb_exchange::transfer::MaintenanceRequest {
        operation: operation(n),
        expected_previous: previous,
        action: gitb_exchange::transfer::MaintenanceAction::Retire {
            transfer,
            collect_unreferenced: true,
        },
    }
}
fn maintain(
    root: &Path,
    request: &gitb_exchange::transfer::MaintenanceRequest,
    limits: gitb_exchange::transfer::MaintenanceLimits,
) -> gitb_core::Result<gitb_exchange::transfer::MaintenanceReport> {
    gitb_exchange::transfer::maintenance(root, request, Limits::default(), limits)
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

fn discovery_limits() -> gitb_exchange::transfer::DiscoveryLimits {
    gitb_exchange::transfer::DiscoveryLimits::default()
}
fn list(root: &Path) -> gitb_core::Result<gitb_exchange::transfer::CacheListReport> {
    gitb_exchange::transfer::list_cache(root, Limits::default(), discovery_limits(), None)
}
fn status(root: &Path) -> gitb_core::Result<gitb_exchange::transfer::MaintenanceStatus> {
    gitb_exchange::transfer::maintenance_status(root, Limits::default(), discovery_limits())
}
fn pending_phase(root: &Path) {
    let marker = root.join(".gitb-cache-maintenance.json");
    let mut bytes = fs::read(&marker).unwrap();
    assert!(bytes.ends_with(b"\"done\":1}"));
    let at = bytes.len() - 2;
    bytes[at] = b'0';
    fs::write(marker, bytes).unwrap();
}
#[test]
fn genuine_shared_archives_report_independent_partial_complete_counts_read_only() {
    let mut f = fixture();
    let (second, m2) = second_export(&mut f);
    let id1 = f.manifest.id(Limits::default()).unwrap();
    let id2 = m2.id(Limits::default()).unwrap();
    let shared = chunk_ids(&f.manifest)
        .intersection(&chunk_ids(&m2))
        .copied()
        .collect::<BTreeSet<_>>();
    assert!(!shared.is_empty());
    let root = cache(f.directory.path(), "discovery");
    retain(&root, &f.bundle, &f.manifest);
    drop(Receiver::open(&root, m2.clone(), Limits::default()).unwrap());
    let before = files(&root);
    let source = evidence(&f.repo, &f.path);
    let report = list(&root).unwrap();
    assert_eq!(files(&root), before);
    assert_eq!(report.transfers.len(), 2);
    assert!(!report.pending_maintenance);
    assert_eq!(report.omitted_pending_transfer, None);
    for row in &report.transfers {
        let m = if row.id == id1 {
            &f.manifest
        } else {
            assert_eq!(row.id, id2);
            &m2
        };
        let retained = m
            .chunks
            .iter()
            .filter(|c| root.join("chunks").join(c.hash.to_string()).is_file())
            .count();
        assert_eq!(row.project, m.project);
        assert_eq!(row.checksum, m.checksum);
        assert_eq!(row.total_bytes, m.total_bytes);
        assert_eq!(row.total_chunks, m.chunks.len());
        assert_eq!(row.retained_chunks, retained);
        assert_eq!(row.missing_chunks, m.chunks.len() - retained);
        assert_eq!(row.transport_complete, retained == m.chunks.len());
        assert_eq!(row.assembly_present, row.id == id1);
        assert_eq!(row.assembly_verified, row.id == id1);
    }
    let partial = report.transfers.iter().find(|r| r.id == id2).unwrap();
    assert!(partial.retained_chunks > 0);
    assert!(partial.missing_chunks > 0);
    retain(&root, &second, &m2);
    let before = files(&root);
    let report = list(&root).unwrap();
    assert!(
        report
            .transfers
            .iter()
            .all(|r| r.transport_complete && r.assembly_verified)
    );
    assert_eq!(files(&root), before);
    assert_eq!(evidence(&f.repo, &f.path), source);
}
#[test]
fn pagination_uses_exclusive_canonical_ids_without_mutating_cache() {
    let mut f = fixture();
    let (second, m2) = second_export(&mut f);
    let root = cache(f.directory.path(), "pagination");
    retain(&root, &f.bundle, &f.manifest);
    retain(&root, &second, &m2);
    let before = files(&root);
    let limits = gitb_exchange::transfer::DiscoveryLimits {
        max_output_transfers: 1,
        ..discovery_limits()
    };
    let first =
        gitb_exchange::transfer::list_cache(&root, Limits::default(), limits, None).unwrap();
    assert_eq!(first.transfers.len(), 1);
    assert_eq!(first.next, Some(first.transfers[0].id));
    let second =
        gitb_exchange::transfer::list_cache(&root, Limits::default(), limits, first.next).unwrap();
    assert_eq!(second.transfers.len(), 1);
    assert!(second.transfers[0].id > first.transfers[0].id);
    assert_eq!(second.next, None);
    let empty = gitb_exchange::transfer::list_cache(
        &root,
        Limits::default(),
        limits,
        Some(second.transfers[0].id),
    )
    .unwrap();
    assert!(empty.transfers.is_empty());
    assert_eq!(empty.next, None);
    assert_eq!(files(&root), before);
}
#[test]
fn absent_checkpoint_and_missing_roots_are_strict_read_only_observations() {
    let f = fixture();
    let absent = f.directory.path().join("missing-cache");
    assert!(list(&absent).is_err());
    assert!(status(&absent).is_err());
    assert!(!absent.exists());
    let root = cache(f.directory.path(), "no-control");
    retain(&root, &f.bundle, &f.manifest);
    let before = files(&root);
    let observed = status(&root).unwrap();
    assert!(observed.published.is_none());
    assert!(observed.unpublished.is_none());
    assert_eq!(files(&root), before);
}
#[test]
fn synthetic_pending_retirement_status_reports_exact_history_without_resuming() {
    let mut f = fixture();
    let (second, m2) = second_export(&mut f);
    let id1 = f.manifest.id(Limits::default()).unwrap();
    let id2 = m2.id(Limits::default()).unwrap();
    let root = cache(f.directory.path(), "pending-status");
    retain(&root, &f.bundle, &f.manifest);
    retain(&root, &second, &m2);
    let req = retire(id1, 80, None);
    let saved = maintain(&root, &req, maintenance_limits()).unwrap();
    pending_phase(&root); // Synthetic canonical phase, not a process-death experiment.
    let before = files(&root);
    assert!(Receiver::open_existing(&root, id2, Limits::default()).is_err());
    let observed = status(&root).unwrap();
    let published = observed.published.unwrap();
    assert_eq!(
        published.phase,
        gitb_exchange::transfer::MaintenancePhase::Pending
    );
    assert_eq!(published.request, req);
    assert_eq!(published.checkpoint, saved.checkpoint);
    assert_eq!(published.removed_files, saved.removed_files);
    assert_eq!(published.removed_bytes, saved.removed_bytes);
    assert_eq!(published.retired_transfer, Some(id1));
    assert!(observed.unpublished.is_none());
    assert!(!observed.remaining_files_verified);
    let listed = list(&root).unwrap();
    assert!(listed.pending_maintenance);
    assert_eq!(listed.omitted_pending_transfer, Some(id1));
    assert_eq!(listed.transfers.len(), 1);
    assert_eq!(listed.transfers[0].id, id2);
    assert_eq!(files(&root), before);
    let unknown = root.join("preserve-unknown");
    fs::write(&unknown, b"Unknown pending cache contents").unwrap();
    let before = files(&root);
    assert!(status(&root).is_err());
    assert!(list(&root).is_err());
    assert_eq!(files(&root), before);
}
#[test]
fn completed_history_does_not_reapply_retirement_to_recreated_transfer() {
    let f = fixture();
    let id = f.manifest.id(Limits::default()).unwrap();
    let root = cache(f.directory.path(), "completed-status");
    retain(&root, &f.bundle, &f.manifest);
    let req = retire(id, 81, None);
    let saved = maintain(&root, &req, maintenance_limits()).unwrap();
    retain(&root, &f.bundle, &f.manifest);
    let before = files(&root);
    let observed = status(&root).unwrap();
    let historical = observed.published.unwrap();
    assert_eq!(
        historical.phase,
        gitb_exchange::transfer::MaintenancePhase::Completed
    );
    assert_eq!(historical.request, req);
    assert_eq!(historical.checkpoint, saved.checkpoint);
    assert_eq!(historical.retired_transfer, Some(id));
    let listed = list(&root).unwrap();
    assert!(!listed.pending_maintenance);
    assert_eq!(listed.transfers.len(), 1);
    assert_eq!(listed.transfers[0].id, id);
    assert_eq!(files(&root), before);
}
#[test]
fn discovery_work_and_output_zero_caps_refuse_without_mutation() {
    let f = fixture();
    let root = cache(f.directory.path(), "caps");
    retain(&root, &f.bundle, &f.manifest);
    let before = files(&root);
    for cap in 0..5 {
        let mut limits = discovery_limits();
        match cap {
            0 => limits.max_output_bytes = 0,
            1 => limits.max_output_transfers = 0,
            2 => limits.max_scanned_files = 0,
            3 => limits.max_reference_edges = 0,
            _ => limits.max_hash_bytes = 0,
        };
        assert!(
            gitb_exchange::transfer::list_cache(&root, Limits::default(), limits, None).is_err(),
            "cap {cap}"
        );
        assert_eq!(files(&root), before);
    }
    let id = f.manifest.id(Limits::default()).unwrap();
    maintain(&root, &retire(id, 82, None), maintenance_limits()).unwrap();
    let before = files(&root);
    let limits = gitb_exchange::transfer::DiscoveryLimits {
        max_control_bytes: 0,
        ..discovery_limits()
    };
    assert!(gitb_exchange::transfer::maintenance_status(&root, Limits::default(), limits).is_err());
    assert_eq!(files(&root), before);
    assert!(status(&root).is_ok());
    assert_eq!(files(&root), before);
}
#[test]
fn active_owner_corrupt_payloads_and_unknown_files_refuse_preserving_every_byte() {
    let f = fixture();
    let id = f.manifest.id(Limits::default()).unwrap();
    for fault in 0..5 {
        let root = cache(f.directory.path(), &format!("malformed-{fault}"));
        retain(&root, &f.bundle, &f.manifest);
        let path = match fault {
            0 => root
                .join("chunks")
                .join(f.manifest.chunks[0].hash.to_string()),
            1 => root
                .join("transfers")
                .join(id.to_string())
                .join("manifest.bin"),
            2 => root
                .join("transfers")
                .join(id.to_string())
                .join("assembled.bundle"),
            3 => root.join("unrecognized-operator-data"),
            _ => root.join(".gitb-cache-maintenance.json"),
        };
        if fault == 3 || fault == 4 {
            fs::write(&path, b"Malformed or unknown state must survive").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
            }
        } else {
            let mut bytes = fs::read(&path).unwrap();
            bytes[0] ^= 0x5a;
            fs::write(path, bytes).unwrap();
        }
        let before = files(&root);
        assert!(list(&root).is_err(), "fault {fault}");
        if fault >= 3 {
            assert!(status(&root).is_err(), "fault {fault}");
        } else {
            // Status observes control metadata only, never payload validity.
            let observed = status(&root).unwrap();
            assert!(!observed.remaining_files_verified);
            assert!(observed.published.is_none());
        }
        assert_eq!(files(&root), before);
    }
    let root = cache(f.directory.path(), "busy");
    retain(&root, &f.bundle, &f.manifest);
    let owner = Receiver::open_existing(&root, id, Limits::default()).unwrap();
    let before = files(&root);
    assert!(list(&root).is_err());
    assert!(status(&root).is_err());
    assert_eq!(files(&root), before);
    drop(owner);
}
#[cfg(unix)]
#[test]
fn unsafe_modes_and_symlink_cache_paths_are_refused_without_modification() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let f = fixture();
    let root = cache(f.directory.path(), "unsafe-cache");
    retain(&root, &f.bundle, &f.manifest);
    let before = files(&root);
    let link = f.directory.path().join("cache-alias");
    symlink(&root, &link).unwrap();
    assert!(list(&link).is_err());
    assert!(status(&link).is_err());
    assert_eq!(files(&root), before);
    fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(list(&root).is_err());
    assert!(status(&root).is_err());
    assert_eq!(files(&root), before);
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
}
#[test]
fn exact_json_output_caps_accept_and_one_byte_below_refuses_without_writing() {
    let f = fixture();
    let root = cache(f.directory.path(), "exact-output");
    retain(&root, &f.bundle, &f.manifest);
    let before = files(&root);
    let report = list(&root).unwrap();
    let size = serde_json::to_vec(&report).unwrap().len();
    assert!(size > 1);
    let exact = gitb_exchange::transfer::DiscoveryLimits {
        max_output_bytes: size,
        ..discovery_limits()
    };
    let observed =
        gitb_exchange::transfer::list_cache(&root, Limits::default(), exact, None).unwrap();
    assert_eq!(
        serde_json::to_vec(&observed).unwrap(),
        serde_json::to_vec(&report).unwrap()
    );
    let below = gitb_exchange::transfer::DiscoveryLimits {
        max_output_bytes: size - 1,
        ..exact
    };
    assert!(gitb_exchange::transfer::list_cache(&root, Limits::default(), below, None).is_err());
    assert_eq!(files(&root), before);
    let report = status(&root).unwrap();
    let size = serde_json::to_vec(&report).unwrap().len();
    assert!(size > 1);
    let exact = gitb_exchange::transfer::DiscoveryLimits {
        max_output_bytes: size,
        ..discovery_limits()
    };
    let observed =
        gitb_exchange::transfer::maintenance_status(&root, Limits::default(), exact).unwrap();
    assert_eq!(
        serde_json::to_vec(&observed).unwrap(),
        serde_json::to_vec(&report).unwrap()
    );
    let below = gitb_exchange::transfer::DiscoveryLimits {
        max_output_bytes: size - 1,
        ..exact
    };
    assert!(gitb_exchange::transfer::maintenance_status(&root, Limits::default(), below).is_err());
    assert_eq!(files(&root), before);
}
#[test]
fn exact_content_scan_and_descriptor_budgets_accept_one_below_refuses() {
    let f = fixture();
    let root = cache(f.directory.path(), "exact-work");
    retain(&root, &f.bundle, &f.manifest);
    let before = files(&root);
    // Independent physical inventory: each content file is scanned once;
    // assemblies have one per-chunk pass and one whole-file guard hash pass.
    // Control and lock files are outside the content verification ledger.
    let content = before
        .iter()
        .filter(|(p, _)| p.starts_with("chunks") || p.starts_with("transfers"))
        .collect::<Vec<_>>();
    let bytes = content
        .iter()
        .map(|(p, b)| {
            u64::try_from(b.len()).unwrap()
                * if p.file_name().unwrap() == "assembled.bundle" {
                    2
                } else {
                    1
                }
        })
        .sum();
    let exact = gitb_exchange::transfer::DiscoveryLimits {
        max_scanned_files: content.len(),
        max_reference_edges: f.manifest.chunks.len(),
        max_hash_bytes: bytes,
        ..discovery_limits()
    };
    let report =
        gitb_exchange::transfer::list_cache(&root, Limits::default(), exact, None).unwrap();
    assert_eq!(report.transfers.len(), 1);
    assert!(report.transfers[0].transport_complete);
    for axis in 0..3 {
        let mut below = exact;
        match axis {
            0 => below.max_scanned_files -= 1,
            1 => below.max_reference_edges -= 1,
            _ => below.max_hash_bytes -= 1,
        };
        assert!(
            gitb_exchange::transfer::list_cache(&root, Limits::default(), below, None).is_err(),
            "axis {axis}"
        );
        assert_eq!(files(&root), before);
    }
    assert_eq!(files(&root), before);
}
