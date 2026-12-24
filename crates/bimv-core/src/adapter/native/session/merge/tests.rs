// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use crate::adapter::{
    AdapterDescriptor, Cancellation, Clock, NeverCancelled, OperationLimits, Record, RecordSink,
    RecordSource, ReferenceCoverage,
};
use crate::{Change, ProjectId, TransactionId};
use sha2::{Digest, Sha256};
use std::{cell::Cell, time::Duration};
mod candidate;
mod multi_open;
struct Still;
impl Clock for Still {
    fn now(&self) -> Duration {
        Duration::ZERO
    }
}
fn context<T>(limits: OperationLimits, f: impl FnOnce(&mut OperationContext<'_>) -> T) -> T {
    f(&mut OperationContext::new(limits, &Still, &NeverCancelled).unwrap())
}
fn record(key: u8, value: &[u8]) -> Record {
    Record {
        address: RecordAddress {
            namespace: vec![0, 255],
            key: vec![key],
        },
        value: value.to_vec(),
    }
}
// Independent literal projection and BLOB framing, not the production codec.
fn projected(row: &Record) -> (ElementId, Vec<u8>, ContentId) {
    let mut hash = Sha256::new();
    hash.update(b"bimv/adapter-record-id/v1\0");
    for field in [&row.address.namespace, &row.address.key] {
        hash.update((field.len() as u64).to_be_bytes());
        hash.update(field);
    }
    let digest = hash.finalize();
    let mut bytes = b"GBAR\0\x01".to_vec();
    for field in [&row.address.namespace, &row.address.key, &row.value] {
        bytes.extend_from_slice(&(field.len() as u64).to_be_bytes());
        bytes.extend_from_slice(field);
    }
    let mut blob = b"GB\x01\x00".to_vec();
    blob.extend_from_slice(&bytes);
    (
        ElementId::from_bytes(digest[..16].try_into().unwrap()),
        bytes,
        ContentId::hash(&blob),
    )
}
struct Rows(Vec<Record>);
impl RecordSource for Rows {
    fn visit(&self, out: &mut dyn RecordSink, cx: &mut OperationContext<'_>) -> Result<()> {
        for row in &self.0 {
            out.record(row.as_ref(), cx)?;
        }
        Ok(())
    }
    fn read(
        &self,
        a: RecordAddressRef<'_>,
        out: &mut dyn RecordSink,
        cx: &mut OperationContext<'_>,
    ) -> Result<bool> {
        for row in &self.0 {
            if row.address.as_ref() == a {
                out.record(row.as_ref(), cx)?;
                return Ok(true);
            }
        }
        Ok(false)
    }
}
type Model = BTreeMap<u8, Vec<u8>>;
struct Fixture {
    repository: Repository,
    base: ContentId,
    ours: ContentId,
    theirs: ContentId,
    models: [Model; 3],
    _directory: tempfile::TempDir,
}
impl Fixture {
    fn new() -> Self {
        Self::kind(
            IdentityKind::PermanentBirth,
            ReconstructionKind::ExactRecords,
        )
    }
    fn kind(identity: IdentityKind, reconstruction: ReconstructionKind) -> Self {
        let builder = tempfile::Builder::new();
        #[cfg(unix)]
        let mut builder = builder;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(std::fs::Permissions::from_mode(0o700));
        }
        let directory = builder.tempdir().unwrap();
        let repository = Repository::create(
            directory.path().join("model"),
            ProjectId::from_bytes([216; 16]),
        )
        .unwrap();
        let base = BTreeMap::from([
            (0, vec![77; 4096]),
            (1, b"a".to_vec()),
            (2, b"b".to_vec()),
            (3, b"c".to_vec()),
            (4, b"d".to_vec()),
            (6, vec![]),
            (8, b"e".to_vec()),
            (9, b"f".to_vec()),
        ]);
        let mut ours = base.clone();
        ours.insert(1, b"ours".to_vec());
        ours.insert(3, b"ours".to_vec());
        ours.remove(&4);
        ours.insert(5, b"same".to_vec());
        ours.remove(&8);
        ours.insert(9, b"both".to_vec());
        ours.insert(10, b"ours-add".to_vec());
        let mut theirs = base.clone();
        theirs.insert(2, b"theirs".to_vec());
        theirs.insert(3, b"theirs".to_vec());
        theirs.insert(4, b"edit".to_vec());
        theirs.insert(5, b"same".to_vec());
        theirs.remove(&6);
        theirs.insert(7, vec![]);
        theirs.remove(&8);
        theirs.insert(9, b"both".to_vec());
        let declaration = AdapterDeclaration {
            project: repository.project(),
            lineage: b"host-established-test-lineage".to_vec(),
            descriptor: AdapterDescriptor {
                adapter_id: "it.bimopen.versions.test.merge".into(),
                implementation_version: "1".into(),
                contract_version: 1,
                projection_version: 1,
                payload_read_version: 1,
                payload_write_version: 1,
                identity,
                identity_scheme: "test-addresses".into(),
                identity_version: 1,
                reconstruction,
                reference_schema: None,
                references: ReferenceCoverage::NotInspected,
                descriptions: false,
                incremental: false,
                candidate_validation: false,
                incremental_validation: false,
                field_merge_proposals: false,
            },
        };
        let original = context(OperationLimits::default(), |cx| {
            crate::adapter::native::import_new_model(
                &repository,
                &crate::adapter::native::ImportModel {
                    branch: "main",
                    transaction: TransactionId::from_bytes([1; 16]),
                    declaration: &declaration,
                    message: "Independent three-way baseline",
                },
                &Rows(
                    base.iter()
                        .map(|(key, value)| record(*key, value))
                        .collect(),
                ),
                cx,
            )
        })
        .unwrap()
        .revision;
        repository.create_branch("theirs", Some(original)).unwrap();
        let commit = |branch: &str, model: &Model, tx: u8| {
            let mut changes = Vec::new();
            for key in 0..=10 {
                if base.get(&key) != model.get(&key) {
                    changes.push(Change {
                        element: projected(&record(key, b"")).0,
                        expected: base.get(&key).map(|v| projected(&record(key, v)).2),
                        value: model.get(&key).map(|v| projected(&record(key, v)).1),
                    });
                }
            }
            repository
                .commit_in_local_draft_profile(&CommitRequest {
                    branch: branch.into(),
                    transaction: TransactionId::from_bytes([tx; 16]),
                    expected_head: Some(original),
                    message: "Independent endpoint".into(),
                    changes,
                })
                .unwrap()
                .revision
        };
        let a = commit("main", &ours, 2);
        let b = commit("theirs", &theirs, 3);
        Self {
            repository,
            base: original,
            ours: a,
            theirs: b,
            models: [base, ours, theirs],
            _directory: directory,
        }
    }
    fn opened(
        &self,
        pending: SessionPendingLimits,
    ) -> (
        RecordEditSession<'_>,
        NativeRecordSnapshot<'_>,
        NativeRecordSnapshot<'_>,
    ) {
        context(OperationLimits::default(), |cx| {
            (
                RecordEditSession::open(&self.repository, "main".into(), self.ours, pending, cx)
                    .unwrap(),
                NativeRecordSnapshot::open(&self.repository, self.base, cx).unwrap(),
                NativeRecordSnapshot::open(&self.repository, self.theirs, cx).unwrap(),
            )
        })
    }
    fn image(&self) -> (Vec<u8>, Vec<u8>, Option<ContentId>, Option<ContentId>) {
        let root = self._directory.path().join("model");
        (
            std::fs::read(root.join("repository.redb")).unwrap(),
            std::fs::read(root.join(".bimv-storage/witness.json")).unwrap(),
            self.repository.head("main").unwrap(),
            self.repository.head("theirs").unwrap(),
        )
    }
}
#[test]
fn literal_complete_model_oracle_matches_sparse_plan_and_explicit_conflicts() {
    let f = Fixture::new();
    let image = f.image();
    let (session, base, theirs) = f.opened(SessionPendingLimits::default());
    let plan = context(
        OperationLimits {
            max_input_bytes: 2048,
            ..Default::default()
        },
        |cx| {
            cx.reserve_staging(17).unwrap();
            let p = session
                .plan_merge(&base, &theirs, RecordMergeLimits::default(), cx)
                .unwrap();
            assert_eq!(cx.work().staging_bytes, 17);
            assert!(cx.work().input_bytes < 2048);
            p
        },
    );
    assert_eq!(
        (
            plan.base(),
            plan.ours(),
            plan.theirs(),
            plan.declaration_id()
        ),
        (f.base, f.ours, f.theirs, base.declaration_id())
    );
    assert!(!plan.semantically_validated());
    assert_eq!(
        (
            plan.summary().affected_records,
            plan.summary().automatic_changes,
            plan.summary().conflicts
        ),
        (10, 3, 3)
    );
    let mut observed = BTreeMap::new();
    let mut last = None;
    context(OperationLimits::default(), |cx| {
        plan.visit(cx, |row, _| {
            let key = row.address.key[0];
            assert_eq!(row.address.namespace, b"\0\xff");
            let id = projected(&record(key, b"")).0;
            assert!(last.is_none_or(|old| old < id));
            last = Some(id);
            let expected = f
                .models
                .each_ref()
                .map(|m| m.get(&key).map(|v| projected(&record(key, v)).2));
            assert_eq!([row.base, row.ours, row.theirs], expected);
            observed.insert(key, row.decision);
            Ok(())
        })
    })
    .unwrap();
    use merge::{Conflict::*, Decision::*};
    let cid = |key: u8, bytes: &[u8]| Some(projected(&record(key, bytes)).2);
    assert_eq!(
        observed,
        BTreeMap::from([
            (1, Selected(cid(1, b"ours"))),
            (2, Selected(cid(2, b"theirs"))),
            (3, Conflict(EditEdit)),
            (4, Conflict(EditDelete)),
            (5, Conflict(ConcurrentAdd)),
            (6, Selected(None)),
            (7, Selected(cid(7, b""))),
            (8, Selected(None)),
            (9, Selected(cid(9, b"both"))),
            (10, Selected(cid(10, b"ours-add")))
        ])
    );
    assert_eq!(
        session.pending().unwrap(),
        SessionPendingUsage {
            leases: 1,
            bytes: plan.summary().retained_bytes
        }
    );
    drop(plan);
    assert_eq!(session.pending().unwrap(), SessionPendingUsage::default());
    assert_eq!(f.image(), image);
}
#[test]
fn exact_plan_and_operation_caps_release_all_owned_staging_on_refusal() {
    let f = Fixture::new();
    let image = f.image();
    let (session, base, theirs) = f.opened(SessionPendingLimits::default());
    let (summary, work) = context(OperationLimits::default(), |cx| {
        cx.reserve_staging(17).unwrap();
        let p = session
            .plan_merge(&base, &theirs, RecordMergeLimits::default(), cx)
            .unwrap();
        (p.summary(), cx.work())
    });
    for axis in 0..8 {
        let mut limits = RecordMergeLimits {
            max_affected_records: summary.affected_records,
            max_plan_bytes: summary.retained_bytes,
            ..Default::default()
        };
        let mut operation = OperationLimits {
            max_work: work.work,
            max_input_bytes: work.input_bytes,
            max_records: work.records,
            max_record_bytes: work.record_bytes,
            max_staging_bytes: work.peak_staging_bytes,
            ..Default::default()
        };
        match axis {
            1 => limits.max_affected_records -= 1,
            2 => limits.max_plan_bytes -= 1,
            3 => operation.max_work -= 1,
            4 => operation.max_input_bytes -= 1,
            5 => operation.max_records -= 1,
            6 => operation.max_record_bytes -= 1,
            7 => operation.max_staging_bytes -= 1,
            _ => {}
        }
        context(operation, |cx| {
            cx.reserve_staging(17).unwrap();
            let result = session.plan_merge(&base, &theirs, limits, cx);
            assert_eq!(result.is_ok(), axis == 0, "axis {axis}");
            assert_eq!(cx.work().staging_bytes, 17);
        });
        assert_eq!(session.pending().unwrap(), SessionPendingUsage::default());
    }
    let (small, base, theirs) = f.opened(SessionPendingLimits {
        max_leases: 1,
        max_bytes: summary.retained_bytes - 1,
    });
    context(OperationLimits::default(), |cx| {
        assert!(
            small
                .plan_merge(&base, &theirs, RecordMergeLimits::default(), cx)
                .is_err()
        )
    });
    assert_eq!(small.pending().unwrap(), SessionPendingUsage::default());
    assert_eq!(f.image(), image);
}
#[test]
fn fresh_contexts_cannot_reset_shared_plan_retention_and_drop_restores_capacity() {
    let f = Fixture::new();
    let (session, base, theirs) = f.opened(SessionPendingLimits {
        max_leases: 2,
        ..Default::default()
    });
    let plan = || {
        context(OperationLimits::default(), |cx| {
            session.plan_merge(&base, &theirs, RecordMergeLimits::default(), cx)
        })
    };
    let first = plan().unwrap();
    let bytes = first.summary().retained_bytes;
    let second = plan().unwrap();
    assert!(plan().is_err());
    assert_eq!(
        session.pending().unwrap(),
        SessionPendingUsage {
            leases: 2,
            bytes: 2 * bytes
        }
    );
    drop(first);
    let replacement = plan().unwrap();
    drop(second);
    drop(replacement);
    assert_eq!(session.pending().unwrap(), SessionPendingUsage::default());
}
#[test]
fn zero_affected_allowance_accepts_empty_plan_and_reusable_identity_stays_unvalidated() {
    let f = Fixture::kind(
        IdentityKind::LineageScopedReusable,
        ReconstructionKind::ExactRecords,
    );
    let (session, base, theirs) = f.opened(SessionPendingLimits::default());
    context(OperationLimits::default(), |cx| {
        let p = session
            .plan_merge(&base, &theirs, RecordMergeLimits::default(), cx)
            .unwrap();
        assert!(!p.semantically_validated());
    });
    let old = context(OperationLimits::default(), |cx| {
        RecordEditSession::open(
            &f.repository,
            "main".into(),
            f.base,
            SessionPendingLimits::default(),
            cx,
        )
    })
    .unwrap();
    context(OperationLimits::default(), |cx| {
        let p = old
            .plan_merge(
                &base,
                &base,
                RecordMergeLimits {
                    max_affected_records: 0,
                    ..Default::default()
                },
                cx,
            )
            .unwrap();
        assert_eq!(p.summary().affected_records, 0);
        let mut calls = 0;
        p.visit(cx, |_, _| {
            calls += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!(calls, 0);
    });
}
#[test]
fn representation_only_opaque_foreign_and_changed_declarations_are_refused() {
    for (identity, reconstruction) in [
        (
            IdentityKind::RepresentationOnly,
            ReconstructionKind::ExactRecords,
        ),
        (
            IdentityKind::PermanentBirth,
            ReconstructionKind::ExactFileBytes,
        ),
    ] {
        let f = Fixture::kind(identity, reconstruction);
        let image = f.image();
        let (s, b, t) = f.opened(SessionPendingLimits::default());
        context(OperationLimits::default(), |cx| {
            assert!(
                s.plan_merge(&b, &t, RecordMergeLimits::default(), cx)
                    .is_err()
            )
        });
        assert_eq!(s.pending().unwrap(), SessionPendingUsage::default());
        assert_eq!(f.image(), image);
    }
    let f = Fixture::new();
    let g = Fixture::new();
    let (s, b, _) = f.opened(SessionPendingLimits::default());
    let (_, _, foreign) = g.opened(SessionPendingLimits::default());
    context(OperationLimits::default(), |cx| {
        assert!(
            s.plan_merge(&b, &foreign, RecordMergeLimits::default(), cx)
                .is_err()
        )
    });
    f.repository.create_branch("different", None).unwrap();
    let mut declaration = s.declaration().clone();
    declaration.descriptor.implementation_version = "2".into();
    let revision = context(OperationLimits::default(), |cx| {
        crate::adapter::native::import_new_model(
            &f.repository,
            &crate::adapter::native::ImportModel {
                branch: "different",
                transaction: TransactionId::from_bytes([4; 16]),
                declaration: &declaration,
                message: "Different declaration",
            },
            &Rows(vec![record(1, b"a")]),
            cx,
        )
    })
    .unwrap()
    .revision;
    let different = context(OperationLimits::default(), |cx| {
        NativeRecordSnapshot::open(&f.repository, revision, cx)
    })
    .unwrap();
    context(OperationLimits::default(), |cx| {
        assert!(
            s.plan_merge(&b, &different, RecordMergeLimits::default(), cx)
                .is_err()
        )
    });
}
#[test]
fn observer_refusal_and_context_replacement_do_not_consume_or_mutate_the_plan() {
    let f = Fixture::new();
    let image = f.image();
    let (s, b, t) = f.opened(SessionPendingLimits::default());
    let p = context(OperationLimits::default(), |cx| {
        s.plan_merge(&b, &t, RecordMergeLimits::default(), cx)
    })
    .unwrap();
    let usage = s.pending().unwrap();
    context(OperationLimits::default(), |cx| {
        cx.reserve_staging(17).unwrap();
        assert!(
            p.visit(cx, |_, cx| {
                cx.reserve_staging(13)?;
                Err(Error::Limit("observer refuses"))
            })
            .is_err()
        );
        assert_eq!(cx.work().staging_bytes, 30);
    });
    context(OperationLimits::default(), |cx| {
        assert!(
            p.visit(cx, |_, cx| {
                *cx = OperationContext::new(OperationLimits::default(), &Still, &NeverCancelled)
                    .unwrap();
                Ok(())
            })
            .is_err()
        )
    });
    let mut count = 0;
    context(OperationLimits::default(), |cx| {
        p.visit(cx, |_, _| {
            count += 1;
            Ok(())
        })
    })
    .unwrap();
    assert_eq!(count, 10);
    assert_eq!(s.pending().unwrap(), usage);
    assert_eq!(f.image(), image);
}
struct Steps(Cell<u64>);
impl Clock for Steps {
    fn now(&self) -> Duration {
        let n = self.0.get() + 1;
        self.0.set(n);
        Duration::from_nanos(n)
    }
}
struct Cut<'a>(&'a Cell<u64>, u64);
impl Cancellation for Cut<'_> {
    fn is_cancelled(&self) -> bool {
        self.0.get() >= self.1
    }
}
#[test]
fn late_deadline_and_cancellation_release_inventory_and_keep_existing_caller_staging() {
    let f = Fixture::new();
    let image = f.image();
    let (s, b, t) = f.opened(SessionPendingLimits::default());
    let steps = Steps(Cell::new(0));
    let mut cx =
        OperationContext::new(OperationLimits::default(), &steps, &NeverCancelled).unwrap();
    cx.reserve_staging(17).unwrap();
    drop(
        s.plan_merge(&b, &t, RecordMergeLimits::default(), &mut cx)
            .unwrap(),
    );
    let completed_checks = steps.0.get();
    let midpoint = completed_checks / 2;
    assert!(midpoint > 10);
    for stop_at in [midpoint, completed_checks - 1] {
        for cancel in [false, true] {
            let steps = Steps(Cell::new(0));
            let cut = Cut(&steps.0, stop_at);
            let limits = OperationLimits {
                max_duration: if cancel {
                    Duration::from_secs(1)
                } else {
                    Duration::from_nanos(stop_at)
                },
                ..Default::default()
            };
            let mut cx =
                OperationContext::new(limits, &steps, if cancel { &cut } else { &NeverCancelled })
                    .unwrap();
            cx.reserve_staging(17).unwrap();
            assert!(
                s.plan_merge(&b, &t, RecordMergeLimits::default(), &mut cx)
                    .is_err()
            );
            assert!(cx.work().input_bytes > 0);
            assert!(cx.work().peak_staging_bytes > 17);
            assert_eq!(cx.work().staging_bytes, 17);
            assert_eq!(s.pending().unwrap(), SessionPendingUsage::default());
        }
    }
    assert_eq!(f.image(), image);
}
#[test]
fn missing_changed_payload_retires_owner_and_releases_partial_plan() {
    let f = Fixture::new();
    let (s, b, t) = f.opened(SessionPendingLimits::default());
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
        assert!(matches!(
            s.plan_merge(&b, &t, RecordMergeLimits::default(), cx),
            Err(Error::Missing(_))
        ))
    });
    assert!(s.is_retired());
    assert_eq!(s.pending().unwrap(), SessionPendingUsage::default());
    assert_eq!(f.image(), image);
    context(OperationLimits::default(), |cx| {
        assert!(
            s.plan_merge(&b, &b, RecordMergeLimits::default(), cx)
                .is_err()
        )
    });
}

#[test]
fn format_drift_retires_existing_plan_without_releasing_its_live_retention() {
    let f = Fixture::new();
    let (s, b, t) = f.opened(SessionPendingLimits::default());
    let p = context(OperationLimits::default(), |cx| {
        s.plan_merge(&b, &t, RecordMergeLimits::default(), cx)
    })
    .unwrap();
    let retained = s.pending().unwrap();
    f.repository
        .upgrade_merge_dag(crate::MaintenanceLimits::default())
        .unwrap();
    let image = f.image();
    let mut calls = 0;
    context(OperationLimits::default(), |cx| {
        assert!(
            p.visit(cx, |_, _| {
                calls += 1;
                Ok(())
            })
            .is_err()
        )
    });
    assert_eq!(calls, 0);
    assert!(s.is_retired());
    assert_eq!(s.pending().unwrap(), retained);
    drop(p);
    assert_eq!(s.pending().unwrap(), SessionPendingUsage::default());
    let (fresh, base, theirs) = f.opened(SessionPendingLimits::default());
    context(OperationLimits::default(), |cx| {
        assert_eq!(
            fresh
                .plan_merge(&base, &theirs, RecordMergeLimits::default(), cx)
                .unwrap()
                .summary()
                .affected_records,
            10
        )
    });
    assert_eq!(f.image(), image);
}

fn observation(
    plan: &RecordMergePlan<'_, '_>,
) -> Vec<(
    RecordAddress,
    [Option<ContentId>; 3],
    merge::Decision<ContentId>,
)> {
    let mut out = Vec::new();
    context(OperationLimits::default(), |cx| {
        plan.visit(cx, |row, _| {
            out.push((
                RecordAddress {
                    namespace: row.address.namespace.to_vec(),
                    key: row.address.key.to_vec(),
                },
                [row.base, row.ours, row.theirs],
                row.decision,
            ));
            Ok(())
        })
    })
    .unwrap();
    out
}
#[test]
fn source_deleted_backup_reconstructs_exact_plan_from_retained_endpoint_history() {
    let f = Fixture::new();
    let (s, b, t) = f.opened(SessionPendingLimits::default());
    let p = context(OperationLimits::default(), |cx| {
        s.plan_merge(&b, &t, RecordMergeLimits::default(), cx)
    })
    .unwrap();
    let expected = observation(&p);
    let summary = p.summary();
    let mut archive = Vec::new();
    f.repository
        .write_backup(&mut archive, crate::MaintenanceLimits::default())
        .unwrap();
    drop(p);
    drop(s);
    drop(b);
    drop(t);
    let Fixture {
        repository,
        base,
        ours,
        theirs,
        _directory: directory,
        ..
    } = f;
    let source = directory.path().join("model");
    let backup = directory.path().join("portable.backup");
    let destination = directory.path().join("restored");
    std::fs::write(&backup, archive).unwrap();
    drop(repository);
    std::fs::remove_dir_all(&source).unwrap();
    assert!(!source.exists());
    let (restored, _) = Repository::restore_backup(
        &backup,
        &destination,
        None,
        crate::MaintenanceLimits::default(),
    )
    .unwrap();
    let (s, b, t) = context(OperationLimits::default(), |cx| {
        (
            RecordEditSession::open(
                &restored,
                "main".into(),
                ours,
                SessionPendingLimits::default(),
                cx,
            )
            .unwrap(),
            NativeRecordSnapshot::open(&restored, base, cx).unwrap(),
            NativeRecordSnapshot::open(&restored, theirs, cx).unwrap(),
        )
    });
    let database = std::fs::read(destination.join("repository.redb")).unwrap();
    let witness = std::fs::read(destination.join(".bimv-storage/witness.json")).unwrap();
    let p = context(OperationLimits::default(), |cx| {
        s.plan_merge(&b, &t, RecordMergeLimits::default(), cx)
    })
    .unwrap();
    assert_eq!(p.summary(), summary);
    assert_eq!(observation(&p), expected);
    assert_eq!(restored.head("main").unwrap(), Some(ours));
    assert_eq!(restored.head("theirs").unwrap(), Some(theirs));
    assert_eq!(
        std::fs::read(destination.join("repository.redb")).unwrap(),
        database
    );
    assert_eq!(
        std::fs::read(destination.join(".bimv-storage/witness.json")).unwrap(),
        witness
    );
}
