// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
#![cfg(all(feature = "native", not(target_family = "wasm")))]
use bimv_core::{
    Change, CommitRequest, ContentId, ElementId, MaintenanceLimits, MergeCommitRequest,
    MergeParentLimits, NodeId, ProjectId, Repository, TransactionId,
};
use bimv_exchange::{
    ExchangeLimits, ImportRequest, PublishRequest, catalog_status, export, import, initialize,
    list, publish, stage_bundle,
};
use sha2::{Digest, Sha256};
use std::{fs, path::Path};
fn tx(value: u8) -> TransactionId {
    TransactionId::from_bytes([value; 16])
}
fn key(value: u8) -> ElementId {
    ElementId::from_bytes([value; 16])
}
fn empty(path: &Path) -> Repository {
    Repository::create(path, ProjectId::from_bytes([121; 16])).unwrap()
}
fn witness(path: &Path) -> Vec<u8> {
    fs::read(path.join(".bimv-storage/witness.json")).unwrap()
}
fn archive(repo: &Repository) -> Vec<u8> {
    let mut bytes = Vec::new();
    repo.write_backup(&mut bytes, MaintenanceLimits::default())
        .unwrap();
    bytes
}
fn merged(path: &Path) -> (Repository, ContentId, ContentId, ContentId) {
    let repo = empty(path);
    let base = repo
        .commit(&CommitRequest {
            branch: "main".into(),
            transaction: tx(1),
            expected_head: None,
            changes: vec![Change {
                element: key(1),
                expected: None,
                value: Some(vec![1]),
            }],
            message: "Exchange base".into(),
        })
        .unwrap()
        .revision;
    repo.create_branch("other", Some(base)).unwrap();
    repo.upgrade_merge_dag(MaintenanceLimits::default())
        .unwrap();
    let theirs = repo
        .commit(&CommitRequest {
            branch: "other".into(),
            transaction: tx(2),
            expected_head: Some(base),
            changes: vec![Change {
                element: key(2),
                expected: None,
                value: Some(vec![2]),
            }],
            message: "Additional parent".into(),
        })
        .unwrap()
        .revision;
    let ours = repo
        .commit(&CommitRequest {
            branch: "main".into(),
            transaction: tx(3),
            expected_head: Some(base),
            changes: vec![Change {
                element: key(3),
                expected: None,
                value: Some(vec![3]),
            }],
            message: "First parent".into(),
        })
        .unwrap()
        .revision;
    let request = MergeCommitRequest {
        branch: "main".into(),
        transaction: tx(4),
        expected_head: ours,
        additional_parents: vec![theirs],
        changes: vec![Change {
            element: key(2),
            expected: None,
            value: Some(vec![2]),
        }],
        message: "Joined history".into(),
    };
    let proof = repo
        .prepare_merge_parents(ours, &[theirs], MergeParentLimits::default())
        .unwrap();
    let result = repo.commit_merge(&request, &proof).unwrap().revision;
    drop(proof);
    (repo, ours, theirs, result)
}
#[test]
fn dag_advertisements_forward_unchanged_and_old_targets_require_explicit_upgrade() {
    let directory = tempfile::tempdir().unwrap();
    let limits = ExchangeLimits::default();
    let source_path = directory.path().join("source");
    let (mut source, ours, theirs, result) = merged(&source_path);
    let catalog = initialize(&mut source, tx(10), limits).unwrap();
    let publication = publish(
        &mut source,
        &PublishRequest {
            branch: "main".into(),
            origin: NodeId::from_bytes([122; 16]),
            expected_head: Some(result),
            expected_catalog_head: catalog.head,
            transaction: tx(11),
        },
        limits,
    )
    .unwrap();
    let bundle = directory.path().join("dag.bundle");
    let exported = export(&mut source, &bundle, directory.path(), limits).unwrap();
    assert_eq!(&fs::read(&bundle).unwrap()[..8], b"GBEXCH\x02\0");
    let staged = stage_bundle(&bundle, directory.path(), limits).unwrap();
    assert_eq!(
        staged.advertisements(),
        std::slice::from_ref(&publication.advertisement)
    );
    assert_eq!(staged.report().verification.merge_revisions, 1);
    drop(staged);
    let target_path = directory.path().join("target");
    let mut target = empty(&target_path);
    let target_catalog = initialize(&mut target, tx(12), limits).unwrap();
    let request = ImportRequest {
        transaction: tx(13),
        expected_catalog_head: target_catalog.head,
        expected_bundle: Some(exported.checksum),
    };
    let before = archive(&target);
    let floor = witness(&target_path);
    assert!(import(&mut target, &bundle, directory.path(), &request, limits).is_err());
    assert_eq!(archive(&target), before);
    assert_eq!(witness(&target_path), floor);
    target
        .upgrade_merge_dag(MaintenanceLimits::default())
        .unwrap();
    let received = import(&mut target, &bundle, directory.path(), &request, limits).unwrap();
    assert_eq!(received.advertisements_added, 1);
    assert_eq!(
        target.bounded_revision_envelope(result).unwrap().parents(),
        &[ours, theirs]
    );
    assert_eq!(
        target.head("main").unwrap(),
        None,
        "intake must not move a local model branch"
    );
    let page = list(&target, None, 100, limits).unwrap();
    assert_eq!(
        page.items.as_slice(),
        std::slice::from_ref(&publication.advertisement)
    );
    let forwarded = directory.path().join("forwarded.bundle");
    export(&mut target, &forwarded, directory.path(), limits).unwrap();
    let source_catalog = catalog_status(&source, limits).unwrap();
    let back = import(
        &mut source,
        &forwarded,
        directory.path(),
        &ImportRequest {
            transaction: tx(14),
            expected_catalog_head: source_catalog.head,
            expected_bundle: None,
        },
        limits,
    )
    .unwrap();
    assert_eq!(back.advertisements_added, 0);
    let roundtrip = directory.path().join("roundtrip.bundle");
    export(&mut source, &roundtrip, directory.path(), limits).unwrap();
    let current = catalog_status(&target, limits).unwrap();
    let fixed = import(
        &mut target,
        &roundtrip,
        directory.path(),
        &ImportRequest {
            transaction: tx(15),
            expected_catalog_head: current.head,
            expected_bundle: None,
        },
        limits,
    )
    .unwrap();
    assert_eq!(fixed.advertisements_added, 0);
    assert_eq!(fixed.intake.objects_inserted, 0);
    assert_eq!(fixed.intake.transactions_inserted, 0);
    assert_eq!(
        list(&target, None, 100, limits).unwrap().items,
        [publication.advertisement]
    );
}
#[test]
fn capability_header_cannot_be_downgraded_even_after_rehashing_transport() {
    let directory = tempfile::tempdir().unwrap();
    let limits = ExchangeLimits::default();
    let (mut source, _, _, _) = merged(&directory.path().join("source"));
    initialize(&mut source, tx(20), limits).unwrap();
    let bundle = directory.path().join("source.bundle");
    export(&mut source, &bundle, directory.path(), limits).unwrap();
    let original = fs::read(&bundle).unwrap();
    let length = u64::from_be_bytes(original[8..16].try_into().unwrap()) as usize;
    for change_header in [false, true] {
        let mut bytes = original.clone();
        bytes[..8].copy_from_slice(b"GBEXCH\x01\0");
        if change_header {
            let mut header: serde_json::Value =
                serde_json::from_slice(&bytes[16..16 + length]).unwrap();
            header["profile"] = 1.into();
            // Preserve the original typed JSON field order when changing this one scalar.
            let old = std::str::from_utf8(&original[16..16 + length]).unwrap();
            let encoded = old.replacen("\"profile\":2", "\"profile\":1", 1);
            assert_eq!(encoded.len(), length);
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&encoded).unwrap(),
                header
            );
            bytes[16..16 + length].copy_from_slice(encoded.as_bytes());
        }
        let end = bytes.len() - 32;
        let digest = Sha256::digest(&bytes[..end]);
        bytes[end..].copy_from_slice(&digest);
        let tampered = directory
            .path()
            .join(format!("downgraded-{change_header}.bundle"));
        fs::write(&tampered, &bytes).unwrap();
        assert!(stage_bundle(&tampered, directory.path(), limits).is_err());
    }
    // A genuinely old bundle remains consumable by an explicitly DAG-capable target.
    let mut old = empty(&directory.path().join("old"));
    let old_catalog = initialize(&mut old, tx(21), limits).unwrap();
    let legacy = directory.path().join("legacy.bundle");
    export(&mut old, &legacy, directory.path(), limits).unwrap();
    assert_eq!(&fs::read(&legacy).unwrap()[..8], b"GBEXCH\x01\0");
    let mut target = empty(&directory.path().join("new"));
    target
        .upgrade_merge_dag(MaintenanceLimits::default())
        .unwrap();
    let current = initialize(&mut target, tx(22), limits).unwrap();
    import(
        &mut target,
        &legacy,
        directory.path(),
        &ImportRequest {
            transaction: tx(23),
            expected_catalog_head: current.head,
            expected_bundle: None,
        },
        limits,
    )
    .unwrap();
    assert!(target.supports_merge_dag().unwrap());
    assert!(target.bounded_revision(old_catalog.head).is_ok());
}

#[test]
fn coherent_extra_catalog_parent_is_rejected_by_typed_audits_without_mutation() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source");
    let (mut repository, _, _, model) = merged(&path);
    let limits = ExchangeLimits::default();
    let catalog = initialize(&mut repository, tx(30), limits).unwrap();
    let clean_bundle = directory.path().join("clean.bundle");
    let clean = export(&mut repository, &clean_bundle, directory.path(), limits).unwrap();
    let request = MergeCommitRequest {
        branch: bimv_exchange::CATALOG_BRANCH.into(),
        transaction: tx(31),
        expected_head: catalog.head,
        additional_parents: vec![model],
        changes: vec![],
        message: "Structurally valid extra catalog parent".into(),
    };
    let proof = repository
        .prepare_merge_parents(catalog.head, &[model], MergeParentLimits::default())
        .unwrap();
    let forged = repository.commit_merge(&request, &proof).unwrap().revision;
    drop(proof);
    repository.verify(MaintenanceLimits::default()).unwrap();
    assert_eq!(
        repository
            .bounded_revision_envelope(forged)
            .unwrap()
            .parents(),
        &[catalog.head, model]
    );
    assert_eq!(
        repository.bounded_revision_envelope(forged).unwrap().root(),
        repository
            .bounded_revision_envelope(catalog.head)
            .unwrap()
            .root()
    );
    let unchanged_archive = archive(&repository);
    let unchanged_witness = witness(&path);
    assert!(catalog_status(&repository, limits).is_err());
    assert!(list(&repository, None, 100, limits).is_err());
    assert!(
        publish(
            &mut repository,
            &PublishRequest {
                branch: "main".into(),
                origin: NodeId::from_bytes([123; 16]),
                expected_head: Some(model),
                expected_catalog_head: forged,
                transaction: tx(32),
            },
            limits,
        )
        .is_err()
    );
    assert!(
        import(
            &mut repository,
            &clean_bundle,
            directory.path(),
            &ImportRequest {
                transaction: tx(33),
                expected_catalog_head: forged,
                expected_bundle: Some(clean.checksum),
            },
            limits,
        )
        .is_err()
    );
    let rejected_export = directory.path().join("rejected.bundle");
    assert!(export(&mut repository, &rejected_export, directory.path(), limits).is_err());
    assert!(!rejected_export.exists());
    assert_eq!(repository.head("main").unwrap(), Some(model));
    assert_eq!(
        repository.head(bimv_exchange::CATALOG_BRANCH).unwrap(),
        Some(forged)
    );
    assert_eq!(archive(&repository), unchanged_archive);
    assert_eq!(witness(&path), unchanged_witness);
    repository.verify(MaintenanceLimits::default()).unwrap();
}
