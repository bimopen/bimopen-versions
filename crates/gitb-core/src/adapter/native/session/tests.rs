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
    hash.update(b"gitb/adapter-record-id/v1\0");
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
            adapter_id: "org.gitb.test.session".into(),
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
        let declaration = declaration(repository.project());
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
            std::fs::read(root.join(".gitb-storage/witness.json")).unwrap(),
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
fn a_forged_retained_result_root_is_refused_and_retires_without_cursor_changes() {
    use redb::ReadableTable;
    let fixture = Fixture::new(3);
    let mut session = fixture.open(OperationLimits::default(), SessionPendingLimits::default());
    let prepared = prepare(
        &session,
        &batch(&session, 2, vec![change(0, Some(&[0]), Some(&[10]))]),
    );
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
