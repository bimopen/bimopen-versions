// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
mod finalize;
fn resolutions() -> Vec<RecordMergeResolution> {
    vec![
        RecordMergeResolution {
            address: record(3, b"").address,
            choice: RecordMergeResolutionChoice::Edited(b"resolved".to_vec()),
        },
        RecordMergeResolution {
            address: record(4, b"").address,
            choice: RecordMergeResolutionChoice::Choose(merge::Choice::Base),
        },
        RecordMergeResolution {
            address: record(5, b"").address,
            choice: RecordMergeResolutionChoice::Choose(merge::Choice::Ours),
        },
    ]
}
fn request<'a>(
    p: &RecordMergePlan<'_, '_>,
    choices: &'a [RecordMergeResolution],
) -> RecordMergeRequest<'a> {
    RecordMergeRequest {
        context: p.context(),
        transaction: TransactionId::from_bytes([22; 16]),
        message: "Explicit whole-record candidate",
        resolutions: choices,
    }
}
fn prepare(
    p: &RecordMergePlan<'_, '_>,
    choices: &[RecordMergeResolution],
) -> PreparedRecordMergeCandidate {
    context(OperationLimits::default(), |cx| {
        p.prepare_candidate(
            &request(p, choices),
            RecordMergeCandidateLimits::default(),
            cx,
        )
    })
    .unwrap()
}
fn rows(
    s: &RecordEditSession<'_>,
    c: &PreparedRecordMergeCandidate,
) -> BTreeMap<u8, (Option<ContentId>, Option<Vec<u8>>)> {
    let mut out = BTreeMap::new();
    context(OperationLimits::default(), |cx| {
        s.visit_merge_candidate(c, cx, |row, _| {
            assert_eq!(row.address.namespace, b"\0\xff");
            out.insert(
                row.address.key[0],
                (row.expected_blob, row.value.map(<[u8]>::to_vec)),
            );
            Ok(())
        })
    })
    .unwrap();
    out
}
#[test]
fn all_whole_record_choices_and_edited_values_match_independent_full_model_oracle() {
    let f = Fixture::new();
    let image = f.image();
    let (s, b, t) = f.opened(SessionPendingLimits::default());
    let p = context(OperationLimits::default(), |cx| {
        s.plan_merge(&b, &t, RecordMergeLimits::default(), cx)
    })
    .unwrap();
    let variants = [
        Some(merge::Choice::Base),
        Some(merge::Choice::Ours),
        Some(merge::Choice::Theirs),
        Some(merge::Choice::Delete),
        None,
    ];
    for variant in variants {
        let choices = variant
            .map(|choice| {
                [3, 4, 5]
                    .map(|key| RecordMergeResolution {
                        address: record(key, b"").address,
                        choice: RecordMergeResolutionChoice::Choose(choice),
                    })
                    .to_vec()
            })
            .unwrap_or_else(resolutions);
        let mut expected = f.models[1].clone();
        expected.insert(2, b"theirs".to_vec());
        expected.remove(&6);
        expected.insert(7, vec![]);
        for resolution in &choices {
            let key = resolution.address.key[0];
            let value = match &resolution.choice {
                RecordMergeResolutionChoice::Choose(choice) => match choice {
                    merge::Choice::Base => f.models[0].get(&key).cloned(),
                    merge::Choice::Ours => f.models[1].get(&key).cloned(),
                    merge::Choice::Theirs => f.models[2].get(&key).cloned(),
                    merge::Choice::Delete => None,
                },
                RecordMergeResolutionChoice::Edited(value) => Some(value.clone()),
            };
            if let Some(value) = value {
                expected.insert(key, value);
            } else {
                expected.remove(&key);
            }
        }
        let expected_rows = (0..=10)
            .filter(|key| expected.get(key) != f.models[1].get(key))
            .map(|key| {
                (
                    key,
                    (
                        f.models[1].get(&key).map(|v| projected(&record(key, v)).2),
                        expected.get(&key).cloned(),
                    ),
                )
            })
            .collect::<BTreeMap<_, _>>();
        let input = request(&p, &choices);
        let candidate = context(
            OperationLimits {
                max_input_bytes: 2048,
                ..Default::default()
            },
            |cx| {
                cx.reserve_staging(17).unwrap();
                let result = p
                    .prepare_candidate(&input, RecordMergeCandidateLimits::default(), cx)
                    .unwrap();
                assert_eq!(cx.work().staging_bytes, 17);
                assert!(cx.work().input_bytes < 2048);
                result
            },
        );
        assert_eq!(candidate.context(), input.context);
        assert!(!candidate.semantically_validated());
        assert_eq!(rows(&s, &candidate), expected_rows);
        assert_eq!(candidate.changes(), expected_rows.len());
        assert_eq!(
            candidate.resulting_summary(),
            SnapshotSummary {
                records: expected.len(),
                record_bytes: expected.values().map(|v| 3 + v.len()).sum()
            }
        );
        assert_eq!(candidate.request.expected_head, Some(f.ours));
        assert_eq!(candidate.request.transaction, input.transaction);
        assert_eq!(candidate.request.branch, "main");
        assert_eq!(candidate.request.message, input.message);
        for change in &candidate.request.changes {
            let key = expected_rows
                .keys()
                .find(|key| projected(&record(**key, b"")).0 == change.element)
                .unwrap();
            assert_eq!(
                change.value,
                expected.get(key).map(|v| projected(&record(*key, v)).1)
            );
        }
        assert_eq!(f.image(), image);
    }
}
#[test]
fn endpoint_context_and_exact_conflict_choice_set_are_required_before_retention() {
    let f = Fixture::new();
    let image = f.image();
    let (s, b, t) = f.opened(SessionPendingLimits::default());
    let p = context(OperationLimits::default(), |cx| {
        s.plan_merge(&b, &t, RecordMergeLimits::default(), cx)
    })
    .unwrap();
    let usage = s.pending().unwrap();
    for axis in 0..5 {
        let choices = resolutions();
        let mut input = request(&p, &choices);
        let bad = ContentId::from_bytes([0; 32]);
        match axis {
            0 => input.context.project = ProjectId::from_bytes([0; 16]),
            1 => input.context.declaration = bad,
            2 => input.context.base = bad,
            3 => input.context.ours = bad,
            _ => input.context.theirs = bad,
        }
        context(OperationLimits::default(), |cx| {
            assert!(
                p.prepare_candidate(&input, RecordMergeCandidateLimits::default(), cx)
                    .is_err()
            )
        });
        assert_eq!(s.pending().unwrap(), usage);
    }
    for axis in 0..5 {
        let mut choices = resolutions();
        match axis {
            0 => {
                choices.pop();
            }
            1 => choices.push(choices[0].clone()),
            2 => choices[1] = choices[0].clone(),
            3 => choices[0].address = record(2, b"").address,
            _ => choices[0].address = record(100, b"").address,
        }
        context(OperationLimits::default(), |cx| {
            cx.reserve_staging(17).unwrap();
            assert!(
                p.prepare_candidate(
                    &request(&p, &choices),
                    RecordMergeCandidateLimits::default(),
                    cx
                )
                .is_err()
            );
            assert_eq!(cx.work().staging_bytes, 17);
        });
        assert_eq!(s.pending().unwrap(), usage);
    }
    assert_eq!(f.image(), image);
}
#[test]
fn exact_candidate_limits_and_every_cumulative_operation_axis_release_failed_ownership() {
    let f = Fixture::new();
    let image = f.image();
    let (s, b, t) = f.opened(SessionPendingLimits::default());
    let p = context(OperationLimits::default(), |cx| {
        s.plan_merge(&b, &t, RecordMergeLimits::default(), cx)
    })
    .unwrap();
    let usage = s.pending().unwrap();
    let choices = resolutions();
    let (bytes, work) = context(OperationLimits::default(), |cx| {
        cx.reserve_staging(17).unwrap();
        let c = p
            .prepare_candidate(
                &request(&p, &choices),
                RecordMergeCandidateLimits {
                    max_changes: 5,
                    ..Default::default()
                },
                cx,
            )
            .unwrap();
        assert_eq!(c.changes(), 5);
        (c.retained_bytes(), cx.work())
    });
    for axis in 0..9 {
        let mut limits = RecordMergeCandidateLimits {
            max_changes: 5,
            max_retained_bytes: bytes,
        };
        let mut op = OperationLimits {
            max_work: work.work,
            max_input_bytes: work.input_bytes,
            max_output_bytes: work.output_bytes,
            max_records: work.records,
            max_record_bytes: work.record_bytes,
            max_staging_bytes: work.peak_staging_bytes,
            ..Default::default()
        };
        match axis {
            1 => limits.max_changes -= 1,
            2 => limits.max_retained_bytes -= 1,
            3 => op.max_work -= 1,
            4 => op.max_input_bytes -= 1,
            5 => op.max_output_bytes -= 1,
            6 => op.max_records -= 1,
            7 => op.max_record_bytes -= 1,
            8 => op.max_staging_bytes -= 1,
            _ => {}
        }
        context(op, |cx| {
            cx.reserve_staging(17).unwrap();
            let c = p.prepare_candidate(&request(&p, &choices), limits, cx);
            assert_eq!(c.is_ok(), axis == 0, "axis {axis}");
            assert_eq!(cx.work().staging_bytes, 17);
        });
        assert_eq!(s.pending().unwrap(), usage, "axis {axis}");
    }
    context(
        OperationLimits {
            max_input_bytes: work.input_bytes,
            ..Default::default()
        },
        |cx| {
            drop(
                p.prepare_candidate(
                    &request(&p, &choices),
                    RecordMergeCandidateLimits {
                        max_changes: 5,
                        ..Default::default()
                    },
                    cx,
                )
                .unwrap(),
            );
            assert!(
                p.prepare_candidate(
                    &request(&p, &choices),
                    RecordMergeCandidateLimits::default(),
                    cx
                )
                .is_err()
            );
            assert_eq!(cx.work().staging_bytes, 0);
        },
    );
    assert_eq!(f.image(), image);
}
#[test]
fn empty_candidates_and_edited_noops_preserve_model_and_never_publish() {
    let f = Fixture::new();
    let image = f.image();
    let (s, b, t) = f.opened(SessionPendingLimits::default());
    let empty = context(OperationLimits::default(), |cx| {
        s.plan_merge(
            s.snapshot(),
            s.snapshot(),
            RecordMergeLimits {
                max_affected_records: 0,
                ..Default::default()
            },
            cx,
        )
    })
    .unwrap();
    let c = context(OperationLimits::default(), |cx| {
        empty.prepare_candidate(
            &request(&empty, &[]),
            RecordMergeCandidateLimits {
                max_changes: 0,
                ..Default::default()
            },
            cx,
        )
    })
    .unwrap();
    assert_eq!(c.changes(), 0);
    assert_eq!(c.resulting_summary(), s.summary());
    assert!(rows(&s, &c).is_empty());
    drop(c);
    drop(empty);
    let p = context(OperationLimits::default(), |cx| {
        s.plan_merge(&b, &t, RecordMergeLimits::default(), cx)
    })
    .unwrap();
    let mut choices = resolutions();
    choices[0].choice = RecordMergeResolutionChoice::Edited(b"ours".to_vec());
    choices[1].choice = RecordMergeResolutionChoice::Choose(merge::Choice::Ours);
    let c = prepare(&p, &choices);
    assert_eq!(
        rows(&s, &c).keys().copied().collect::<Vec<_>>(),
        vec![2, 6, 7]
    );
    assert_eq!(f.image(), image);
}
#[test]
fn edited_input_is_copied_and_pending_capacity_survives_plan_drop_and_fresh_contexts() {
    let f = Fixture::new();
    let (s, b, t) = f.opened(SessionPendingLimits {
        max_leases: 2,
        ..Default::default()
    });
    let p = context(OperationLimits::default(), |cx| {
        s.plan_merge(&b, &t, RecordMergeLimits::default(), cx)
    })
    .unwrap();
    let mut choices = resolutions();
    let c = prepare(&p, &choices);
    let usage = s.pending().unwrap();
    assert_eq!(usage.leases, 2);
    choices[0].choice = RecordMergeResolutionChoice::Edited(b"changed after preparation".to_vec());
    assert_eq!(rows(&s, &c)[&3].1, Some(b"resolved".to_vec()));
    context(OperationLimits::default(), |cx| {
        assert!(
            p.prepare_candidate(
                &request(&p, &choices),
                RecordMergeCandidateLimits::default(),
                cx
            )
            .is_err()
        )
    });
    assert_eq!(s.pending().unwrap(), usage);
    drop(p);
    assert_eq!(
        s.pending().unwrap(),
        SessionPendingUsage {
            leases: 1,
            bytes: c.retained_bytes()
        }
    );
    let (other, _, _) = f.opened(SessionPendingLimits::default());
    let mut calls = 0;
    context(OperationLimits::default(), |cx| {
        assert!(
            other
                .visit_merge_candidate(&c, cx, |_, _| {
                    calls += 1;
                    Ok(())
                })
                .is_err()
        )
    });
    assert_eq!(calls, 0);
    let pool = s.owner.related().unwrap();
    drop(s);
    assert_eq!(
        pool.pending().unwrap(),
        SessionPendingUsage {
            leases: 1,
            bytes: c.retained_bytes()
        }
    );
    drop(c);
    assert_eq!(pool.pending().unwrap(), SessionPendingUsage::default());
}
#[test]
fn candidate_observers_refuse_late_cancellation_deadline_and_context_replacement() {
    struct Signals {
        time: Cell<Duration>,
        cancel: Cell<bool>,
    }
    impl Clock for Signals {
        fn now(&self) -> Duration {
            self.time.get()
        }
    }
    impl Cancellation for Signals {
        fn is_cancelled(&self) -> bool {
            self.cancel.get()
        }
    }
    let f = Fixture::new();
    let image = f.image();
    let (s, b, t) = f.opened(SessionPendingLimits::default());
    let p = context(OperationLimits::default(), |cx| {
        s.plan_merge(&b, &t, RecordMergeLimits::default(), cx)
    })
    .unwrap();
    let c = prepare(&p, &resolutions());
    let usage = s.pending().unwrap();
    for cancel in [false, true] {
        let signals = Signals {
            time: Cell::new(Duration::ZERO),
            cancel: Cell::new(false),
        };
        let mut cx = OperationContext::new(
            OperationLimits {
                max_duration: Duration::from_secs(1),
                ..Default::default()
            },
            &signals,
            &signals,
        )
        .unwrap();
        cx.reserve_staging(17).unwrap();
        let mut calls = 0;
        assert!(
            s.visit_merge_candidate(&c, &mut cx, |_, cx| {
                calls += 1;
                cx.reserve_staging(13)?;
                if cancel {
                    signals.cancel.set(true);
                } else {
                    signals.time.set(Duration::from_secs(2));
                }
                Ok(())
            })
            .is_err()
        );
        assert_eq!(calls, 1);
        assert_eq!(cx.work().staging_bytes, 30);
    }
    context(OperationLimits::default(), |cx| {
        assert!(
            s.visit_merge_candidate(&c, cx, |_, cx| {
                *cx = OperationContext::new(OperationLimits::default(), &Still, &NeverCancelled)
                    .unwrap();
                Ok(())
            })
            .is_err()
        )
    });
    assert_eq!(s.pending().unwrap(), usage);
    assert_eq!(f.image(), image);
}
#[test]
fn preparation_midpoint_and_final_deadlines_release_all_candidate_storage() {
    let f = Fixture::new();
    let image = f.image();
    let (s, b, t) = f.opened(SessionPendingLimits::default());
    let p = context(OperationLimits::default(), |cx| {
        s.plan_merge(&b, &t, RecordMergeLimits::default(), cx)
    })
    .unwrap();
    let choices = resolutions();
    let usage = s.pending().unwrap();
    let steps = Steps(Cell::new(0));
    let mut cx =
        OperationContext::new(OperationLimits::default(), &steps, &NeverCancelled).unwrap();
    cx.reserve_staging(17).unwrap();
    drop(
        p.prepare_candidate(
            &request(&p, &choices),
            RecordMergeCandidateLimits::default(),
            &mut cx,
        )
        .unwrap(),
    );
    let complete = steps.0.get();
    for stop in [complete / 2, complete - 1] {
        for cancel in [false, true] {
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
                p.prepare_candidate(
                    &request(&p, &choices),
                    RecordMergeCandidateLimits::default(),
                    &mut cx
                )
                .is_err()
            );
            assert_eq!(cx.work().staging_bytes, 17);
            assert_eq!(s.pending().unwrap(), usage);
        }
    }
    assert_eq!(f.image(), image);
}
#[test]
fn missing_selected_content_retires_owner_without_retaining_a_partial_candidate() {
    let f = Fixture::new();
    let (s, b, t) = f.opened(SessionPendingLimits::default());
    let p = context(OperationLimits::default(), |cx| {
        s.plan_merge(&b, &t, RecordMergeLimits::default(), cx)
    })
    .unwrap();
    let usage = s.pending().unwrap();
    let missing = projected(&record(2, b"theirs")).2;
    let write = f.repository.db.begin_write().unwrap();
    write
        .open_table(crate::repository::OBJECTS)
        .unwrap()
        .remove(missing.as_bytes().as_slice())
        .unwrap();
    write.commit().unwrap();
    let image = f.image();
    context(OperationLimits::default(), |cx| {
        assert!(
            p.prepare_candidate(
                &request(&p, &resolutions()),
                RecordMergeCandidateLimits::default(),
                cx
            )
            .is_err()
        )
    });
    assert!(s.is_retired());
    assert_eq!(s.pending().unwrap(), usage);
    assert_eq!(f.image(), image);
}

#[test]
fn inspecting_deletions_obeys_record_and_address_limits_without_consuming_candidate() {
    let f = Fixture::new();
    let image = f.image();
    let (s, b, t) = f.opened(SessionPendingLimits::default());
    let p = context(OperationLimits::default(), |cx| {
        s.plan_merge(&b, &t, RecordMergeLimits::default(), cx)
    })
    .unwrap();
    let c = prepare(&p, &resolutions());
    let usage = s.pending().unwrap();
    context(
        OperationLimits {
            max_records: c.changes(),
            ..Default::default()
        },
        |cx| {
            s.visit_merge_candidate(&c, cx, |_, _| Ok(())).unwrap();
            assert_eq!(cx.work().records, c.changes());
        },
    );
    for axis in 0..3 {
        let mut op = OperationLimits::default();
        match axis {
            0 => op.max_records = c.changes() - 1,
            1 => op.max_namespace_bytes = 1,
            _ => op.max_key_bytes = 0,
        }
        context(op, |cx| {
            assert!(s.visit_merge_candidate(&c, cx, |_, _| Ok(())).is_err())
        });
        assert_eq!(s.pending().unwrap(), usage);
    }
    assert_eq!(f.image(), image);
}

#[test]
fn captured_whole_model_growth_and_edited_value_bounds_refuse_before_publication() {
    let f = Fixture::new();
    let image = f.image();
    let (_, b, t) = f.opened(SessionPendingLimits::default());
    for axis in 0..3 {
        let mut limits = OperationLimits::default();
        match axis {
            0 => limits.max_records = f.models[1].len(),
            1 => limits.max_record_bytes = f.models[1].values().map(|v| 3 + v.len()).sum(),
            _ => limits.max_value_bytes = 4096,
        }
        let s = context(limits, |cx| {
            RecordEditSession::open(
                &f.repository,
                "main".into(),
                f.ours,
                SessionPendingLimits::default(),
                cx,
            )
        })
        .unwrap();
        let p = context(OperationLimits::default(), |cx| {
            s.plan_merge(&b, &t, RecordMergeLimits::default(), cx)
        })
        .unwrap();
        let usage = s.pending().unwrap();
        let mut choices = resolutions();
        if axis == 2 {
            choices[0].choice = RecordMergeResolutionChoice::Edited(vec![0; 4097]);
        }
        context(OperationLimits::default(), |cx| {
            cx.reserve_staging(17).unwrap();
            assert!(
                p.prepare_candidate(
                    &request(&p, &choices),
                    RecordMergeCandidateLimits::default(),
                    cx
                )
                .is_err()
            );
            assert_eq!(cx.work().staging_bytes, 17);
        });
        assert_eq!(s.pending().unwrap(), usage);
        assert!(!s.is_retired());
    }
    assert_eq!(f.image(), image);
}

#[test]
fn historical_candidate_inspection_never_rewinds_cursor_and_format_drift_retires_it() {
    let f = Fixture::new();
    let (mut s, b, t) = f.opened(SessionPendingLimits::default());
    let p = context(OperationLimits::default(), |cx| {
        s.plan_merge(&b, &t, RecordMergeLimits::default(), cx)
    })
    .unwrap();
    let c = prepare(&p, &resolutions());
    let original = rows(&s, &c);
    drop(p);
    let input = crate::adapter::RecordBatch {
        project: s.declaration().project,
        branch: "main".into(),
        base: s.revision(),
        declaration: s.declaration_id(),
        transaction: TransactionId::from_bytes([33; 16]),
        message: "Later ordinary edit".into(),
        changes: vec![crate::adapter::RecordChange {
            address: record(10, b"").address,
            expected_blob: Some(projected(&record(10, b"ours-add")).2),
            value: Some(b"later".to_vec()),
        }],
    };
    let edit = context(OperationLimits::default(), |cx| s.prepare(&input, cx)).unwrap();
    let saved = s.commit(&edit).unwrap().receipt.revision;
    drop(edit);
    assert_ne!(saved, f.ours);
    let image = f.image();
    assert_eq!(rows(&s, &c), original);
    assert_eq!(s.revision(), saved);
    assert_eq!(f.image(), image);
    let pending = s.pending().unwrap();
    f.repository
        .upgrade_merge_dag(crate::MaintenanceLimits::default())
        .unwrap();
    let image = f.image();
    let mut calls = 0;
    context(OperationLimits::default(), |cx| {
        assert!(
            s.visit_merge_candidate(&c, cx, |_, _| {
                calls += 1;
                Ok(())
            })
            .is_err()
        )
    });
    assert_eq!(calls, 0);
    assert!(s.is_retired());
    assert_eq!(s.pending().unwrap(), pending);
    assert_eq!(f.image(), image);
}
