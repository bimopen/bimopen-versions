// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
#![cfg(all(feature = "native", not(target_family = "wasm")))]
use gitb_core::{
    Change, CommitRequest, ContentId, ElementId, NodeId, ProjectId, Repository, TransactionId,
};
use gitb_exchange::{Advertisement, ExchangeLimits, branch_identity, stage_bundle, write_bundle};
use sha2::{Digest, Sha256};
use std::{fs, path::Path};

fn fixture(path: &Path) -> (Repository, Advertisement) {
    let project = ProjectId::from_bytes([1; 16]);
    let origin = NodeId::from_bytes([2; 16]);
    let repo = Repository::create(path, project).unwrap();
    let first = repo
        .commit(&CommitRequest {
            branch: "main".into(),
            transaction: TransactionId::from_bytes([3; 16]),
            expected_head: None,
            message: "Initial value".into(),
            changes: vec![Change {
                element: ElementId::from_bytes([4; 16]),
                expected: None,
                value: Some(vec![5; 4096]),
            }],
        })
        .unwrap();
    let second = repo
        .commit(&CommitRequest {
            branch: "main".into(),
            transaction: TransactionId::from_bytes([6; 16]),
            expected_head: Some(first.revision),
            message: "Empty replacement".into(),
            changes: vec![Change {
                element: ElementId::from_bytes([4; 16]),
                expected: Some(Repository::blob_id(&vec![5; 4096])),
                value: Some(vec![]),
            }],
        })
        .unwrap();
    repo.create_branch("unpublished", Some(first.revision))
        .unwrap();
    let advertisement = Advertisement {
        project,
        origin,
        branch: branch_identity(project, origin, "main"),
        name: "main".into(),
        head: Some(second.revision),
    };
    (repo, advertisement)
}
fn rehash(bytes: &mut [u8]) {
    let end = bytes.len() - 32;
    let digest = Sha256::digest(&bytes[..end]);
    bytes[end..].copy_from_slice(&digest);
}
fn backup_id(repository: &Repository) -> ContentId {
    repository
        .write_backup(&mut Vec::new(), ExchangeLimits::default().maintenance)
        .unwrap()
        .snapshot
}
#[test]
fn complete_round_trip_is_deterministic_explicit_and_drops_private_staging() {
    let dir = tempfile::tempdir().unwrap();
    let (mut repo, advertisement) = fixture(&dir.path().join("source"));
    let initial = backup_id(&repo);
    let limits = ExchangeLimits::default();
    let first = write_bundle(
        &mut repo,
        std::slice::from_ref(&advertisement),
        &dir.path().join("one.bundle"),
        dir.path(),
        limits,
    )
    .unwrap();
    let second = write_bundle(
        &mut repo,
        std::slice::from_ref(&advertisement),
        &dir.path().join("two.bundle"),
        dir.path(),
        limits,
    )
    .unwrap();
    assert_eq!(first.checksum, second.checksum);
    assert_eq!(first.backup_snapshot, initial);
    assert_eq!(initial, backup_id(&repo));
    assert_eq!(first.advertisements, 1); // Other physical refs are not advertised.
    assert_eq!(first.verification.branches, 2);
    assert_eq!(first.verification.revisions, 2);
    assert_eq!(first.verification.transactions, 2);
    let before = fs::read_dir(dir.path()).unwrap().count();
    let staged = stage_bundle(&dir.path().join("one.bundle"), dir.path(), limits).unwrap();
    assert_eq!(staged.advertisements(), &[advertisement]);
    assert_eq!(staged.project(), repo.project());
    assert_eq!(staged.checksum(), first.checksum);
    assert_eq!(staged.report().backup_snapshot, initial);
    assert_eq!(
        staged.report().bytes,
        fs::metadata(dir.path().join("one.bundle")).unwrap().len()
    );
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), before + 1);
    drop(staged);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), before);
}
#[test]
fn corrupt_outer_and_inner_checksums_and_trailing_or_truncated_data_fail() {
    let dir = tempfile::tempdir().unwrap();
    let (mut repo, advertisement) = fixture(&dir.path().join("source"));
    let bundle = dir.path().join("source.bundle");
    write_bundle(
        &mut repo,
        &[advertisement],
        &bundle,
        dir.path(),
        ExchangeLimits::default(),
    )
    .unwrap();
    let original = fs::read(&bundle).unwrap();
    let header = u64::from_be_bytes(original[8..16].try_into().unwrap()) as usize;
    for mode in 0..5 {
        let mut bytes = original.clone();
        match mode {
            0 => bytes[16 + header + 50] ^= 1,
            1 => {
                let last_payload = bytes.len() - 33;
                bytes[last_payload] ^= 1;
                rehash(&mut bytes);
            }
            2 => {
                bytes.push(0);
            }
            3 => {
                bytes.truncate(bytes.len() - 1);
            }
            _ => {
                bytes.truncate(15);
            }
        }
        let path = dir.path().join(format!("bad-{mode}"));
        fs::write(&path, bytes).unwrap();
        let before = fs::read_dir(dir.path()).unwrap().count();
        assert!(stage_bundle(&path, dir.path(), ExchangeLimits::default()).is_err());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), before);
    }
}
#[test]
fn unknown_profiles_noncanonical_headers_and_oversized_lengths_fail() {
    let dir = tempfile::tempdir().unwrap();
    let (mut repo, advertisement) = fixture(&dir.path().join("source"));
    let bundle = dir.path().join("source.bundle");
    write_bundle(
        &mut repo,
        &[advertisement],
        &bundle,
        dir.path(),
        ExchangeLimits::default(),
    )
    .unwrap();
    let original = fs::read(&bundle).unwrap();
    for mode in 0..4 {
        let mut bytes = original.clone();
        match mode {
            0 => bytes[6] = 2,
            1 => {
                let index = bytes
                    .windows(11)
                    .position(|w| w == b"\"profile\":1")
                    .unwrap();
                bytes[index + 10] = b'2';
                rehash(&mut bytes);
            }
            2 => bytes[8..16].copy_from_slice(&u64::MAX.to_be_bytes()),
            _ => {
                let size = u64::from_be_bytes(bytes[8..16].try_into().unwrap()) as usize;
                let header: serde_json::Value =
                    serde_json::from_slice(&bytes[16..16 + size]).unwrap();
                let mut encoded = serde_json::to_vec(&header).unwrap();
                encoded.push(b' ');
                let mut changed = bytes[..8].to_vec();
                changed.extend_from_slice(&(encoded.len() as u64).to_be_bytes());
                changed.extend(encoded);
                changed.extend_from_slice(&bytes[16 + size..]);
                bytes = changed;
                rehash(&mut bytes);
            }
        }
        let path = dir.path().join(format!("bad-{mode}"));
        fs::write(&path, bytes).unwrap();
        assert!(stage_bundle(&path, dir.path(), ExchangeLimits::default()).is_err());
    }
}
#[test]
fn explicit_limits_apply_before_publishing_or_staging_large_fields() {
    let dir = tempfile::tempdir().unwrap();
    let (mut repo, advertisement) = fixture(&dir.path().join("source"));
    let bundle = dir.path().join("source.bundle");
    write_bundle(
        &mut repo,
        std::slice::from_ref(&advertisement),
        &bundle,
        dir.path(),
        ExchangeLimits::default(),
    )
    .unwrap();
    for mode in 0..4 {
        let mut limits = ExchangeLimits::default();
        match mode {
            0 => limits.max_metadata_bytes = 1,
            1 => limits.max_bundle_bytes = 100,
            2 => limits.catalog.max_advertisements = 0,
            _ => limits.maintenance.max_bytes = 100,
        }
        assert!(stage_bundle(&bundle, dir.path(), limits).is_err());
        let path = dir.path().join(format!("limited-{mode}"));
        assert!(
            write_bundle(
                &mut repo,
                std::slice::from_ref(&advertisement),
                &path,
                dir.path(),
                limits
            )
            .is_err()
        );
        assert!(!path.exists());
    }
}
#[test]
fn missing_heads_foreign_projects_duplicates_and_signed_profiles_are_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let (mut repo, advertisement) = fixture(&dir.path().join("source"));
    let mut bad_head = advertisement.clone();
    bad_head.head = Some(ContentId::hash(b"absent revision"));
    let mut foreign = advertisement.clone();
    foreign.project = ProjectId::from_bytes([9; 16]);
    foreign.branch = branch_identity(foreign.project, foreign.origin, &foreign.name);
    for (index, ads) in [
        vec![bad_head],
        vec![foreign],
        vec![advertisement.clone(), advertisement.clone()],
    ]
    .into_iter()
    .enumerate()
    {
        let path = dir.path().join(format!("invalid-{index}"));
        assert!(
            write_bundle(
                &mut repo,
                &ads,
                &path,
                dir.path(),
                ExchangeLimits::default()
            )
            .is_err()
        );
        assert!(!path.exists());
    }
    repo.enable_authority_journal().unwrap();
    assert!(
        write_bundle(
            &mut repo,
            &[advertisement],
            &dir.path().join("signed"),
            dir.path(),
            ExchangeLimits::default()
        )
        .is_err()
    );
}
#[test]
fn existing_destinations_are_preserved_and_nonregular_sources_fail() {
    let dir = tempfile::tempdir().unwrap();
    let (mut repo, advertisement) = fixture(&dir.path().join("source"));
    let destination = dir.path().join("existing");
    fs::write(&destination, b"keep me").unwrap();
    assert!(
        write_bundle(
            &mut repo,
            &[advertisement],
            &destination,
            dir.path(),
            ExchangeLimits::default()
        )
        .is_err()
    );
    assert_eq!(fs::read(&destination).unwrap(), b"keep me");
    assert!(stage_bundle(dir.path(), dir.path(), ExchangeLimits::default()).is_err());
}

#[derive(serde::Serialize, serde::Deserialize)]
struct HeaderFixture {
    profile: u16,
    project: ProjectId,
    advertisements: Vec<Advertisement>,
    payload_bytes: u64,
    backup_snapshot: ContentId,
}
fn encoded_bundle(header: &HeaderFixture, payload: &[u8]) -> Vec<u8> {
    let encoded = serde_json::to_vec(header).unwrap();
    let mut bytes = b"GBEXCH\x01\0".to_vec();
    bytes.extend_from_slice(&(encoded.len() as u64).to_be_bytes());
    bytes.extend(encoded);
    bytes.extend_from_slice(payload);
    let digest = Sha256::digest(&bytes);
    bytes.extend_from_slice(&digest);
    bytes
}
#[test]
fn coherent_metadata_tampering_cannot_bypass_source_profile_project_or_head_checks() {
    let dir = tempfile::tempdir().unwrap();
    let (repo, advertisement) = fixture(&dir.path().join("source"));
    let mut payload = Vec::new();
    let backup = repo
        .write_backup(&mut payload, ExchangeLimits::default().maintenance)
        .unwrap();
    for mode in 0..4 {
        let mut header = HeaderFixture {
            profile: 1,
            project: repo.project(),
            advertisements: vec![advertisement.clone()],
            payload_bytes: payload.len() as u64,
            backup_snapshot: backup.snapshot,
        };
        match mode {
            0 => header.advertisements[0].head = Some(ContentId::hash(b"missing")),
            1 => header.advertisements[0].head = Some(Repository::blob_id(&[])),
            2 => {
                header.project = ProjectId::from_bytes([9; 16]);
                header.advertisements[0].project = header.project;
                header.advertisements[0].branch =
                    branch_identity(header.project, advertisement.origin, &advertisement.name);
            }
            _ => header.advertisements.push(advertisement.clone()),
        }
        let path = dir.path().join(format!("coherent-{mode}"));
        fs::write(&path, encoded_bundle(&header, &payload)).unwrap();
        assert!(stage_bundle(&path, dir.path(), ExchangeLimits::default()).is_err());
    }
    repo.enable_authority_journal().unwrap();
    payload.clear();
    let backup = repo
        .write_backup(&mut payload, ExchangeLimits::default().maintenance)
        .unwrap();
    let header = HeaderFixture {
        profile: 1,
        project: repo.project(),
        advertisements: vec![advertisement],
        payload_bytes: payload.len() as u64,
        backup_snapshot: backup.snapshot,
    };
    let path = dir.path().join("non-draft");
    fs::write(&path, encoded_bundle(&header, &payload)).unwrap();
    assert!(stage_bundle(&path, dir.path(), ExchangeLimits::default()).is_err());
}
