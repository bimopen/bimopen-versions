// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use crate::{Revision, adapter::OperationWork, repository::OBJECTS, tree::Node};

fn wide_row(key: u16, value: &[u8]) -> Record {
    Record {
        address: RecordAddress {
            namespace: vec![0, 255],
            key: key.to_be_bytes().to_vec(),
        },
        value: value.to_vec(),
    }
}

fn wide(fixture: &Fixture) -> RecordMergeContext {
    let repository = &fixture.repository;
    let declaration = context(OperationLimits::default(), |cx| {
        NativeRecordSnapshot::open(repository, fixture.base, cx)
            .unwrap()
            .declaration_id()
    });
    repository
        .create_branch("wide/ours", Some(fixture.base))
        .unwrap();
    let commit = |branch: &str, mark: u8, head, changes| {
        repository
            .commit(&CommitRequest {
                branch: branch.into(),
                transaction: TransactionId::from_bytes([mark; 16]),
                expected_head: Some(head),
                message: "Shared subtree opening fixture".into(),
                changes,
            })
            .unwrap()
            .revision
    };
    let base = commit(
        "wide/ours",
        10,
        fixture.base,
        (0..4096)
            .map(|key| {
                let (element, value, _) = projected(&wide_row(key, b"unchanged"));
                Change {
                    element,
                    expected: None,
                    value: Some(value),
                }
            })
            .collect(),
    );
    repository.create_branch("wide/theirs", Some(base)).unwrap();
    let edit = |key, value: &[u8]| {
        let (element, bytes, _) = projected(&wide_row(key, value));
        Change {
            element,
            expected: Some(projected(&wide_row(key, b"unchanged")).2),
            value: Some(bytes),
        }
    };
    let ours = commit("wide/ours", 11, base, vec![edit(1, b"ours")]);
    let theirs = commit("wide/theirs", 12, base, vec![edit(2, b"theirs")]);
    RecordMergeContext {
        project: repository.project(),
        declaration,
        base,
        ours,
        theirs,
    }
}

fn open<'a>(
    repo: &'a Repository,
    model: RecordMergeContext,
    cx: &mut OperationContext<'_>,
) -> Result<(
    RecordEditSession<'a>,
    NativeRecordSnapshot<'a>,
    NativeRecordSnapshot<'a>,
)> {
    RecordEditSession::open_merge(
        repo,
        "wide/ours".into(),
        model,
        SessionPendingLimits::default(),
        cx,
    )
}

fn logical(work: OperationWork) -> [usize; 6] {
    [
        work.records,
        work.input_bytes,
        work.metadata_bytes,
        work.namespace_bytes,
        work.key_bytes,
        work.value_bytes,
    ]
}

#[test]
fn edit_open_reports_bounded_record_checkpoints_and_exact_completion() {
    let fixture = Fixture::new();
    let model = wide(&fixture);
    context(OperationLimits::default(), |cx| {
        let mut observed = Vec::new();
        let session = RecordEditSession::open_head_with_progress(
            &fixture.repository,
            "wide/ours".into(),
            model.ours,
            SessionPendingLimits::default(),
            cx,
            |records| observed.push(records),
        )
        .unwrap();
        let exact = session.summary().records;
        assert!(exact > 4096);
        assert!(
            observed
                .iter()
                .copied()
                .eq((1024..exact).step_by(1024).chain(std::iter::once(exact)))
        );
    });
}

#[test]
fn shared_open_preserves_summaries_and_logical_limits_with_less_verification_work() {
    let fixture = Fixture::new();
    let model = wide(&fixture);
    let repo = &fixture.repository;
    let (expected, standalone) = context(OperationLimits::default(), |cx| {
        let expected = [model.ours, model.base, model.theirs]
            .map(|id| NativeRecordSnapshot::open(repo, id, cx).unwrap().summary());
        (expected, cx.work())
    });
    let observed = context(OperationLimits::default(), |cx| {
        let (session, base, theirs) = open(repo, model, cx).unwrap();
        assert_eq!(
            [session.summary(), base.summary(), theirs.summary()],
            expected
        );
        assert_eq!(
            [session.revision(), base.revision(), theirs.revision()],
            [model.ours, model.base, model.theirs]
        );
        let observed = cx.work();
        assert_eq!(observed.staging_bytes, 0);
        assert!(observed.work < standalone.work * 2 / 3);
        assert_eq!(logical(observed), logical(standalone));
        let plan = session
            .plan_merge(&base, &theirs, RecordMergeLimits::default(), cx)
            .unwrap();
        assert_eq!(plan.summary().affected_records, 2);
        assert_eq!(plan.summary().automatic_changes, 1);
        assert_eq!(plan.summary().conflicts, 0);
        observed
    });
    let (pair_expected, separate_pair) = context(OperationLimits::default(), |cx| {
        let expected = [model.base, model.theirs]
            .map(|id| NativeRecordSnapshot::open(repo, id, cx).unwrap().summary());
        (expected, cx.work())
    });
    context(OperationLimits::default(), |cx| {
        let pair = NativeRecordSnapshot::open_pair(repo, model.base, model.theirs, cx).unwrap();
        assert_eq!(pair.map(|snapshot| snapshot.summary()), pair_expected);
        assert_eq!(logical(cx.work()), logical(separate_pair));
        assert!(cx.work().work < separate_pair.work);
    });
    for limits in [
        OperationLimits {
            max_records: observed.records - 1,
            ..OperationLimits::default()
        },
        OperationLimits {
            max_input_bytes: observed.input_bytes - 1,
            ..OperationLimits::default()
        },
        OperationLimits {
            max_metadata_bytes: observed.metadata_bytes - 1,
            ..OperationLimits::default()
        },
    ] {
        context(limits, |cx| {
            assert!(matches!(open(repo, model, cx), Err(Error::Limit(_))));
            assert_eq!(cx.work().staging_bytes, 0);
        });
    }
    // With tight staging there is no room for summaries. The full checks
    // still succeed and all three logical model counts remain intact.
    context(
        OperationLimits {
            max_staging_bytes: 4096,
            ..OperationLimits::default()
        },
        |cx| {
            assert!(open(repo, model, cx).is_ok());
            assert_eq!(logical(cx.work()), logical(standalone));
            assert_eq!(cx.work().work, standalone.work);
        },
    );
}

#[test]
fn repeated_root_reuses_verification_even_without_subtree_cache() {
    let fixture = Fixture::new();
    let revision = wide(&fixture).base;
    let repo = &fixture.repository;
    let limits = OperationLimits {
        max_staging_bytes: 4096,
        ..OperationLimits::default()
    };
    let (summary, separate) = context(limits, |cx| {
        let first = NativeRecordSnapshot::open(repo, revision, cx).unwrap();
        NativeRecordSnapshot::open(repo, revision, cx).unwrap();
        (first.summary(), cx.work())
    });
    context(limits, |cx| {
        let pair = NativeRecordSnapshot::open_pair(repo, revision, revision, cx).unwrap();
        assert_eq!(pair.map(|snapshot| snapshot.summary()), [summary; 2]);
        assert_eq!(logical(cx.work()), logical(separate));
        assert!(cx.work().work < separate.work);
        assert_eq!(cx.work().staging_bytes, 0);
    });
    context(
        OperationLimits {
            max_records: separate.records - 1,
            ..limits
        },
        |cx| {
            assert!(matches!(
                NativeRecordSnapshot::open_pair(repo, revision, revision, cx),
                Err(Error::Limit(_))
            ));
            assert_eq!(cx.work().staging_bytes, 0);
        },
    );
}

#[test]
fn each_open_checks_unchanged_payloads_in_its_own_pinned_read() {
    let fixture = Fixture::new();
    let repo = &fixture.repository;
    let model = wide(&fixture);
    context(OperationLimits::default(), |cx| {
        assert!(open(repo, model, cx).is_ok())
    });
    let (element, value, blob) = projected(&wide_row(1024, b"unchanged"));
    for revision in [model.base, model.ours, model.theirs] {
        assert_eq!(
            repo.value_bounded(revision, element, 4096)
                .unwrap()
                .as_deref(),
            Some(value.as_slice())
        );
    }
    let mut forged = crate::codec::header(crate::codec::BLOB);
    forged.extend(value);
    *forged.last_mut().unwrap() ^= 1;
    let write = repo.db.raw_write_for_test().unwrap();
    write
        .open_table(OBJECTS)
        .unwrap()
        .insert(blob.as_bytes().as_slice(), forged.as_slice())
        .unwrap();
    write.commit().unwrap();
    context(OperationLimits::default(), |cx| {
        assert!(
            matches!(open(repo, model, cx), Err(Error::Integrity(text)) if text.contains("content hash mismatch"))
        );
        assert_eq!(cx.work().staging_bytes, 0);
    });
}

#[test]
fn reused_subtree_rejects_a_different_invalid_placement() {
    let fixture = Fixture::new();
    let repo = &fixture.repository;
    let mut model = wide(&fixture);
    let root = repo.bounded_revision(model.base).unwrap().root.unwrap();
    let old = {
        let read = repo.db.begin_read().unwrap();
        let table = read.open_table(OBJECTS).unwrap();
        let row = table.get(root.as_bytes().as_slice()).unwrap().unwrap();
        Node::decode(row.value()).unwrap()
    };
    // First validate the whole root as the base. Graft that cached subtree
    // under either a duplicate key or a higher-ranked parent that leaves
    // all child keys below its upper bound.
    let upper = ElementId::from_bytes([0xff; 16]);
    assert!(old.key < upper && crate::tree::above(old.key, upper));
    for (key, left, right) in [(old.key, None, Some(root)), (upper, Some(root), None)] {
        let graft = Node {
            key,
            left,
            right,
            ..old.clone()
        }
        .encode();
        let graft_id = ContentId::hash(&graft);
        let revision = Revision {
            root: Some(graft_id),
            ..repo.bounded_revision(model.ours).unwrap()
        }
        .encode();
        model.ours = ContentId::hash(&revision);
        let write = repo.db.raw_write_for_test().unwrap();
        {
            let mut objects = write.open_table(OBJECTS).unwrap();
            objects
                .insert(graft_id.as_bytes().as_slice(), graft.as_slice())
                .unwrap();
            objects
                .insert(model.ours.as_bytes().as_slice(), revision.as_slice())
                .unwrap();
        }
        write.commit().unwrap();
        context(OperationLimits::default(), |cx| {
            assert!(
                matches!(open(repo, model, cx), Err(Error::Integrity(text)) if text.contains("invalid persistent tree order"))
            );
            assert_eq!(cx.work().staging_bytes, 0);
        });
    }
}

#[test]
fn comparison_pair_refuses_different_declarations_in_one_repository() {
    use crate::adapter::native::{ImportModel, import_new_model};
    let fixture = Fixture::new();
    let repo = &fixture.repository;
    repo.create_branch("other", None).unwrap();
    context(OperationLimits::default(), |cx| {
        let mut declaration = NativeRecordSnapshot::open(repo, fixture.base, cx)
            .unwrap()
            .declaration()
            .clone();
        declaration.lineage = b"independently selected lineage".to_vec();
        let other = import_new_model(
            repo,
            &ImportModel {
                branch: "other",
                transaction: TransactionId::from_bytes([93; 16]),
                declaration: &declaration,
                message: "Other archive declaration",
            },
            &Rows(vec![wide_row(1, b"other")]),
            cx,
        )
        .unwrap()
        .revision;
        let prior = cx.work().staging_bytes;
        assert!(matches!(
            NativeRecordSnapshot::open_pair(repo, fixture.base, other, cx),
            Err(Error::Invalid(text)) if text.contains("declaration differs")
        ));
        assert_eq!(cx.work().staging_bytes, prior);
    });
}
