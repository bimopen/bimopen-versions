// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use crate::{
    ElementId, MaintenanceLimits, ProjectId, TransactionId,
    adapter::{
        AdapterDescriptor, Cancellation, Clock, IdentityKind, NeverCancelled, OperationLimits,
        ReconstructionKind, Record, RecordAddress, RecordChange, RecordSink, RecordSource,
        ReferenceCoverage,
        native::{ImportModel, import_new_model},
    },
};
use sha2::{Digest, Sha256};
use std::{cell::Cell, collections::BTreeMap, time::Duration};

struct Still;
impl Clock for Still {
    fn now(&self) -> Duration {
        Duration::ZERO
    }
}
fn context<T>(limits: OperationLimits, f: impl FnOnce(&mut OperationContext<'_>) -> T) -> T {
    f(&mut OperationContext::new(limits, &Still, &NeverCancelled).unwrap())
}
fn tx(n: u8) -> TransactionId {
    TransactionId::from_bytes([n; 16])
}
fn record(n: u8, value: &[u8]) -> Record {
    Record {
        address: RecordAddress {
            namespace: vec![0, 255],
            key: vec![n],
        },
        value: value.to_vec(),
    }
}
struct Rows(Vec<Record>);
impl RecordSource for Rows {
    fn visit(&self, out: &mut dyn RecordSink, cx: &mut OperationContext<'_>) -> Result<()> {
        for row in &self.0 {
            cx.charge_work(1)?;
            out.record(row.as_ref(), cx)?;
        }
        Ok(())
    }
    fn read(
        &self,
        address: crate::adapter::RecordAddressRef<'_>,
        out: &mut dyn RecordSink,
        cx: &mut OperationContext<'_>,
    ) -> Result<bool> {
        for row in &self.0 {
            cx.charge_work(1)?;
            if row.address.as_ref() == address {
                out.record(row.as_ref(), cx)?;
                return Ok(true);
            }
        }
        Ok(false)
    }
}
// Literal independent GBAR framing/projection; these expectations do not use
// the codec or preparation kernel being tested.
fn projected(row: &Record) -> (ElementId, Vec<u8>) {
    let mut hash = Sha256::new();
    hash.update(b"bimv/adapter-record-id/v1\0");
    for bytes in [&row.address.namespace, &row.address.key] {
        hash.update((bytes.len() as u64).to_be_bytes());
        hash.update(bytes);
    }
    let digest = hash.finalize();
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
fn change(n: u8, before: Option<&[u8]>, after: Option<&[u8]>) -> RecordChange {
    RecordChange {
        address: record(n, &[]).address,
        expected_blob: before.map(|value| {
            let (_, bytes) = projected(&record(n, value));
            let mut blob = b"GB\x01\x00".to_vec();
            blob.extend_from_slice(&bytes);
            ContentId::hash(&blob)
        }),
        value: after.map(<[u8]>::to_vec),
    }
}
fn declaration(project: ProjectId) -> AdapterDeclaration {
    AdapterDeclaration {
        project,
        lineage: b"session-fixture-lineage".to_vec(),
        descriptor: AdapterDescriptor {
            adapter_id: "it.bimopen.versions.test.session".into(),
            implementation_version: "1".into(),
            contract_version: 1,
            projection_version: 1,
            payload_read_version: 1,
            payload_write_version: 1,
            identity: IdentityKind::RepresentationOnly,
            identity_scheme: "binary-test-address-v1".into(),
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
    }
}
struct Fixture {
    repository: Repository,
    revision: ContentId,
    _directory: tempfile::TempDir,
}
impl Fixture {
    fn new(count: u8) -> Self {
        Self::with_incremental(count, false)
    }

    fn with_incremental(count: u8, incremental: bool) -> Self {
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
            ProjectId::from_bytes([141; 16]),
        )
        .unwrap();
        let mut declaration = declaration(repository.project());
        declaration.descriptor.incremental = incremental;
        let rows = Rows((0..count).map(|n| record(n, &[n])).collect());
        let revision = context(OperationLimits::default(), |cx| {
            import_new_model(
                &repository,
                &ImportModel {
                    branch: "main",
                    transaction: tx(1),
                    declaration: &declaration,
                    message: "Independent session baseline",
                },
                &rows,
                cx,
            )
        })
        .unwrap()
        .revision;
        Self {
            repository,
            revision,
            _directory: directory,
        }
    }
    fn open(
        &self,
        limits: OperationLimits,
        pending: SessionPendingLimits,
    ) -> RecordEditSession<'_> {
        context(limits, |cx| {
            RecordEditSession::open(&self.repository, "main".into(), self.revision, pending, cx)
        })
        .unwrap()
    }
    fn retained(&self) -> (Vec<u8>, Vec<u8>, Vec<u8>, Option<ContentId>) {
        let mut archive = Vec::new();
        self.repository
            .write_backup(&mut archive, MaintenanceLimits::default())
            .unwrap();
        let root = self._directory.path().join("model");
        (
            archive,
            std::fs::read(root.join("repository.redb")).unwrap(),
            std::fs::read(root.join(".bimv-storage/witness.json")).unwrap(),
            self.repository.head("main").unwrap(),
        )
    }
}
fn batch(
    session: &RecordEditSession<'_>,
    transaction: u8,
    changes: Vec<RecordChange>,
) -> RecordBatch {
    RecordBatch {
        project: session.declaration().project,
        branch: "main".into(),
        base: session.revision(),
        declaration: session.declaration_id(),
        transaction: tx(transaction),
        message: "Checked generic session batch".into(),
        changes,
    }
}
fn prepare(session: &RecordEditSession<'_>, batch: &RecordBatch) -> PreparedRecordBatch {
    context(OperationLimits::default(), |cx| {
        let prepared = session.prepare(batch, cx).unwrap();
        assert_eq!(cx.work().staging_bytes, 0);
        prepared
    })
}
fn assert_model(session: &RecordEditSession<'_>, expected: &[Record]) {
    let actual = session
        .owner
        .repository()
        .records(session.revision(), crate::RecordReadLimits::default())
        .unwrap()
        .into_iter()
        .filter(|(id, _)| *id != crate::adapter::codec::manifest_id())
        .collect::<BTreeMap<_, _>>();
    let expected_rows = expected.iter().map(projected).collect::<BTreeMap<_, _>>();
    assert_eq!(actual, expected_rows);
    assert_eq!(
        session.summary(),
        SnapshotSummary {
            records: expected.len(),
            record_bytes: expected
                .iter()
                .map(|row| row.address.namespace.len() + row.address.key.len() + row.value.len())
                .sum()
        }
    );
}

#[test]
fn advancing_batches_match_independent_full_import_and_historical_retry_never_rewinds() {
    let fixture = Fixture::new(3);
    let mut session = fixture.open(OperationLimits::default(), SessionPendingLimits::default());
    let first = prepare(
        &session,
        &batch(
            &session,
            2,
            vec![
                change(0, Some(&[0]), Some(&[])),
                change(1, Some(&[1]), None),
                change(9, None, Some(&[255, 0])),
            ],
        ),
    );
    let result = session.commit(&first).unwrap();
    assert!(!result.receipt.replayed);
    assert!(!result.semantically_validated);
    assert_model(
        &session,
        &[record(0, &[]), record(2, &[2]), record(9, &[255, 0])],
    );
    let later = prepare(
        &session,
        &batch(&session, 3, vec![change(2, Some(&[2]), Some(&[8, 9, 10]))]),
    );
    session.commit(&later).unwrap();
    assert_model(
        &session,
        &[record(0, &[]), record(2, &[8, 9, 10]), record(9, &[255, 0])],
    );
    let now = (
        session.revision(),
        session.summary(),
        session.pending().unwrap(),
        fixture.retained(),
    );
    for retry in [
        session.retained_receipt(&first).unwrap().unwrap(),
        session.commit(&first).unwrap(),
    ] {
        assert!(retry.receipt.replayed);
        assert_eq!(retry.receipt.revision, result.receipt.revision);
        assert_eq!(retry.session_revision, now.0);
        assert_eq!(retry.session_summary, now.1);
    }
    assert_eq!(
        (
            session.revision(),
            session.summary(),
            session.pending().unwrap(),
            fixture.retained()
        ),
        now
    );
    // A second, complete import has a different history and the exact same
    // content tree as the independently listed expected final model.
    fixture.repository.create_branch("oracle", None).unwrap();
    let oracle = context(OperationLimits::default(), |cx| {
        import_new_model(
            &fixture.repository,
            &ImportModel {
                branch: "oracle",
                transaction: tx(4),
                declaration: session.declaration(),
                message: "Independent full model oracle",
            },
            &Rows(vec![
                record(0, &[]),
                record(2, &[8, 9, 10]),
                record(9, &[255, 0]),
            ]),
            cx,
        )
    })
    .unwrap();
    assert_eq!(
        fixture.repository.revision(oracle.revision).unwrap().root,
        fixture
            .repository
            .revision(session.revision())
            .unwrap()
            .root
    );
}

#[test]
fn pending_count_and_exact_byte_boundaries_survive_fresh_contexts_and_drop() {
    let fixture = Fixture::new(3);
    let probe = fixture.open(OperationLimits::default(), SessionPendingLimits::default());
    let input = batch(&probe, 2, vec![change(0, Some(&[0]), Some(&[10]))]);
    let bytes = prepare(&probe, &input).retained_bytes();
    for max_bytes in [bytes - 1, bytes] {
        let session = fixture.open(
            OperationLimits::default(),
            SessionPendingLimits {
                max_leases: 1,
                max_bytes,
            },
        );
        let before = fixture.retained();
        let result = context(OperationLimits::default(), |cx| session.prepare(&input, cx));
        if max_bytes < bytes {
            assert!(matches!(
                result,
                Err(Error::Limit("session pending capacity"))
            ));
            assert_eq!(session.pending().unwrap(), SessionPendingUsage::default());
        } else {
            let prepared = result.unwrap();
            assert_eq!(
                session.pending().unwrap(),
                SessionPendingUsage { leases: 1, bytes }
            );
            assert!(context(OperationLimits::default(), |cx| session.prepare(&input, cx)).is_err());
            assert_eq!(session.pending().unwrap().bytes, bytes);
            drop(prepared);
            assert_eq!(session.pending().unwrap(), SessionPendingUsage::default());
            drop(prepare(&session, &input));
        }
        assert_eq!(fixture.retained(), before);
    }
}

#[test]
fn invalid_or_cancelled_preparation_releases_only_its_own_retention() {
    let fixture = Fixture::new(3);
    let session = fixture.open(OperationLimits::default(), SessionPendingLimits::default());
    let input = batch(&session, 2, vec![change(0, Some(&[99]), Some(&[10]))]);
    let before = fixture.retained();
    context(OperationLimits::default(), |cx| {
        cx.reserve_staging(17).unwrap();
        assert!(matches!(
            session.prepare(&input, cx),
            Err(Error::Precondition(_))
        ));
        assert_eq!(cx.work().staging_bytes, 17);
    });
    assert_eq!(session.pending().unwrap(), SessionPendingUsage::default());
    assert!(!session.is_retired());
    let valid = batch(&session, 2, vec![change(0, Some(&[0]), Some(&[10]))]);
    let work = context(OperationLimits::default(), |cx| {
        drop(session.prepare(&valid, cx).unwrap());
        cx.work()
    });
    for limits in [
        OperationLimits {
            max_work: work.work - 1,
            ..OperationLimits::default()
        },
        OperationLimits {
            max_staging_bytes: work.peak_staging_bytes - 1,
            ..OperationLimits::default()
        },
    ] {
        context(limits, |cx| {
            assert!(session.prepare(&valid, cx).is_err());
            assert_eq!(cx.work().staging_bytes, 0);
        });
        assert_eq!(session.pending().unwrap(), SessionPendingUsage::default());
        assert!(!session.is_retired());
    }
    assert_eq!(fixture.retained(), before);
}

struct CountedClock {
    calls: Cell<usize>,
    expires_at: usize,
}
impl Clock for CountedClock {
    fn now(&self) -> Duration {
        let call = self.calls.get() + 1;
        self.calls.set(call);
        if call >= self.expires_at {
            Duration::from_secs(31)
        } else {
            Duration::ZERO
        }
    }
}
struct CancelAt<'a> {
    clock: &'a CountedClock,
    call: usize,
}
impl Cancellation for CancelAt<'_> {
    fn is_cancelled(&self) -> bool {
        self.clock.calls.get() >= self.call
    }
}
#[test]
fn late_real_cancellation_and_deadline_release_staged_requests_without_writes() {
    let fixture = Fixture::new(3);
    let session = fixture.open(OperationLimits::default(), SessionPendingLimits::default());
    let input = batch(&session, 2, vec![change(0, Some(&[0]), Some(&[10]))]);
    let measured = CountedClock {
        calls: Cell::new(0),
        expires_at: usize::MAX,
    };
    let mut cx =
        OperationContext::new(OperationLimits::default(), &measured, &NeverCancelled).unwrap();
    drop(session.prepare(&input, &mut cx).unwrap());
    let last_call = measured.calls.get();
    assert!(last_call > 5);
    let before = fixture.retained();
    for deadline in [false, true] {
        let clock = CountedClock {
            calls: Cell::new(0),
            expires_at: if deadline { last_call } else { usize::MAX },
        };
        let cancel = CancelAt {
            clock: &clock,
            call: last_call - 1,
        };
        let mut cx = OperationContext::new(
            OperationLimits::default(),
            &clock,
            if deadline { &NeverCancelled } else { &cancel },
        )
        .unwrap();
        let error = session
            .prepare(&input, &mut cx)
            .err()
            .expect("late interruption must refuse");
        if deadline {
            assert!(matches!(error, Error::Limit("adapter duration")));
        } else {
            assert!(
                matches!(error, Error::Invalid(message) if message == "adapter operation cancelled")
            );
        }
        assert!(
            cx.work().input_bytes > 0,
            "interruption follows actual point reads"
        );
        assert!(cx.work().peak_staging_bytes > 0);
        assert_eq!(cx.work().staging_bytes, 0);
        assert_eq!(session.pending().unwrap(), SessionPendingUsage::default());
        assert!(!session.is_retired());
        assert_eq!(fixture.retained(), before);
    }
    drop(prepare(&session, &input));
}

#[test]
fn foreign_prepared_owners_stale_inputs_and_transaction_reuse_do_not_publish() {
    let fixture = Fixture::new(3);
    let mut session = fixture.open(OperationLimits::default(), SessionPendingLimits::default());
    let mut other = fixture.open(OperationLimits::default(), SessionPendingLimits::default());
    let input = batch(&session, 2, vec![change(0, Some(&[0]), Some(&[10]))]);
    let prepared = prepare(&session, &input);
    let replica = Fixture::new(3);
    assert_eq!(replica.revision, fixture.revision);
    let mut other_replica =
        replica.open(OperationLimits::default(), SessionPendingLimits::default());
    let replica_before = replica.retained();
    assert!(other_replica.commit(&prepared).is_err());
    assert_eq!(replica.retained(), replica_before);
    let before = fixture.retained();
    assert!(other.commit(&prepared).is_err());
    assert!(other.retained_receipt(&prepared).is_err());
    assert_eq!(fixture.retained(), before);
    assert!(!other.is_retired());
    session.commit(&prepared).unwrap();
    let before = fixture.retained();
    let changed = prepare(
        &session,
        &batch(&session, 2, vec![change(1, Some(&[1]), Some(&[11]))]),
    );
    assert!(matches!(
        session.commit(&changed),
        Err(Error::TransactionReused)
    ));
    assert!(!session.is_retired());
    let stale = prepare(
        &other,
        &batch(&other, 3, vec![change(1, Some(&[1]), Some(&[11]))]),
    );
    assert!(matches!(other.commit(&stale), Err(Error::HeadChanged)));
    assert!(!other.is_retired());
    for fault in 0..5 {
        let mut bad = batch(&session, 4, vec![change(1, Some(&[1]), Some(&[11]))]);
        match fault {
            0 => bad.base = fixture.revision,
            1 => bad.project = ProjectId::from_bytes([8; 16]),
            2 => bad.declaration = ContentId::hash(b"foreign declaration"),
            3 => bad.branch = "other".into(),
            _ => bad.changes.push(bad.changes[0].clone()),
        };
        assert!(context(OperationLimits::default(), |cx| session.prepare(&bad, cx)).is_err());
        assert!(!session.is_retired());
    }
    assert_eq!(fixture.retained(), before);
}

#[test]
fn captured_model_bounds_refuse_growth_without_rescanning_complete_baseline() {
    let fixture = Fixture::new(32);
    let limits = OperationLimits {
        max_records: 32,
        max_record_bytes: 131,
        ..OperationLimits::default()
    };
    let session = fixture.open(limits, SessionPendingLimits::default());
    let growth = batch(&session, 2, vec![change(99, None, Some(&[]))]);
    assert!(
        context(OperationLimits::default(), |cx| session
            .prepare(&growth, cx))
        .is_err()
    );
    let input = batch(&session, 2, vec![change(0, Some(&[0]), Some(&[9]))]);
    let byte_limited = fixture.open(
        OperationLimits {
            max_records: 33,
            max_record_bytes: 128,
            ..OperationLimits::default()
        },
        SessionPendingLimits::default(),
    );
    let byte_growth = batch(&byte_limited, 2, vec![change(0, Some(&[0]), Some(&[0, 1]))]);
    assert!(
        context(OperationLimits::default(), |cx| byte_limited
            .prepare(&byte_growth, cx))
        .is_err()
    );
    assert_eq!(
        byte_limited.pending().unwrap(),
        SessionPendingUsage::default()
    );
    let consumed = context(OperationLimits::default(), |cx| {
        drop(session.prepare(&input, cx).unwrap());
        cx.work().input_bytes
    });
    let tight = OperationLimits {
        max_input_bytes: consumed,
        ..OperationLimits::default()
    };
    assert!(
        context(tight, |cx| NativeRecordSnapshot::open(
            &fixture.repository,
            fixture.revision,
            cx
        ))
        .is_err()
    );
    let prepared = context(tight, |cx| session.prepare(&input, cx)).unwrap();
    assert_eq!(prepared.resulting_summary(), session.summary());
    assert_eq!(
        fixture.repository.head("main").unwrap(),
        Some(fixture.revision)
    );
}

#[test]
fn raced_exact_retention_returns_historical_outcome_without_cursor_adoption() {
    let fixture = Fixture::new(3);
    let mut session = fixture.open(OperationLimits::default(), SessionPendingLimits::default());
    let prepared = prepare(
        &session,
        &batch(&session, 2, vec![change(0, Some(&[0]), Some(&[10]))]),
    );
    let before = (
        session.revision(),
        session.summary(),
        session.pending().unwrap(),
    );
    let receipt = session
        .commit_observed(&prepared, || {
            fixture.repository.commit(&prepared.request)?;
            Ok(())
        })
        .unwrap();
    assert!(receipt.receipt.replayed);
    assert_eq!(
        (
            session.revision(),
            session.summary(),
            session.pending().unwrap()
        ),
        before
    );
    assert_eq!(
        fixture.repository.head("main").unwrap(),
        Some(receipt.receipt.revision)
    );
    let after = fixture.retained();
    assert_eq!(
        session.commit(&prepared).unwrap().receipt.revision,
        receipt.receipt.revision
    );
    assert_eq!(fixture.retained(), after);
}

#[test]
fn raced_different_request_refuses_transaction_reuse_without_adopting_a_cursor() {
    let fixture = Fixture::new(3);
    let mut session = fixture.open(OperationLimits::default(), SessionPendingLimits::default());
    let prepared = prepare(
        &session,
        &batch(&session, 2, vec![change(0, Some(&[0]), Some(&[10]))]),
    );
    let mut different = prepared.request.clone();
    different.changes[0].value = Some(projected(&record(0, &[20])).1);
    let current = (
        session.revision(),
        session.summary(),
        session.pending().unwrap(),
    );
    assert!(matches!(
        session.commit_observed(&prepared, || {
            fixture.repository.commit(&different)?;
            Ok(())
        }),
        Err(Error::TransactionReused)
    ));
    assert!(!session.is_retired());
    assert_eq!(
        (
            session.revision(),
            session.summary(),
            session.pending().unwrap()
        ),
        current
    );
    let before = fixture.retained();
    assert!(matches!(
        session.commit(&prepared),
        Err(Error::TransactionReused)
    ));
    assert_eq!(fixture.retained(), before);
}

#[test]
fn before_writer_refusal_keeps_the_transaction_and_live_owner_usable() {
    let fixture = Fixture::new(3);
    let mut session = fixture.open(OperationLimits::default(), SessionPendingLimits::default());
    let prepared = prepare(
        &session,
        &batch(&session, 2, vec![change(0, Some(&[0]), Some(&[10]))]),
    );
    let before = fixture.retained();
    assert!(
        session
            .commit_observed(&prepared, || Err(Error::Limit(
                "prepublication cancellation"
            )))
            .is_err()
    );
    assert_eq!(fixture.retained(), before);
    assert!(!session.is_retired());
    assert!(!session.commit(&prepared).unwrap().receipt.replayed);
    assert_model(
        &session,
        &[record(0, &[10]), record(1, &[1]), record(2, &[2])],
    );
}

#[test]
fn format_drift_retires_the_owner_and_only_fresh_opening_can_continue() {
    let fixture = Fixture::new(3);
    let mut session = fixture.open(OperationLimits::default(), SessionPendingLimits::default());
    let prepared = prepare(
        &session,
        &batch(&session, 2, vec![change(0, Some(&[0]), Some(&[10]))]),
    );
    fixture
        .repository
        .upgrade_merge_dag(MaintenanceLimits::default())
        .unwrap();
    let before = fixture.retained();
    assert!(session.commit(&prepared).is_err());
    assert!(session.is_retired());
    assert!(session.retained_receipt(&prepared).is_err());
    assert_eq!(fixture.retained(), before);
    let mut fresh = fixture.open(OperationLimits::default(), SessionPendingLimits::default());
    assert!(fresh.commit(&prepared).is_err());
    let prepared = prepare(
        &fresh,
        &batch(&fresh, 2, vec![change(0, Some(&[0]), Some(&[10]))]),
    );
    assert!(!fresh.commit(&prepared).unwrap().receipt.replayed);
}

#[test]
fn a_save_retained_after_the_first_probe_is_recovered_read_only() {
    use crate::adapter::native::{
        prepare_record_batch, recover_prepared_record_batch, recover_retained_record_batch,
    };

    let fixture = Fixture::with_incremental(3, true);
    let repository = &fixture.repository;
    let caps = repository.local_draft_capabilities().unwrap();
    let mut session = fixture.open(OperationLimits::default(), SessionPendingLimits::default());
    let batch = batch(&session, 2, vec![change(0, Some(&[0]), Some(&[10]))]);
    let prepared = prepare(&session, &batch);

    context(OperationLimits::default(), |cx| {
        assert!(
            recover_retained_record_batch(repository, &batch, caps, cx)
                .unwrap()
                .is_none()
        );
    });
    let request = context(OperationLimits::default(), |cx| {
        let baseline = NativeRecordSnapshot::open(repository, batch.base, cx).unwrap();
        prepare_record_batch(&baseline, &batch, cx).unwrap()
    });
    let saved = session.commit(&prepared).unwrap().receipt;
    let before = fixture.retained();
    let recovered = context(OperationLimits::default(), |cx| {
        recover_prepared_record_batch(repository, &request, caps, cx)
            .unwrap()
            .unwrap()
    });

    assert_eq!(recovered.revision, saved.revision);
    assert!(recovered.replayed);
    assert_eq!(fixture.retained(), before);
}

#[test]
fn a_forged_retained_result_root_is_refused_and_retires_without_cursor_changes() {
    use redb::ReadableTable;
    let fixture = Fixture::with_incremental(3, true);
    let mut session = fixture.open(OperationLimits::default(), SessionPendingLimits::default());
    let batch = batch(&session, 2, vec![change(0, Some(&[0]), Some(&[10]))]);
    let prepared = prepare(&session, &batch);
    let receipt = session.commit(&prepared).unwrap();
    let current = (
        session.revision(),
        session.summary(),
        session.pending().unwrap(),
    );
    let mut forged = fixture
        .repository
        .revision(receipt.receipt.revision)
        .unwrap();
    forged.root = fixture.repository.revision(fixture.revision).unwrap().root;
    let bytes = forged.encode();
    let id = ContentId::hash(&bytes);
    let write = fixture.repository.db.begin_write().unwrap();
    {
        let mut objects = write.open_table(crate::repository::OBJECTS).unwrap();
        objects
            .insert(id.as_bytes().as_slice(), bytes.as_slice())
            .unwrap();
        let mut transactions = write.open_table(crate::repository::TRANSACTIONS).unwrap();
        let mut value = transactions
            .get(tx(2).as_bytes().as_slice())
            .unwrap()
            .unwrap()
            .value()
            .to_vec();
        value[32..].copy_from_slice(id.as_bytes());
        transactions
            .insert(tx(2).as_bytes().as_slice(), value.as_slice())
            .unwrap();
    }
    write.commit().unwrap();
    let before = (
        std::fs::read(fixture._directory.path().join("model/repository.redb")).unwrap(),
        fixture.repository.head("main").unwrap(),
    );
    let capabilities = fixture.repository.local_draft_capabilities().unwrap();
    context(OperationLimits::default(), |recovery| {
        let result = crate::adapter::native::recover_retained_record_batch(
            &fixture.repository,
            &batch,
            capabilities,
            recovery,
        );
        assert!(matches!(result, Err(Error::Integrity(_))), "{result:?}");
        assert_eq!(recovery.work().staging_bytes, 0);
    });
    assert!(session.retained_receipt(&prepared).is_err());
    assert!(session.is_retired());
    assert_eq!(
        (
            session.revision(),
            session.summary(),
            session.pending().unwrap()
        ),
        current
    );
    assert_eq!(
        (
            std::fs::read(fixture._directory.path().join("model/repository.redb")).unwrap(),
            fixture.repository.head("main").unwrap()
        ),
        before
    );
}

fn pair_fixture() -> Fixture {
    let fixture = Fixture::new(3);
    fixture.repository.create_branch("save-log", None).unwrap();
    fixture
}
fn completion(n: u8, head: Option<ContentId>) -> CommitRequest {
    let mut frame = vec![0x91, 0xfe];
    frame.extend_from_slice(&[0; 32]);
    frame.push(0xc1);
    CommitRequest {
        branch: "save-log".into(),
        transaction: tx(n),
        expected_head: head,
        changes: vec![crate::Change {
            element: ElementId::from_bytes([n; 16]),
            expected: None,
            value: Some(frame),
        }],
        message: "Bind exact saved model".into(),
    }
}
fn revision_slot() -> crate::adapter::session::RevisionSlot {
    crate::adapter::session::RevisionSlot {
        change_index: 0,
        byte_offset: 2,
    }
}
fn bound_completion(template: &CommitRequest, model: ContentId) -> CommitRequest {
    let mut request = template.clone();
    request.changes[0].value.as_mut().unwrap()[2..34].copy_from_slice(model.as_bytes());
    request
}
fn prepared_pair(
    session: &RecordEditSession<'_>,
    input: &RecordBatch,
    template: &CommitRequest,
) -> PreparedRecordPair {
    let model = prepare(session, input);
    context(OperationLimits::default(), |cx| {
        let pair = session
            .prepare_pair(model, template, revision_slot(), cx)
            .unwrap();
        assert_eq!(cx.work().staging_bytes, 0);
        pair
    })
}
fn ordinary_request(session: &RecordEditSession<'_>, input: &RecordBatch) -> CommitRequest {
    context(OperationLimits::default(), |cx| {
        crate::adapter::native::prepare_record_batch(session.snapshot(), input, cx)
    })
    .unwrap()
}

#[test]
fn atomic_pairs_bind_exact_revision_bytes_and_historical_retry_preserves_later_saves() {
    let fixture = pair_fixture();
    let mut session = fixture.open(OperationLimits::default(), SessionPendingLimits::default());
    let first_template = completion(20, None);
    let first = prepared_pair(
        &session,
        &batch(&session, 2, vec![change(0, Some(&[0]), Some(&[]))]),
        &first_template,
    );
    assert!(session.retained_pair_receipt(&first).unwrap().is_none());
    let saved = session.commit_pair(&first).unwrap();
    assert!(!saved.model.receipt.replayed && !saved.followup.replayed);
    assert!(!saved.model.semantically_validated);
    assert_eq!(
        fixture
            .repository
            .value(saved.followup.revision, ElementId::from_bytes([20; 16]))
            .unwrap(),
        bound_completion(&first_template, saved.model.receipt.revision).changes[0].value
    );
    assert_model(
        &session,
        &[record(0, &[]), record(1, &[1]), record(2, &[2])],
    );
    let second_template = completion(21, Some(saved.followup.revision));
    let second = prepared_pair(
        &session,
        &batch(&session, 3, vec![change(2, Some(&[2]), Some(&[7, 8]))]),
        &second_template,
    );
    session.commit_pair(&second).unwrap();
    let now = (
        session.revision(),
        session.summary(),
        session.pending().unwrap(),
        fixture.retained(),
        fixture.repository.head("save-log").unwrap(),
    );
    for outcome in [
        session.retained_pair_receipt(&first).unwrap().unwrap(),
        session.commit_pair(&first).unwrap(),
    ] {
        assert!(outcome.model.receipt.replayed && outcome.followup.replayed);
        assert_eq!(outcome.model.receipt.revision, saved.model.receipt.revision);
        assert_eq!(outcome.followup.revision, saved.followup.revision);
        assert_eq!(outcome.model.session_revision, now.0);
    }
    assert_eq!(
        (
            session.revision(),
            session.summary(),
            session.pending().unwrap(),
            fixture.retained(),
            fixture.repository.head("save-log").unwrap()
        ),
        now
    );
    assert_model(
        &session,
        &[record(0, &[]), record(1, &[1]), record(2, &[7, 8])],
    );
}

#[test]
fn pair_refusal_rolls_back_both_heads_and_leaves_owner_and_transaction_usable() {
    let fixture = pair_fixture();
    let mut session = fixture.open(OperationLimits::default(), SessionPendingLimits::default());
    let input = batch(&session, 2, vec![change(0, Some(&[0]), Some(&[10]))]);
    let pair = prepared_pair(&session, &input, &completion(20, None));
    let before = fixture.retained();
    assert!(
        session
            .commit_pair_observed(&pair, || Err(Error::Limit(
                "explicit before-writer refusal"
            )))
            .is_err()
    );
    assert_eq!(fixture.retained(), before);
    assert!(!session.is_retired());
    assert_eq!(fixture.repository.head("save-log").unwrap(), None);
    let stale = prepared_pair(
        &session,
        &input,
        &completion(21, Some(ContentId::hash(b"absent completion predecessor"))),
    );
    assert!(matches!(
        session.commit_pair(&stale),
        Err(Error::HeadChanged)
    ));
    assert_eq!(fixture.retained(), before);
    assert!(!session.is_retired());
    assert!(!session.commit_pair(&pair).unwrap().model.receipt.replayed);
}

#[test]
fn neither_direction_of_partially_retained_pair_can_publish_the_missing_half() {
    for completion_only in [false, true] {
        let fixture = pair_fixture();
        let mut session = fixture.open(OperationLimits::default(), SessionPendingLimits::default());
        let input = batch(&session, 2, vec![change(0, Some(&[0]), Some(&[10]))]);
        let primary = ordinary_request(&session, &input);
        let template = completion(20, None);
        let pair = prepared_pair(&session, &input, &template);
        if completion_only {
            // A second complete replica independently derives the exact future
            // model revision; only its matching completion is retained here.
            let replica = Fixture::new(3);
            assert_eq!(replica.revision, fixture.revision);
            let predicted = replica.repository.commit(&primary).unwrap().revision;
            fixture
                .repository
                .commit(&bound_completion(&template, predicted))
                .unwrap();
        } else {
            fixture.repository.commit(&primary).unwrap();
        }
        let before = (
            fixture.retained(),
            fixture.repository.head("save-log").unwrap(),
            session.revision(),
            session.summary(),
            session.pending().unwrap(),
        );
        assert!(session.commit_pair(&pair).is_err());
        assert!(!session.is_retired());
        assert_eq!(
            (
                fixture.retained(),
                fixture.repository.head("save-log").unwrap(),
                session.revision(),
                session.summary(),
                session.pending().unwrap()
            ),
            before
        );
    }
}

#[test]
fn pair_retention_exact_caps_and_operation_failures_release_consumed_preparations() {
    let fixture = pair_fixture();
    let probe = fixture.open(OperationLimits::default(), SessionPendingLimits::default());
    let input = batch(&probe, 2, vec![change(0, Some(&[0]), Some(&[10]))]);
    let template = completion(20, None);
    let bytes = prepared_pair(&probe, &input, &template).retained_bytes();
    let before = fixture.retained();
    for (leases, max_bytes) in [(1, usize::MAX), (2, bytes - 1), (2, bytes)] {
        let session = fixture.open(
            OperationLimits::default(),
            SessionPendingLimits {
                max_leases: leases,
                max_bytes,
            },
        );
        let model = prepare(&session, &input);
        let result = context(OperationLimits::default(), |cx| {
            cx.reserve_staging(17).unwrap();
            let result = session.prepare_pair(model, &template, revision_slot(), cx);
            assert_eq!(cx.work().staging_bytes, 17);
            result
        });
        if leases < 2 || max_bytes < bytes {
            assert!(matches!(
                result,
                Err(Error::Limit("session pending capacity"))
            ));
            assert_eq!(session.pending().unwrap(), SessionPendingUsage::default());
        } else {
            let pair = result.unwrap();
            assert_eq!(
                session.pending().unwrap(),
                SessionPendingUsage { leases: 2, bytes }
            );
            assert!(context(OperationLimits::default(), |cx| session.prepare(&input, cx)).is_err());
            drop(pair);
            assert_eq!(session.pending().unwrap(), SessionPendingUsage::default());
        }
    }
    let work = context(OperationLimits::default(), |cx| {
        drop(
            probe
                .prepare_pair(prepare(&probe, &input), &template, revision_slot(), cx)
                .unwrap(),
        );
        cx.work()
    });
    for limits in [
        OperationLimits {
            max_input_bytes: work.input_bytes - 1,
            ..OperationLimits::default()
        },
        OperationLimits {
            max_work: work.work - 1,
            ..OperationLimits::default()
        },
        OperationLimits {
            max_staging_bytes: work.peak_staging_bytes - 1,
            ..OperationLimits::default()
        },
    ] {
        let model = prepare(&probe, &input);
        context(limits, |cx| {
            assert!(
                probe
                    .prepare_pair(model, &template, revision_slot(), cx)
                    .is_err()
            );
            assert_eq!(cx.work().staging_bytes, 0);
        });
        assert_eq!(probe.pending().unwrap(), SessionPendingUsage::default());
        assert!(!probe.is_retired());
    }
    assert_eq!(fixture.retained(), before);
}

#[test]
fn pair_preparation_late_cancel_and_deadline_leave_no_owned_request_or_write() {
    let fixture = pair_fixture();
    let session = fixture.open(OperationLimits::default(), SessionPendingLimits::default());
    let input = batch(&session, 2, vec![change(0, Some(&[0]), Some(&[10]))]);
    let template = completion(20, None);
    let measured = CountedClock {
        calls: Cell::new(0),
        expires_at: usize::MAX,
    };
    let mut cx =
        OperationContext::new(OperationLimits::default(), &measured, &NeverCancelled).unwrap();
    drop(
        session
            .prepare_pair(
                prepare(&session, &input),
                &template,
                revision_slot(),
                &mut cx,
            )
            .unwrap(),
    );
    let last = measured.calls.get();
    let before = fixture.retained();
    for deadline in [false, true] {
        let model = prepare(&session, &input);
        let clock = CountedClock {
            calls: Cell::new(0),
            expires_at: if deadline { last } else { usize::MAX },
        };
        let cancel = CancelAt {
            clock: &clock,
            call: last - 1,
        };
        let mut cx = OperationContext::new(
            OperationLimits::default(),
            &clock,
            if deadline { &NeverCancelled } else { &cancel },
        )
        .unwrap();
        let error = session
            .prepare_pair(model, &template, revision_slot(), &mut cx)
            .err()
            .expect("late interruption");
        if deadline {
            assert!(matches!(error, Error::Limit("adapter duration")));
        } else {
            assert!(
                matches!(error,Error::Invalid(message) if message=="adapter operation cancelled")
            );
        }
        assert!(cx.work().input_bytes > 0 && cx.work().peak_staging_bytes > 0);
        assert_eq!(cx.work().staging_bytes, 0);
        assert_eq!(session.pending().unwrap(), SessionPendingUsage::default());
        assert!(!session.is_retired());
        assert_eq!(fixture.retained(), before);
    }
}

#[test]
fn followup_slots_frames_and_repository_caps_are_admitted_before_publication() {
    use crate::adapter::session::{FixedRevisionFollowup, RevisionSlot};
    let mut fixture = pair_fixture();
    let mut limits = fixture.repository.draft_limits();
    limits.max_value_bytes = 512;
    limits.max_commit_bytes = 512;
    limits.max_changes = 4;
    fixture.repository.set_limits(limits).unwrap();
    let session = fixture.open(OperationLimits::default(), SessionPendingLimits::default());
    let input = batch(&session, 2, vec![change(0, Some(&[0]), Some(&[10]))]);
    let primary = ordinary_request(&session, &input);
    let template = completion(20, None);
    let before = fixture.retained();
    for mode in 0..8 {
        let mut write = template.clone();
        let mut verify = template.clone();
        let mut slot = revision_slot();
        match mode {
            0 => slot.change_index = usize::MAX,
            1 => slot.byte_offset = usize::MAX,
            2 => slot.byte_offset = 4,
            3 => write.changes[0].value = None,
            4 => write.changes[0].value.as_mut().unwrap()[2] = 1,
            5 => verify.message.push('x'),
            6 => write.message = "x".repeat(limits.max_message_bytes + 1),
            _ => write.changes[0].value = Some(vec![0; limits.max_value_bytes + 1]),
        }
        assert!(FixedRevisionFollowup::from_staged(write, verify, slot, limits).is_err());
    }
    let mut large = template.clone();
    large.changes[0].value = Some(vec![0; 500]);
    let frames =
        FixedRevisionFollowup::from_staged(large.clone(), large, revision_slot(), limits).unwrap();
    assert!(matches!(
        session.owner.publish_pair(&primary, frames),
        Err(Error::Limit("paired changeset bytes"))
    ));
    // A caller-provided constructor allowance cannot widen the actual handle.
    let mut wider = limits;
    wider.max_value_bytes = 2048;
    wider.max_commit_bytes = 2048;
    let mut oversized = template.clone();
    oversized.changes[0].value = Some(vec![0; 1024]);
    let frames = FixedRevisionFollowup::from_staged(
        oversized.clone(),
        oversized,
        RevisionSlot {
            change_index: 0,
            byte_offset: 2,
        },
        wider,
    )
    .unwrap();
    assert!(matches!(
        session.owner.publish_pair(&primary, frames),
        Err(Error::Limit("followup value bytes"))
    ));
    assert_eq!(fixture.retained(), before);
    assert_eq!(fixture.repository.head("save-log").unwrap(), None);
    assert!(!session.is_retired());
}

#[test]
fn raced_pair_replays_are_proved_without_adopting_historical_cursors() {
    for changed in [false, true] {
        let fixture = pair_fixture();
        let mut session = fixture.open(OperationLimits::default(), SessionPendingLimits::default());
        let input = batch(&session, 2, vec![change(0, Some(&[0]), Some(&[10]))]);
        let primary = ordinary_request(&session, &input);
        let template = completion(20, None);
        let pair = prepared_pair(&session, &input, &template);
        let current = (
            session.revision(),
            session.summary(),
            session.pending().unwrap(),
        );
        let outcome = session.commit_pair_observed(&pair, || {
            fixture.repository.commit_pair(&primary, |revision| {
                let mut next = bound_completion(&template, revision);
                if changed {
                    next.changes[0].value.as_mut().unwrap()[0] ^= 1;
                }
                Ok(next)
            })?;
            Ok(())
        });
        if changed {
            assert!(matches!(outcome, Err(Error::TransactionReused)));
        } else {
            let outcome = outcome.unwrap();
            assert!(outcome.model.receipt.replayed && outcome.followup.replayed);
        }
        assert_eq!(
            (
                session.revision(),
                session.summary(),
                session.pending().unwrap()
            ),
            current
        );
        assert!(!session.is_retired());
        let before = fixture.retained();
        if changed {
            assert!(session.commit_pair(&pair).is_err());
        } else {
            assert!(session.commit_pair(&pair).unwrap().model.receipt.replayed);
        }
        assert_eq!(fixture.retained(), before);
    }
}

#[test]
fn pair_format_drift_at_writer_entry_requires_fresh_opening_without_partial_save() {
    let fixture = pair_fixture();
    let mut session = fixture.open(OperationLimits::default(), SessionPendingLimits::default());
    let input = batch(&session, 2, vec![change(0, Some(&[0]), Some(&[10]))]);
    let template = completion(20, None);
    let pair = prepared_pair(&session, &input, &template);
    assert!(
        session
            .commit_pair_observed(&pair, || {
                fixture
                    .repository
                    .upgrade_merge_dag(MaintenanceLimits::default())?;
                Ok(())
            })
            .is_err()
    );
    assert!(session.is_retired());
    assert_eq!(
        fixture.repository.head("main").unwrap(),
        Some(fixture.revision)
    );
    assert_eq!(fixture.repository.head("save-log").unwrap(), None);
    let mut fresh = fixture.open(OperationLimits::default(), SessionPendingLimits::default());
    assert!(fresh.commit_pair(&pair).is_err());
    let pair = prepared_pair(&fresh, &input, &template);
    assert!(!fresh.commit_pair(&pair).unwrap().model.receipt.replayed);
}

fn forge_followup_root(fixture: &Fixture, revision: ContentId, transaction: TransactionId) {
    use redb::ReadableTable;
    let mut forged = fixture.repository.revision(revision).unwrap();
    forged.root = None;
    let bytes = forged.encode();
    let id = ContentId::hash(&bytes);
    let write = fixture.repository.db.begin_write().unwrap();
    {
        let mut objects = write.open_table(crate::repository::OBJECTS).unwrap();
        objects
            .insert(id.as_bytes().as_slice(), bytes.as_slice())
            .unwrap();
        let mut transactions = write.open_table(crate::repository::TRANSACTIONS).unwrap();
        let mut value = transactions
            .get(transaction.as_bytes().as_slice())
            .unwrap()
            .unwrap()
            .value()
            .to_vec();
        value[32..].copy_from_slice(id.as_bytes());
        transactions
            .insert(transaction.as_bytes().as_slice(), value.as_slice())
            .unwrap();
    }
    write.commit().unwrap();
}
#[test]
fn both_lookup_and_raced_pair_verification_refuse_forged_followup_roots() {
    for race in [false, true] {
        let fixture = pair_fixture();
        let mut session = fixture.open(OperationLimits::default(), SessionPendingLimits::default());
        let input = batch(&session, 2, vec![change(0, Some(&[0]), Some(&[10]))]);
        let primary = ordinary_request(&session, &input);
        let template = completion(20, None);
        let pair = prepared_pair(&session, &input, &template);
        let state = || {
            (
                std::fs::read(fixture._directory.path().join("model/repository.redb")).unwrap(),
                std::fs::read(
                    fixture
                        ._directory
                        .path()
                        .join("model/.bimv-storage/witness.json"),
                )
                .unwrap(),
                fixture.repository.head("main").unwrap(),
                fixture.repository.head("save-log").unwrap(),
            )
        };
        if race {
            let current = (
                session.revision(),
                session.summary(),
                session.pending().unwrap(),
            );
            let mut before = None;
            assert!(
                session
                    .commit_pair_observed(&pair, || {
                        let saved = fixture.repository.commit_pair(&primary, |revision| {
                            Ok(bound_completion(&template, revision))
                        })?;
                        forge_followup_root(&fixture, saved.1.revision, tx(20));
                        before = Some(state());
                        Ok(())
                    })
                    .is_err()
            );
            assert_eq!(state(), before.unwrap());
            assert_eq!(
                (
                    session.revision(),
                    session.summary(),
                    session.pending().unwrap()
                ),
                current
            );
        } else {
            let saved = session.commit_pair(&pair).unwrap();
            forge_followup_root(&fixture, saved.followup.revision, tx(20));
            let before = state();
            let current = (
                session.revision(),
                session.summary(),
                session.pending().unwrap(),
            );
            assert!(session.retained_pair_receipt(&pair).is_err());
            assert_eq!(state(), before);
            assert_eq!(
                (
                    session.revision(),
                    session.summary(),
                    session.pending().unwrap()
                ),
                current
            );
        }
        assert!(session.is_retired());
    }
}

#[test]
fn pair_preparations_cannot_cross_owners_or_change_after_borrowed_template_copy() {
    let fixture = pair_fixture();
    let mut owner = fixture.open(OperationLimits::default(), SessionPendingLimits::default());
    let mut other = fixture.open(OperationLimits::default(), SessionPendingLimits::default());
    let input = batch(&owner, 2, vec![change(0, Some(&[0]), Some(&[10]))]);
    let mut template = completion(20, None);
    let original = template.clone();
    let pair = prepared_pair(&owner, &input, &template);
    let replica = pair_fixture();
    assert_eq!(replica.revision, fixture.revision);
    let mut physical = replica.open(OperationLimits::default(), SessionPendingLimits::default());
    let before = (
        fixture.retained(),
        replica.retained(),
        owner.pending().unwrap(),
    );
    assert!(other.retained_pair_receipt(&pair).is_err());
    assert!(other.commit_pair(&pair).is_err());
    assert!(physical.commit_pair(&pair).is_err());
    assert_eq!(
        (
            fixture.retained(),
            replica.retained(),
            owner.pending().unwrap()
        ),
        before
    );
    let foreign_model = prepare(&owner, &input);
    assert!(
        context(OperationLimits::default(), |cx| other.prepare_pair(
            foreign_model,
            &original,
            revision_slot(),
            cx
        ))
        .is_err()
    );
    assert_eq!(owner.pending().unwrap().leases, 2);
    template.changes[0].value.as_mut().unwrap().fill(99);
    template.message.push_str(" changed after preparation");
    let receipt = owner.commit_pair(&pair).unwrap();
    assert_eq!(
        fixture
            .repository
            .value(receipt.followup.revision, ElementId::from_bytes([20; 16]))
            .unwrap(),
        bound_completion(&original, receipt.model.receipt.revision).changes[0].value
    );
    assert!(!other.is_retired() && !physical.is_retired());
}

#[test]
fn malformed_followup_data_refuses_before_preparation_without_retiring_valid_model() {
    let fixture = pair_fixture();
    let session = fixture.open(OperationLimits::default(), SessionPendingLimits::default());
    let input = batch(&session, 2, vec![change(0, Some(&[0]), Some(&[10]))]);
    let before = fixture.retained();
    for mode in 0..5 {
        let mut template = completion(20, None);
        let mut slot = revision_slot();
        match mode {
            0 => template.changes.push(template.changes[0].clone()),
            1 => {
                template.changes.clear();
                slot.change_index = 0;
            }
            2 => template.branch = "main".into(),
            3 => template.transaction = input.transaction,
            _ => template.branch = "invalid branch".into(),
        }
        let model = prepare(&session, &input);
        context(OperationLimits::default(), |cx| {
            assert!(session.prepare_pair(model, &template, slot, cx).is_err());
            assert_eq!(cx.work().staging_bytes, 0);
        });
        assert_eq!(session.pending().unwrap(), SessionPendingUsage::default());
        assert!(!session.is_retired());
        assert_eq!(fixture.retained(), before);
    }
    drop(prepared_pair(&session, &input, &completion(20, None)));
}

#[test]
fn atomic_pair_history_restores_without_source_and_retries_original_inputs_without_head_changes() {
    let fixture = pair_fixture();
    let base = fixture.revision;
    let mut session = fixture.open(OperationLimits::default(), SessionPendingLimits::default());
    let input = batch(&session, 2, vec![change(0, Some(&[0]), Some(&[10]))]);
    let template = completion(20, None);
    let pair = prepared_pair(&session, &input, &template);
    let saved = session.commit_pair(&pair).unwrap();
    let later = prepare(
        &session,
        &batch(&session, 3, vec![change(1, Some(&[1]), Some(&[11]))]),
    );
    session.commit(&later).unwrap();
    fixture
        .repository
        .commit(&bound_completion(
            &completion(21, Some(saved.followup.revision)),
            session.revision(),
        ))
        .unwrap();
    let heads = (
        fixture.repository.head("main").unwrap(),
        fixture.repository.head("save-log").unwrap(),
    );
    let mut archive = Vec::new();
    fixture
        .repository
        .write_backup(&mut archive, MaintenanceLimits::default())
        .unwrap();
    drop(pair);
    drop(later);
    drop(session);
    let Fixture {
        repository,
        revision: _,
        _directory: directory,
    } = fixture;
    let source = directory.path().join("model");
    let backup = directory.path().join("portable.backup");
    let destination = directory.path().join("restored");
    std::fs::write(&backup, archive).unwrap();
    drop(repository);
    std::fs::remove_dir_all(&source).unwrap();
    assert!(!source.exists());
    let (restored, _) =
        Repository::restore_backup(&backup, &destination, None, MaintenanceLimits::default())
            .unwrap();
    restored.verify(MaintenanceLimits::default()).unwrap();
    let mut owner = context(OperationLimits::default(), |cx| {
        RecordEditSession::open(
            &restored,
            "main".into(),
            base,
            SessionPendingLimits::default(),
            cx,
        )
    })
    .unwrap();
    let pair = prepared_pair(&owner, &input, &template);
    let mut before = Vec::new();
    restored
        .write_backup(&mut before, MaintenanceLimits::default())
        .unwrap();
    let database = std::fs::read(destination.join("repository.redb")).unwrap();
    let witness = std::fs::read(destination.join(".bimv-storage/witness.json")).unwrap();
    let result = owner.commit_pair(&pair).unwrap();
    assert!(result.model.receipt.replayed && result.followup.replayed);
    assert_eq!(
        (result.model.receipt.revision, result.followup.revision),
        (saved.model.receipt.revision, saved.followup.revision)
    );
    assert_eq!(owner.revision(), base);
    assert_eq!(
        (
            restored.head("main").unwrap(),
            restored.head("save-log").unwrap()
        ),
        heads
    );
    let mut after = Vec::new();
    restored
        .write_backup(&mut after, MaintenanceLimits::default())
        .unwrap();
    assert_eq!(after, before);
    assert_eq!(
        std::fs::read(destination.join("repository.redb")).unwrap(),
        database
    );
    assert_eq!(
        std::fs::read(destination.join(".bimv-storage/witness.json")).unwrap(),
        witness
    );
}

#[test]
fn edit_open_refuses_a_branch_advanced_during_baseline_verification() {
    struct Advance<'a> {
        repository: &'a Repository,
        revision: ContentId,
        calls: Cell<usize>,
        published: Cell<Option<ContentId>>,
    }
    impl Clock for Advance<'_> {
        fn now(&self) -> Duration {
            let count = self.calls.get() + 1;
            self.calls.set(count);
            if count == 6 {
                let (element, value) = projected(&record(99, b"concurrent edit"));
                let receipt = self
                    .repository
                    .commit(&CommitRequest {
                        branch: "main".into(),
                        transaction: tx(42),
                        expected_head: Some(self.revision),
                        changes: vec![crate::Change {
                            element,
                            expected: None,
                            value: Some(value),
                        }],
                        message: "Advance during verified opening".into(),
                    })
                    .unwrap();
                self.published.set(Some(receipt.revision));
            }
            Duration::ZERO
        }
    }

    let fixture = Fixture::with_incremental(20, true);
    let clock = Advance {
        repository: &fixture.repository,
        revision: fixture.revision,
        calls: Cell::new(0),
        published: Cell::new(None),
    };
    let pending = SessionPendingLimits::default();
    let mut cx =
        OperationContext::new(OperationLimits::default(), &clock, &NeverCancelled).unwrap();
    let reply = RecordEditSession::open_head(
        &fixture.repository,
        "main".into(),
        fixture.revision,
        pending,
        &mut cx,
    );
    assert!(matches!(reply, Err(Error::HeadChanged)));
    let advanced = clock.published.get().unwrap();
    assert_eq!(fixture.repository.head("main").unwrap(), Some(advanced));

    context(OperationLimits::default(), |cx| {
        let session =
            RecordEditSession::open_head(&fixture.repository, "main".into(), advanced, pending, cx)
                .unwrap();
        assert_eq!(session.revision(), advanced);
        assert_eq!(session.summary().records, 21);
    });
}
