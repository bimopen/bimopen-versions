// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
#![cfg(all(feature = "native-store", not(target_family = "wasm")))]
use bimv_core::{
    Change, CommitRequest, ContentId, ElementId, Error, MaintenanceLimits, ProjectId, Repository,
    TransactionId,
};
use std::io::{self, Write};

#[test]
fn legacy_gitb_backup_is_refused_without_modifying_input_or_creating_target() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("legacy.backup");
    let target = directory.path().join("restored");
    let bytes = b"GBBACK\x01\0";
    std::fs::write(&source, bytes).unwrap();
    let error = Repository::restore_backup(&source, &target, None, MaintenanceLimits::default())
        .err()
        .expect("legacy backup must be refused");
    assert!(error.to_string().contains("legacy GitB backups"));
    assert_eq!(std::fs::read(&source).unwrap(), bytes);
    assert!(!target.exists());
}

fn element(n: u128) -> ElementId {
    ElementId::from_bytes(n.to_be_bytes())
}
fn request(n: u128, head: Option<ContentId>, changes: Vec<Change>) -> CommitRequest {
    CommitRequest {
        branch: "main".into(),
        transaction: TransactionId::from_bytes(n.to_be_bytes()),
        expected_head: head,
        changes,
        message: format!("Draft {n}"),
    }
}
fn add(n: u128, bytes: &[u8]) -> Change {
    Change {
        element: element(n),
        expected: None,
        value: Some(bytes.to_vec()),
    }
}
fn setup() -> (
    tempfile::TempDir,
    Repository,
    CommitRequest,
    ContentId,
    ContentId,
) {
    let t = tempfile::TempDir::new().unwrap();
    let r = Repository::create(t.path().join("source"), ProjectId::from_bytes([1; 16])).unwrap();
    let first = request(1, None, vec![add(1, b"wall"), add(2, b"image bytes")]);
    let a = r.commit(&first).unwrap().revision;
    r.create_branch("variant", Some(a)).unwrap();
    let b = r
        .commit(&request(
            2,
            Some(a),
            vec![Change {
                element: element(2),
                expected: Some(Repository::blob_id(b"image bytes")),
                value: None,
            }],
        ))
        .unwrap()
        .revision;
    (t, r, first, a, b)
}
fn archive(r: &Repository) -> (Vec<u8>, ContentId) {
    let mut out = vec![];
    let report = r
        .write_backup(&mut out, MaintenanceLimits::default())
        .unwrap();
    (out, report.snapshot)
}
fn failed_restore(bytes: &[u8], limits: MaintenanceLimits) {
    let t = tempfile::TempDir::new().unwrap();
    let source = t.path().join("input.backup");
    std::fs::write(&source, bytes).unwrap();
    let destination = t.path().join("destination");
    assert!(Repository::restore_backup(&source, &destination, None, limits).is_err());
    assert!(!destination.exists());
    assert!(!std::fs::read_dir(t.path()).unwrap().any(|entry| {
        entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".bimv-restore-")
    }));
}
fn checksum(bytes: &mut [u8]) {
    let n = bytes.len() - 32;
    let digest = ContentId::hash(&bytes[..n]);
    bytes[n..].copy_from_slice(digest.as_bytes());
}

#[test]
fn full_restore_retains_old_resources_branches_and_idempotent_receipts() {
    let (t, r, q, a, b) = setup();
    std::fs::write(
        t.path().join("source").join("device-private-data"),
        b"DO NOT INCLUDE",
    )
    .unwrap();
    let file = t.path().join("snapshot.backup");
    let report = r
        .export_backup(&file, MaintenanceLimits::default())
        .unwrap();
    assert_eq!(report.verification.revisions, 2);
    assert_eq!(report.verification.branches, 2);
    drop(r);
    std::fs::remove_dir_all(t.path().join("source")).unwrap();
    let (restored, restoration) = Repository::restore_backup(
        &file,
        t.path().join("restored"),
        Some(report.snapshot),
        MaintenanceLimits::default(),
    )
    .unwrap();
    assert_eq!(restored.head("main").unwrap(), Some(b));
    assert_eq!(restored.head("variant").unwrap(), Some(a));
    assert_eq!(
        restored.value(a, element(2)).unwrap(),
        Some(b"image bytes".to_vec())
    );
    assert_eq!(restored.value(b, element(2)).unwrap(), None);
    assert!(restored.commit(&q).unwrap().replayed);
    assert_eq!(restoration.snapshot, report.snapshot);
    assert!(!t.path().join("restored/device-private-data").exists());
    let (rewritten, digest) = archive(&restored);
    assert_eq!(rewritten, std::fs::read(&file).unwrap());
    assert_eq!(digest, report.snapshot);
}
#[test]
fn empty_repository_roundtrips_and_existing_targets_are_never_replaced() {
    let t = tempfile::TempDir::new().unwrap();
    let r = Repository::create(t.path().join("source"), ProjectId::from_bytes([7; 16])).unwrap();
    let file = t.path().join("backup");
    let report = r
        .export_backup(&file, MaintenanceLimits::default())
        .unwrap();
    assert_eq!(report.verification.objects, 0);
    assert_eq!(report.bytes, 93);
    assert_eq!(
        report.snapshot.to_string(),
        "dc393fcf028e174c3cdafc0cd2474e07a51e39d05a667cee2828fe974145e94f"
    );
    assert!(
        r.export_backup(&file, MaintenanceLimits::default())
            .is_err()
    );
    let target = t.path().join("existing");
    std::fs::create_dir(&target).unwrap();
    std::fs::write(target.join("keep"), b"important").unwrap();
    assert!(
        Repository::restore_backup(&file, &target, None, MaintenanceLimits::default()).is_err()
    );
    assert_eq!(std::fs::read(target.join("keep")).unwrap(), b"important");
    let (new, _) = Repository::restore_backup(
        &file,
        t.path().join("restored"),
        None,
        MaintenanceLimits::default(),
    )
    .unwrap();
    assert_eq!(new.head("main").unwrap(), None);
}
#[test]
fn truncated_changed_trailing_and_unknown_profile_backups_are_rejected() {
    let (_t, r, _, _, _) = setup();
    let (good, _) = archive(&r);
    for length in [0, 7, 47, good.len() / 2, good.len() - 1] {
        failed_restore(&good[..length], MaintenanceLimits::default());
    }
    let mut changed = good.clone();
    changed[50] ^= 1;
    failed_restore(&changed, MaintenanceLimits::default());
    let mut trailer = good.clone();
    *trailer.last_mut().unwrap() ^= 1;
    failed_restore(&trailer, MaintenanceLimits::default());
    let mut extra = good.clone();
    extra.push(0);
    failed_restore(&extra, MaintenanceLimits::default());
    let mut unknown = good.clone();
    unknown[6] = 99;
    checksum(&mut unknown);
    failed_restore(&unknown, MaintenanceLimits::default());
}
#[test]
fn lengths_counts_and_expected_checkpoints_are_enforced_before_publication() {
    let (t, r, _, _, _) = setup();
    let (good, _) = archive(&r);
    failed_restore(
        &good,
        MaintenanceLimits {
            max_objects: 0,
            ..Default::default()
        },
    );
    failed_restore(
        &good,
        MaintenanceLimits {
            max_bytes: good.len() as u64 - 1,
            ..Default::default()
        },
    );
    let mut count = good.clone();
    count[24..32].copy_from_slice(&u64::MAX.to_be_bytes());
    checksum(&mut count);
    failed_restore(&count, MaintenanceLimits::default());
    let mut length = good.clone();
    length[80..88].copy_from_slice(&u64::MAX.to_be_bytes());
    checksum(&mut length);
    failed_restore(&length, MaintenanceLimits::default());
    let file = t.path().join("backup");
    std::fs::write(&file, good).unwrap();
    let destination = t.path().join("wrong-checkpoint");
    assert!(
        Repository::restore_backup(
            file,
            &destination,
            Some(ContentId::from_bytes([99; 32])),
            MaintenanceLimits::default()
        )
        .is_err()
    );
    assert!(!destination.exists());
}
#[test]
fn verification_budgets_fail_without_mutating_the_repository() {
    let (_t, r, _, _, b) = setup();
    for limits in [
        MaintenanceLimits {
            max_objects: 0,
            ..Default::default()
        },
        MaintenanceLimits {
            max_pending_work: 0,
            ..Default::default()
        },
        MaintenanceLimits {
            max_duration: std::time::Duration::ZERO,
            ..Default::default()
        },
        MaintenanceLimits {
            max_object_bytes: 1,
            ..Default::default()
        },
    ] {
        assert!(matches!(r.verify(limits), Err(Error::Limit(_))));
    }
    assert_eq!(r.head("main").unwrap(), Some(b));
    assert_eq!(r.verify(MaintenanceLimits::default()).unwrap().revisions, 2);
}
struct BrokenWriter;
impl Write for BrokenWriter {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        Err(io::Error::other("injected output failure"))
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
#[test]
fn backup_write_failure_does_not_mutate_source() {
    let (_t, r, _, _, b) = setup();
    assert!(
        r.write_backup(&mut BrokenWriter, MaintenanceLimits::default())
            .is_err()
    );
    assert_eq!(r.head("main").unwrap(), Some(b));
    assert_eq!(r.verify(MaintenanceLimits::default()).unwrap().revisions, 2);
}
struct ConcurrentWriter<'a> {
    repo: &'a Repository,
    request: Option<CommitRequest>,
    bytes: Vec<u8>,
    new_head: Option<ContentId>,
}
impl Write for ConcurrentWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if let Some(request) = self.request.take() {
            self.new_head = Some(
                self.repo
                    .commit(&request)
                    .map_err(io::Error::other)?
                    .revision,
            );
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
#[test]
fn live_backup_pins_one_snapshot_while_new_commits_are_accepted() {
    let (t, r, _, _, b) = setup();
    let mut writer = ConcurrentWriter {
        repo: &r,
        request: Some(request(3, Some(b), vec![add(3, b"later work")])),
        bytes: vec![],
        new_head: None,
    };
    let report = r
        .write_backup(&mut writer, MaintenanceLimits::default())
        .unwrap();
    let later = writer.new_head.unwrap();
    assert_eq!(r.head("main").unwrap(), Some(later));
    let file = t.path().join("pinned");
    std::fs::write(&file, &writer.bytes).unwrap();
    let (restored, _) = Repository::restore_backup(
        file,
        t.path().join("restored"),
        Some(report.snapshot),
        MaintenanceLimits::default(),
    )
    .unwrap();
    assert_eq!(restored.head("main").unwrap(), Some(b));
    assert!(matches!(restored.revision(later), Err(Error::Missing(_))));
    assert_eq!(restored.value(b, element(3)).unwrap(), None);
}

fn handmade_archive(objects: &[Vec<u8>], branches: &[(&str, u8)]) -> Vec<u8> {
    let mut out = b"BVBACK\x01\0".to_vec();
    out.extend_from_slice(&[1; 16]);
    for count in [objects.len(), branches.len(), 0] {
        out.extend_from_slice(&(count as u64).to_be_bytes());
    }
    let mut objects: Vec<_> = objects.iter().map(|b| (ContentId::hash(b), b)).collect();
    objects.sort_by_key(|(id, _)| *id);
    for (id, value) in objects {
        out.extend_from_slice(id.as_bytes());
        out.extend_from_slice(&(value.len() as u64).to_be_bytes());
        out.extend_from_slice(value);
    }
    for &(name, tag) in branches {
        out.extend_from_slice(&(name.len() as u64).to_be_bytes());
        out.extend_from_slice(name.as_bytes());
        out.push(tag);
    }
    let digest = ContentId::hash(&out);
    out.extend_from_slice(digest.as_bytes());
    out
}
#[test]
fn self_consistent_checksums_do_not_bypass_semantic_and_path_validation() {
    for names in [
        vec![("../../escape", 0)],
        vec![("main", 2)],
        vec![("main", 0), ("main", 0)],
        vec![("z", 0), ("a", 0)],
    ] {
        failed_restore(&handmade_archive(&[], &names), MaintenanceLimits::default());
    }
    let unknown = b"GB\x01\x03unsupported".to_vec();
    failed_restore(
        &handmade_archive(&[unknown], &[("main", 0)]),
        MaintenanceLimits::default(),
    );
    let blob = b"GB\x01\x00resource".to_vec();
    failed_restore(
        &handmade_archive(&[blob.clone(), blob], &[("main", 0)]),
        MaintenanceLimits::default(),
    );
    let mut missing = b"GB\x01\x01".to_vec();
    missing.extend_from_slice(&[1; 16]);
    missing.extend_from_slice(&[9; 32]);
    missing.extend_from_slice(&[0, 0]);
    failed_restore(
        &handmade_archive(&[missing], &[("main", 0)]),
        MaintenanceLimits::default(),
    );
}
#[test]
fn failed_file_export_leaves_no_published_partial_backup() {
    let (t, r, _, _, _) = setup();
    let output = t.path().join("limited.backup");
    assert!(
        r.export_backup(
            &output,
            MaintenanceLimits {
                max_bytes: 100,
                ..Default::default()
            }
        )
        .is_err()
    );
    assert!(!output.exists());
    assert_eq!(std::fs::read_dir(t.path()).unwrap().count(), 1);
}
