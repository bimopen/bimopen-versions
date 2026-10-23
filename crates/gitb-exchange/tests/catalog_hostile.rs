// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
#![cfg(all(feature = "native", not(target_family = "wasm")))]
use gitb_core::{
    Change, CommitRequest, ElementId, NodeId, ProjectId, RecordReadLimits, Repository,
    TransactionId,
};
use gitb_exchange::{
    CATALOG_BRANCH, ExchangeLimits, PublishRequest, catalog_status, initialize, publish,
};

fn deleted_catalog() -> (tempfile::TempDir, Repository, ElementId, Vec<u8>) {
    let dir = tempfile::tempdir().unwrap();
    let mut repo = Repository::create(
        dir.path().join("repository"),
        ProjectId::from_bytes([1; 16]),
    )
    .unwrap();
    let limits = ExchangeLimits::default();
    let initialized = initialize(&mut repo, TransactionId::from_bytes([2; 16]), limits).unwrap();
    let model = repo
        .commit(&CommitRequest {
            branch: "main".into(),
            transaction: TransactionId::from_bytes([3; 16]),
            expected_head: None,
            message: "Model fixture".into(),
            changes: vec![Change {
                element: ElementId::from_bytes([4; 16]),
                expected: None,
                value: Some(b"model".to_vec()),
            }],
        })
        .unwrap();
    let publication = publish(
        &mut repo,
        &PublishRequest {
            branch: "main".into(),
            origin: NodeId::from_bytes([5; 16]),
            expected_head: Some(model.revision),
            expected_catalog_head: initialized.head,
            transaction: TransactionId::from_bytes([6; 16]),
        },
        limits,
    )
    .unwrap();
    let (element, value) = repo
        .records(publication.catalog.head, RecordReadLimits::default())
        .unwrap()
        .into_iter()
        .find(|(_, value)| {
            serde_json::from_slice::<serde_json::Value>(value).unwrap()["kind"] == "Advertisement"
        })
        .unwrap();
    repo.commit(&CommitRequest {
        branch: CATALOG_BRANCH.into(),
        transaction: TransactionId::from_bytes([7; 16]),
        expected_head: Some(publication.catalog.head),
        message: "Coherent but invalid catalog deletion".into(),
        changes: vec![Change {
            element,
            expected: Some(Repository::blob_id(&value)),
            value: None,
        }],
    })
    .unwrap();
    (dir, repo, element, value)
}
#[test]
fn a_structurally_valid_deletion_cannot_hide_a_retained_catalog_observation() {
    let (_dir, repo, _, _) = deleted_catalog();
    let limits = ExchangeLimits::default();
    // Native storage remains valid. Typed catalog history must refuse the loss.
    repo.verify(limits.maintenance).unwrap();
    assert!(catalog_status(&repo, limits).is_err());
}
#[test]
fn restoring_a_deleted_advertisement_cannot_hide_invalid_intermediate_history() {
    let (_dir, repo, element, value) = deleted_catalog();
    repo.commit(&CommitRequest {
        branch: CATALOG_BRANCH.into(),
        transaction: TransactionId::from_bytes([8; 16]),
        expected_head: repo.head(CATALOG_BRANCH).unwrap(),
        message: "Restore advertisement after invalid deletion".into(),
        changes: vec![Change {
            element,
            expected: None,
            value: Some(value),
        }],
    })
    .unwrap();
    let limits = ExchangeLimits::default();
    repo.verify(limits.maintenance).unwrap();
    assert!(catalog_status(&repo, limits).is_err());
}
