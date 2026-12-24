// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
#![cfg(all(feature = "native", not(target_family = "wasm")))]
//! Publication refusals precede native ACK; success reports preserve observed context.
use bimv_core::{
    Change, CommitRequest, ContentId, ElementId, Error, NodeId, ProjectId, Repository,
    TransactionId,
};
use bimv_exchange::{
    Advertisement, BranchObservation, CATALOG_BRANCH, ExchangeLimits, PublishRequest,
    branch_identity, catalog_status, initialize, list, publish, publish_batch, tracking_ref,
};
use std::{fs, path::PathBuf};
const PROJECT: ProjectId = ProjectId::from_bytes([220; 16]);
fn tx(n: u128) -> TransactionId {
    TransactionId::from_bytes(n.to_be_bytes())
}
fn key(n: u128) -> ElementId {
    ElementId::from_bytes(n.to_be_bytes())
}
fn change(element: u128, value: &[u8]) -> Change {
    Change {
        element: key(element),
        expected: None,
        value: Some(value.to_vec()),
    }
}
struct Fixture {
    repository: Repository,
    path: PathBuf,
    main: ContentId,
    other: ContentId,
    catalog: ContentId,
    _directory: tempfile::TempDir,
}
impl Fixture {
    fn new() -> Self {
        #[cfg(unix)]
        let directory = {
            use std::os::unix::fs::PermissionsExt;
            tempfile::Builder::new()
                .permissions(fs::Permissions::from_mode(0o700))
                .tempdir()
                .unwrap()
        };
        #[cfg(not(unix))]
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("repository");
        let mut repository = Repository::create(&path, PROJECT).unwrap();
        let main = repository
            .commit(&CommitRequest {
                branch: "main".into(),
                transaction: tx(1),
                expected_head: None,
                changes: vec![change(1, b"main source")],
                message: "Observed main fixture".into(),
            })
            .unwrap()
            .revision;
        repository.create_branch("other", None).unwrap();
        let other = repository
            .commit(&CommitRequest {
                branch: "other".into(),
                transaction: tx(2),
                expected_head: None,
                changes: vec![change(2, b"different independent source")],
                message: "Independent alias target".into(),
            })
            .unwrap()
            .revision;
        let catalog = initialize(&mut repository, tx(3), ExchangeLimits::default()).unwrap();
        assert_eq!(catalog.advertisements, 0);
        assert_eq!(catalog.project, PROJECT);
        assert_eq!(repository.head(CATALOG_BRANCH).unwrap(), Some(catalog.head));
        let header = repository.bounded_revision(catalog.head).unwrap();
        assert_eq!(header.parent, None);
        assert_eq!(header.transaction, tx(3));
        Self {
            repository,
            path,
            main,
            other,
            catalog: catalog.head,
            _directory: directory,
        }
    }
    fn evidence(&self) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
        let mut backup = Vec::new();
        self.repository
            .write_backup(&mut backup, ExchangeLimits::default().maintenance)
            .unwrap();
        (
            backup,
            fs::read(self.path.join("repository.redb")).unwrap(),
            fs::read(self.path.join(".bimv-storage/witness.json")).unwrap(),
        )
    }
    fn request(
        &self,
        branch: &str,
        head: ContentId,
        catalog: ContentId,
        n: u128,
        origin: u8,
    ) -> PublishRequest {
        PublishRequest {
            branch: branch.into(),
            origin: NodeId::from_bytes([origin; 16]),
            expected_head: Some(head),
            expected_catalog_head: catalog,
            transaction: tx(n),
        }
    }
}
fn advertisement(request: &PublishRequest) -> Advertisement {
    Advertisement {
        project: PROJECT,
        origin: request.origin,
        branch: branch_identity(PROJECT, request.origin, &request.branch),
        name: request.branch.clone(),
        head: request.expected_head,
    }
}

#[test]
fn wrong_prospective_tracking_alias_refuses_before_catalog_write_or_transaction_consumption() {
    let mut f = Fixture::new();
    let request = f.request("main", f.main, f.catalog, 10, 221);
    let ad = advertisement(&request);
    let alias = tracking_ref(ad.id());
    f.repository.create_branch(&alias, Some(f.other)).unwrap();
    // The occupied alias is not yet a catalog member: current catalog validation
    // succeeds, so only prospective-state validation can catch this before ACK.
    assert_eq!(
        catalog_status(&f.repository, ExchangeLimits::default())
            .unwrap()
            .advertisements,
        0
    );
    let before = f.evidence();
    let result = publish(&mut f.repository, &request, ExchangeLimits::default());
    assert!(matches!(result, Err(Error::Integrity(_))), "{result:?}");
    assert!(
        f.evidence() == before,
        "publication changed canonical history, database bytes or protected witness"
    );
    assert_eq!(f.repository.head(CATALOG_BRANCH).unwrap(), Some(f.catalog));
    assert_eq!(f.repository.head(&alias).unwrap(), Some(f.other));
    assert_eq!(f.repository.head("main").unwrap(), Some(f.main));
    assert!(
        list(&f.repository, None, 100, ExchangeLimits::default())
            .unwrap()
            .items
            .is_empty()
    );
    // An ordinary operation under that exact Tx proves the rejected publication
    // left no fingerprint reservation. It does not repair or rename the alias.
    f.repository
        .create_branch("rejected-publication-probe", Some(f.main))
        .unwrap();
    let probe = f
        .repository
        .commit(&CommitRequest {
            branch: "rejected-publication-probe".into(),
            transaction: request.transaction,
            expected_head: Some(f.main),
            changes: vec![change(99, b"unused rejected transaction")],
            message: "Prove failed publication retained no transaction".into(),
        })
        .unwrap();
    assert!(!probe.replayed);
    assert_eq!(
        f.repository
            .bounded_revision(probe.revision)
            .unwrap()
            .transaction,
        request.transaction
    );
    assert_eq!(f.repository.head(CATALOG_BRANCH).unwrap(), Some(f.catalog));
    assert_eq!(f.repository.head(&alias).unwrap(), Some(f.other));
    assert_eq!(f.repository.head("main").unwrap(), Some(f.main));
}

#[test]
fn an_exact_matching_existing_alias_remains_a_valid_local_publication_observation() {
    let mut f = Fixture::new();
    let request = f.request("main", f.main, f.catalog, 20, 222);
    let ad = advertisement(&request);
    let alias = tracking_ref(ad.id());
    f.repository.create_branch(&alias, Some(f.main)).unwrap();
    let published = publish(&mut f.repository, &request, ExchangeLimits::default()).unwrap();
    assert_eq!(published.advertisement, ad);
    let receipt = published.receipt.unwrap();
    assert!(!receipt.replayed);
    assert_eq!(published.catalog.head, receipt.revision);
    assert_eq!(published.catalog.advertisements, 1);
    assert_eq!(
        f.repository.head(CATALOG_BRANCH).unwrap(),
        Some(receipt.revision)
    );
    assert_eq!(f.repository.head(&alias).unwrap(), Some(f.main));
    assert_eq!(f.repository.head("main").unwrap(), Some(f.main));
    assert_eq!(
        list(&f.repository, None, 100, ExchangeLimits::default())
            .unwrap()
            .items,
        vec![ad]
    );
}

#[test]
fn fresh_nochange_and_historical_acknowledgments_keep_distinct_receipt_and_catalog_facts() {
    let mut f = Fixture::new();
    let first_request = f.request("main", f.main, f.catalog, 30, 223);
    let first = publish(&mut f.repository, &first_request, ExchangeLimits::default()).unwrap();
    let first_receipt = first.receipt.unwrap();
    assert!(!first_receipt.replayed);
    assert_eq!(first.catalog.head, first_receipt.revision);
    assert_eq!(first.catalog.advertisements, 1);
    assert_eq!(
        f.repository
            .bounded_revision(first_receipt.revision)
            .unwrap()
            .parent,
        Some(f.catalog)
    );
    let second_request = f.request("other", f.other, first_receipt.revision, 31, 224);
    let second = publish(
        &mut f.repository,
        &second_request,
        ExchangeLimits::default(),
    )
    .unwrap();
    let second_receipt = second.receipt.unwrap();
    assert!(!second_receipt.replayed);
    assert_eq!(second.catalog.head, second_receipt.revision);
    assert_eq!(second.catalog.advertisements, 2);
    assert_eq!(
        f.repository
            .bounded_revision(second_receipt.revision)
            .unwrap()
            .parent,
        Some(first_receipt.revision)
    );
    let before = f.evidence();
    let nochange = PublishRequest {
        expected_catalog_head: second_receipt.revision,
        transaction: tx(32),
        ..first_request.clone()
    };
    let unchanged = publish(&mut f.repository, &nochange, ExchangeLimits::default()).unwrap();
    assert!(unchanged.receipt.is_none());
    assert_eq!(unchanged.catalog.head, second_receipt.revision);
    assert_eq!(unchanged.catalog.advertisements, 2);
    assert_eq!(f.evidence(), before);
    // A new no-change request cannot use an obsolete catalog context merely
    // because a different historical request once introduced that observation.
    let stale = PublishRequest {
        expected_catalog_head: first_receipt.revision,
        transaction: tx(33),
        ..first_request.clone()
    };
    assert!(matches!(
        publish(&mut f.repository, &stale, ExchangeLimits::default()),
        Err(Error::HeadChanged)
    ));
    assert_eq!(f.evidence(), before);
    let later = f
        .repository
        .commit(&CommitRequest {
            branch: "main".into(),
            transaction: tx(34),
            expected_head: Some(f.main),
            changes: vec![change(100, b"new local model work")],
            message: "Local work after both advertisements".into(),
        })
        .unwrap()
        .revision;
    let before_retry = f.evidence();
    let retry = publish(&mut f.repository, &first_request, ExchangeLimits::default()).unwrap();
    let retained = retry.receipt.unwrap();
    assert!(retained.replayed);
    assert_eq!(retained.revision, first_receipt.revision);
    assert_eq!(retry.catalog.head, second_receipt.revision);
    assert_eq!(retry.catalog.advertisements, 2);
    assert_eq!(f.repository.head("main").unwrap(), Some(later));
    assert_eq!(f.repository.head("other").unwrap(), Some(f.other));
    assert_eq!(
        f.repository.head(CATALOG_BRANCH).unwrap(),
        Some(second_receipt.revision)
    );
    assert_eq!(f.evidence(), before_retry);
    let mut expected = vec![
        advertisement(&first_request),
        advertisement(&second_request),
    ];
    expected.sort_by_key(Advertisement::id);
    assert_eq!(
        list(&f.repository, None, 100, ExchangeLimits::default())
            .unwrap()
            .items,
        expected
    );
}

#[test]
fn batch_publication_is_atomic_replayable_and_visible_after_reopen() {
    let mut f = Fixture::new();
    let limits = ExchangeLimits::default();
    let origin = NodeId::from_bytes([32; 16]);
    let mut observations = [
        BranchObservation {
            branch: "main".into(),
            origin,
            expected_head: Some(f.main),
        },
        BranchObservation {
            branch: "other".into(),
            origin,
            expected_head: Some(f.main),
        },
    ];
    let original = f.evidence();
    assert!(matches!(
        publish_batch(&mut f.repository, &observations, f.catalog, tx(40), limits),
        Err(Error::HeadChanged)
    ));
    assert_eq!(f.evidence(), original);

    observations[1].expected_head = Some(f.other);
    let first = publish_batch(&mut f.repository, &observations, f.catalog, tx(40), limits).unwrap();
    let receipt = first.receipt.unwrap();
    assert!(!receipt.replayed);
    assert_eq!(first.catalog.advertisements, 2);
    assert_eq!(first.advertisements.len(), 2);
    assert_eq!(
        f.repository
            .bounded_revision(receipt.revision)
            .unwrap()
            .parent,
        Some(f.catalog)
    );
    f.repository
        .commit(&CommitRequest {
            branch: "main".into(),
            transaction: tx(41),
            expected_head: Some(f.main),
            changes: vec![change(49, b"Later main revision")],
            message: "Advance main before an exact batch retry".into(),
        })
        .unwrap();
    let retained = f.evidence();
    let retry = publish_batch(&mut f.repository, &observations, f.catalog, tx(40), limits).unwrap();
    assert!(retry.receipt.unwrap().replayed);
    assert_eq!(retry.advertisements, first.advertisements);
    assert_eq!(f.evidence(), retained);

    drop(f.repository);
    let repo = Repository::open(&f.path).unwrap();
    let page = list(&repo, None, 1, limits).unwrap();
    let next = list(&repo, page.next, 1, limits).unwrap();
    assert_eq!(next.next, None);
    assert_eq!(page.catalog.head, receipt.revision);
    let mut actual = [page.items[0].id(), next.items[0].id()];
    actual.sort_unstable();
    let mut expected = [first.advertisements[0].id(), first.advertisements[1].id()];
    expected.sort_unstable();
    assert_eq!(actual, expected);
}

#[test]
fn guarded_writer_refuses_stale_heads_without_consuming_the_transaction() {
    let f = Fixture::new();
    let request = CommitRequest {
        branch: "other".into(),
        transaction: tx(50),
        expected_head: Some(f.other),
        changes: vec![change(50, b"guarded write")],
        message: "Guarded local draft".into(),
    };
    let original = f.evidence();
    assert!(matches!(
        f.repository.commit_in_local_draft_with_head_guards(
            &request,
            &[("main", Some(f.other))],
            None
        ),
        Err(Error::HeadChanged)
    ));
    assert_eq!(f.evidence(), original);
    let observed_epoch = f.repository.cache_epoch().unwrap();
    f.repository.create_branch("another-writer", None).unwrap();
    let after_other_write = f.evidence();
    assert!(matches!(
        f.repository.commit_in_local_draft_with_head_guards(
            &request,
            &[("main", Some(f.main))],
            Some(&observed_epoch),
        ),
        Err(Error::HeadChanged)
    ));
    assert_eq!(f.evidence(), after_other_write);
    let receipt = f
        .repository
        .commit_in_local_draft_with_head_guards(&request, &[("main", Some(f.main))], None)
        .unwrap();
    assert!(!receipt.replayed);
}
