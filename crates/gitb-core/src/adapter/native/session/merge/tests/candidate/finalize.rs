// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use crate::adapter::session::RevisionSlot;
use crate::adapter::{RecordRef, RecordSink};
use crate::{MaintenanceLimits, MergeParentLimits};

fn fixture() -> Fixture {
    let f = Fixture::new();
    f.repository
        .upgrade_merge_dag(MaintenanceLimits::default())
        .unwrap();
    f.repository.create_branch("completion", None).unwrap();
    f
}
fn template() -> CommitRequest {
    CommitRequest {
        branch: "completion".into(),
        transaction: TransactionId::from_bytes([33; 16]),
        expected_head: None,
        changes: vec![Change {
            element: ElementId::from_bytes([220; 16]),
            expected: None,
            value: Some([b"model=".as_slice(), &[0; 32], b"|complete"].concat()),
        }],
        message: "Literal host completion".into(),
    }
}
fn slot() -> RevisionSlot {
    RevisionSlot {
        change_index: 0,
        byte_offset: 6,
    }
}
fn bound(id: ContentId) -> CommitRequest {
    let mut request = template();
    request.changes[0].value = Some([b"model=".as_slice(), id.as_bytes(), b"|complete"].concat());
    request
}
fn pair(
    s: &RecordEditSession<'_>,
    b: &NativeRecordSnapshot<'_>,
    t: &NativeRecordSnapshot<'_>,
    template: &CommitRequest,
) -> PreparedRecordMergePair {
    let p = context(OperationLimits::default(), |cx| {
        s.plan_merge(b, t, RecordMergeLimits::default(), cx)
    })
    .unwrap();
    let c = prepare(&p, &resolutions());
    drop(p);
    context(OperationLimits::default(), |cx| {
        s.prepare_merge_pair(c, template, slot(), cx)
    })
    .unwrap()
}
fn no_parents() -> MergeParentLimits {
    MergeParentLimits {
        closure: MaintenanceLimits {
            max_objects: 0,
            ..Default::default()
        },
        ..Default::default()
    }
}
fn actual(snapshot: &NativeRecordSnapshot<'_>) -> Model {
    struct Sink(Model);
    impl RecordSink for Sink {
        fn record(&mut self, row: RecordRef<'_>, _: &mut OperationContext<'_>) -> Result<()> {
            assert_eq!(row.address.namespace, b"\0\xff");
            assert_eq!(row.address.key.len(), 1);
            assert!(
                self.0
                    .insert(row.address.key[0], row.value.to_vec())
                    .is_none()
            );
            Ok(())
        }
    }
    let mut sink = Sink(Model::new());
    context(OperationLimits::default(), |cx| {
        snapshot.visit(&mut sink, cx)
    })
    .unwrap();
    sink.0
}
#[test]
fn fresh_pair_matches_complete_model_and_literal_completion_then_retries_without_rewind() {
    let f = fixture();
    let (mut s, b, t) = f.opened(SessionPendingLimits::default());
    let p = pair(&s, &b, &t, &template());
    let usage = s.pending().unwrap();
    assert_eq!(usage.leases, 2);
    assert_eq!(usage.bytes, p.retained_bytes());
    assert!(s.retained_merge_pair_receipt(&p).unwrap().is_none());
    let original = p.context();
    let saved = s
        .commit_merge_pair(&p, true, MergeParentLimits::default())
        .unwrap();
    assert!(!saved.model.receipt.replayed && !saved.followup.replayed);
    assert_eq!(saved.context, original);
    assert!(!saved.model.semantically_validated);
    assert_eq!(s.revision(), saved.model.receipt.revision);
    let model = f
        .repository
        .bounded_revision_envelope(saved.model.receipt.revision)
        .unwrap();
    assert_eq!(model.parents(), &[f.ours, f.theirs]);
    assert_eq!(
        f.repository
            .value(saved.followup.revision, template().changes[0].element)
            .unwrap(),
        bound(saved.model.receipt.revision).changes[0].value
    );
    let mut expected = f.models[1].clone();
    expected.insert(2, b"theirs".to_vec());
    expected.insert(3, b"resolved".to_vec());
    expected.insert(4, b"d".to_vec());
    expected.remove(&6);
    expected.insert(7, vec![]);
    let checked = context(OperationLimits::default(), |cx| {
        NativeRecordSnapshot::open(&f.repository, saved.model.receipt.revision, cx)
    })
    .unwrap();
    assert_eq!(actual(&checked), expected);
    assert_eq!(s.summary(), checked.summary());
    assert_eq!(s.summary(), p.resulting_summary());
    let input = crate::adapter::RecordBatch {
        project: s.declaration().project,
        branch: "main".into(),
        base: s.revision(),
        declaration: s.declaration_id(),
        transaction: TransactionId::from_bytes([44; 16]),
        message: "Later model change".into(),
        changes: vec![crate::adapter::RecordChange {
            address: record(10, b"").address,
            expected_blob: Some(projected(&record(10, b"ours-add")).2),
            value: Some(b"later".to_vec()),
        }],
    };
    let later = context(OperationLimits::default(), |cx| s.prepare(&input, cx)).unwrap();
    s.commit(&later).unwrap();
    drop(later);
    let mut extra = template();
    extra.transaction = TransactionId::from_bytes([45; 16]);
    extra.expected_head = Some(saved.followup.revision);
    extra.changes[0].element = ElementId::from_bytes([221; 16]);
    f.repository.commit_in_local_draft_profile(&extra).unwrap();
    let current = (s.revision(), s.summary(), f.image());
    for outcome in [
        s.retained_merge_pair_receipt(&p).unwrap().unwrap(),
        s.commit_merge_pair(&p, true, no_parents()).unwrap(),
    ] {
        assert!(outcome.model.receipt.replayed && outcome.followup.replayed);
        assert_eq!(outcome.model.receipt.revision, saved.model.receipt.revision);
        assert_eq!(outcome.followup.revision, saved.followup.revision);
        assert_eq!(outcome.model.session_revision, current.0);
        assert_eq!(outcome.model.session_summary, current.1);
    }
    assert_eq!((s.revision(), s.summary(), f.image()), current);
    assert_eq!(s.pending().unwrap(), usage);
}
#[test]
fn opt_in_parent_budget_and_explicit_pre_writer_refusal_publish_nothing_and_allow_retry() {
    let f = fixture();
    let (mut s, b, t) = f.opened(SessionPendingLimits::default());
    let p = pair(&s, &b, &t, &template());
    let image = f.image();
    assert!(
        s.commit_merge_pair(&p, false, MergeParentLimits::default())
            .is_err()
    );
    assert_eq!(f.image(), image);
    assert!(s.commit_merge_pair(&p, true, no_parents()).is_err());
    assert_eq!(f.image(), image);
    assert!(!s.is_retired());
    assert!(
        s.commit_merge_pair_observed(&p, true, MergeParentLimits::default(), || Err(
            Error::Limit("before writer")
        ))
        .is_err()
    );
    assert_eq!(f.image(), image);
    assert_eq!(s.revision(), f.ours);
    assert!(
        !s.commit_merge_pair(&p, true, MergeParentLimits::default())
            .unwrap()
            .model
            .receipt
            .replayed
    );
}
#[test]
fn stale_completion_cas_rolls_back_model_and_original_transactions_remain_available() {
    let f = fixture();
    let (mut s, b, t) = f.opened(SessionPendingLimits::default());
    let p = pair(&s, &b, &t, &template());
    let mut other = template();
    other.transaction = TransactionId::from_bytes([50; 16]);
    other.changes[0].element = ElementId::from_bytes([221; 16]);
    let head = f
        .repository
        .commit_in_local_draft_profile(&other)
        .unwrap()
        .revision;
    let image = f.image();
    assert!(matches!(
        s.commit_merge_pair(&p, true, MergeParentLimits::default()),
        Err(Error::HeadChanged)
    ));
    assert_eq!(f.image(), image);
    assert_eq!(s.revision(), f.ours);
    let mut updated = template();
    updated.expected_head = Some(head);
    let fixed = pair(&s, &b, &t, &updated);
    assert!(
        !s.commit_merge_pair(&fixed, true, MergeParentLimits::default())
            .unwrap()
            .model
            .receipt
            .replayed
    );
}
#[test]
fn both_partial_directions_refuse_without_repairing_or_advancing_session() {
    let oracle = fixture();
    let (mut os, b, t) = oracle.opened(SessionPendingLimits::default());
    let p = pair(&os, &b, &t, &template());
    let id = os
        .commit_merge_pair(&p, true, MergeParentLimits::default())
        .unwrap()
        .model
        .receipt
        .revision;
    for model_only in [false, true] {
        let f = fixture();
        let (mut s, b, t) = f.opened(SessionPendingLimits::default());
        let p = pair(&s, &b, &t, &template());
        if model_only {
            let proof = f
                .repository
                .prepare_merge_parents(f.ours, &[f.theirs], MergeParentLimits::default())
                .unwrap();
            f.repository.commit_merge(&p.model.request, &proof).unwrap();
        } else {
            f.repository
                .commit_in_local_draft_profile(&bound(id))
                .unwrap();
        }
        let image = f.image();
        if model_only {
            assert!(s.retained_merge_pair_receipt(&p).is_err());
        } else {
            assert!(s.retained_merge_pair_receipt(&p).unwrap().is_none());
        }
        assert!(
            s.commit_merge_pair(&p, true, MergeParentLimits::default())
                .is_err()
        );
        assert_eq!(f.image(), image);
        assert_eq!(s.revision(), f.ours);
        assert!(!s.is_retired());
    }
}
#[test]
fn exact_changed_and_format_publication_races_are_guarded_without_false_cursor_adoption() {
    for mode in 0..3 {
        let f = fixture();
        let (mut s, b, t) = f.opened(SessionPendingLimits::default());
        let p = pair(&s, &b, &t, &template());
        let mut after = None;
        let result = s.commit_merge_pair_observed(&p, true, MergeParentLimits::default(), || {
            if mode == 2 {
                f.repository
                    .upgrade_ref_events(MaintenanceLimits::default())?;
            } else {
                let proof = f.repository.prepare_merge_parents(
                    f.ours,
                    &[f.theirs],
                    MergeParentLimits::default(),
                )?;
                let mut request = p.model.request.clone();
                if mode == 1 {
                    request.message.push_str(" changed");
                }
                f.repository
                    .commit_merge_pair(&request, &proof, |id| Ok(bound(id)))?;
            }
            after = Some(f.image());
            Ok(())
        });
        if mode == 0 {
            let result = result.unwrap();
            assert!(result.model.receipt.replayed && result.followup.replayed);
        } else {
            assert!(result.is_err());
        }
        assert_eq!(s.revision(), f.ours);
        assert_eq!(f.image(), after.unwrap());
        assert_eq!(s.is_retired(), mode == 2);
    }
}
#[test]
fn exact_preparation_caps_release_consumed_models_and_preserve_caller_staging() {
    let f = fixture();
    let (s, b, t) = f.opened(SessionPendingLimits::default());
    let measure = || {
        let p = context(OperationLimits::default(), |cx| {
            s.plan_merge(&b, &t, RecordMergeLimits::default(), cx)
        })
        .unwrap();
        prepare(&p, &resolutions())
    };
    let model = measure();
    let model_bytes = model.retained_bytes();
    let (total, work) = context(OperationLimits::default(), |cx| {
        cx.reserve_staging(17).unwrap();
        let p = s
            .prepare_merge_pair(model, &template(), slot(), cx)
            .unwrap();
        (p.retained_bytes(), cx.work())
    });
    assert!(total > model_bytes);
    assert_eq!(s.pending().unwrap(), SessionPendingUsage::default());
    for axis in 0..5 {
        let model = measure();
        let mut limits = OperationLimits {
            max_work: work.work,
            max_input_bytes: work.input_bytes,
            max_output_bytes: work.output_bytes,
            max_staging_bytes: work.peak_staging_bytes,
            ..Default::default()
        };
        match axis {
            1 => limits.max_work -= 1,
            2 => limits.max_input_bytes -= 1,
            3 => limits.max_output_bytes -= 1,
            4 => limits.max_staging_bytes -= 1,
            _ => {}
        }
        context(limits, |cx| {
            cx.reserve_staging(17).unwrap();
            let result = s.prepare_merge_pair(model, &template(), slot(), cx);
            assert_eq!(result.is_ok(), axis == 0);
            assert_eq!(cx.work().staging_bytes, 17);
        });
        assert_eq!(s.pending().unwrap(), SessionPendingUsage::default());
    }
    let plan_bytes = context(OperationLimits::default(), |cx| {
        s.plan_merge(&b, &t, RecordMergeLimits::default(), cx)
            .unwrap()
            .summary()
            .retained_bytes
    });
    let cap = total + plan_bytes;
    let (small, b, t) = f.opened(SessionPendingLimits {
        max_leases: 3,
        max_bytes: cap,
    });
    let p = context(OperationLimits::default(), |cx| {
        small.plan_merge(&b, &t, RecordMergeLimits::default(), cx)
    })
    .unwrap();
    let model = prepare(&p, &resolutions());
    drop(p);
    // Leave one byte less than the additional pair reservation, after admitting
    // the larger plan/candidate preparation phase under the same lifetime pool.
    let filler_bytes = cap - total + 1;
    let filler = small.owner.reserve(filler_bytes).unwrap();
    context(OperationLimits::default(), |cx| {
        assert!(
            small
                .prepare_merge_pair(model, &template(), slot(), cx)
                .is_err()
        )
    });
    assert_eq!(
        small.pending().unwrap(),
        SessionPendingUsage {
            leases: 1,
            bytes: filler_bytes
        }
    );
    drop(filler);
    assert_eq!(small.pending().unwrap(), SessionPendingUsage::default());
}
#[test]
fn malformed_templates_foreign_owners_and_missing_dag_never_create_prepared_evidence() {
    let f = fixture();
    let (s, b, t) = f.opened(SessionPendingLimits::default());
    let (other, _, _) = f.opened(SessionPendingLimits::default());
    for mode in 0..5 {
        let p = context(OperationLimits::default(), |cx| {
            s.plan_merge(&b, &t, RecordMergeLimits::default(), cx)
        })
        .unwrap();
        let model = prepare(&p, &resolutions());
        drop(p);
        let mut completion = template();
        let mut location = slot();
        match mode {
            0 => completion.branch = "main".into(),
            1 => completion.transaction = TransactionId::from_bytes([22; 16]),
            2 => location.byte_offset = usize::MAX,
            3 => completion.changes[0].value.as_mut().unwrap()[6] = 1,
            _ => {}
        }
        context(OperationLimits::default(), |cx| {
            let owner = if mode == 4 { &other } else { &s };
            assert!(
                owner
                    .prepare_merge_pair(model, &completion, location, cx)
                    .is_err()
            );
        });
        assert_eq!(s.pending().unwrap(), SessionPendingUsage::default());
        assert_eq!(other.pending().unwrap(), SessionPendingUsage::default());
    }
    let plain = Fixture::new();
    plain.repository.create_branch("completion", None).unwrap();
    let (s, b, t) = plain.opened(SessionPendingLimits::default());
    let p = context(OperationLimits::default(), |cx| {
        s.plan_merge(&b, &t, RecordMergeLimits::default(), cx)
    })
    .unwrap();
    let model = prepare(&p, &resolutions());
    drop(p);
    context(OperationLimits::default(), |cx| {
        assert!(
            s.prepare_merge_pair(model, &template(), slot(), cx)
                .is_err()
        )
    });
    assert_eq!(s.pending().unwrap(), SessionPendingUsage::default());
}
#[test]
fn late_preparation_deadline_and_cancellation_release_model_and_pair_leases() {
    let f = fixture();
    let (s, b, t) = f.opened(SessionPendingLimits::default());
    let model = || {
        let p = context(OperationLimits::default(), |cx| {
            s.plan_merge(&b, &t, RecordMergeLimits::default(), cx)
        })
        .unwrap();
        prepare(&p, &resolutions())
    };
    let steps = Steps(Cell::new(0));
    let mut cx =
        OperationContext::new(OperationLimits::default(), &steps, &NeverCancelled).unwrap();
    cx.reserve_staging(17).unwrap();
    drop(
        s.prepare_merge_pair(model(), &template(), slot(), &mut cx)
            .unwrap(),
    );
    let complete = steps.0.get();
    for stop in [complete / 2, complete - 1] {
        for cancel in [false, true] {
            let value = model();
            let steps = Steps(Cell::new(0));
            let cut = Cut(&steps.0, stop);
            let mut cx = OperationContext::new(
                OperationLimits {
                    max_duration: if cancel {
                        Duration::from_secs(1)
                    } else {
                        Duration::from_nanos(stop)
                    },
                    ..Default::default()
                },
                &steps,
                if cancel { &cut } else { &NeverCancelled },
            )
            .unwrap();
            cx.reserve_staging(17).unwrap();
            assert!(
                s.prepare_merge_pair(value, &template(), slot(), &mut cx)
                    .is_err()
            );
            assert_eq!(cx.work().staging_bytes, 17);
            assert_eq!(s.pending().unwrap(), SessionPendingUsage::default());
        }
    }
}
#[test]
fn prepared_pair_retention_is_shared_and_survives_owner_destruction() {
    let f = fixture();
    let (s, b, t) = f.opened(SessionPendingLimits {
        max_leases: 2,
        ..Default::default()
    });
    let p = pair(&s, &b, &t, &template());
    let usage = s.pending().unwrap();
    assert_eq!(usage.leases, 2);
    context(OperationLimits::default(), |cx| {
        assert!(
            s.plan_merge(&b, &t, RecordMergeLimits::default(), cx)
                .is_err()
        )
    });
    let pool = s.owner.related().unwrap();
    drop(s);
    assert_eq!(pool.pending().unwrap(), usage);
    drop(p);
    assert_eq!(pool.pending().unwrap(), SessionPendingUsage::default());
}
#[test]
fn unchanged_records_with_distinct_revisions_still_publish_both_parents() {
    let f = fixture();
    f.repository
        .create_branch("identical", Some(f.ours))
        .unwrap();
    let (id, bytes, cid) = projected(&record(1, b"ours"));
    let alt = f
        .repository
        .commit_in_local_draft_profile(&CommitRequest {
            branch: "identical".into(),
            transaction: TransactionId::from_bytes([60; 16]),
            expected_head: Some(f.ours),
            changes: vec![Change {
                element: id,
                expected: Some(cid),
                value: Some(bytes),
            }],
            message: "Same records in a distinct revision".into(),
        })
        .unwrap()
        .revision;
    let (mut s, _, _) = f.opened(SessionPendingLimits::default());
    let t = context(OperationLimits::default(), |cx| {
        NativeRecordSnapshot::open(&f.repository, alt, cx)
    })
    .unwrap();
    let p = context(OperationLimits::default(), |cx| {
        s.plan_merge(s.snapshot(), &t, RecordMergeLimits::default(), cx)
    })
    .unwrap();
    let c = prepare(&p, &[]);
    assert_eq!(c.changes(), 0);
    let pair = context(OperationLimits::default(), |cx| {
        s.prepare_merge_pair(c, &template(), slot(), cx)
    })
    .unwrap();
    drop(p);
    let saved = s
        .commit_merge_pair(&pair, true, MergeParentLimits::default())
        .unwrap();
    assert_eq!(saved.model.declared_records, 0);
    let actual = f
        .repository
        .bounded_revision_envelope(saved.model.receipt.revision)
        .unwrap();
    assert_eq!(actual.parents(), &[f.ours, alt]);
    assert_eq!(
        actual.root(),
        f.repository
            .bounded_revision_envelope(f.ours)
            .unwrap()
            .root()
    );
}
#[test]
fn fresh_parent_proof_catches_missing_unchanged_content_before_publication() {
    let f = fixture();
    let (mut s, b, t) = f.opened(SessionPendingLimits::default());
    let p = pair(&s, &b, &t, &template());
    let missing = projected(&record(0, &vec![77; 4096])).2;
    let write = f.repository.db.begin_write().unwrap();
    write
        .open_table(crate::repository::OBJECTS)
        .unwrap()
        .remove(missing.as_bytes().as_slice())
        .unwrap();
    write.commit().unwrap();
    let image = f.image();
    assert!(
        s.commit_merge_pair(&p, true, MergeParentLimits::default())
            .is_err()
    );
    assert!(s.is_retired());
    assert_eq!(s.revision(), f.ours);
    assert_eq!(f.image(), image);
}
#[test]
fn source_deleted_restore_reprepares_original_inputs_and_returns_exact_pair_facts() {
    let f = fixture();
    let (mut s, b, t) = f.opened(SessionPendingLimits::default());
    let p = pair(&s, &b, &t, &template());
    let original = p.context();
    let saved = s
        .commit_merge_pair(&p, true, MergeParentLimits::default())
        .unwrap();
    let ids = (saved.model.receipt.revision, saved.followup.revision);
    let mut archive = Vec::new();
    f.repository
        .write_backup(&mut archive, MaintenanceLimits::default())
        .unwrap();
    drop(p);
    drop(s);
    drop(b);
    drop(t);
    let Fixture {
        repository,
        _directory: dir,
        ..
    } = f;
    let source = dir.path().join("model");
    let backup = dir.path().join("portable.backup");
    let destination = dir.path().join("restored");
    std::fs::write(&backup, archive).unwrap();
    drop(repository);
    std::fs::remove_dir_all(&source).unwrap();
    assert!(!source.exists());
    let (repository, _) =
        Repository::restore_backup(&backup, &destination, None, MaintenanceLimits::default())
            .unwrap();
    let (mut s, b, t) = context(OperationLimits::default(), |cx| {
        (
            RecordEditSession::open(
                &repository,
                "main".into(),
                original.ours,
                SessionPendingLimits::default(),
                cx,
            )
            .unwrap(),
            NativeRecordSnapshot::open(&repository, original.base, cx).unwrap(),
            NativeRecordSnapshot::open(&repository, original.theirs, cx).unwrap(),
        )
    });
    let p = pair(&s, &b, &t, &template());
    let db = std::fs::read(destination.join("repository.redb")).unwrap();
    let witness = std::fs::read(destination.join(".gitb-storage/witness.json")).unwrap();
    let result = s.commit_merge_pair(&p, true, no_parents()).unwrap();
    assert!(result.model.receipt.replayed && result.followup.replayed);
    assert_eq!(
        (result.model.receipt.revision, result.followup.revision),
        ids
    );
    assert_eq!(s.revision(), original.ours);
    assert_eq!(
        std::fs::read(destination.join("repository.redb")).unwrap(),
        db
    );
    assert_eq!(
        std::fs::read(destination.join(".gitb-storage/witness.json")).unwrap(),
        witness
    );
}
