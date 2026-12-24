// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
#![cfg(all(feature = "native-store", not(target_family = "wasm")))]
//! Capability migration, complete merge closure, archives and mechanical recovery.
use bimv_core::{
    BranchBinding, BranchId, Change, CommitRequest, ContentId, DomainId, ElementId,
    MaintenanceLimits, MergeCommitRequest, MergeParentLimits, ProjectId, RecoveryLimits,
    Repository, RepositoryProfile, TransactionId,
    identity::{
        crypto::{MemorySigner, Signer},
        policy::{ControlChange, PolicyState, TrustAnchor},
    },
};
use std::{fs, path::Path};
fn tx(n: u128) -> TransactionId {
    TransactionId::from_bytes(n.to_be_bytes())
}
fn key(n: u128) -> ElementId {
    ElementId::from_bytes(n.to_be_bytes())
}
fn private_directory() -> tempfile::TempDir {
    let mut builder = tempfile::Builder::new();
    builder.prefix("dag-storage-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    builder.tempdir().unwrap()
}
fn linear(path: &Path) -> (Repository, ContentId) {
    let repo = Repository::create(path, ProjectId::from_bytes([113; 16])).unwrap();
    let revision = repo
        .commit(&CommitRequest {
            branch: "main".into(),
            transaction: tx(1),
            expected_head: None,
            changes: vec![Change {
                element: key(1),
                expected: None,
                value: Some(vec![1]),
            }],
            message: "Retained linear source".into(),
        })
        .unwrap()
        .revision;
    (repo, revision)
}
fn authority_role(repo: &Repository, role: usize) {
    if role == 0 {
        return;
    }
    repo.enable_authority_journal().unwrap();
    let mut root = MemorySigner::from_seed([114; 32]);
    let domain = DomainId::from_bytes([115; 16]);
    let anchor = TrustAnchor::new(repo.project(), domain, root.public_key());
    repo.register_authority(anchor.clone()).unwrap();
    if role == 1 {
        return;
    }
    repo.enable_signed_realization(&[BranchBinding {
        name: "main".into(),
        branch: BranchId::from_bytes([116; 16]),
        domain,
    }])
    .unwrap();
    if role == 2 {
        return;
    }
    let state = PolicyState::new(anchor);
    let change = ControlChange::RequireCredentialProofs;
    let confirmation = state
        .prepare_control(change.clone(), root.public_key().credential_id())
        .digest()
        .unwrap();
    let activation = state
        .create_control(change, &mut root, confirmation)
        .unwrap();
    repo.enable_credential_lifecycle(&[activation]).unwrap();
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
fn merged(
    path: &Path,
) -> (
    Repository,
    ContentId,
    ContentId,
    ContentId,
    MergeCommitRequest,
) {
    let (repo, base) = linear(path);
    repo.create_branch("alternate", Some(base)).unwrap();
    repo.upgrade_merge_dag(MaintenanceLimits::default())
        .unwrap();
    let theirs = repo
        .commit(&CommitRequest {
            branch: "alternate".into(),
            transaction: tx(2),
            expected_head: Some(base),
            changes: vec![Change {
                element: key(2),
                expected: None,
                value: Some(vec![2]),
            }],
            message: "Additional model parent".into(),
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
            message: "Destination model parent".into(),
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
        message: "Retain both histories".into(),
    };
    let proof = repo
        .prepare_merge_parents(ours, &[theirs], MergeParentLimits::default())
        .unwrap();
    let result = repo.commit_merge(&request, &proof).unwrap().revision;
    drop(proof);
    (repo, ours, theirs, result, request)
}
#[test]
fn guarded_branch_deletion_requires_reachability_and_both_exact_heads() {
    let directory = private_directory();
    let (repo, ours, theirs, merged, _) = merged(&directory.path().join("repo"));
    repo.create_branch("unmerged", Some(ours)).unwrap();
    assert!(matches!(
        repo.delete_merged_branch("alternate", theirs, "unmerged", ours, Default::default()),
        Err(bimv_core::Error::Invalid(_))
    ));
    assert!(matches!(
        repo.delete_merged_branch("alternate", theirs, "unmerged", merged, Default::default()),
        Err(bimv_core::Error::HeadChanged)
    ));
    repo.create_branch("advanced", Some(merged)).unwrap();
    assert!(matches!(
        repo.delete_merged_branch("advanced", theirs, "main", merged, Default::default()),
        Err(bimv_core::Error::HeadChanged)
    ));
    assert_eq!(repo.head("alternate").unwrap(), Some(theirs));
    assert_eq!(repo.head("advanced").unwrap(), Some(merged));

    repo.delete_merged_branch("alternate", theirs, "main", merged, Default::default())
        .unwrap();
    assert!(matches!(
        repo.head("alternate"),
        Err(bimv_core::Error::BranchMissing(_))
    ));
    assert_eq!(repo.head("main").unwrap(), Some(merged));
    assert_eq!(repo.value(theirs, key(2)).unwrap(), Some(vec![2]));
}

#[test]
fn every_base_family_round_trips_legacy_and_explicit_v5_without_rewriting_old_ids() {
    for (role, expected) in [
        RepositoryProfile::LocalDraft,
        RepositoryProfile::AuthorityJournal,
        RepositoryProfile::SignedRealization,
        RepositoryProfile::CredentialLifecycle,
    ]
    .into_iter()
    .enumerate()
    {
        let directory = private_directory();
        let path = directory.path().join("source");
        let (repo, revision) = linear(&path);
        authority_role(&repo, role);
        let old = repo.revision(revision).unwrap();
        let legacy = archive(&repo);
        assert_eq!(
            &legacy[..8],
            &[b'B', b'V', b'B', b'A', b'C', b'K', (role + 1) as u8, 0]
        );
        let input = directory.path().join("legacy.backup");
        fs::write(&input, &legacy).unwrap();
        let (restored, _) = Repository::restore_backup(
            &input,
            directory.path().join("legacy-restored"),
            None,
            MaintenanceLimits::default(),
        )
        .unwrap();
        assert_eq!(archive(&restored), legacy);
        assert!(!restored.supports_merge_dag().unwrap());
        drop(restored);
        let prior = witness(&path);
        repo.upgrade_merge_dag(MaintenanceLimits::default())
            .unwrap();
        assert_ne!(witness(&path), prior);
        assert!(repo.supports_merge_dag().unwrap());
        assert_eq!(repo.profile().unwrap(), expected);
        assert_eq!(repo.revision(revision).unwrap(), old);
        let protected = witness(&path);
        repo.upgrade_merge_dag(MaintenanceLimits::default())
            .unwrap();
        assert_eq!(witness(&path), protected);
        let bytes = archive(&repo);
        assert_eq!(&bytes[..8], b"BVBACK\x05\0");
        assert_eq!(bytes[8], (role + 1) as u8);
        let input = directory.path().join("dag.backup");
        fs::write(&input, &bytes).unwrap();
        drop(repo);
        fs::remove_dir_all(&path).unwrap();
        let (restored, _) = Repository::restore_backup(
            &input,
            directory.path().join("dag-restored"),
            None,
            MaintenanceLimits::default(),
        )
        .unwrap();
        assert!(restored.supports_merge_dag().unwrap());
        assert_eq!(restored.profile().unwrap(), expected);
        assert_eq!(restored.revision(revision).unwrap(), old);
        assert_eq!(archive(&restored), bytes);
        drop(restored); // The path diagnostic acquires its own read-only native lock.
        assert_eq!(
            Repository::storage_status(directory.path().join("dag-restored"))
                .unwrap()
                .supports_merge_dag,
            Some(true)
        );
    }
}
#[test]
fn successive_authority_upgrades_preserve_an_existing_dag_capability() {
    let directory = private_directory();
    let (repo, _) = linear(&directory.path().join("repository"));
    repo.upgrade_merge_dag(MaintenanceLimits::default())
        .unwrap();
    authority_role(&repo, 3);
    assert!(repo.supports_merge_dag().unwrap());
    assert_eq!(
        repo.profile().unwrap(),
        RepositoryProfile::CredentialLifecycle
    );
    repo.verify(MaintenanceLimits::default()).unwrap();
}
#[test]
fn complete_merge_backup_intake_and_parent_edge_budgets_preserve_both_histories() {
    let directory = private_directory();
    let (repo, ours, theirs, result, request) = merged(&directory.path().join("source"));
    let revision = repo.bounded_revision_envelope(result).unwrap();
    assert_eq!(revision.parents(), &[ours, theirs]);
    assert!(
        repo.revision(result).is_err(),
        "a linear API must never hide the additional edge"
    );
    let report = repo.verify(MaintenanceLimits::default()).unwrap();
    assert_eq!(report.merge_revisions, 1);
    assert_eq!(report.revisions, 4);
    assert_eq!(report.revision_parent_edges, 4);
    let mut exact = MaintenanceLimits {
        max_revision_edges: 4,
        ..MaintenanceLimits::default()
    };
    repo.verify(exact).unwrap();
    exact.max_revision_edges = 3;
    assert!(repo.verify(exact).is_err());
    let stable = witness(&directory.path().join("source"));
    let failed = directory.path().join("limited.backup");
    assert!(repo.export_backup(&failed, exact).is_err());
    assert!(!failed.exists());
    assert_eq!(witness(&directory.path().join("source")), stable);
    let backup = directory.path().join("complete.backup");
    repo.export_backup(&backup, MaintenanceLimits::default())
        .unwrap();
    let (restored, _) = Repository::restore_backup(
        &backup,
        directory.path().join("restored"),
        None,
        MaintenanceLimits::default(),
    )
    .unwrap();
    assert_eq!(
        restored
            .bounded_revision_envelope(result)
            .unwrap()
            .parents(),
        &[ours, theirs]
    );
    let proof = restored
        .prepare_merge_parents(ours, &[theirs], MergeParentLimits::default())
        .unwrap();
    assert!(restored.commit_merge(&request, &proof).unwrap().replayed);
    drop(proof);
    let target_path = directory.path().join("linear-target");
    let (mut target, _) = linear(&target_path);
    let before = archive(&target);
    let floor = witness(&target_path);
    assert!(
        target
            .intake_local_draft(&repo, &[], None, MaintenanceLimits::default())
            .is_err()
    );
    assert_eq!(archive(&target), before);
    assert_eq!(witness(&target_path), floor);
    target
        .upgrade_merge_dag(MaintenanceLimits::default())
        .unwrap();
    let intake = target
        .intake_local_draft(&repo, &[], None, MaintenanceLimits::default())
        .unwrap();
    assert!(intake.objects_inserted > 0);
    assert_eq!(
        target.bounded_revision_envelope(result).unwrap().parents(),
        &[ours, theirs]
    );
    let retry = target
        .intake_local_draft(&repo, &[], None, MaintenanceLimits::default())
        .unwrap();
    assert_eq!(retry.objects_inserted, 0);
    assert_eq!(retry.transactions_inserted, 0);
}
#[test]
fn completed_recovery_replays_capability_transition_and_retains_merge_edges() {
    let directory = private_directory();
    let path = directory.path().join("source");
    let (repo, ours, theirs, result, request) = merged(&path);
    let expected = archive(&repo);
    let floor = witness(&path);
    drop(repo);
    fs::remove_file(path.join("repository.redb")).unwrap();
    let (recovered, _) = Repository::recover_completed_storage(
        &path,
        directory.path().join("recovered"),
        RecoveryLimits::default(),
    )
    .unwrap();
    assert!(recovered.supports_merge_dag().unwrap());
    assert_eq!(
        recovered
            .bounded_revision_envelope(result)
            .unwrap()
            .parents(),
        &[ours, theirs]
    );
    assert_eq!(archive(&recovered), expected);
    assert_eq!(witness(&path), floor);
    let proof = recovered
        .prepare_merge_parents(ours, &[theirs], MergeParentLimits::default())
        .unwrap();
    assert!(recovered.commit_merge(&request, &proof).unwrap().replayed);
}

#[test]
fn exact_native_capability_is_guarded_before_fresh_or_historical_writer_effects() {
    for already_retained in [false, true] {
        let directory = private_directory();
        let path = directory.path().join("source");
        let (repo, base) = linear(&path);
        let request = CommitRequest {
            branch: "main".into(),
            transaction: tx(77),
            expected_head: Some(base),
            changes: vec![Change {
                element: key(2),
                expected: None,
                value: Some(vec![2]),
            }],
            message: "Capability-bound session edit".into(),
        };
        let old = if already_retained {
            Some(
                repo.commit_in_local_draft_capability(&request, false)
                    .unwrap()
                    .revision,
            )
        } else {
            None
        };
        repo.upgrade_merge_dag(MaintenanceLimits::default())
            .unwrap();
        let stable = witness(&path);
        let head = repo.head("main").unwrap();
        assert!(matches!(
            repo.commit_in_local_draft_capability(&request, false),
            Err(bimv_core::Error::Invalid(_))
        ));
        assert_eq!(repo.head("main").unwrap(), head);
        assert_eq!(witness(&path), stable);
        let accepted = repo
            .commit_in_local_draft_capability(&request, true)
            .unwrap();
        assert_eq!(accepted.replayed, already_retained);
        if let Some(old) = old {
            assert_eq!(accepted.revision, old);
        }
        repo.verify_draft_revision(accepted.revision, &request, repo.draft_limits())
            .unwrap();
        repo.verify(MaintenanceLimits::default()).unwrap();
    }
}

#[test]
fn pinned_receipt_read_cannot_ack_a_fresh_post_upgrade_retention_for_an_old_session() {
    let directory = private_directory();
    let path = directory.path().join("source");
    let (repo, base) = linear(&path);
    let old_observation = repo.supports_merge_dag().unwrap();
    assert!(!old_observation);
    let request = CommitRequest {
        branch: "main".into(),
        transaction: tx(78),
        expected_head: Some(base),
        changes: vec![Change {
            element: key(2),
            expected: None,
            value: Some(vec![2]),
        }],
        message: "Retained after capability changed".into(),
    };
    assert!(
        repo.retained_draft_receipt_capability(&request, old_observation)
            .unwrap()
            .is_none()
    );
    repo.upgrade_merge_dag(MaintenanceLimits::default())
        .unwrap();
    let fresh = repo
        .commit_in_local_draft_capability(&request, true)
        .unwrap();
    let head = repo.head("main").unwrap();
    let stable = witness(&path);
    assert!(matches!(
        repo.retained_draft_receipt_capability(&request, old_observation),
        Err(bimv_core::Error::Invalid(_))
    ));
    let current = repo
        .retained_draft_receipt_capability(&request, true)
        .unwrap()
        .unwrap();
    assert!(current.replayed);
    assert_eq!(current.revision, fresh.revision);
    // General historical inspection retains its existing role-only contract.
    assert_eq!(
        repo.retained_draft_receipt(&request)
            .unwrap()
            .unwrap()
            .revision,
        fresh.revision
    );
    assert_eq!(repo.head("main").unwrap(), head);
    assert_eq!(witness(&path), stable);
}
