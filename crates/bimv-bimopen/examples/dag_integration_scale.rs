// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Synthetic reusable native DAG integration qualification; no geometry semantics.
#![recursion_limit = "256"]
use bimv_bimopen::{
    AdapterLimits, NativeSnapshot, RecordKey,
    merge::{MergeResolution, ResolutionChoice, apply_resolutions, plan_three_way},
    repository::{
        ImportRequest, import_snapshot, load_snapshot,
        session::{NativeBatch, NativeEditSession, NativeRecordChange, SessionLimits},
    },
    workflow::{
        FinalizeIntegration, ResolveIntegration, StartIntegration,
        dag::{
            DagIntegrationInspection, DagIntegrationLimits, DagIntegrationSession,
            DagIntegrationStatus, finalize_dag_integration,
        },
    },
};
use bimv_core::{
    Change, CommitRequest, ContentId, ElementId, MaintenanceLimits, ProjectId, Repository,
    TransactionId,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    path::Path,
    time::{Duration, Instant},
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const SAMPLES: usize = 101;
const RESOURCE_BYTES: usize = 1 << 20;
const WORKSPACE: &str = "integration/scale";
fn ms(start: Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1000.0
}
fn tx(value: u128) -> TransactionId {
    TransactionId::from_bytes(value.to_be_bytes())
}
fn derived_target_transaction(project: ProjectId, transaction: TransactionId) -> TransactionId {
    let mut bytes = b"bimv/bimopen-workflow-target-tx/v3\0".to_vec();
    bytes.extend(project.as_bytes());
    bytes.extend(transaction.as_bytes());
    TransactionId::from_bytes(
        ContentId::hash(&bytes).as_bytes()[..16]
            .try_into()
            .expect("fixed digest"),
    )
}
fn element(id: u64, marker: u8) -> Vec<u8> {
    let mut bytes = vec![1, 0x83, 0xa2, b'i', b'd', 0xcf];
    bytes.extend(id.to_be_bytes());
    bytes.extend([
        0xa7, b'e', b'l', b'e', b'm', b'e', b'n', b't', 0xa4, b'W', b'a', b'l', b'l', 0xa1, b'x',
        marker,
    ]);
    bytes
}
fn header(marker: u8) -> Vec<u8> {
    vec![0x81, 0xa1, b'x', marker]
}
fn extras(n: u64) -> BTreeMap<RecordKey, Vec<u8>> {
    [
        (RecordKey::Meta("format".into()), b"bimopen".to_vec()),
        (
            RecordKey::Meta("version".into()),
            2u32.to_le_bytes().to_vec(),
        ),
        (RecordKey::Meta("header".into()), header(0)),
        (
            RecordKey::Meta("unknown-extension".into()),
            vec![0xc1, 255, 0],
        ),
        (RecordKey::Type(n + 1), element(n + 1, 0)),
        (RecordKey::View(n + 2), element(n + 2, 0)),
        (
            RecordKey::Blob(vec![255, 0, 128]),
            vec![0x9d; RESOURCE_BYTES],
        ),
        (RecordKey::Family(n + 3), vec![0xc1, 255, 0]),
    ]
    .into()
}
fn fixture(n: u64) -> NativeSnapshot {
    let mut records = extras(n);
    for id in 1..=n {
        records.insert(RecordKey::Element(id), element(id, 0));
    }
    NativeSnapshot { records }
}
#[derive(Clone, Copy)]
enum State {
    Initial,
    Ours,
    Theirs,
    Final,
}
fn expected(
    key: &RecordKey,
    n: u64,
    state: State,
    extra: &BTreeMap<RecordKey, Vec<u8>>,
) -> Option<Vec<u8>> {
    let ours = matches!(state, State::Ours | State::Final);
    let theirs = matches!(state, State::Theirs | State::Final);
    match key {
        RecordKey::Element(id) if (1..=n).contains(id) => {
            if ours && *id == n - 1 {
                return None;
            }
            let marker = if *id == 1 {
                match state {
                    State::Initial => 0,
                    State::Ours => 1,
                    _ => 2,
                }
            } else if *id == 2 && ours {
                1
            } else if *id == 3 && theirs {
                2
            } else {
                0
            };
            Some(element(*id, marker))
        }
        RecordKey::Type(id) if ours && *id == n - 1 => Some(element(*id, 0)),
        RecordKey::Meta(name) if name == "header" => Some(header(match state {
            State::Initial => 0,
            State::Ours => 1,
            _ => 2,
        })),
        RecordKey::Meta(name) if name == "unknown-extension" && ours => Some(Vec::new()),
        RecordKey::Family(id) if *id == n + 3 && theirs => Some(vec![255, 0, 0xc1, 2]),
        _ => extra.get(key).cloned(),
    }
}
fn key_bytes(key: &RecordKey) -> Vec<u8> {
    let (tag, raw) = match key {
        RecordKey::Meta(v) => (0, v.as_bytes().to_vec()),
        RecordKey::Element(v) => (1, v.to_be_bytes().to_vec()),
        RecordKey::Type(v) => (2, v.to_be_bytes().to_vec()),
        RecordKey::View(v) => (3, v.to_be_bytes().to_vec()),
        RecordKey::Blob(v) => (4, v.clone()),
        RecordKey::Family(v) => (5, v.to_be_bytes().to_vec()),
        RecordKey::Journal(v) => (6, v.to_be_bytes().to_vec()),
    };
    let mut encoded = vec![tag];
    encoded.extend(raw);
    encoded
}
fn projected(key: &RecordKey, value: &[u8]) -> (ElementId, Vec<u8>) {
    let key = key_bytes(key);
    let mut id = b"bimv/bimopen-record-id/v1\0".to_vec();
    id.extend(&key);
    let hash = ContentId::hash(&id);
    let id = ElementId::from_bytes(hash.as_bytes()[..16].try_into().expect("fixed hash"));
    let mut bytes = b"gbbr\x01".to_vec();
    bytes.extend(u32::try_from(key.len()).expect("bounded key").to_be_bytes());
    bytes.extend(key);
    bytes.extend(value);
    (id, bytes)
}
fn full_oracle(snapshot: &NativeSnapshot, n: u64, state: State) -> Result<Value> {
    let extra = extras(n);
    assert_eq!(snapshot.records.len(), n as usize + 8);
    let mut hash = Sha256::new();
    let mut bytes = 0usize;
    for (key, value) in &snapshot.records {
        assert_eq!(
            *value,
            expected(key, n, state, &extra).ok_or("unexpected native key")?,
            "full native value mismatch {key:?}"
        );
        let key = key_bytes(key);
        bytes = bytes
            .checked_add(key.len() - 1)
            .and_then(|v| v.checked_add(value.len()))
            .ok_or("oracle bytes overflow")?;
        hash.update((key.len() as u64).to_be_bytes());
        hash.update(key);
        hash.update((value.len() as u64).to_be_bytes());
        hash.update(value);
    }
    let digest: [u8; 32] = hash.finalize().into();
    Ok(
        json!({"records":snapshot.records.len(),"raw_key_value_bytes":bytes,"ordered_native_key_value_sha256":ContentId::from_bytes(digest)}),
    )
}
fn stats(samples: &[f64]) -> Value {
    assert_eq!(samples.len(), SAMPLES);
    let mut sorted = samples.to_vec();
    sorted.sort_by(f64::total_cmp);
    json!({"samples":SAMPLES,"first_ms":samples[0],"minimum_ms":sorted[0],"p50_ms":sorted[50],"p95_ms":sorted[95],"p99_ms":sorted[99],"maximum_ms":sorted[100],"total_ms":samples.iter().sum::<f64>()})
}
fn witness(path: &Path) -> Result<ContentId> {
    Ok(ContentId::hash(&fs::read(
        path.join(".bimv-storage/witness.json"),
    )?))
}
fn change(
    session: &NativeEditSession<'_>,
    key: RecordKey,
    replacement: Option<Vec<u8>>,
) -> Result<NativeRecordChange> {
    let expected_record = session
        .read_record(&key, 2 << 20)?
        .map(|v| v.expected_record);
    Ok(NativeRecordChange {
        key,
        expected_record,
        replacement,
    })
}
fn batch(
    project: ProjectId,
    branch: &str,
    head: ContentId,
    number: u128,
    changes: Vec<NativeRecordChange>,
) -> NativeBatch {
    NativeBatch {
        projection: 1,
        native_version: 2,
        project,
        branch: branch.into(),
        expected_head: head,
        transaction: tx(number),
        message: format!("Integration source {number}"),
        changes,
    }
}
fn compare_full_plan(
    actual: &bimv_bimopen::delta_merge::DeltaMergePlan,
    full: &bimv_bimopen::merge::MergePlan,
) {
    assert_eq!(actual.profile, 2);
    assert_eq!(full.profile, 1);
    assert_ne!(actual.id, full.id);
    assert_eq!(actual.conflicts.len(), full.conflicts.len());
    assert_eq!(actual.automatic_changes, full.automatic_changes);
    for conflict in &actual.conflicts {
        let other = full
            .conflicts
            .iter()
            .find(|v| v.key == conflict.key)
            .expect("matching full logical conflict");
        assert_eq!(
            (
                conflict.kind,
                &conflict.base,
                &conflict.ours,
                &conflict.theirs
            ),
            (other.kind, &other.base, &other.ours, &other.theirs)
        );
    }
}
fn inspect_samples(
    integration: &DagIntegrationSession<'_>,
    repository: &Repository,
    path: &Path,
    ours: ContentId,
    stable: ContentId,
    resolved: bool,
) -> Result<(Value, DagIntegrationInspection)> {
    let mut samples = Vec::with_capacity(SAMPLES);
    let mut times = Vec::with_capacity(SAMPLES);
    let mut first = None;
    let mut last = None;
    for _ in 0..SAMPLES {
        let started = Instant::now();
        let inspection = integration.inspect(WORKSPACE)?;
        let elapsed = ms(started);
        times.push(elapsed);
        assert_eq!(inspection.unresolved, if resolved { 0 } else { 2 });
        assert_eq!(inspection.candidate_available, resolved);
        assert!(!inspection.semantically_validated);
        assert_eq!(inspection.metadata.profile, 3);
        assert!(inspection.candidate_error.is_none());
        let preview = serde_json::to_value(inspection.preview_work)?;
        let signature = json!({"plan":inspection.plan,"resolutions":inspection.resolutions,"preview_work":preview,"audit_steps":inspection.audit_steps,"audit_bytes":inspection.audit_bytes});
        if let Some(prior) = &first {
            assert_eq!(&signature, prior);
        } else {
            first = Some(signature);
        }
        samples.push(json!({"elapsed_ms":elapsed,"preview_work":preview,"audit_steps":inspection.audit_steps,"audit_bytes":inspection.audit_bytes}));
        assert_eq!(repository.head("main")?, Some(ours));
        assert_eq!(witness(path)?, stable);
        last = Some(inspection);
    }
    Ok((
        json!({"state":if resolved{"resolved"}else{"active"},"timing":stats(&times),"samples":samples}),
        last.ok_or("missing inspection")?,
    ))
}
fn main() -> Result<()> {
    let arguments: Vec<_> = std::env::args().skip(1).collect();
    if arguments.len() != 1 {
        return Err("expected one synthetic Element count".into());
    }
    let n: u64 = arguments[0].parse()?;
    if !matches!(n, 100_000 | 500_000 | 1_000_000 | 10_000_000) {
        return Err("unsupported synthetic count".into());
    }
    let parent = std::env::var_os("TMPDIR").ok_or("explicit TMPDIR required")?;
    let mut builder = tempfile::Builder::new();
    builder.prefix("bimv-dag-integration-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    let directory = builder.tempdir_in(parent)?;
    let path = directory.path().join("repo");
    let count = usize::try_from(n)?;
    let adapter = AdapterLimits {
        max_records: count.checked_add(16).ok_or("record overflow")?,
        max_record_bytes: 2 << 20,
        max_key_bytes: 64,
        max_total_bytes: count
            .checked_mul(128)
            .ok_or("byte overflow")?
            .max(512 << 20),
        max_file_bytes: 16 << 30,
    };
    let native_limits = SessionLimits {
        adapter,
        max_batch_changes: 8,
        max_batch_bytes: 64 << 10,
        max_preimage_bytes: 64 << 10,
        max_point_reads: 128,
        max_pending_batches: 8,
        max_pending_bytes: 2 << 20,
    };
    let mut limits = DagIntegrationLimits {
        session: native_limits,
        ..Default::default()
    };
    limits.preview.comparison.max_point_reads = 256;
    limits.preview.comparison.max_envelope_bytes = 64 << 10;
    limits.preview.comparison.max_staged_bytes = 256 << 10;
    limits.preview.max_logical_keys = 16;
    limits.preview.max_plan_bytes = 64 << 10;
    limits.preview.max_candidate_changes = 16;
    limits.preview.max_candidate_bytes = 64 << 10;
    let maintenance = MaintenanceLimits {
        max_objects: n
            .checked_mul(2)
            .and_then(|v| v.checked_add(10_000))
            .ok_or("object quota overflow")?,
        max_branches: 1_000,
        max_transactions: 1_000,
        max_object_bytes: (2 << 20) + 64,
        max_bytes: 16 << 30,
        max_revision_edges: 8_000,
        max_duration: Duration::from_secs(3_600),
        ..MaintenanceLimits::default()
    };
    limits.parents.closure = maintenance;
    limits.parents.graph = bimv_core::revision_graph::GraphLimits {
        max_revisions: 1_000,
        max_edges: 8_000,
        max_revision_bytes: 8 << 20,
        max_pending_work: 1_000,
        max_work: 100_000,
        max_scratch_bytes: 8 << 20,
        max_duration: Duration::from_secs(3_600),
    };
    let project = ProjectId::from_bytes([96; 16]);
    let mut repository = Repository::create(&path, project)?;
    let mut stages = BTreeMap::new();
    eprintln!("phase=fixture elements={n}");
    let started = Instant::now();
    let initial_snapshot = fixture(n);
    stages.insert("fixture_ms", ms(started));
    eprintln!("phase=full_import elements={n}");
    let started = Instant::now();
    let imported = import_snapshot(
        &mut repository,
        &initial_snapshot,
        &ImportRequest {
            branch: "main".into(),
            transaction: tx(1),
            expected_head: None,
            message: "DAG integration baseline".into(),
        },
        adapter,
    )?;
    stages.insert("full_import_ms", ms(started));
    let initial = imported.revision.ok_or("missing initial revision")?;
    let initial_stats = imported.receipt.ok_or("missing initial receipt")?.stats;
    assert_eq!(initial_stats.objects_inserted, 2 * n + 19);
    drop(initial_snapshot);
    let initial_envelope = repository.bounded_revision_envelope(initial)?;
    let migration_prior_witness = witness(&path)?;
    eprintln!("phase=explicit_migration elements={n}");
    let started = Instant::now();
    repository.upgrade_merge_dag(maintenance)?;
    stages.insert("explicit_migration_ms", ms(started));
    assert!(repository.supports_merge_dag()?);
    let migration_proposed_witness = witness(&path)?;
    assert_ne!(migration_prior_witness, migration_proposed_witness);
    assert_eq!(
        repository.bounded_revision_envelope(initial)?,
        initial_envelope
    );
    repository.create_branch("alternate", Some(initial))?;
    eprintln!("phase=facade_base_open elements={n}");
    let started = Instant::now();
    let integration = DagIntegrationSession::open(&repository, "main".into(), initial, limits)?;
    stages.insert("facade_base_open_ms", ms(started));
    eprintln!("phase=ours_base_open elements={n}");
    let started = Instant::now();
    let mut ours_session =
        NativeEditSession::open(&repository, "main".into(), initial, native_limits)?;
    stages.insert("ours_base_open_ms", ms(started));
    let started = Instant::now();
    let ours_batch = ours_session.prepare(batch(
        project,
        "main",
        initial,
        2,
        vec![
            change(&ours_session, RecordKey::Element(1), Some(element(1, 1)))?,
            change(&ours_session, RecordKey::Element(2), Some(element(2, 1)))?,
            change(&ours_session, RecordKey::Element(n - 1), None)?,
            change(
                &ours_session,
                RecordKey::Type(n - 1),
                Some(element(n - 1, 0)),
            )?,
            change(
                &ours_session,
                RecordKey::Meta("unknown-extension".into()),
                Some(Vec::new()),
            )?,
            change(
                &ours_session,
                RecordKey::Meta("header".into()),
                Some(header(1)),
            )?,
        ],
    ))?;
    stages.insert("ours_prepare_ms", ms(started));
    let started = Instant::now();
    let ours_receipt = ours_session.commit(&ours_batch)?;
    stages.insert("ours_commit_ms", ms(started));
    assert!(!ours_receipt.receipt.replayed);
    let ours = ours_receipt.receipt.revision;
    eprintln!("phase=theirs_base_open elements={n}");
    let started = Instant::now();
    let mut theirs_session =
        NativeEditSession::open(&repository, "alternate".into(), initial, native_limits)?;
    stages.insert("theirs_base_open_ms", ms(started));
    let started = Instant::now();
    let theirs_batch = theirs_session.prepare(batch(
        project,
        "alternate",
        initial,
        3,
        vec![
            change(&theirs_session, RecordKey::Element(1), Some(element(1, 2)))?,
            change(&theirs_session, RecordKey::Element(3), Some(element(3, 2)))?,
            change(
                &theirs_session,
                RecordKey::Meta("header".into()),
                Some(header(2)),
            )?,
            change(
                &theirs_session,
                RecordKey::Family(n + 3),
                Some(vec![255, 0, 0xc1, 2]),
            )?,
        ],
    ))?;
    stages.insert("theirs_prepare_ms", ms(started));
    let started = Instant::now();
    let theirs_receipt = theirs_session.commit(&theirs_batch)?;
    stages.insert("theirs_commit_ms", ms(started));
    assert!(!theirs_receipt.receipt.replayed);
    let theirs = theirs_receipt.receipt.revision;
    drop(theirs_batch);
    assert_eq!(theirs_session.pending()?.batches, 0);
    drop(theirs_session);
    let start = StartIntegration {
        workspace: WORKSPACE.into(),
        target: "main".into(),
        base: initial,
        ours,
        theirs,
        expected_target_head: ours,
        transaction: tx(10),
    };
    eprintln!("phase=workspace_start elements={n}");
    let started = Instant::now();
    let begun = integration.start(&start)?;
    stages.insert("workspace_start_ms", ms(started));
    assert!(!begun.replayed);
    eprintln!("phase=inspect_active elements={n}");
    let stable = witness(&path)?;
    let (active, active_inspection) =
        inspect_samples(&integration, &repository, &path, ours, stable, false)?;
    assert_eq!(active_inspection.plan.conflicts.len(), 2);
    assert_eq!(active_inspection.plan.automatic_changes, 2);
    let mut head = begun.revision;
    let mut decisions = Vec::new();
    let mut decision_receipts = Vec::new();
    eprintln!("phase=resolve_choices elements={n}");
    let started = Instant::now();
    for (index, conflict) in active_inspection.plan.conflicts.iter().enumerate() {
        let request = ResolveIntegration {
            workspace: WORKSPACE.into(),
            expected_head: head,
            conflict: conflict.id,
            choice: ResolutionChoice::Theirs,
            transaction: tx(11 + index as u128),
        };
        let receipt = integration.resolve(&request)?;
        assert!(!receipt.replayed);
        head = receipt.revision;
        decisions.push(request);
        decision_receipts.push(receipt);
    }
    stages.insert("resolve_choices_ms", ms(started));
    eprintln!("phase=inspect_resolved elements={n}");
    let stable = witness(&path)?;
    let (resolved, resolved_inspection) =
        inspect_samples(&integration, &repository, &path, ours, stable, true)?;
    assert_eq!(active_inspection.plan, resolved_inspection.plan);
    assert_eq!(resolved_inspection.resolutions.len(), 2);
    let final_request = FinalizeIntegration {
        workspace: WORKSPACE.into(),
        expected_head: head,
        transaction: tx(20),
        allow_unvalidated: true,
        message: "Explicit synthetic DAG integration".into(),
    };
    eprintln!("phase=dag_finalize elements={n}");
    let started = Instant::now();
    let finalized = integration.finalize(&final_request)?;
    stages.insert("dag_finalize_ms", ms(started));
    assert!(
        !finalized.target.replayed
            && !finalized.workspace.replayed
            && !finalized.semantically_validated
    );
    let result = finalized.target.revision;
    let model_result = repository.bounded_revision_envelope(result)?;
    assert!(model_result.is_merge());
    assert_eq!(model_result.parents(), &[ours, theirs]);
    assert!(repository.bounded_revision(result).is_err());
    assert_eq!(repository.head("main")?, Some(result));
    assert_eq!(
        repository.head(WORKSPACE)?,
        Some(finalized.workspace.revision)
    );
    let started = Instant::now();
    let final_inspection = integration.inspect(WORKSPACE)?;
    stages.insert("finalized_inspection_ms", ms(started));
    let DagIntegrationStatus::Finalized(final_context) = &final_inspection.metadata.status else {
        return Err("missing finalized context".into());
    };
    assert_eq!(final_context.result, result);
    assert_eq!(final_context.transaction, tx(20));
    assert_eq!(final_context.resolved_head, head);
    let target_transaction = derived_target_transaction(project, tx(20));
    assert_eq!(final_context.target_transaction, target_transaction);
    // Valid independent projected metadata publication: no extra complete base opening.
    eprintln!("phase=external_publication_and_retries elements={n}");
    let (key, value) = projected(
        &RecordKey::Meta("after-integration".into()),
        &[255, 0, 0xc1],
    );
    let started = Instant::now();
    let external = repository.commit(&CommitRequest {
        branch: "main".into(),
        transaction: tx(30),
        expected_head: Some(result),
        changes: vec![Change {
            element: key,
            expected: None,
            value: Some(value.clone()),
        }],
        message: "Independent native metadata after integration".into(),
    })?;
    stages.insert("external_publication_ms", ms(started));
    let latest = external.revision;
    let stable = witness(&path)?;
    let started = Instant::now();
    let start_retry = integration.start(&start)?;
    assert!(start_retry.replayed);
    assert_eq!(start_retry.revision, begun.revision);
    let mut resolution_retries = Vec::new();
    for (request, original) in decisions.iter().zip(&decision_receipts) {
        let retry = integration.resolve(request)?;
        assert!(retry.replayed);
        assert_eq!(retry.revision, original.revision);
        resolution_retries.push(retry);
    }
    let final_retry = integration.finalize(&final_request)?;
    assert!(final_retry.target.replayed && final_retry.workspace.replayed);
    assert_eq!(final_retry.target.revision, result);
    assert_eq!(final_retry.workspace.revision, finalized.workspace.revision);
    stages.insert("workflow_historical_retries_ms", ms(started));
    let started = Instant::now();
    let model_retry = ours_session.commit(&ours_batch)?;
    stages.insert("original_model_retry_ms", ms(started));
    assert!(model_retry.receipt.replayed);
    assert_eq!(model_retry.receipt.revision, ours);
    assert_eq!(ours_session.baseline().revision, ours);
    drop(ours_batch);
    assert_eq!(ours_session.pending()?.batches, 0);
    assert_eq!(ours_session.pending()?.bytes, 0);
    drop(ours_session);
    assert_eq!(repository.head("main")?, Some(latest));
    assert_eq!(
        repository.head(WORKSPACE)?,
        Some(finalized.workspace.revision)
    );
    assert_eq!(witness(&path)?, stable);
    eprintln!("phase=full_selected_oracles elements={n}");
    let mut snapshots = Vec::new();
    let mut oracles = Vec::new();
    let mut full_load_samples = Vec::new();
    let mut generated_oracle_samples = Vec::new();
    for (revision, state) in [
        (initial, State::Initial),
        (ours, State::Ours),
        (theirs, State::Theirs),
        (result, State::Final),
    ] {
        let started = Instant::now();
        let snapshot = load_snapshot(&repository, revision, adapter)?;
        full_load_samples.push(ms(started));
        let started = Instant::now();
        oracles.push(full_oracle(&snapshot, n, state)?);
        generated_oracle_samples.push(ms(started));
        snapshots.push(snapshot);
    }
    eprintln!("phase=full_plan_and_result_oracles elements={n}");
    let started = Instant::now();
    let full = plan_three_way(&snapshots[0], &snapshots[1], &snapshots[2], adapter)?;
    stages.insert("full_plan_ms", ms(started));
    compare_full_plan(&active_inspection.plan, &full);
    let full_resolutions: Vec<_> = full
        .conflicts
        .iter()
        .map(|c| MergeResolution {
            conflict: c.id,
            choice: ResolutionChoice::Theirs,
        })
        .collect();
    let started = Instant::now();
    let full_result = apply_resolutions(
        &snapshots[0],
        &snapshots[1],
        &snapshots[2],
        &full_resolutions,
        adapter,
    )?;
    stages.insert("full_resolved_snapshot_ms", ms(started));
    assert_eq!(full_result, snapshots[3]);
    drop(full_result);
    drop(snapshots);
    assert_eq!(
        repository.value_bounded(latest, key, value.len())?,
        Some(value)
    );
    assert_eq!(witness(&path)?, stable);
    drop(integration);
    drop(repository);
    eprintln!("phase=cold_reopen_and_retry elements={n}");
    let started = Instant::now();
    let repository = Repository::open(&path)?;
    stages.insert("repository_reopen_ms", ms(started));
    let started = Instant::now();
    let cold_retry = finalize_dag_integration(&repository, &final_request, limits)?;
    stages.insert("cold_finalize_retry_ms", ms(started));
    assert!(cold_retry.target.replayed && cold_retry.workspace.replayed);
    assert_eq!(cold_retry.target.revision, result);
    assert_eq!(cold_retry.workspace.revision, finalized.workspace.revision);
    assert_eq!(repository.head("main")?, Some(latest));
    assert_eq!(
        repository.head(WORKSPACE)?,
        Some(finalized.workspace.revision)
    );
    assert_eq!(witness(&path)?, stable);
    eprintln!("phase=retained_history_checks elements={n}");
    let started = Instant::now();
    let links = [
        (ours, initial, tx(2)),
        (theirs, initial, tx(3)),
        (result, ours, target_transaction),
        (latest, result, tx(30)),
        (decision_receipts[0].revision, begun.revision, tx(11)),
        (
            decision_receipts[1].revision,
            decision_receipts[0].revision,
            tx(12),
        ),
        (finalized.workspace.revision, head, tx(20)),
    ];
    for (child, parent, transaction) in links {
        let revision = repository.bounded_revision_envelope(child)?;
        assert_eq!(revision.first_parent(), Some(parent));
        assert_eq!(revision.transaction(), transaction);
        if child == result {
            assert!(revision.is_merge());
            assert_eq!(revision.parents(), &[ours, theirs]);
        } else {
            assert!(!revision.is_merge());
            assert_eq!(revision.parents(), &[parent]);
        }
    }
    assert_eq!(repository.bounded_revision(begun.revision)?.parent, None);
    assert!(
        !repository
            .bounded_revision_envelope(begun.revision)?
            .is_merge()
    );
    assert_eq!(
        repository.bounded_revision_envelope(initial)?.parents(),
        &[]
    );
    stages.insert("retained_history_checks_ms", ms(started));
    let started = Instant::now();
    let ours_ancestry = repository.is_ancestor(ours, result, limits.parents.graph)?;
    let theirs_ancestry = repository.is_ancestor(theirs, result, limits.parents.graph)?;
    assert!(ours_ancestry.value && theirs_ancestry.value);
    assert!(
        repository
            .is_ancestor(theirs, latest, limits.parents.graph)?
            .value
    );
    stages.insert("both_parent_ancestry_checks_ms", ms(started));
    assert_eq!(witness(&path)?, stable);
    assert!(repository.supports_merge_dag()?);
    let database_bytes = fs::metadata(path.join("repository.redb"))?.len();
    let setup_receipts = [
        serde_json::to_value(&ours_receipt.receipt)?,
        serde_json::to_value(&theirs_receipt.receipt)?,
    ];
    println!(
        "{}",
        serde_json::to_string(
            &json!({"workload":"synthetic-dag-native-integration-v1","initial_elements":n,"initial_native_records":n+8,"retained_model_versions":5,"retained_workspace_versions":4,"retained_total_revisions":9,"retained_parent_edges_checked":8,"native_capability":"bimv-local-draft-dag-v5","workspace_profile":3,"merge_revision_kind":3,"complete_baseline_openings_before_samples":3,"complete_baseline_openings_whole_process":4,"derived_target_transaction":target_transaction,
        "timed_inspections_per_state":SAMPLES,"timed_inspections":2*SAMPLES,"setup_fresh_commits":2,"workspace_start_commits":1,"resolution_commits":2,"finalization_paired_commits":1,"external_publications":1,
        "initial_revision":initial,"ours_revision":ours,"theirs_revision":theirs,"result_revision":result,"latest_revision":latest,
        "migration":{"prior_witness":migration_prior_witness,"proposed_witness":migration_proposed_witness,"preexisting_revision_and_root_unchanged":true},
        "result_parents":[ours,theirs],"ancestry":{"ours":ours_ancestry,"theirs":theirs_ancestry},
        "initial_write_stats":initial_stats,"setup_receipts":setup_receipts,"started":begun,"decisions":decision_receipts,"finalized":finalized,"external_publication":external,
        "inspections":[active,resolved],"plan":active_inspection.plan,"final_inspection":final_inspection,"full_plan":full,"selected_state_order":["initial","ours","theirs","final"],"selected_oracles":oracles,"full_load_ms":full_load_samples,"generated_oracle_ms":generated_oracle_samples,
        "stages":stages,"workflow_retries":{"start":start_retry,"decisions":resolution_retries,"finalized":final_retry},"original_model_retry":model_retry,"cold_finalize_retry":cold_retry,"database_apparent_file_length_bytes":database_bytes,
        "caps":{
            "parent_graph":{"max_revisions":limits.parents.graph.max_revisions,"max_edges":limits.parents.graph.max_edges,
                "max_revision_bytes":limits.parents.graph.max_revision_bytes,"max_pending_work":limits.parents.graph.max_pending_work,
                "max_work":limits.parents.graph.max_work,"max_scratch_bytes":limits.parents.graph.max_scratch_bytes,
                "max_seconds":limits.parents.graph.max_duration.as_secs()},
            "parent_closure_and_migration":{"max_objects":maintenance.max_objects,"max_branches":maintenance.max_branches,
                "max_transactions":maintenance.max_transactions,"max_object_bytes":maintenance.max_object_bytes,
                "max_resource_bytes":maintenance.max_resource_bytes,"max_descriptor_bytes":maintenance.max_descriptor_bytes,
                "max_scratch_bytes":maintenance.max_scratch_bytes,"max_bytes":maintenance.max_bytes,
                "max_pending_work":maintenance.max_pending_work,"max_shape_reads":maintenance.max_shape_reads,
                "max_revision_edges":maintenance.max_revision_edges,"max_seconds":maintenance.max_duration.as_secs()},
            "adapter_records":adapter.max_records,"adapter_record_bytes":adapter.max_record_bytes,"adapter_total_bytes":adapter.max_total_bytes,"adapter_key_bytes":adapter.max_key_bytes,"adapter_file_bytes":adapter.max_file_bytes,
            "session_batch_changes":native_limits.max_batch_changes,"session_batch_bytes":native_limits.max_batch_bytes,"session_preimage_bytes":native_limits.max_preimage_bytes,
            "session_point_reads":native_limits.max_point_reads,"session_pending_batches":native_limits.max_pending_batches,"session_pending_bytes":native_limits.max_pending_bytes,
            "core_node_reads":limits.preview.comparison.core.max_node_reads,"core_node_bytes":limits.preview.comparison.core.max_read_bytes,
            "core_changes":limits.preview.comparison.core.max_changes,"core_pending_work":limits.preview.comparison.core.max_pending_work,"core_work":limits.preview.comparison.core.max_work,
            "preview_touched_ids":limits.preview.comparison.max_touched_ids,"max_ancestry":limits.max_ancestry,"workspace_records":limits.max_workspace_records,
            "workspace_bytes":limits.max_workspace_bytes,"history_bytes":limits.max_history_bytes,
            "preview_point_reads":limits.preview.comparison.max_point_reads,"preview_envelope_bytes":limits.preview.comparison.max_envelope_bytes,"preview_staging_bytes":limits.preview.comparison.max_staged_bytes,
            "logical_keys":limits.preview.max_logical_keys,"plan_bytes":limits.preview.max_plan_bytes,"candidate_changes":limits.preview.max_candidate_changes,"candidate_bytes":limits.preview.max_candidate_bytes},
        "checks":{"all_202_inspection_reports_and_work_repeat":true,"all_four_selected_native_payload_oracles":true,"full_plan_conflict_alternative_equivalence":true,"full_resolved_snapshot_equivalence":true,
            "historical_workflow_and_model_retries_preserve_latest_heads":true,"cold_reopen_retry_preserves_latest_heads":true,"read_only_checks_preserve_witness":true,"model_setup_leases_released":true,"facade_calls_succeed_with_bounded_shared_ledger":true,"eight_parent_edges_checked":true,"model_result_has_both_actual_parents":true,"typed_workspace_history_remains_linear":true,"both_parent_ancestry_after_reopen":true,"explicit_dag_migration_preserves_old_object_identity":true,"external_native_row_point_checked":true},
        "qualification":"One local synthetic serial native-codec2/projection1 DAG process per size; a new workload, not a controlled timing comparison against historical single-parent integration. Explicit capability migration performs a complete retained verification and is separately timed before the initial facade opening. dag_finalize_ms includes the facade's own complete selected-parent proof, history/candidate work and guarded atomic merge-plus-linear-completion commit; it is not an isolated native commit timer. No separate inner-proof counters or timing are exposed, and no diagnostic proof scan is added. No cold-storage claim. The result has real ordered model parents [ours,theirs], while all four workspace revisions remain linear; eight retained edges are point-checked after reopening and both model parent ancestries are proven. Each of101 active and101 resolved inspections reuses one private full-base facade opening; two additional complete native base openings publish divergent setup branches. Timers include actual workspace/history auditing, endpoint previews and candidate validation when resolved; preview_work excludes workflow history, ancestry, candidate and commit work, while audit_steps/audit_bytes count their stated typed-history scopes. Every raw sample includes first/max and accepted logical counters. The later cold convenience retry performs a fourth complete base opening, outside the202 inspection samples. Full initial/ours/theirs/final row/value/count/hash oracles and independent full planner/resolved snapshot equivalence run ALL sizes incl10M outside inspect timers. The latest independent external metadata revision is point-checked, not one of the four complete selected-state oracles. RSS includes initial bulk construction/caches and four materialized selected snapshots plus the independent full planner and reconstructed result. Cold retry means a freshly reopened repository handle and complete convenience-facade baseline opening in the same process, not cold OS storage. Facade pending occupancy is private, so repeated calls under fixed caps provide no direct zero-occupancy gauge; original model-session lease counters are checked exactly. No geometry/semantics/editor/network/CPUparallel/long-history/full-retained-graph/power-loss/production-capacity claim."})
        )?
    );
    Ok(())
}
