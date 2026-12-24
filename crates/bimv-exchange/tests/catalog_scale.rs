// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
#![cfg(all(feature = "native", not(target_family = "wasm")))]

use bimv_core::{
    Change, CommitRequest, ElementId, Error, NodeId, ProjectId, Repository, TransactionId,
};
use bimv_exchange::{
    BranchObservation, CATALOG_BRANCH, ExchangeLimits, PublishRequest, catalog_status, initialize,
    list, publish, publish_batch,
};
use std::{collections::BTreeMap, path::Path, time::Instant};

const ADVERTISEMENT_CEILING: usize = 10_000;

fn id_bytes(value: u64) -> [u8; 16] {
    let mut bytes = [0; 16];
    bytes[..8].copy_from_slice(&value.to_be_bytes());
    bytes[8..].copy_from_slice(&(!value).to_be_bytes());
    bytes
}

fn create(path: &Path) -> Repository {
    let repository = Repository::create(path, ProjectId::from_bytes([1; 16])).unwrap();
    repository
        .commit(&CommitRequest {
            branch: "main".into(),
            transaction: TransactionId::from_bytes(id_bytes(1)),
            expected_head: None,
            message: "Catalog scale fixture".into(),
            changes: vec![Change {
                element: ElementId::from_bytes([1; 16]),
                expected: None,
                value: Some(vec![1]),
            }],
        })
        .unwrap();
    repository
}

/// Explicit release qualification for the configured maximum catalog size.
/// Run with `cargo test --release -p bimv-exchange --test catalog_scale
/// -- --ignored --exact publishes_the_default_advertisement_ceiling`.
#[test]
#[ignore = "explicit release scale qualification at the default catalog ceiling"]
fn publishes_the_default_advertisement_ceiling() {
    qualify_catalog_publication(1);
}

#[test]
#[ignore = "explicit release scale qualification at the default catalog ceiling"]
fn publishes_the_default_advertisement_ceiling_in_batches() {
    qualify_catalog_publication(100);
}

fn qualify_catalog_publication(batch_size: usize) {
    let directory = tempfile::tempdir().unwrap();
    let repository_path = directory.path().join("repository");
    let mut repository = create(&repository_path);
    let limits = ExchangeLimits::default();
    assert_eq!(limits.catalog.max_advertisements, ADVERTISEMENT_CEILING);
    let mut catalog_head = initialize(
        &mut repository,
        TransactionId::from_bytes(id_bytes(2)),
        limits,
    )
    .unwrap()
    .head;
    let model_head = repository.head("main").unwrap().unwrap();
    let mut expected = BTreeMap::new();

    let publication_started = Instant::now();
    for start in (0..ADVERTISEMENT_CEILING).step_by(batch_size) {
        let end = (start + batch_size).min(ADVERTISEMENT_CEILING);
        let transaction = TransactionId::from_bytes(id_bytes(start as u64 + 3));
        if batch_size == 1 {
            let report = publish(
                &mut repository,
                &PublishRequest {
                    branch: "main".into(),
                    origin: NodeId::from_bytes(id_bytes(start as u64 + 1)),
                    expected_head: Some(model_head),
                    expected_catalog_head: catalog_head,
                    transaction,
                },
                limits,
            )
            .unwrap();
            assert_eq!(report.catalog.advertisements, end as u64);
            assert!(!report.receipt.unwrap().replayed);
            assert!(
                expected
                    .insert(report.advertisement.id(), report.advertisement)
                    .is_none()
            );
            catalog_head = report.catalog.head;
        } else {
            let observations: Vec<_> = (start..end)
                .map(|ordinal| BranchObservation {
                    branch: "main".into(),
                    origin: NodeId::from_bytes(id_bytes(ordinal as u64 + 1)),
                    expected_head: Some(model_head),
                })
                .collect();
            let report = publish_batch(
                &mut repository,
                &observations,
                catalog_head,
                transaction,
                limits,
            )
            .unwrap();
            assert_eq!(report.catalog.advertisements, end as u64);
            assert!(!report.receipt.unwrap().replayed);
            assert_eq!(report.advertisements.len(), observations.len());
            for (ad, observation) in report.advertisements.into_iter().zip(observations) {
                assert_eq!(ad.origin, observation.origin);
                assert_eq!(ad.head, observation.expected_head);
                assert_eq!(ad.name, observation.branch);
                assert!(expected.insert(ad.id(), ad).is_none());
            }
            catalog_head = report.catalog.head;
        }
    }

    let publication_elapsed = publication_started.elapsed();
    let overflow_origin = NodeId::from_bytes(id_bytes(ADVERTISEMENT_CEILING as u64 + 1));
    assert!(matches!(
        publish(
            &mut repository,
            &PublishRequest {
                branch: "main".into(),
                origin: overflow_origin,
                expected_head: Some(model_head),
                expected_catalog_head: catalog_head,
                transaction: TransactionId::from_bytes(id_bytes(ADVERTISEMENT_CEILING as u64 + 3)),
            },
            limits,
        ),
        Err(Error::Limit("catalog advertisements"))
    ));

    drop(repository);
    let reopen_started = Instant::now();
    let repository = Repository::open(&repository_path).unwrap();
    let final_status = catalog_status(&repository, limits).unwrap();
    assert_eq!(final_status.head, catalog_head);
    assert_eq!(final_status.advertisements, ADVERTISEMENT_CEILING as u64);

    let reopen_elapsed = reopen_started.elapsed();
    let pagination_started = Instant::now();
    let mut collected = BTreeMap::new();
    let mut after = None;
    loop {
        let page = list(&repository, after, 1_000, limits).unwrap();
        for advertisement in page.items {
            assert!(
                collected
                    .insert(advertisement.id(), advertisement)
                    .is_none()
            );
        }
        match page.next {
            Some(cursor) => after = Some(cursor),
            None => break,
        }
    }
    let pagination_elapsed = pagination_started.elapsed();
    assert_eq!(collected, expected);
    assert_eq!(repository.head(CATALOG_BRANCH).unwrap(), Some(catalog_head));
    eprintln!(
        "catalog publications (batch size {batch_size}): {:.3} s; cold reopen and audit: {:.3} s; pagination: {:.3} s",
        publication_elapsed.as_secs_f64(),
        reopen_elapsed.as_secs_f64(),
        pagination_elapsed.as_secs_f64(),
    );
}
