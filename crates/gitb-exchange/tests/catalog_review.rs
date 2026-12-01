// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
#![cfg(all(feature = "native", not(target_family = "wasm")))]
use gitb_core::{
    Change, CommitRequest, ContentId, ElementId, Error, NodeId, ProjectId, Repository,
    TransactionId,
};
use gitb_exchange::{
    Advertisement, CATALOG_BRANCH, ExchangeLimits, ImportRequest, PublishRequest, branch_identity,
    catalog_status, export, import, initialize, list, publish, tracking_ref, write_bundle,
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::path::Path;

fn tx(value: u8) -> TransactionId {
    TransactionId::from_bytes([value; 16])
}
fn create(path: &Path, seed: u8) -> Repository {
    let repository = Repository::create(path, ProjectId::from_bytes([1; 16])).unwrap();
    repository
        .commit(&CommitRequest {
            branch: "main".into(),
            transaction: tx(seed),
            expected_head: None,
            message: "Model fixture".into(),
            changes: vec![Change {
                element: ElementId::from_bytes([seed; 16]),
                expected: None,
                value: Some(vec![seed]),
            }],
        })
        .unwrap();
    repository
}
fn backup(repository: &Repository) -> ContentId {
    repository
        .write_backup(&mut Vec::new(), ExchangeLimits::default().maintenance)
        .unwrap()
        .snapshot
}
fn setup_publish(repository: &mut Repository, seed: u8) -> Advertisement {
    let limits = ExchangeLimits::default();
    let catalog = initialize(repository, tx(seed), limits).unwrap();
    publish(
        repository,
        &PublishRequest {
            branch: "main".into(),
            origin: NodeId::from_bytes([seed; 16]),
            expected_head: repository.head("main").unwrap(),
            expected_catalog_head: catalog.head,
            transaction: tx(seed + 1),
        },
        limits,
    )
    .unwrap()
    .advertisement
}
#[derive(Serialize)]
#[serde(tag = "kind")]
enum AdRecord {
    Advertisement { value: Advertisement },
}
fn record(advertisement: &Advertisement) -> (ElementId, Vec<u8>) {
    let mut digest = Sha256::new();
    digest.update(b"gitb/exchange/catalog/advertisement/v1\0");
    digest.update(advertisement.id().as_bytes());
    let key = ElementId::from_bytes(digest.finalize()[..16].try_into().unwrap());
    let bytes = serde_json::to_vec(&AdRecord::Advertisement {
        value: advertisement.clone(),
    })
    .unwrap();
    (key, bytes)
}
fn insert_ad(
    repository: &Repository,
    advertisement: &Advertisement,
    head: ContentId,
    transaction: u8,
) -> CommitRequest {
    let (element, value) = record(advertisement);
    let request = CommitRequest {
        branch: CATALOG_BRANCH.into(),
        transaction: tx(transaction),
        expected_head: Some(head),
        message: "Retain incoming branch observations v1".into(),
        changes: vec![Change {
            element,
            expected: None,
            value: Some(value),
        }],
    };
    repository.commit(&request).unwrap();
    request
}

#[test]
fn occupied_identical_head_without_catalog_mapping_is_not_an_import_receipt() {
    let dir = tempfile::tempdir().unwrap();
    let mut source = create(&dir.path().join("source"), 1);
    let advertisement = setup_publish(&mut source, 10);
    let path = dir.path().join("source.bundle");
    export(&mut source, &path, dir.path(), ExchangeLimits::default()).unwrap();
    let mut target = create(&dir.path().join("target"), 2);
    let catalog = initialize(&mut target, tx(20), ExchangeLimits::default()).unwrap();
    // Retain the immutable source first, without accepting an advertisement.
    let no_ads = dir.path().join("no-ads.bundle");
    write_bundle(
        &mut source,
        &[],
        &no_ads,
        dir.path(),
        ExchangeLimits::default(),
    )
    .unwrap();
    import(
        &mut target,
        &no_ads,
        dir.path(),
        &ImportRequest {
            transaction: tx(30),
            expected_catalog_head: catalog.head,
            expected_bundle: None,
        },
        ExchangeLimits::default(),
    )
    .unwrap();
    target
        .create_branch(&tracking_ref(advertisement.id()), advertisement.head)
        .unwrap();
    let before = backup(&target);
    assert!(matches!(
        import(
            &mut target,
            &path,
            dir.path(),
            &ImportRequest {
                transaction: tx(31),
                expected_catalog_head: catalog.head,
                expected_bundle: None,
            },
            ExchangeLimits::default()
        ),
        Err(Error::Integrity(_))
    ));
    assert_eq!(backup(&target), before);
    assert_eq!(
        catalog_status(&target, ExchangeLimits::default())
            .unwrap()
            .advertisements,
        0
    );
}

#[test]
fn moved_mapped_tracking_ref_refuses_reimport_without_partial_changes() {
    let dir = tempfile::tempdir().unwrap();
    let mut source = create(&dir.path().join("source"), 1);
    let advertisement = setup_publish(&mut source, 10);
    let path = dir.path().join("source.bundle");
    export(&mut source, &path, dir.path(), ExchangeLimits::default()).unwrap();
    let mut target = create(&dir.path().join("target"), 2);
    let initial = initialize(&mut target, tx(20), ExchangeLimits::default()).unwrap();
    let request = ImportRequest {
        transaction: tx(30),
        expected_catalog_head: initial.head,
        expected_bundle: None,
    };
    import(
        &mut target,
        &path,
        dir.path(),
        &request,
        ExchangeLimits::default(),
    )
    .unwrap();
    target
        .commit(&CommitRequest {
            branch: tracking_ref(advertisement.id()),
            transaction: tx(40),
            expected_head: advertisement.head,
            message: "Deliberately moved tracking reference".into(),
            changes: vec![Change {
                element: ElementId::from_bytes([40; 16]),
                expected: None,
                value: Some(vec![40]),
            }],
        })
        .unwrap();
    let before = backup(&target);
    assert!(
        import(
            &mut target,
            &path,
            dir.path(),
            &request,
            ExchangeLimits::default()
        )
        .is_err()
    );
    assert_eq!(backup(&target), before);
}

#[test]
fn exact_historical_retry_after_later_publication_returns_original_catalog_receipt() {
    let dir = tempfile::tempdir().unwrap();
    let mut source = create(&dir.path().join("source"), 1);
    setup_publish(&mut source, 10);
    let path = dir.path().join("source.bundle");
    export(&mut source, &path, dir.path(), ExchangeLimits::default()).unwrap();
    let mut target = create(&dir.path().join("target"), 2);
    let initial = initialize(&mut target, tx(20), ExchangeLimits::default()).unwrap();
    let request = ImportRequest {
        transaction: tx(30),
        expected_catalog_head: initial.head,
        expected_bundle: None,
    };
    let first = import(
        &mut target,
        &path,
        dir.path(),
        &request,
        ExchangeLimits::default(),
    )
    .unwrap();
    let original = first.intake.catalog.unwrap().revision;
    let owned = target.head("main").unwrap();
    let later = publish(
        &mut target,
        &PublishRequest {
            branch: "main".into(),
            origin: NodeId::from_bytes([20; 16]),
            expected_head: owned,
            expected_catalog_head: first.catalog.head,
            transaction: tx(31),
        },
        ExchangeLimits::default(),
    )
    .unwrap()
    .catalog
    .head;
    let before = backup(&target);
    let retry = import(
        &mut target,
        &path,
        dir.path(),
        &request,
        ExchangeLimits::default(),
    )
    .unwrap();
    let receipt = retry.intake.catalog.unwrap();
    assert!(receipt.replayed);
    assert_eq!(receipt.revision, original);
    assert_eq!(retry.catalog.head, later);
    assert_eq!(target.head("main").unwrap(), owned);
    assert_eq!(backup(&target), before);
}

#[test]
fn copied_exact_catalog_transaction_outside_local_catalog_ancestry_is_not_replay() {
    let dir = tempfile::tempdir().unwrap();
    let mut source = create(&dir.path().join("source"), 1);
    let source_base = initialize(&mut source, tx(10), ExchangeLimits::default()).unwrap();
    let advertisement = Advertisement {
        project: source.project(),
        origin: NodeId::from_bytes([3; 16]),
        branch: branch_identity(source.project(), NodeId::from_bytes([3; 16]), "main"),
        name: "main".into(),
        head: source.head("main").unwrap(),
    };
    let crafted = insert_ad(&source, &advertisement, source_base.head, 30);
    let mut target = create(&dir.path().join("target"), 2);
    let target_base = initialize(&mut target, tx(10), ExchangeLimits::default()).unwrap();
    assert_eq!(target_base.head, source_base.head);
    let no_ads = dir.path().join("unadvertised.bundle");
    write_bundle(
        &mut source,
        &[],
        &no_ads,
        dir.path(),
        ExchangeLimits::default(),
    )
    .unwrap();
    import(
        &mut target,
        &no_ads,
        dir.path(),
        &ImportRequest {
            transaction: tx(40),
            expected_catalog_head: target_base.head,
            expected_bundle: None,
        },
        ExchangeLimits::default(),
    )
    .unwrap();
    assert!(target.retained_draft_receipt(&crafted).unwrap().is_some());
    let advertised = dir.path().join("advertised.bundle");
    write_bundle(
        &mut source,
        &[advertisement],
        &advertised,
        dir.path(),
        ExchangeLimits::default(),
    )
    .unwrap();
    let before = backup(&target);
    assert!(matches!(
        import(
            &mut target,
            &advertised,
            dir.path(),
            &ImportRequest {
                transaction: tx(30),
                expected_catalog_head: target_base.head,
                expected_bundle: None,
            },
            ExchangeLimits::default()
        ),
        Err(Error::Integrity(_))
    ));
    assert_eq!(backup(&target), before);
    assert_eq!(target.head(CATALOG_BRANCH).unwrap(), Some(target_base.head));
}

#[test]
fn first_import_cannot_adopt_source_only_matching_catalog_receipt() {
    let dir = tempfile::tempdir().unwrap();
    let mut source = create(&dir.path().join("source"), 1);
    let base = initialize(&mut source, tx(10), ExchangeLimits::default()).unwrap();
    let advertisement = Advertisement {
        project: source.project(),
        origin: NodeId::from_bytes([3; 16]),
        branch: branch_identity(source.project(), NodeId::from_bytes([3; 16]), "main"),
        name: "main".into(),
        head: source.head("main").unwrap(),
    };
    insert_ad(&source, &advertisement, base.head, 30);
    let path = dir.path().join("source.bundle");
    write_bundle(
        &mut source,
        &[advertisement],
        &path,
        dir.path(),
        ExchangeLimits::default(),
    )
    .unwrap();
    let mut target = create(&dir.path().join("target"), 2);
    let initial = initialize(&mut target, tx(10), ExchangeLimits::default()).unwrap();
    let before = backup(&target);
    assert!(matches!(
        import(
            &mut target,
            &path,
            dir.path(),
            &ImportRequest {
                transaction: tx(30),
                expected_catalog_head: initial.head,
                expected_bundle: None,
            },
            ExchangeLimits::default()
        ),
        Err(Error::TransactionReused)
    ));
    assert_eq!(backup(&target), before);
}

#[test]
fn canonical_catalog_missing_or_blob_head_fails_typed_inspection() {
    for missing in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let mut repository = create(&dir.path().join("repository"), 1);
        let base = initialize(&mut repository, tx(10), ExchangeLimits::default()).unwrap();
        let advertisement = Advertisement {
            project: repository.project(),
            origin: NodeId::from_bytes([3; 16]),
            branch: branch_identity(repository.project(), NodeId::from_bytes([3; 16]), "main"),
            name: "main".into(),
            head: Some(if missing {
                ContentId::hash(b"missing revision")
            } else {
                Repository::blob_id(&[1])
            }),
        };
        insert_ad(&repository, &advertisement, base.head, 30);
        // Generic native verification deliberately cannot infer opaque catalog closure.
        repository
            .verify(ExchangeLimits::default().maintenance)
            .unwrap();
        assert!(catalog_status(&repository, ExchangeLimits::default()).is_err());
        assert!(list(&repository, None, 100, ExchangeLimits::default()).is_err());
    }
}

#[test]
fn repeated_forwarding_reaches_content_catalog_and_bundle_fixed_points() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = create(&dir.path().join("a"), 1);
    let mut b = create(&dir.path().join("b"), 2);
    setup_publish(&mut a, 10);
    setup_publish(&mut b, 20);
    let a_owned = a.head("main").unwrap();
    let b_owned = b.head("main").unwrap();
    let transfer = |source: &mut Repository, target: &mut Repository, sequence: u8| {
        let path = dir.path().join(format!("transfer-{sequence}.bundle"));
        let report = export(source, &path, dir.path(), ExchangeLimits::default()).unwrap();
        assert_eq!(report.advertisements, if sequence == 40 { 1 } else { 2 });
        let expected = catalog_status(target, ExchangeLimits::default())
            .unwrap()
            .head;
        let imported = import(
            target,
            &path,
            dir.path(),
            &ImportRequest {
                transaction: tx(sequence),
                expected_catalog_head: expected,
                expected_bundle: Some(report.checksum),
            },
            ExchangeLimits::default(),
        )
        .unwrap();
        (report, imported)
    };
    transfer(&mut a, &mut b, 40);
    transfer(&mut b, &mut a, 41);
    transfer(&mut a, &mut b, 42);
    transfer(&mut b, &mut a, 43);
    let a_inventory = a.verify(ExchangeLimits::default().maintenance).unwrap();
    let b_inventory = b.verify(ExchangeLimits::default().maintenance).unwrap();
    let a_catalog = catalog_status(&a, ExchangeLimits::default()).unwrap();
    let b_catalog = catalog_status(&b, ExchangeLimits::default()).unwrap();
    let mut previous_a = None;
    let mut previous_b = None;
    for round in 0..3 {
        let (a_bundle, received_b) = transfer(&mut a, &mut b, 50 + round * 2);
        let (b_bundle, received_a) = transfer(&mut b, &mut a, 51 + round * 2);
        for received in [received_a, received_b] {
            assert_eq!(received.advertisements_added, 0);
            assert!(received.intake.catalog.is_none());
            assert_eq!(
                (
                    received.intake.objects_inserted,
                    received.intake.transactions_inserted,
                    received.intake.refs_inserted
                ),
                (0, 0, 0)
            );
        }
        if let Some(previous) = previous_a {
            assert_eq!(previous, a_bundle.checksum);
        }
        if let Some(previous) = previous_b {
            assert_eq!(previous, b_bundle.checksum);
        }
        previous_a = Some(a_bundle.checksum);
        previous_b = Some(b_bundle.checksum);
    }
    let a_after = a.verify(ExchangeLimits::default().maintenance).unwrap();
    let b_after = b.verify(ExchangeLimits::default().maintenance).unwrap();
    assert_eq!(
        (a_after.objects, a_after.transactions, a_after.branches),
        (
            a_inventory.objects,
            a_inventory.transactions,
            a_inventory.branches
        )
    );
    assert_eq!(
        (b_after.objects, b_after.transactions, b_after.branches),
        (
            b_inventory.objects,
            b_inventory.transactions,
            b_inventory.branches
        )
    );
    assert_eq!(
        catalog_status(&a, ExchangeLimits::default()).unwrap().head,
        a_catalog.head
    );
    assert_eq!(
        catalog_status(&b, ExchangeLimits::default()).unwrap().head,
        b_catalog.head
    );
    assert_eq!(a.head("main").unwrap(), a_owned);
    assert_eq!(b.head("main").unwrap(), b_owned);
    assert_eq!(
        list(&a, None, 100, ExchangeLimits::default())
            .unwrap()
            .items
            .len(),
        2
    );
    assert_eq!(
        list(&b, None, 100, ExchangeLimits::default())
            .unwrap()
            .items
            .len(),
        2
    );
}

#[test]
fn catalog_work_boundary_preflights_initialization_and_first_publication() {
    let dir = tempfile::tempdir().unwrap();
    let mut repository = create(&dir.path().join("repository"), 1);
    let mut limits = ExchangeLimits::default();
    limits.catalog.max_history_work = 1;
    let before_init = backup(&repository);
    assert!(matches!(
        initialize(&mut repository, tx(10), limits),
        Err(Error::Limit(_))
    ));
    assert_eq!(backup(&repository), before_init);
    limits.catalog.max_history_work = 4;
    let initial = initialize(&mut repository, tx(10), limits).unwrap();
    let request = PublishRequest {
        branch: "main".into(),
        origin: NodeId::from_bytes([3; 16]),
        expected_head: repository.head("main").unwrap(),
        expected_catalog_head: initial.head,
        transaction: tx(11),
    };
    let before = backup(&repository);
    assert!(matches!(
        publish(&mut repository, &request, limits),
        Err(Error::Limit(_))
    ));
    assert_eq!(backup(&repository), before);
    limits.catalog.max_history_work = 5;
    let first = publish(&mut repository, &request, limits).unwrap();
    assert!(first.receipt.is_some());
    assert_eq!(
        catalog_status(&repository, limits).unwrap().head,
        first.catalog.head
    );
    assert!(
        publish(&mut repository, &request, limits)
            .unwrap()
            .receipt
            .unwrap()
            .replayed
    );
}

#[test]
fn catalog_work_boundary_preflights_first_import_and_preserves_exact_retry() {
    let dir = tempfile::tempdir().unwrap();
    let mut source =
        Repository::create(dir.path().join("source"), ProjectId::from_bytes([1; 16])).unwrap();
    let origin = NodeId::from_bytes([3; 16]);
    let advertisement = Advertisement {
        project: source.project(),
        origin,
        branch: branch_identity(source.project(), origin, "main"),
        name: "main".into(),
        head: None,
    };
    let bundle = dir.path().join("source.bundle");
    write_bundle(
        &mut source,
        &[advertisement],
        &bundle,
        dir.path(),
        ExchangeLimits::default(),
    )
    .unwrap();
    let mut target = Repository::create(dir.path().join("target"), source.project()).unwrap();
    let initial = initialize(&mut target, tx(10), ExchangeLimits::default()).unwrap();
    let request = ImportRequest {
        transaction: tx(11),
        expected_catalog_head: initial.head,
        expected_bundle: None,
    };
    let mut limits = ExchangeLimits::default();
    limits.catalog.max_history_work = 4;
    let before = backup(&target);
    assert!(matches!(
        import(&mut target, &bundle, dir.path(), &request, limits),
        Err(Error::Limit(_))
    ));
    assert_eq!(backup(&target), before);
    limits.catalog.max_history_work = 5;
    let first = import(&mut target, &bundle, dir.path(), &request, limits).unwrap();
    assert_eq!(
        catalog_status(&target, limits).unwrap().head,
        first.catalog.head
    );
    let retry = import(&mut target, &bundle, dir.path(), &request, limits).unwrap();
    assert!(retry.intake.catalog.unwrap().replayed);
}

#[test]
fn catalog_history_audit_scales_with_changed_rows_across_many_publications() {
    let dir = tempfile::tempdir().unwrap();
    let mut repository = create(&dir.path().join("repository"), 1);
    let mut limits = ExchangeLimits::default();
    limits.catalog.max_history_work = 300;
    let mut head = initialize(&mut repository, tx(10), limits).unwrap().head;

    for seed in 1..=80u8 {
        let origin = NodeId::from_bytes([seed; 16]);
        let expected_head = repository.head("main").unwrap();
        let published = publish(
            &mut repository,
            &PublishRequest {
                branch: "main".into(),
                origin,
                expected_head,
                expected_catalog_head: head,
                transaction: tx(100 + seed),
            },
            limits,
        )
        .unwrap();
        assert_eq!(published.advertisement.origin, origin);
        head = published.catalog.head;
    }

    let status = catalog_status(&repository, limits).unwrap();
    assert_eq!(status.head, head);
    assert_eq!(status.advertisements, 80);
}

#[test]
fn same_head_publish_rejects_mismatched_incoming_alias_without_catalog_write() {
    let dir = tempfile::tempdir().unwrap();
    let mut repository = create(&dir.path().join("repo"), 1);
    let first = setup_publish(&mut repository, 10);
    let base_head = repository.head(CATALOG_BRANCH).unwrap().unwrap();
    let main_head = repository.head("main").unwrap().unwrap();
    repository
        .create_branch("incoming", Some(main_head))
        .unwrap();
    let incoming_head = repository
        .commit(&CommitRequest {
            branch: "incoming".into(),
            transaction: tx(50),
            expected_head: Some(main_head),
            message: "Advance incoming branch".into(),
            changes: vec![Change {
                element: ElementId::from_bytes([50; 16]),
                expected: None,
                value: Some(vec![50]),
            }],
        })
        .unwrap()
        .revision;
    let origin = NodeId::from_bytes([51; 16]);
    let incoming = Advertisement {
        project: repository.project(),
        origin,
        branch: branch_identity(repository.project(), origin, "incoming"),
        name: "incoming".into(),
        head: Some(incoming_head),
    };
    repository
        .create_branch(&tracking_ref(incoming.id()), Some(main_head))
        .unwrap();

    assert!(matches!(
        publish(
            &mut repository,
            &PublishRequest {
                branch: "incoming".into(),
                origin,
                expected_head: Some(incoming_head),
                expected_catalog_head: base_head,
                transaction: tx(52),
            },
            ExchangeLimits::default(),
        ),
        Err(Error::Integrity(_))
    ));
    assert_eq!(repository.head(CATALOG_BRANCH).unwrap(), Some(base_head));
    assert_eq!(
        repository.head(&tracking_ref(incoming.id())).unwrap(),
        Some(main_head)
    );
    assert_ne!(first.head, incoming.head);
}

#[test]
fn cached_catalog_rechecks_limits_and_ref_only_writes() {
    let dir = tempfile::tempdir().unwrap();
    let mut repository = create(&dir.path().join("repository"), 1);
    let model_head = repository.head("main").unwrap().unwrap();
    let initialized = initialize(&mut repository, tx(10), ExchangeLimits::default()).unwrap();
    let published = publish(
        &mut repository,
        &PublishRequest {
            branch: "main".into(),
            origin: NodeId::from_bytes([7; 16]),
            expected_head: Some(model_head),
            expected_catalog_head: initialized.head,
            transaction: tx(11),
        },
        ExchangeLimits::default(),
    )
    .unwrap();

    assert_eq!(
        catalog_status(&repository, ExchangeLimits::default())
            .unwrap()
            .head,
        published.catalog.head
    );
    let mut tighter = ExchangeLimits::default();
    tighter.catalog.max_history_work = 1;
    assert!(matches!(
        catalog_status(&repository, tighter),
        Err(Error::Limit("catalog history work"))
    ));

    repository.create_branch("other", Some(model_head)).unwrap();
    let other = repository
        .commit(&CommitRequest {
            branch: "other".into(),
            transaction: tx(12),
            expected_head: Some(model_head),
            message: "Advance a separate model branch".into(),
            changes: vec![Change {
                element: ElementId::from_bytes([80; 16]),
                expected: None,
                value: Some(vec![80]),
            }],
        })
        .unwrap();
    repository
        .create_branch(
            &tracking_ref(published.advertisement.id()),
            Some(other.revision),
        )
        .unwrap();
    assert!(matches!(
        catalog_status(&repository, ExchangeLimits::default()),
        Err(Error::Integrity(_))
    ));
}

#[test]
fn catalog_history_audit_rejects_an_advertisement_removed_and_readded() {
    let dir = tempfile::tempdir().unwrap();
    let mut repository = create(&dir.path().join("repository"), 1);
    let advertisement = setup_publish(&mut repository, 10);
    let (element, value) = record(&advertisement);
    let initial_head = repository.head(CATALOG_BRANCH).unwrap().unwrap();
    let removal = CommitRequest {
        branch: CATALOG_BRANCH.into(),
        transaction: tx(40),
        expected_head: Some(initial_head),
        message: "Corrupt catalog history by removing an advertisement".into(),
        changes: vec![Change {
            element,
            expected: Some(Repository::blob_id(&value)),
            value: None,
        }],
    };
    let removed = repository.commit(&removal).unwrap().revision;
    let readdition = CommitRequest {
        branch: CATALOG_BRANCH.into(),
        transaction: tx(41),
        expected_head: Some(removed),
        message: "Corrupt catalog history by readding an advertisement".into(),
        changes: vec![Change {
            element,
            expected: None,
            value: Some(value),
        }],
    };
    repository.commit(&readdition).unwrap();

    assert!(matches!(
        catalog_status(&repository, ExchangeLimits::default()),
        Err(Error::Integrity(_))
    ));
}

#[test]
fn catalog_history_indexes_share_the_existing_maintenance_scratch_budget() {
    let dir = tempfile::tempdir().unwrap();
    let mut repository = create(&dir.path().join("repository"), 1);
    initialize(&mut repository, tx(10), ExchangeLimits::default()).unwrap();
    catalog_status(&repository, ExchangeLimits::default()).unwrap();

    let mut limits = ExchangeLimits::default();
    limits.maintenance.max_scratch_bytes = 2303;
    assert!(matches!(
        catalog_status(&repository, limits),
        Err(Error::Limit("catalog staging bytes"))
    ));

    limits.maintenance.max_scratch_bytes = 2304;
    assert_eq!(
        catalog_status(&repository, limits).unwrap().advertisements,
        0
    );
}
