// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
#![cfg(all(feature = "native-store", not(target_family = "wasm")))]
use bimv_core::{
    Change, CommitRequest, ContentId, ElementId, Error, MaintenanceLimits, ProjectId,
    RecoveryLimits, Repository, TransactionId,
};
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Seek, SeekFrom, Write},
    path::Path,
    process::Command,
};
fn request(second: bool, first: Option<ContentId>) -> CommitRequest {
    CommitRequest {
        branch: "main".into(),
        transaction: TransactionId::from_bytes([if second { 2 } else { 1 }; 16]),
        expected_head: first,
        changes: vec![Change {
            element: ElementId::from_bytes([9; 16]),
            expected: if second {
                Some(Repository::blob_id(b"first"))
            } else {
                None
            },
            value: Some(if second {
                b"second".to_vec()
            } else {
                b"first".to_vec()
            }),
        }],
        message: "Durable model boundary".into(),
    }
}
#[test]
#[ignore = "subprocess worker invoked by explicit completed model recovery test"]
fn acknowledged_model_worker() {
    let root = std::env::var_os("BIMV_MODEL_CRASH_ROOT").expect("worker directory");
    let root = Path::new(&root);
    let repository =
        Repository::create(root.join("source"), ProjectId::from_bytes([8; 16])).unwrap();
    let first = repository.commit(&request(false, None)).unwrap().revision;
    let second = repository
        .commit(&request(true, Some(first)))
        .unwrap()
        .revision;
    let mut receipt = fs::File::create(root.join("acknowledged.json")).unwrap();
    receipt
        .write_all(&serde_json::to_vec(&[first, second]).unwrap())
        .unwrap();
    receipt.sync_all().unwrap();
    // Exit without Rust destructors; only successful API acknowledgments above
    // define which logical history must survive explicit recovery.
    std::process::exit(0);
}
fn evidence(path: &Path) -> BTreeMap<String, ContentId> {
    fn collect(root: &Path, path: &Path, output: &mut BTreeMap<String, ContentId>) {
        for entry in fs::read_dir(path).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                collect(root, &path, output);
            } else {
                output.insert(
                    path.strip_prefix(root)
                        .unwrap()
                        .to_string_lossy()
                        .into_owned(),
                    ContentId::hash(&fs::read(path).unwrap()),
                );
            }
        }
    }
    let mut result = BTreeMap::new();
    collect(path, path, &mut result);
    result
}
#[test]
fn abrupt_exit_and_unreadable_database_recover_exact_acknowledged_model_without_changing_source() {
    for damage in ["unreadable", "selected_slot_checksum"] {
        let temporary = tempfile::tempdir().unwrap();
        assert!(
            Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "acknowledged_model_worker",
                    "--ignored",
                    "--nocapture"
                ])
                .env("BIMV_MODEL_CRASH_ROOT", temporary.path())
                .status()
                .unwrap()
                .success()
        );
        let ids: Vec<ContentId> =
            serde_json::from_slice(&fs::read(temporary.path().join("acknowledged.json")).unwrap())
                .unwrap();
        let source = temporary.path().join("source");
        let mut damaged = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(source.join("repository.redb"))
            .unwrap();
        if damage == "unreadable" {
            damaged.write_all(&[0; 16]).unwrap();
        } else {
            // Test-only fault injection for the exactly pinned redb 4.3.0 layout:
            // 64-byte prefix, two 128-byte slots, 16-byte terminal checksums.
            // Production code never reads or depends on these private offsets.
            let mut header = [0; 320];
            damaged.read_exact(&mut header).unwrap();
            assert_eq!(&header[..9], b"redb\x1a\x0a\xa9\x0d\x0a");
            let offset = 64 + usize::from(header[9] & 1) * 128 + 112;
            damaged.seek(SeekFrom::Start(offset as u64)).unwrap();
            damaged.write_all(&[header[offset] ^ 0xff]).unwrap();
        }
        damaged.sync_all().unwrap();
        drop(damaged);
        let before = evidence(&source);
        assert_eq!(
            Repository::storage_status(&source).unwrap().state,
            "quarantined"
        );
        assert!(matches!(
            Repository::open(&source),
            Err(Error::StorageQuarantined(_))
        ));
        let destination = temporary.path().join("recovered");
        let (recovered, report) =
            Repository::recover_completed_storage(&source, &destination, RecoveryLimits::default())
                .unwrap();
        assert_eq!(recovered.head("main").unwrap(), Some(ids[1]));
        assert_eq!(
            recovered
                .value(ids[0], ElementId::from_bytes([9; 16]))
                .unwrap(),
            Some(b"first".to_vec())
        );
        assert_eq!(
            recovered
                .value(ids[1], ElementId::from_bytes([9; 16]))
                .unwrap(),
            Some(b"second".to_vec())
        );
        let retry = recovered.commit(&request(true, Some(ids[0]))).unwrap();
        assert!(retry.replayed);
        assert_eq!(retry.revision, ids[1]);
        assert_ne!(report.source_replica, report.destination_replica);
        assert_eq!(
            recovered
                .verify(MaintenanceLimits::default())
                .unwrap()
                .revisions,
            2
        );
        assert!(destination.join(".bimv-storage/recovery.json").is_file());
        assert_eq!(evidence(&source), before);
    }
}
