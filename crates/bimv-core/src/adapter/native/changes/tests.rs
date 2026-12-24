// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use crate::{
    ProjectId, TransactionId,
    adapter::{
        AdapterDescriptor, Clock, IdentityKind, NeverCancelled, ReconstructionKind, Record,
        RecordAddress, ReferenceCoverage,
        native::{ImportModel, import_new_model},
    },
};
use std::{collections::BTreeMap, time::Duration};
struct Still;
impl Clock for Still {
    fn now(&self) -> Duration {
        Duration::ZERO
    }
}
fn context<T>(limits: OperationLimits, run: impl FnOnce(&mut OperationContext<'_>) -> T) -> T {
    run(&mut OperationContext::new(limits, &Still, &NeverCancelled).unwrap())
}
fn row(key: u8, value: &[u8]) -> Record {
    Record {
        address: RecordAddress {
            namespace: vec![0, 255],
            key: vec![key],
        },
        value: value.to_vec(),
    }
}
fn projected(row: &Record) -> (ElementId, Vec<u8>) {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(b"bimv/adapter-record-id/v1\0");
    for field in [&row.address.namespace, &row.address.key] {
        h.update((field.len() as u64).to_be_bytes());
        h.update(field);
    }
    let digest = h.finalize();
    let mut bytes = b"GBAR\0\x01".to_vec();
    for field in [&row.address.namespace, &row.address.key, &row.value] {
        bytes.extend_from_slice(&(field.len() as u64).to_be_bytes());
        bytes.extend_from_slice(field);
    }
    (
        ElementId::from_bytes(digest[..16].try_into().unwrap()),
        bytes,
    )
}
struct Rows(Vec<Record>);
impl RecordSource for Rows {
    fn visit(&self, sink: &mut dyn RecordSink, cx: &mut OperationContext<'_>) -> Result<()> {
        for row in &self.0 {
            sink.record(row.as_ref(), cx)?;
        }
        Ok(())
    }
    fn read(
        &self,
        address: RecordAddressRef<'_>,
        sink: &mut dyn RecordSink,
        cx: &mut OperationContext<'_>,
    ) -> Result<bool> {
        for row in &self.0 {
            if row.address.as_ref() == address {
                sink.record(row.as_ref(), cx)?;
                return Ok(true);
            }
        }
        Ok(false)
    }
}
struct Fixture {
    repo: Repository,
    before: ContentId,
    after: ContentId,
    declaration: AdapterDeclaration,
    _dir: tempfile::TempDir,
}
impl Fixture {
    fn new() -> Self {
        let builder = tempfile::Builder::new();
        #[cfg(unix)]
        let mut builder = builder;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(std::fs::Permissions::from_mode(0o700));
        }
        let dir = builder.tempdir().unwrap();
        let repo =
            Repository::create(dir.path().join("model"), ProjectId::from_bytes([215; 16])).unwrap();
        let declaration = AdapterDeclaration {
            project: repo.project(),
            lineage: vec![],
            descriptor: AdapterDescriptor {
                adapter_id: "it.bimopen.versions.change-test".into(),
                implementation_version: "1".into(),
                contract_version: 1,
                projection_version: 1,
                payload_read_version: 1,
                payload_write_version: 1,
                identity: IdentityKind::RepresentationOnly,
                identity_scheme: "raw-test".into(),
                identity_version: 1,
                reconstruction: ReconstructionKind::ExactRecords,
                reference_schema: None,
                references: ReferenceCoverage::NotInspected,
                descriptions: false,
                incremental: false,
                candidate_validation: false,
                incremental_validation: false,
                field_merge_proposals: false,
            },
        };
        let before = context(OperationLimits::default(), |cx| {
            import_new_model(
                &repo,
                &ImportModel {
                    branch: "main",
                    transaction: TransactionId::from_bytes([1; 16]),
                    declaration: &declaration,
                    message: "Literal baseline",
                },
                &Rows(vec![
                    row(0, b""),
                    row(1, b"before"),
                    row(2, &vec![99; 4096]),
                ]),
                cx,
            )
        })
        .unwrap()
        .revision;
        let (id0, old0) = projected(&row(0, b""));
        let (id1, old1) = projected(&row(1, b"before"));
        let (_, new1) = projected(&row(1, b""));
        let (id3, new3) = projected(&row(3, b"\0\xffnew"));
        let after = repo
            .commit_in_local_draft_profile(&CommitRequest {
                branch: "main".into(),
                transaction: TransactionId::from_bytes([2; 16]),
                expected_head: Some(before),
                message: "Literal changes".into(),
                changes: vec![
                    Change {
                        element: id0,
                        expected: Some(crate::draft::blob_id(&old0)),
                        value: None,
                    },
                    Change {
                        element: id1,
                        expected: Some(crate::draft::blob_id(&old1)),
                        value: Some(new1),
                    },
                    Change {
                        element: id3,
                        expected: None,
                        value: Some(new3),
                    },
                ],
            })
            .unwrap()
            .revision;
        Self {
            repo,
            before,
            after,
            declaration,
            _dir: dir,
        }
    }
    fn snapshots(&self) -> (NativeRecordSnapshot<'_>, NativeRecordSnapshot<'_>) {
        context(OperationLimits::default(), |cx| {
            (
                NativeRecordSnapshot::open(&self.repo, self.before, cx).unwrap(),
                NativeRecordSnapshot::open(&self.repo, self.after, cx).unwrap(),
            )
        })
    }
    fn image(&self) -> (ContentId, ContentId, Option<ContentId>) {
        (
            ContentId::hash(
                &std::fs::read(self._dir.path().join("model/repository.redb")).unwrap(),
            ),
            ContentId::hash(
                &std::fs::read(self._dir.path().join("model/.bimv-storage/witness.json")).unwrap(),
            ),
            self.repo.head("main").unwrap(),
        )
    }
}
fn compare(
    before: &NativeRecordSnapshot<'_>,
    after: &NativeRecordSnapshot<'_>,
    cx: &mut OperationContext<'_>,
) -> Result<tree::ChangeReport> {
    before.visit_record_changes(after, tree::ChangeLimits::default(), cx, |_, _| Ok(()))
}

#[test]
fn literal_record_delta_preserves_empty_binary_payloads_and_skips_unchanged_large_values() {
    let f = Fixture::new();
    let image = f.image();
    let (before, after) = f.snapshots();
    let mut seen = BTreeMap::new();
    context(
        OperationLimits {
            max_input_bytes: 1024,
            ..Default::default()
        },
        |cx| {
            let report = before
                .visit_record_changes(&after, tree::ChangeLimits::default(), cx, |delta, _| {
                    assert_eq!(delta.address.namespace, b"\0\xff");
                    for (raw, blob) in [
                        (delta.before, delta.before_blob),
                        (delta.after, delta.after_blob),
                    ] {
                        assert_eq!(
                            raw.map(|raw| crate::draft::blob_id(
                                &projected(&row(delta.address.key[0], raw)).1
                            )),
                            blob
                        );
                    }
                    seen.insert(
                        delta.address.key[0],
                        (
                            delta.before.map(<[u8]>::to_vec),
                            delta.after.map(<[u8]>::to_vec),
                        ),
                    );
                    Ok(())
                })
                .unwrap();
            assert_eq!(
                (
                    report.changes,
                    report.added,
                    report.modified,
                    report.removed
                ),
                (3, 1, 1, 1)
            );
            assert!(cx.work().input_bytes < 1024);
            assert_eq!(cx.work().staging_bytes, 0);
        },
    );
    assert_eq!(
        seen,
        BTreeMap::from([
            (0, (Some(vec![]), None)),
            (1, (Some(b"before".to_vec()), Some(vec![]))),
            (3, (None, Some(b"\0\xffnew".to_vec())))
        ])
    );
    assert_eq!(f.image(), image);
}
#[test]
fn exact_operation_caps_are_cumulative_and_failed_visits_release_payload_scratch() {
    let f = Fixture::new();
    let (before, after) = f.snapshots();
    let work = context(OperationLimits::default(), |cx| {
        cx.reserve_staging(17).unwrap();
        compare(&before, &after, cx).unwrap();
        cx.work()
    });
    for axis in 0..6 {
        let mut limits = OperationLimits {
            max_work: work.work,
            max_input_bytes: work.input_bytes,
            max_records: work.records,
            max_record_bytes: work.record_bytes,
            max_staging_bytes: work.peak_staging_bytes,
            ..Default::default()
        };
        match axis {
            1 => limits.max_work -= 1,
            2 => limits.max_input_bytes -= 1,
            3 => limits.max_records -= 1,
            4 => limits.max_record_bytes -= 1,
            5 => limits.max_staging_bytes -= 1,
            _ => {}
        }
        context(limits, |cx| {
            cx.reserve_staging(17).unwrap();
            let result = compare(&before, &after, cx);
            assert_eq!(result.is_ok(), axis == 0);
            assert_eq!(cx.work().staging_bytes, 17);
        });
    }
    context(
        OperationLimits {
            max_input_bytes: work.input_bytes,
            ..Default::default()
        },
        |cx| {
            compare(&before, &after, cx).unwrap();
            assert!(compare(&before, &after, cx).is_err());
            assert_eq!(cx.work().staging_bytes, 0);
        },
    );
}
#[test]
fn callback_staging_is_preserved_on_refusal_and_replaced_context_is_rejected() {
    let f = Fixture::new();
    let image = f.image();
    let (before, after) = f.snapshots();
    context(OperationLimits::default(), |cx| {
        cx.reserve_staging(17).unwrap();
        assert!(
            before
                .visit_record_changes(&after, tree::ChangeLimits::default(), cx, |_, cx| {
                    cx.reserve_staging(13)?;
                    Err(Error::Limit("test observer refuses"))
                })
                .is_err()
        );
        assert_eq!(cx.work().staging_bytes, 30);
    });
    context(OperationLimits::default(), |cx| {
        assert!(
            before
                .visit_record_changes(&after, tree::ChangeLimits::default(), cx, |_, cx| {
                    *cx =
                        OperationContext::new(OperationLimits::default(), &Still, &NeverCancelled)
                            .unwrap();
                    Ok(())
                })
                .is_err()
        );
    });
    assert_eq!(f.image(), image);
}
#[test]
fn cancellation_and_deadline_after_provisional_output_release_owned_scratch() {
    use std::cell::Cell;
    struct Signals {
        time: Cell<Duration>,
        cancelled: Cell<bool>,
    }
    impl Clock for Signals {
        fn now(&self) -> Duration {
            self.time.get()
        }
    }
    impl crate::adapter::Cancellation for Signals {
        fn is_cancelled(&self) -> bool {
            self.cancelled.get()
        }
    }
    let f = Fixture::new();
    let image = f.image();
    let (before, after) = f.snapshots();
    for cancel in [false, true] {
        let signals = Signals {
            time: Cell::new(Duration::ZERO),
            cancelled: Cell::new(false),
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
        let result =
            before.visit_record_changes(&after, tree::ChangeLimits::default(), &mut cx, |_, _| {
                calls += 1;
                if cancel {
                    signals.cancelled.set(true);
                } else {
                    signals.time.set(Duration::from_secs(2));
                }
                Ok(())
            });
        assert!(result.is_err());
        assert_eq!(calls, 1);
        assert_eq!(cx.work().staging_bytes, 17);
        assert_eq!(f.image(), image);
    }
}
#[test]
fn foreign_handles_and_different_declarations_cannot_be_compared_as_one_projection() {
    let f = Fixture::new();
    let foreign = Fixture::new();
    let (before, _) = f.snapshots();
    let (_, outside) = foreign.snapshots();
    context(OperationLimits::default(), |cx| {
        assert!(compare(&before, &outside, cx).is_err())
    });
    f.repo.create_branch("different", None).unwrap();
    let mut declaration = f.declaration.clone();
    declaration.descriptor.implementation_version = "2".into();
    let revision = context(OperationLimits::default(), |cx| {
        import_new_model(
            &f.repo,
            &ImportModel {
                branch: "different",
                transaction: TransactionId::from_bytes([3; 16]),
                declaration: &declaration,
                message: "Different declaration",
            },
            &Rows(vec![row(1, b"before")]),
            cx,
        )
    })
    .unwrap()
    .revision;
    let changed = context(OperationLimits::default(), |cx| {
        NativeRecordSnapshot::open(&f.repo, revision, cx)
    })
    .unwrap();
    context(OperationLimits::default(), |cx| {
        assert!(compare(&before, &changed, cx).is_err())
    });
}
#[test]
fn revision_and_task_gates_refuse_before_unavailable_reads_or_identity_skips() {
    let f = Fixture::new();
    let mut gates = 0;
    let error = f
        .repo
        .visit_changes_preflight(
            ContentId::from_bytes([0; 32]),
            f.after,
            tree::ChangeLimits::default(),
            |event| {
                gates += 1;
                assert!(matches!(
                    event,
                    RecordChangeEvent::BeforeStructureHash { .. }
                ));
                Err(Error::Limit("before revision read"))
            },
        )
        .unwrap_err();
    assert!(matches!(error, Error::Limit("before revision read")));
    assert_eq!(gates, 1);
    let mut structures = 0;
    let error = f
        .repo
        .visit_changes_preflight(f.before, f.before, tree::ChangeLimits::default(), |event| {
            match event {
                RecordChangeEvent::BeforeStructureHash { .. } => {
                    structures += 1;
                    Ok(())
                }
                RecordChangeEvent::BeforeTask => Err(Error::Limit("before equal task")),
                _ => panic!("no changed row expected"),
            }
        })
        .unwrap_err();
    assert!(matches!(error, Error::Limit("before equal task")));
    assert_eq!(structures, 2);
}
