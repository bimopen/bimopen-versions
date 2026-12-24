// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Synthetic generic-record merge qualification, including full publication cost.
//! Run serially in fresh directories; this is not geometry/editor qualification.
use bimv_core::{
    Change, CommitRequest, ContentId, ElementId, Limits, MaintenanceLimits, MergeParentLimits,
    ProjectId, RecordReadLimits, Repository, Result, TransactionId,
    adapter::{
        AdapterDeclaration, AdapterDescriptor, Clock, IdentityKind, NeverCancelled,
        OperationContext, OperationLimits, OperationWork, ReconstructionKind, RecordAddress,
        RecordAddressRef, RecordRef, RecordSink, RecordSource, ReferenceCoverage,
        native::{
            self, ImportModel, NativeRecordSnapshot, RecordEditSession, RecordMergeCandidateLimits,
            RecordMergeLimits, RecordMergeRequest, RecordMergeResolution,
            RecordMergeResolutionChoice,
        },
        session::{RevisionSlot, SessionPendingLimits},
    },
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::Path,
    time::{Duration, Instant},
};

type AnyResult<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const NS: &[u8] = b"records";
struct RealClock(Instant);
impl Clock for RealClock {
    fn now(&self) -> Duration {
        self.0.elapsed()
    }
}
fn scaled(n: usize, unit: usize, extra: usize) -> Result<usize> {
    n.checked_mul(unit)
        .and_then(|v| v.checked_add(extra))
        .ok_or(bimv_core::Error::Limit("scale arithmetic"))
}
fn tx(n: u8) -> TransactionId {
    TransactionId::from_bytes([n; 16])
}
fn raw(n: usize, marker: u8) -> [u8; 32] {
    let mut bytes = [0x5a; 32];
    bytes[..8].copy_from_slice(&(n as u64).to_be_bytes());
    bytes[8] = marker;
    bytes
}
fn address(n: usize) -> RecordAddress {
    RecordAddress {
        namespace: NS.to_vec(),
        key: (n as u64).to_be_bytes().to_vec(),
    }
}
// Independent literal address/BLOB framing; the result oracle does not use
// production adapter encoding, decoding, candidate selection or model summaries.
fn projected(n: usize, value: &[u8]) -> (ElementId, Vec<u8>) {
    let key = (n as u64).to_be_bytes();
    let mut hash = Sha256::new();
    hash.update(b"bimv/adapter-record-id/v1\0");
    for field in [NS, key.as_slice()] {
        hash.update((field.len() as u64).to_be_bytes());
        hash.update(field);
    }
    let digest = hash.finalize();
    let mut bytes = b"GBAR\0\x01".to_vec();
    for field in [NS, key.as_slice(), value] {
        bytes.extend_from_slice(&(field.len() as u64).to_be_bytes());
        bytes.extend_from_slice(field);
    }
    (
        ElementId::from_bytes(digest[..16].try_into().unwrap()),
        bytes,
    )
}
fn manifest_id() -> ElementId {
    ElementId::from_bytes(
        ContentId::hash(b"bimv/adapter-manifest-id/v1\0").as_bytes()[..16]
            .try_into()
            .unwrap(),
    )
}
struct Generated(usize);
impl RecordSource for Generated {
    fn visit(&self, out: &mut dyn RecordSink, cx: &mut OperationContext<'_>) -> Result<()> {
        for n in 0..self.0 {
            if n % 1_000_000 == 0 {
                eprintln!("phase=fixture records_generated={n}");
            }
            cx.charge_work(1)?;
            let key = (n as u64).to_be_bytes();
            let value = raw(n, 0);
            out.record(
                RecordRef {
                    address: RecordAddressRef {
                        namespace: NS,
                        key: &key,
                    },
                    value: &value,
                },
                cx,
            )?;
        }
        Ok(())
    }
    fn read(
        &self,
        a: RecordAddressRef<'_>,
        out: &mut dyn RecordSink,
        cx: &mut OperationContext<'_>,
    ) -> Result<bool> {
        cx.charge_work(1)?;
        if a.namespace != NS || a.key.len() != 8 {
            return Ok(false);
        }
        let n = u64::from_be_bytes(a.key.try_into().unwrap());
        if n >= self.0 as u64 {
            return Ok(false);
        }
        let value = raw(n as usize, 0);
        out.record(
            RecordRef {
                address: a,
                value: &value,
            },
            cx,
        )?;
        Ok(true)
    }
}
fn work(w: OperationWork) -> Value {
    json!({"input_bytes":w.input_bytes,"output_bytes":w.output_bytes,"metadata_bytes":w.metadata_bytes,
        "records":w.records,"record_bytes":w.record_bytes,"work_units":w.work,
        "retained_operation_staging_bytes":w.staging_bytes,"peak_staging_bytes":w.peak_staging_bytes})
}
fn stage<T>(
    stages: &mut Vec<Value>,
    label: &str,
    limits: OperationLimits,
    f: impl FnOnce(&mut OperationContext<'_>) -> Result<T>,
) -> Result<T> {
    eprintln!("phase={label}");
    let start = Instant::now();
    let clock = RealClock(start);
    let mut cx = OperationContext::new(limits, &clock, &NeverCancelled)?;
    let value = f(&mut cx)?;
    stages.push(json!({"stage":label,"milliseconds":start.elapsed().as_secs_f64()*1000.0,"operation_work":work(cx.work())}));
    Ok(value)
}
fn plain<T>(stages: &mut Vec<Value>, label: &str, f: impl FnOnce() -> Result<T>) -> Result<T> {
    eprintln!("phase={label}");
    let start = Instant::now();
    let value = f()?;
    stages.push(json!({"stage":label,"milliseconds":start.elapsed().as_secs_f64()*1000.0}));
    Ok(value)
}
fn field<'a>(bytes: &'a [u8], offset: &mut usize) -> &'a [u8] {
    let n = usize::try_from(u64::from_be_bytes(
        bytes[*offset..*offset + 8].try_into().unwrap(),
    ))
    .unwrap();
    *offset += 8;
    let value = &bytes[*offset..*offset + n];
    *offset += n;
    value
}
fn oracle(
    repo: &Repository,
    revision: ContentId,
    n: usize,
    final_model: bool,
    manifest: &[u8],
) -> Result<()> {
    let mut seen = vec![false; n + 1];
    let mut declarations = 0;
    let mut count = 0;
    repo.visit_records(
        revision,
        RecordReadLimits {
            max_records: n + 2,
            max_value_bytes: 4096,
            max_total_bytes: scaled(n, 128, 4096)?,
        },
        |id, bytes| {
            if id == manifest_id() {
                assert_eq!(bytes, manifest);
                declarations += 1;
                return Ok(());
            }
            assert_eq!(&bytes[..6], b"GBAR\0\x01");
            let mut offset = 6;
            let namespace = field(bytes, &mut offset);
            let key = field(bytes, &mut offset);
            let value = field(bytes, &mut offset);
            assert_eq!(offset, bytes.len());
            assert_eq!(namespace, NS);
            assert_eq!(key.len(), 8);
            let index = usize::try_from(u64::from_be_bytes(key.try_into().unwrap())).unwrap();
            assert!(index <= n);
            assert!(!seen[index]);
            seen[index] = true;
            count += 1;
            let marker = if final_model {
                match index {
                    0 => 3,
                    1 => 1,
                    2 => 2,
                    i if i == n => 2,
                    _ => 0,
                }
            } else {
                0
            };
            let raw_value = raw(index, marker);
            let expected = if final_model && index == 4 {
                &[][..]
            } else {
                raw_value.as_slice()
            };
            let (expected_id, expected_bytes) = projected(index, expected);
            assert_eq!(id, expected_id);
            assert_eq!(bytes, expected_bytes);
            assert_eq!(value, expected);
            Ok(())
        },
    )?;
    assert_eq!(declarations, 1);
    assert_eq!(count, n);
    for (index, present) in seen.into_iter().enumerate() {
        assert_eq!(present, if final_model { index != 3 } else { index < n });
    }
    Ok(())
}
fn run(n: usize, root: &Path) -> AnyResult<Value> {
    if n < 16 || root.exists() {
        return Err("require at least 16 records and a new destination".into());
    }
    let mut stages = Vec::new();
    let mut repo = Repository::create(root, ProjectId::from_bytes([31; 16]))?;
    let core = Limits {
        max_changes: n + 1,
        max_value_bytes: 4096,
        max_commit_bytes: scaled(n, 128, 4096)?,
        max_message_bytes: 4096,
    };
    repo.set_limits(core)?;
    let maintenance = MaintenanceLimits {
        max_objects: scaled(n, 4, 10_000)? as u64,
        max_bytes: scaled(n, 4096, 1 << 20)? as u64,
        max_scratch_bytes: scaled(n, 512, 1 << 20)? as u64,
        max_shape_reads: scaled(n, 64, 10_000)?,
        max_duration: Duration::from_secs(3600),
        ..Default::default()
    };
    repo.upgrade_merge_dag(maintenance)?;
    repo.create_branch("completion", None)?;
    let raised = OperationLimits {
        max_records: scaled(n, 3, 16)?,
        max_record_bytes: scaled(n, 512, 1 << 20)?,
        max_input_bytes: scaled(n, 512, 1 << 20)?,
        max_output_bytes: scaled(n, 512, 1 << 20)?,
        max_work: scaled(n, 4096, 1 << 20)?,
        max_staging_bytes: scaled(n, 1024, 1 << 20)?,
        max_duration: Duration::from_secs(3600),
        ..Default::default()
    };
    let declaration = AdapterDeclaration {
        project: repo.project(),
        lineage: b"synthetic-generic-scale/v1".to_vec(),
        descriptor: AdapterDescriptor {
            adapter_id: "it.bimopen.versions.synthetic-scale".into(),
            implementation_version: env!("CARGO_PKG_VERSION").into(),
            contract_version: 1,
            projection_version: 1,
            payload_read_version: 1,
            payload_write_version: 1,
            identity: IdentityKind::LineageScopedReusable,
            identity_scheme: "synthetic-index-within-lineage".into(),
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
    let base = stage(&mut stages, "import_complete_fixture", raised, |cx| {
        native::import_new_model(
            &repo,
            &ImportModel {
                branch: "main",
                transaction: tx(1),
                declaration: &declaration,
                message: "Synthetic generic baseline",
            },
            &Generated(n),
            cx,
        )
    })?
    .revision;
    let manifest = repo
        .value(base, manifest_id())?
        .ok_or("missing fixture declaration")?;
    plain(&mut stages, "independent_base_oracle", || {
        oracle(&repo, base, n, false, &manifest)
    })?;
    repo.create_branch("theirs", Some(base))?;
    let fixture_change = |number: usize, value: Option<Vec<u8>>| {
        let (element, old) = projected(number, &raw(number, 0));
        Change {
            element,
            expected: (number < n).then(|| Repository::blob_id(&old)),
            value: value.map(|v| projected(number, &v).1),
        }
    };
    let ours = plain(&mut stages, "create_ours_endpoint", || {
        repo.commit(&CommitRequest {
            branch: "main".into(),
            transaction: tx(2),
            expected_head: Some(base),
            changes: vec![
                fixture_change(0, Some(raw(0, 1).to_vec())),
                fixture_change(1, Some(raw(1, 1).to_vec())),
            ],
            message: "Synthetic ours".into(),
        })
    })?
    .revision;
    let theirs = plain(&mut stages, "create_theirs_endpoint", || {
        repo.commit(&CommitRequest {
            branch: "theirs".into(),
            transaction: tx(3),
            expected_head: Some(base),
            changes: vec![
                fixture_change(0, Some(raw(0, 2).to_vec())),
                fixture_change(2, Some(raw(2, 2).to_vec())),
                fixture_change(3, None),
                fixture_change(4, Some(vec![])),
                fixture_change(n, Some(raw(n, 2).to_vec())),
            ],
            message: "Synthetic theirs".into(),
        })
    })?
    .revision;
    let pending = SessionPendingLimits {
        max_leases: 4,
        max_bytes: 2 << 20,
    };
    let mut session = stage(&mut stages, "open_complete_ours_session", raised, |cx| {
        RecordEditSession::open(&repo, "main".into(), ours, pending, cx)
    })?;
    let b = stage(&mut stages, "open_complete_base", raised, |cx| {
        NativeRecordSnapshot::open(&repo, base, cx)
    })?;
    let t = stage(&mut stages, "open_complete_theirs", raised, |cx| {
        NativeRecordSnapshot::open(&repo, theirs, cx)
    })?;
    let plan = stage(
        &mut stages,
        "sparse_record_plan",
        OperationLimits::default(),
        |cx| {
            session.plan_merge(
                &b,
                &t,
                RecordMergeLimits {
                    max_affected_records: 16,
                    max_plan_bytes: 1 << 20,
                    ..Default::default()
                },
                cx,
            )
        },
    )?;
    let summary = plan.summary();
    assert_eq!(summary.affected_records, 6);
    assert_eq!(summary.conflicts, 1);
    assert_eq!(summary.automatic_changes, 4);
    let resolutions = [RecordMergeResolution {
        address: address(0),
        choice: RecordMergeResolutionChoice::Edited(raw(0, 3).to_vec()),
    }];
    let candidate = stage(
        &mut stages,
        "sparse_explicit_candidate",
        OperationLimits::default(),
        |cx| {
            plan.prepare_candidate(
                &RecordMergeRequest {
                    context: plan.context(),
                    transaction: tx(4),
                    message: "Synthetic explicit record merge",
                    resolutions: &resolutions,
                },
                RecordMergeCandidateLimits::default(),
                cx,
            )
        },
    )?;
    assert_eq!(candidate.changes(), 5);
    drop(plan);
    let template = CommitRequest {
        branch: "completion".into(),
        transaction: tx(5),
        expected_head: None,
        changes: vec![Change {
            element: ElementId::from_bytes([220; 16]),
            expected: None,
            value: Some([b"model=".as_slice(), &[0; 32], b"|complete"].concat()),
        }],
        message: "Synthetic host completion".into(),
    };
    let packet = stage(
        &mut stages,
        "prepare_atomic_pair",
        OperationLimits::default(),
        |cx| {
            session.prepare_merge_pair(
                candidate,
                &template,
                RevisionSlot {
                    change_index: 0,
                    byte_offset: 6,
                },
                cx,
            )
        },
    )?;
    let retained = session.pending()?;
    assert_eq!(retained.bytes, packet.retained_bytes());
    let result = plain(&mut stages, "publish_with_complete_parent_proof", || {
        session.commit_merge_pair(
            &packet,
            true,
            MergeParentLimits {
                closure: maintenance,
                ..Default::default()
            },
        )
    })?;
    assert!(!result.model.receipt.replayed && !result.followup.replayed);
    assert_eq!(
        repo.bounded_revision_envelope(result.model.receipt.revision)?
            .parents(),
        &[ours, theirs]
    );
    assert_eq!(
        repo.value(result.followup.revision, template.changes[0].element)?,
        Some(
            [
                b"model=".as_slice(),
                result.model.receipt.revision.as_bytes(),
                b"|complete"
            ]
            .concat()
        )
    );
    let witness = fs::read(root.join(".bimv-storage/witness.json"))?;
    let retry = plain(&mut stages, "exact_retained_pair_retry", || {
        session.commit_merge_pair(
            &packet,
            true,
            MergeParentLimits {
                closure: maintenance,
                ..Default::default()
            },
        )
    })?;
    assert!(retry.model.receipt.replayed && retry.followup.replayed);
    assert_eq!(retry.model.receipt.revision, result.model.receipt.revision);
    assert_eq!(session.revision(), result.model.receipt.revision);
    assert_eq!(repo.head("main")?, Some(result.model.receipt.revision));
    assert_eq!(fs::read(root.join(".bimv-storage/witness.json"))?, witness);
    drop(packet);
    assert_eq!(session.pending()?.bytes, 0);
    plain(&mut stages, "independent_complete_result_oracle", || {
        oracle(&repo, result.model.receipt.revision, n, true, &manifest)
    })?;
    eprintln!("phase=default_operation_probe");
    let default_clock = RealClock(Instant::now());
    let mut default_cx =
        OperationContext::new(OperationLimits::default(), &default_clock, &NeverCancelled)?;
    let defaults = match RecordEditSession::open(
        &repo,
        "main".into(),
        result.model.receipt.revision,
        SessionPendingLimits::default(),
        &mut default_cx,
    ) {
        Ok(s) => {
            assert_eq!(s.summary().records, n);
            json!({"accepted":true,"operation_work":work(default_cx.work())})
        }
        Err(error @ bimv_core::Error::Limit(_)) => {
            json!({"accepted":false,"error":error.to_string(),"operation_work":work(default_cx.work())})
        }
        Err(error) => return Err(error.into()),
    };
    let verified = plain(&mut stages, "complete_repository_verification", || {
        repo.verify(maintenance)
    })?;
    Ok(
        json!({"schema":"bimv-generic-record-merge-measurement/v1","records":n,"raw_value_bytes_per_nonempty_record":32,
        "stages":stages,"base":base,"ours":ours,"theirs":theirs,"result":result.model.receipt.revision,"completion":result.followup.revision,
        "plan":{"affected_records":summary.affected_records,"automatic_changes":summary.automatic_changes,"conflicts":summary.conflicts,"retained_bytes":summary.retained_bytes},
        "candidate_changes":5,"pair_pending":{"bytes":retained.bytes,"leases":retained.leases},"default_operation_probe_with_raised_repository_limits":defaults,
        "raised_limits":{"records":raised.max_records,"record_bytes":raised.max_record_bytes,"input_bytes":raised.max_input_bytes,"output_bytes":raised.max_output_bytes,"work":raised.max_work,"staging_bytes":raised.max_staging_bytes,"duration_seconds":3600,
        "writer_changes":core.max_changes,"writer_value_bytes":core.max_value_bytes,"writer_payload_bytes":core.max_commit_bytes,"maintenance_objects":maintenance.max_objects,"maintenance_bytes":maintenance.max_bytes,"maintenance_scratch_bytes":maintenance.max_scratch_bytes,"maintenance_shape_reads":maintenance.max_shape_reads},
        "verification":verified,"complete_independent_base_and_result_oracles":true,"exact_retry_no_storage_generation_change":true,
        "semantically_validated":false,"reference_coverage":"not_inspected","ordinary_local_draft_pair_not_generic_workflow":true,
        "process_scope":"fixture import, warm-process openings, sparse preparations, complete parent proof/publication, exact retry, independent full oracles and complete verification; shared OS/storage caches"}),
    )
}
fn main() -> AnyResult<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.len() != 2 {
        return Err("usage: generic_record_merge_scale RECORDS NEW_DESTINATION".into());
    }
    let n = args[0].to_str().ok_or("invalid count")?.parse::<usize>()?;
    println!(
        "{}",
        serde_json::to_string_pretty(&run(n, Path::new(&args[1]))?)?
    );
    Ok(())
}
