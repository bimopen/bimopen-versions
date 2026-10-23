// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Actual process termination at protected commit boundaries, test builds only.
use crate::native_write::recovery_fault::{self, Boundary};
use crate::{
    Change, CommitRequest, ContentId, ElementId, PreparedActualState, PreparedRecoveryLimits,
    ProjectId, RecoveryLimits, Repository, TransactionId,
};
use std::{collections::BTreeMap, fs, path::Path, process::Command};
fn request(second: bool, head: Option<ContentId>) -> CommitRequest {
    CommitRequest {
        branch: "main".into(),
        transaction: TransactionId::from_bytes([if second { 2 } else { 1 }; 16]),
        expected_head: head,
        changes: vec![Change {
            element: ElementId::from_bytes([3; 16]),
            expected: second.then(|| Repository::blob_id(b"prior")),
            value: Some(if second {
                b"proposed".to_vec()
            } else {
                b"prior".to_vec()
            }),
        }],
        message: "Pending recovery process boundary".into(),
    }
}
fn boundary(name: &str) -> Boundary {
    match name {
        "prepared" | "prepared_ancestor_image" | "prepared_slot" | "prepared_checksum" => {
            Boundary::Prepared
        }
        "native" => Boundary::NativeCommitted,
        "completed" => Boundary::Completed,
        _ => panic!("unknown worker boundary"),
    }
}
#[test]
#[ignore = "process worker explicitly invoked by pending storage boundary parent"]
fn worker() {
    let path = std::env::var_os("GITB_PENDING_CRASH_ROOT").expect("worker path");
    let name = std::env::var("GITB_PENDING_CRASH_BOUNDARY").expect("worker phase");
    let initial = std::env::var("GITB_PENDING_CRASH_INITIAL").unwrap() == "true";
    if initial {
        recovery_fault::arm(boundary(&name));
    }
    let repository = Repository::create(
        Path::new(&path).join("source"),
        ProjectId::from_bytes([7; 16]),
    )
    .unwrap();
    fs::copy(
        Path::new(&path).join("source/repository.redb"),
        Path::new(&path).join("ancestor.redb"),
    )
    .unwrap();
    let first = repository.commit(&request(false, None)).unwrap();
    recovery_fault::arm(boundary(&name));
    repository
        .commit(&request(true, Some(first.revision)))
        .unwrap();
    panic!("armed boundary did not terminate process");
}
fn evidence(path: &Path) -> BTreeMap<String, ContentId> {
    fn visit(root: &Path, at: &Path, result: &mut BTreeMap<String, ContentId>) {
        for item in fs::read_dir(at).unwrap() {
            let path = item.unwrap().path();
            if path.is_dir() {
                visit(root, &path, result);
            } else {
                result.insert(
                    path.strip_prefix(root)
                        .unwrap()
                        .to_string_lossy()
                        .into_owned(),
                    ContentId::hash(&fs::read(&path).unwrap()),
                );
            }
        }
    }
    let mut result = BTreeMap::new();
    visit(path, path, &mut result);
    result
}
#[test]
fn real_prepared_and_native_commit_exits_are_explicitly_classified_and_never_modify_source() {
    for initial in [false, true] {
        for phase in [
            "prepared",
            "native",
            "completed",
            "prepared_ancestor_image",
            "prepared_slot",
            "prepared_checksum",
        ] {
            if initial && phase.starts_with("prepared_") {
                continue;
            }
            let temporary = tempfile::tempdir().unwrap();
            let status = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "storage_pending_crash::worker",
                    "--ignored",
                    "--nocapture",
                ])
                .env("GITB_PENDING_CRASH_ROOT", temporary.path())
                .env("GITB_PENDING_CRASH_BOUNDARY", phase)
                .env("GITB_PENDING_CRASH_INITIAL", initial.to_string())
                .status()
                .unwrap();
            assert_eq!(status.code(), Some(87));
            let source = temporary.path().join("source");
            if phase == "prepared_ancestor_image" {
                fs::copy(
                    temporary.path().join("ancestor.redb"),
                    source.join("repository.redb"),
                )
                .unwrap();
            } else if matches!(phase, "prepared_slot" | "prepared_checksum") {
                use std::io::{Read, Seek, SeekFrom, Write};
                let mut file = fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(source.join("repository.redb"))
                    .unwrap();
                let mut header = [0; 320];
                file.read_exact(&mut header).unwrap();
                assert_eq!(&header[..9], b"redb\x1a\x0a\xa9\x0d\x0a");
                // Exactly pinned redb4.3 test-only corruption, never production parsing.
                let offset = if phase == "prepared_slot" {
                    9
                } else {
                    64 + usize::from(header[9] & 1) * 128 + 112
                };
                let flip = if phase == "prepared_slot" { 1 } else { 0xff };
                file.seek(SeekFrom::Start(offset as u64)).unwrap();
                file.write_all(&[header[offset] ^ flip]).unwrap();
                file.sync_all().unwrap();
            }
            let before = evidence(&source);
            let destination = temporary.path().join("result");
            if phase == "completed" {
                assert!(
                    Repository::prepare_storage_recovery(
                        &source,
                        PreparedRecoveryLimits::default()
                    )
                    .is_err()
                );
                let (recovered, _) = Repository::recover_completed_storage(
                    &source,
                    &destination,
                    RecoveryLimits::default(),
                )
                .unwrap();
                assert_eq!(recovered.head("main").unwrap().is_none(), initial);
            } else {
                assert!(Repository::open(&source).is_err());
                let prepared = Repository::prepare_storage_recovery(
                    &source,
                    PreparedRecoveryLimits::default(),
                )
                .unwrap();
                if phase == "prepared_ancestor_image" {
                    assert_eq!(prepared.summary().actual, PreparedActualState::Ancestor);
                } else if matches!(phase, "prepared_slot" | "prepared_checksum") {
                    assert!(matches!(
                        prepared.summary().actual,
                        PreparedActualState::Prior
                            | PreparedActualState::Ancestor
                            | PreparedActualState::Unavailable
                    ));
                } else {
                    let expected = if phase == "native" {
                        PreparedActualState::Proposed
                    } else if initial {
                        PreparedActualState::EmptyGenesis
                    } else {
                        PreparedActualState::Prior
                    };
                    assert_eq!(prepared.summary().actual, expected);
                }
                let proposed = prepared.proposed_repository().head("main").unwrap();
                if !initial {
                    assert!(
                        prepared
                            .proposed_repository()
                            .commit(&request(false, None))
                            .is_err()
                    );
                }
                let confirmation = prepared.summary().confirmation;
                let (recovered, _) = prepared
                    .publish_proposed(&destination, confirmation)
                    .unwrap();
                assert_eq!(recovered.head("main").unwrap(), proposed);
                if !initial {
                    let latest = proposed.unwrap();
                    let prior = recovered.revision(latest).unwrap().parent.unwrap();
                    assert_eq!(
                        recovered
                            .value(prior, ElementId::from_bytes([3; 16]))
                            .unwrap(),
                        Some(b"prior".to_vec())
                    );
                    assert_eq!(
                        recovered
                            .value(latest, ElementId::from_bytes([3; 16]))
                            .unwrap(),
                        Some(b"proposed".to_vec())
                    );
                    assert!(
                        recovered
                            .commit(&request(true, Some(prior)))
                            .unwrap()
                            .replayed
                    );
                }
            }
            assert_eq!(evidence(&source), before);
        }
    }
}
