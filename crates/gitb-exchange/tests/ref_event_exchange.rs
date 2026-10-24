// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
#![cfg(all(feature = "native", not(target_family = "wasm")))]

use gitb_core::{MaintenanceLimits, ProjectId, Repository};
use gitb_exchange::{ExchangeLimits, stage_bundle, write_bundle};
use sha2::{Digest, Sha256};
use std::{fs, path::Path};

fn archive(repository: &Repository) -> Vec<u8> {
    let mut bytes = Vec::new();
    repository
        .write_backup(&mut bytes, MaintenanceLimits::default())
        .unwrap();
    bytes
}
fn witness(path: &Path) -> Vec<u8> {
    fs::read(path.join(".gitb-storage/witness.json")).unwrap()
}
fn change_profile(raw: &[u8], magic: u8, profile: u8) -> Vec<u8> {
    let mut changed = raw.to_vec();
    changed[6] = magic;
    let length = u64::from_be_bytes(changed[8..16].try_into().unwrap()) as usize;
    let field = b"{\"profile\":";
    assert_eq!(&changed[16..16 + field.len()], field);
    assert!(changed[16 + field.len()].is_ascii_digit());
    changed[16 + field.len()] = b'0' + profile;
    let _: serde_json::Value = serde_json::from_slice(&changed[16..16 + length]).unwrap();
    let end = changed.len() - 32;
    let checksum = Sha256::digest(&changed[..end]);
    changed[end..].copy_from_slice(&checksum);
    changed
}

#[test]
fn profile_three_cannot_claim_plain_or_dag_payload_even_with_valid_outer_checksum() {
    for dag in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("source");
        let mut repository = Repository::create(&path, ProjectId::from_bytes([77; 16])).unwrap();
        if dag {
            repository
                .upgrade_merge_dag(MaintenanceLimits::default())
                .unwrap();
        }
        let before = archive(&repository);
        let floor = witness(&path);
        let bundle = directory.path().join("original.bundle");
        let limits = ExchangeLimits::default();
        write_bundle(&mut repository, &[], &bundle, directory.path(), limits).unwrap();
        let valid = stage_bundle(&bundle, directory.path(), limits).unwrap();
        drop(valid);
        let raw = fs::read(&bundle).unwrap();
        assert_eq!(
            &raw[..8],
            if dag {
                b"GBEXCH\x02\0"
            } else {
                b"GBEXCH\x01\0"
            }
        );
        let altered = directory.path().join("altered.bundle");
        fs::write(&altered, change_profile(&raw, 3, 3)).unwrap();
        let error = match stage_bundle(&altered, directory.path(), limits) {
            Ok(_) => panic!("profile three must retain reference-event capability in its payload"),
            Err(error) => error,
        };
        assert!(
            error.to_string().contains("payload capability mismatch"),
            "{error}"
        );
        assert_eq!(archive(&repository), before);
        assert_eq!(witness(&path), floor);
    }
}

#[test]
fn new_outer_magic_and_header_profile_must_match_before_restore() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source");
    let mut repository = Repository::create(&path, ProjectId::from_bytes([78; 16])).unwrap();
    let bundle = directory.path().join("original.bundle");
    let limits = ExchangeLimits::default();
    write_bundle(&mut repository, &[], &bundle, directory.path(), limits).unwrap();
    let before = archive(&repository);
    let floor = witness(&path);
    let raw = fs::read(&bundle).unwrap();
    for (index, (magic, profile)) in [(3, 1), (1, 3)].into_iter().enumerate() {
        let altered = directory.path().join(format!("mismatch-{index}.bundle"));
        fs::write(&altered, change_profile(&raw, magic, profile)).unwrap();
        let error = match stage_bundle(&altered, directory.path(), limits) {
            Ok(_) => panic!("mixed exchange framing must not select a capability"),
            Err(error) => error,
        };
        assert!(
            error.to_string().contains("framing capability mismatch"),
            "{error}"
        );
        assert_eq!(archive(&repository), before);
        assert_eq!(witness(&path), floor);
    }
}
