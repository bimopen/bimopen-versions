// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Synthetic scale probe for the disk-backed generic record import and replace
//! paths. It contains no BIM geometry and is not end-to-end editor timing.
use bimv_core::{
    ContentId, Limits, ProjectId, Repository, TransactionId,
    adapter::{
        AdapterDeclaration, AdapterDescriptor, Clock, IdentityKind, NeverCancelled,
        OperationContext, OperationLimits, ReconstructionKind, RecordAddressRef, RecordRef,
        RecordSink, ReferenceCoverage, codec,
        native::{ImportModel, NativeRecordSnapshot, StagedRecordSave},
    },
};
use serde_json::json;
use std::{
    env,
    sync::OnceLock,
    time::{Duration, Instant},
};

struct TestClock;
impl Clock for TestClock {
    fn now(&self) -> Duration {
        static START: OnceLock<Instant> = OnceLock::new();
        START.get_or_init(Instant::now).elapsed()
    }
}

fn limits(count: usize) -> OperationLimits {
    OperationLimits {
        max_records: count.saturating_mul(32).saturating_add(100),
        max_record_bytes: count.saturating_mul(2048),
        max_input_bytes: count.saturating_mul(2048),
        max_output_bytes: count.saturating_mul(2048),
        max_work: count.saturating_mul(20_000).max(100_000_000),
        max_staging_bytes: 8usize << 30,
        max_duration: Duration::from_secs(3600),
        ..OperationLimits::default()
    }
}

fn context(limits: OperationLimits) -> OperationContext<'static> {
    static CLOCK: TestClock = TestClock;
    static CANCELLATION: NeverCancelled = NeverCancelled;
    OperationContext::new(limits, &CLOCK, &CANCELLATION).expect("benchmark limits are valid")
}

fn declaration(project: ProjectId) -> AdapterDeclaration {
    AdapterDeclaration {
        project,
        lineage: b"bimv-staged-scale-v1".to_vec(),
        descriptor: AdapterDescriptor {
            adapter_id: "it.bimopen.versions.synthetic-scale".into(),
            implementation_version: "1".into(),
            contract_version: 1,
            projection_version: 1,
            payload_read_version: 1,
            payload_write_version: 1,
            identity: IdentityKind::PermanentBirth,
            identity_scheme: "synthetic-sequence-v1".into(),
            identity_version: 1,
            reconstruction: ReconstructionKind::ExactRecords,
            reference_schema: None,
            references: ReferenceCoverage::NotInspected,
            descriptions: false,
            incremental: true,
            candidate_validation: false,
            incremental_validation: false,
            field_merge_proposals: false,
        },
    }
}

fn stage(
    path: &std::path::Path,
    count: usize,
    changed: Option<u64>,
    limits: OperationLimits,
) -> (StagedRecordSave, OperationContext<'static>) {
    let mut cx = context(limits);
    let mut staged =
        StagedRecordSave::new(path, 8usize << 30, count, &cx).expect("private disk staging opens");
    for index in 0..count as u64 {
        let key = index.to_be_bytes();
        let value = if Some(index) == changed {
            (index ^ 1).to_be_bytes()
        } else {
            index.to_be_bytes()
        };
        staged
            .record(
                RecordRef {
                    address: RecordAddressRef {
                        namespace: b"elements",
                        key: &key,
                    },
                    value: &value,
                },
                &mut cx,
            )
            .expect("synthetic record stages");
    }
    (staged, cx)
}

fn verify_samples(
    repository: &Repository,
    revision: ContentId,
    count: usize,
    changed: Option<u64>,
    limits: OperationLimits,
) {
    let mut cx = context(limits);
    for index in [0, (count / 2) as u64, count.saturating_sub(1) as u64] {
        let key = index.to_be_bytes();
        let address = RecordAddressRef {
            namespace: b"elements",
            key: &key,
        };
        let id = codec::record_id(address, &mut cx).expect("sample identity");
        let value = if Some(index) == changed {
            (index ^ 1).to_be_bytes()
        } else {
            index.to_be_bytes()
        };
        let expected = codec::encode_record(
            RecordRef {
                address,
                value: &value,
            },
            &mut cx,
        )
        .expect("sample encoding");
        assert_eq!(
            repository.value(revision, id).expect("sample read"),
            Some(expected)
        );
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let count: usize = env::args()
        .nth(1)
        .unwrap_or_else(|| "100000".into())
        .parse()?;
    if !matches!(count, 100_000 | 1_000_000 | 10_000_000) {
        return Err("record count must be 100000, 1000000, or 10000000".into());
    }
    let operation_limits = limits(count);
    let project = ProjectId::from_bytes([1; 16]);
    let temporary = tempfile::tempdir()?;
    let path = temporary.path().join("repository");
    let mut repository = Repository::create(&path, project)?;
    repository.set_limits(Limits {
        max_changes: count.saturating_add(2),
        max_value_bytes: 1 << 20,
        max_commit_bytes: count.saturating_mul(128),
        max_message_bytes: 4096,
    })?;
    let declaration = declaration(project);

    eprintln!("phase=initial_import records={count}");
    let started = Instant::now();
    let (staged, mut cx) = stage(&path, count, None, operation_limits);
    let initial = staged.import(
        &repository,
        &ImportModel {
            branch: "main",
            transaction: TransactionId::from_bytes([0; 16]),
            declaration: &declaration,
            message: "Synthetic staged initial import",
        },
        &mut cx,
    )?;
    let initial_seconds = started.elapsed().as_secs_f64();
    let initial_revision = initial.revision;

    eprintln!("phase=snapshot_open records={count}");
    let started = Instant::now();
    let snapshot = NativeRecordSnapshot::open(
        &repository,
        initial_revision,
        &mut context(operation_limits),
    )?;
    let snapshot_open_seconds = started.elapsed().as_secs_f64();

    eprintln!("phase=noop_replace records={count}");
    let started = Instant::now();
    let (staged, mut cx) = stage(&path, count, None, operation_limits);
    assert!(
        staged
            .replace(
                &snapshot,
                "main",
                TransactionId::from_bytes([1; 16]),
                "Synthetic unchanged replacement",
                &mut cx,
            )?
            .is_none()
    );
    let noop_replace_seconds = started.elapsed().as_secs_f64();

    let changed = (count / 2) as u64;
    eprintln!("phase=sparse_replace records={count}");
    let started = Instant::now();
    let (staged, mut cx) = stage(&path, count, Some(changed), operation_limits);
    let sparse = staged
        .replace(
            &snapshot,
            "main",
            TransactionId::from_bytes([2; 16]),
            "Synthetic one-record replacement",
            &mut cx,
        )?
        .expect("one record changed");
    let sparse_replace_seconds = started.elapsed().as_secs_f64();
    verify_samples(
        &repository,
        sparse.revision,
        count,
        Some(changed),
        operation_limits,
    );

    eprintln!("phase=sparse_replay records={count}");
    let started = Instant::now();
    let (staged, mut cx) = stage(&path, count, Some(changed), operation_limits);
    let replay = staged
        .replace(
            &snapshot,
            "main",
            TransactionId::from_bytes([2; 16]),
            "Synthetic one-record replacement",
            &mut cx,
        )?
        .expect("replayed sparse replacement");
    assert!(replay.replayed);
    assert_eq!(replay.revision, sparse.revision);
    let sparse_replay_seconds = started.elapsed().as_secs_f64();
    assert_eq!(repository.head("main")?, Some(sparse.revision));

    let database_bytes = std::fs::metadata(path.join("repository.redb"))?.len();
    println!(
        "{}",
        json!({
            "workload":"synthetic exact generic records; no geometry, network, or editor process",
            "records":count,
            "initial_import_seconds":initial_seconds,
            "snapshot_open_seconds":snapshot_open_seconds,
            "unchanged_replace_seconds":noop_replace_seconds,
            "one_record_replace_seconds":sparse_replace_seconds,
            "one_record_exact_replay_seconds":sparse_replay_seconds,
            "initial_revision":initial_revision,
            "sparse_revision":sparse.revision,
            "sparse_object_writes":sparse.stats.objects_inserted,
            "database_bytes":database_bytes,
            "sampled_values_verified":3,
            "exact_replay_verified":true,
            "branch_head_verified":true,
            "operation_limits":{
                "max_staging_bytes":operation_limits.max_staging_bytes,
                "max_records":operation_limits.max_records,
                "max_duration_seconds":operation_limits.max_duration.as_secs()
            }
        })
    );
    Ok(())
}
