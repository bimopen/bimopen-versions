// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Synthetic complete native comparison/adoption measurement, not geometry.
#![recursion_limit = "256"]
use bimv_bimopen::{
    AdapterLimits, NativeSnapshot, NativeState, RecordKey, diff,
    repository::{
        ImportRequest, import_snapshot, load_snapshot,
        session::{
            NativeBatch, NativeEditSession, NativeRecordChange, SessionLimits,
            comparison::{ComparisonLimits, PreparedNativeComparison},
        },
    },
};
use bimv_core::{ContentId, ElementId, ProjectId, Repository, TransactionId};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, fs, path::Path, time::Instant};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const SAMPLES: usize = 101;
const RESOURCE_BYTES: usize = 1 << 20;
fn ms(start: Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1000.0
}
fn tx(number: u128) -> TransactionId {
    TransactionId::from_bytes(number.to_be_bytes())
}
fn element(id: u64, marker: u8) -> Vec<u8> {
    let mut value = vec![1, 0x83, 0xa2, b'i', b'd', 0xcf];
    value.extend(id.to_be_bytes());
    value.extend([
        0xa7, b'e', b'l', b'e', b'm', b'e', b'n', b't', 0xa4, b'W', b'a', b'l', b'l', 0xa1, b'x',
        marker,
    ]);
    value
}
fn extras(count: u64) -> BTreeMap<RecordKey, Vec<u8>> {
    let mut blob = vec![0x9d; RESOURCE_BYTES];
    blob[..4].copy_from_slice(&[0, 255, 128, 0]);
    [
        (RecordKey::Meta("format".into()), b"bimopen".to_vec()),
        (
            RecordKey::Meta("version".into()),
            2u32.to_le_bytes().to_vec(),
        ),
        (RecordKey::Meta("header".into()), vec![0x81, 0xa1, b'x', 1]),
        (
            RecordKey::Meta("unknown-extension".into()),
            vec![0xc1, 0, 255],
        ),
        (
            RecordKey::Meta("journal_header".into()),
            vec![0x81, 0xa1, b'j', 2],
        ),
        (RecordKey::Type(count + 1), element(count + 1, 0)),
        (RecordKey::View(count + 2), element(count + 2, 0)),
        (RecordKey::Blob(vec![255, 0, 128, 127]), blob),
        (RecordKey::Family(count + 3), vec![255, 0xc1, 0]),
        (RecordKey::Journal(1), Vec::new()),
    ]
    .into()
}
fn fixture(count: u64) -> NativeSnapshot {
    let mut records = extras(count);
    for id in 1..=count {
        records.insert(RecordKey::Element(id), element(id, 0));
    }
    NativeSnapshot { records }
}
fn key_bytes(key: &RecordKey) -> Vec<u8> {
    let (tag, bytes) = match key {
        RecordKey::Meta(v) => (0, v.as_bytes().to_vec()),
        RecordKey::Element(v) => (1, v.to_be_bytes().to_vec()),
        RecordKey::Type(v) => (2, v.to_be_bytes().to_vec()),
        RecordKey::View(v) => (3, v.to_be_bytes().to_vec()),
        RecordKey::Blob(v) => (4, v.clone()),
        RecordKey::Family(v) => (5, v.to_be_bytes().to_vec()),
        RecordKey::Journal(v) => (6, v.to_be_bytes().to_vec()),
    };
    let mut encoded = vec![tag];
    encoded.extend(bytes);
    encoded
}
fn projected(key: &RecordKey, raw: &[u8]) -> (ElementId, Vec<u8>) {
    let native = key_bytes(key);
    let mut name = b"bimv/bimopen-record-id/v1\0".to_vec();
    name.extend(&native);
    let hash = ContentId::hash(&name);
    let id = ElementId::from_bytes(hash.as_bytes()[..16].try_into().expect("fixed digest"));
    let mut envelope = b"gbbr\x01".to_vec();
    envelope.extend(
        u32::try_from(native.len())
            .expect("bounded key")
            .to_be_bytes(),
    );
    envelope.extend(native);
    envelope.extend(raw);
    (id, envelope)
}
fn expected(
    key: &RecordKey,
    count: u64,
    final_state: bool,
    extra: &BTreeMap<RecordKey, Vec<u8>>,
) -> Option<Vec<u8>> {
    match key {
        RecordKey::Element(id) if (1..=count).contains(id) => {
            if final_state && *id == count {
                None
            } else {
                Some(element(*id, u8::from(final_state && *id == count / 2)))
            }
        }
        RecordKey::Type(id) if final_state && *id == count => Some(element(count, 0)),
        RecordKey::Journal(id) if final_state && *id == count / 2 => Some(element(*id, 2)),
        RecordKey::Journal(id) if final_state && *id == count => Some(Vec::new()),
        RecordKey::Journal(1) if final_state => None,
        _ => extra.get(key).cloned(),
    }
}
// Independently check EVERY loaded typed row against its generated expected
// bytes. Ordered maps exclude duplicates; exact cardinality excludes omissions.
// Only one small expected value is generated at a time, not a second full map.
fn full_oracle(snapshot: &NativeSnapshot, count: u64, final_state: bool) -> Result<Value> {
    let extra = extras(count);
    let mut digest = Sha256::new();
    let mut raw_bytes = 0usize;
    let required = usize::try_from(count)? + if final_state { 11 } else { 10 };
    assert_eq!(snapshot.records.len(), required);
    for (key, value) in &snapshot.records {
        let wanted =
            expected(key, count, final_state, &extra).ok_or("unexpected native oracle key")?;
        assert_eq!(
            *value, wanted,
            "generated native value mismatch for {key:?}"
        );
        let native = key_bytes(key);
        raw_bytes = raw_bytes
            .checked_add(native.len() - 1)
            .and_then(|n| n.checked_add(value.len()))
            .ok_or("oracle byte overflow")?;
        digest.update((native.len() as u64).to_be_bytes());
        digest.update(native);
        digest.update((value.len() as u64).to_be_bytes());
        digest.update(value);
    }
    let digest: [u8; 32] = digest.finalize().into();
    Ok(
        json!({"records":required,"raw_key_value_bytes":raw_bytes,"ordered_native_key_value_sha256":ContentId::from_bytes(digest)}),
    )
}
fn stats(samples: &[f64]) -> Value {
    let mut sorted = samples.to_vec();
    sorted.sort_by(f64::total_cmp);
    let n = sorted.len();
    json!({"samples":n,"first_ms":samples[0],"minimum_ms":sorted[0],"p50_ms":sorted[n/2],
        "p95_ms":sorted[(n*95).div_ceil(100)-1],"p99_ms":sorted[(n*99).div_ceil(100)-1],
        "maximum_ms":sorted[n-1],"total_ms":samples.iter().sum::<f64>()})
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
        .map(|value| value.expected_record);
    Ok(NativeRecordChange {
        key,
        expected_record,
        replacement,
    })
}
fn batch(
    project: ProjectId,
    head: ContentId,
    number: u128,
    changes: Vec<NativeRecordChange>,
) -> NativeBatch {
    NativeBatch {
        projection: 1,
        native_version: 2,
        project,
        branch: "main".into(),
        expected_head: head,
        transaction: tx(number),
        message: format!("Comparison target {number}"),
        changes,
    }
}
fn check_events(comparison: &PreparedNativeComparison, count: u64) -> Result<()> {
    // Only this baseline extra can occur among the six known changed keys;
    // unrelated one-MiB data is not allocated by per-sample assertions.
    let extra = [(RecordKey::Journal(1), Vec::new())].into();
    assert_eq!(comparison.raw_events().len(), 6);
    for event in comparison.raw_events() {
        for (value, final_state) in [(&event.before, false), (&event.after, true)] {
            let wanted = expected(&event.key, count, final_state, &extra);
            assert_eq!(value.as_ref().map(|v| v.raw()), wanted.as_deref());
            if let Some(value) = value {
                assert_eq!(
                    value.commitment(),
                    Repository::blob_id(&projected(&event.key, value.raw()).1)
                );
            }
        }
    }
    Ok(())
}
fn main() -> Result<()> {
    let arguments: Vec<_> = std::env::args().skip(1).collect();
    if arguments.len() != 1 {
        return Err("expected one synthetic Element count".into());
    }
    let count: u64 = arguments[0].parse()?;
    if !matches!(count, 100_000 | 500_000 | 1_000_000 | 10_000_000) {
        return Err("unsupported synthetic count".into());
    }
    let count_usize = usize::try_from(count)?;
    let parent = std::env::var_os("TMPDIR").ok_or("explicit TMPDIR required")?;
    let mut builder = tempfile::Builder::new();
    builder.prefix("bimv-native-comparison-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    let directory = builder.tempdir_in(parent)?;
    let path = directory.path().join("repo");
    let project = ProjectId::from_bytes([87; 16]);
    let adapter = AdapterLimits {
        max_records: count_usize.checked_add(16).ok_or("records overflow")?,
        max_record_bytes: 2 << 20,
        max_key_bytes: 64,
        max_total_bytes: count_usize
            .checked_mul(128)
            .ok_or("bytes overflow")?
            .max(512 << 20),
        max_file_bytes: 16 << 30,
    };
    let limits = SessionLimits {
        adapter,
        max_batch_changes: 8,
        max_batch_bytes: 64 << 10,
        max_preimage_bytes: 64 << 10,
        max_point_reads: 64,
        max_pending_batches: 4,
        max_pending_bytes: 1 << 20,
    };
    let compare_limits = ComparisonLimits {
        max_point_reads: 128,
        max_envelope_bytes: 64 << 10,
        max_staged_bytes: 128 << 10,
        max_touched_ids: 8,
        max_samples: 100,
        ..ComparisonLimits::default()
    };
    let mut repository = Repository::create(&path, project)?;
    eprintln!("phase=fixture elements={count}");
    let started = Instant::now();
    let initial_snapshot = fixture(count);
    let fixture_ms = ms(started);
    eprintln!("phase=full_import elements={count}");
    let started = Instant::now();
    let imported = import_snapshot(
        &mut repository,
        &initial_snapshot,
        &ImportRequest {
            branch: "main".into(),
            transaction: tx(1),
            expected_head: None,
            message: "Native comparison baseline".into(),
        },
        adapter,
    )?;
    let full_import_ms = ms(started);
    let initial = imported.revision.ok_or("missing baseline")?;
    let initial_stats = imported.receipt.ok_or("missing baseline receipt")?.stats;
    assert_eq!(initial_stats.objects_inserted, 2 * count + 23);
    drop(initial_snapshot);
    // Consumer evidence and the old batch predate all external publications.
    // The shared repository API lets the independent setup session advance the
    // real branch without invalidating immutable baseline observations.
    eprintln!("phase=baseline_session_open elements={count}");
    let started = Instant::now();
    let mut session = NativeEditSession::open(&repository, "main".into(), initial, limits)?;
    let baseline_session_open_ms = ms(started);
    let initial_summary = session.baseline();
    let started = Instant::now();
    let old = session.prepare(batch(
        project,
        initial,
        2,
        vec![change(
            &session,
            RecordKey::Element(count / 2),
            Some(element(count / 2, 1)),
        )?],
    ))?;
    let old_batch_preparation_ms = ms(started);
    let reserved = session.pending()?;
    eprintln!("phase=setup_session_open elements={count}");
    let started = Instant::now();
    let mut setup = NativeEditSession::open(&repository, "main".into(), initial, limits)?;
    let setup_session_open_ms = ms(started);
    assert_eq!(setup.baseline(), initial_summary);
    eprintln!("phase=setup_targets elements={count}");
    let started = Instant::now();
    let mut revisions = vec![initial];
    let mut setup_receipts = Vec::new();
    for number in 2..=6u128 {
        let changes = match number {
            2 => vec![change(
                &setup,
                RecordKey::Element(count / 2),
                Some(element(count / 2, 1)),
            )?],
            3 => vec![
                change(&setup, RecordKey::Element(count), None)?,
                change(&setup, RecordKey::Type(count), Some(element(count, 0)))?,
            ],
            4 => vec![change(
                &setup,
                RecordKey::Journal(count / 2),
                Some(element(count / 2, 2)),
            )?],
            5 => vec![change(&setup, RecordKey::Journal(count), Some(Vec::new()))?],
            _ => vec![change(&setup, RecordKey::Journal(1), None)?],
        };
        let prepared = setup.prepare(batch(project, setup.baseline().revision, number, changes))?;
        let receipt = setup.commit(&prepared)?;
        assert!(!receipt.receipt.replayed);
        revisions.push(receipt.receipt.revision);
        setup_receipts.push(serde_json::to_value(receipt.receipt)?);
    }
    let setup_targets_ms = ms(started);
    assert_eq!(setup.pending()?.batches, 0);
    drop(setup);
    let tip = *revisions.last().ok_or("missing tip")?;
    assert_eq!(revisions.len(), 6);
    let stable_witness = witness(&path)?;
    let mut cases = Vec::new();
    let mut reports = Vec::new();
    let mut adoption_token = None;
    for state in [NativeState::Saved, NativeState::Recovered] {
        let label = match state {
            NativeState::Saved => "saved",
            NativeState::Recovered => "recovered",
        };
        eprintln!("phase=compare_{label} elements={count}");
        let mut samples = Vec::with_capacity(SAMPLES);
        let mut times = Vec::with_capacity(SAMPLES);
        let mut first_report = None;
        let mut first_work = None;
        for index in 0..SAMPLES {
            let started = Instant::now();
            let prepared = session.prepare_comparison(tip, state, compare_limits)?;
            let elapsed = ms(started);
            times.push(elapsed);
            check_events(&prepared, count)?;
            let report = serde_json::to_value(prepared.report())?;
            let work = serde_json::to_value(prepared.work())?;
            assert_eq!(prepared.report().changed_records, 6);
            assert_eq!(
                prepared.report().changed_elements,
                if matches!(state, NativeState::Saved) {
                    1
                } else {
                    3
                }
            );
            assert!(!prepared.report().records_truncated && !prepared.report().elements_truncated);
            assert_eq!(prepared.target().revision, tip);
            assert_eq!(prepared.target().records, count_usize + 11);
            if let Some(prior) = &first_report {
                assert_eq!(&report, prior);
            } else {
                first_report = Some(report.clone());
            }
            if let Some(prior) = &first_work {
                assert_eq!(&work, prior);
            } else {
                first_work = Some(work.clone());
            }
            samples.push(json!({"elapsed_ms":elapsed,"work":work}));
            assert_eq!(session.baseline(), initial_summary);
            assert_eq!(repository.head("main")?, Some(tip));
            assert_eq!(witness(&path)?, stable_witness);
            if matches!(state, NativeState::Recovered) && index + 1 == SAMPLES {
                adoption_token = Some(prepared);
            } else {
                drop(prepared);
                assert_eq!(session.pending()?.batches, reserved.batches);
                assert_eq!(session.pending()?.bytes, reserved.bytes);
            }
        }
        let report = first_report.ok_or("missing report")?;
        reports.push(report.clone());
        cases.push(json!({"state":label,"timing":stats(&times),"samples":samples,"report":report}));
    }
    eprintln!("phase=explicit_adoption elements={count}");
    let started = Instant::now();
    let historical =
        session.prepare_comparison(revisions[1], NativeState::Saved, compare_limits)?;
    let historical_target_preparation_ms = ms(started);
    let started = Instant::now();
    assert!(session.adopt_comparison(&historical).is_err());
    let historical_head_refusal_ms = ms(started);
    assert_eq!(session.baseline(), initial_summary);
    let token = adoption_token.ok_or("missing adoption token")?;
    let started = Instant::now();
    let adopted = session.adopt_comparison(&token)?;
    let adopt_tip_ms = ms(started);
    assert!(adopted.changed_cursor);
    assert_eq!(adopted.observed_branch_head, tip);
    let final_summary = session.baseline();
    assert_eq!(final_summary.revision, tip);
    let started = Instant::now();
    assert!(session.adopt_comparison(&historical).is_err());
    let stale_adoption_refusal_ms = ms(started);
    assert!(session.adopt_comparison(&token).is_err());
    assert_eq!(session.baseline(), final_summary);
    let started = Instant::now();
    let retry = session.commit(&old)?;
    let old_model_retry_ms = ms(started);
    assert!(retry.receipt.replayed);
    assert_eq!(retry.receipt.revision, revisions[1]);
    assert_eq!(retry.session_revision, tip);
    assert_eq!(session.baseline(), final_summary);
    assert_eq!(witness(&path)?, stable_witness);
    drop(historical);
    drop(token);
    drop(old);
    assert_eq!(session.pending()?.batches, 0);
    assert_eq!(session.pending()?.bytes, 0);
    drop(session);
    eprintln!("phase=full_selected_oracles elements={count}");
    let started = Instant::now();
    let initial_snapshot = load_snapshot(&repository, initial, adapter)?;
    let initial_full_load_ms = ms(started);
    let started = Instant::now();
    let initial_oracle = full_oracle(&initial_snapshot, count, false)?;
    let initial_generated_oracle_ms = ms(started);
    let started = Instant::now();
    let final_snapshot = load_snapshot(&repository, tip, adapter)?;
    let final_full_load_ms = ms(started);
    let started = Instant::now();
    let final_oracle = full_oracle(&final_snapshot, count, true)?;
    let final_generated_oracle_ms = ms(started);
    assert_eq!(
        initial_summary.records,
        initial_oracle["records"].as_u64().ok_or("oracle records")? as usize
    );
    assert_eq!(
        initial_summary.bytes,
        initial_oracle["raw_key_value_bytes"]
            .as_u64()
            .ok_or("oracle bytes")? as usize
    );
    assert_eq!(
        final_summary.records,
        final_oracle["records"].as_u64().ok_or("oracle records")? as usize
    );
    assert_eq!(
        final_summary.bytes,
        final_oracle["raw_key_value_bytes"]
            .as_u64()
            .ok_or("oracle bytes")? as usize
    );
    eprintln!("phase=full_diff_oracles elements={count}");
    let mut full_diff_samples = Vec::new();
    for (index, state) in [NativeState::Saved, NativeState::Recovered]
        .into_iter()
        .enumerate()
    {
        let started = Instant::now();
        let actual = diff(&initial_snapshot, &final_snapshot, state, adapter, 100)?;
        let elapsed = ms(started);
        assert_eq!(serde_json::to_value(&actual)?, reports[index]);
        full_diff_samples.push(elapsed);
    }
    drop(initial_snapshot);
    drop(final_snapshot);
    assert_eq!(witness(&path)?, stable_witness);
    assert_eq!(repository.head("main")?, Some(tip));
    drop(repository);
    eprintln!("phase=reopen_history elements={count}");
    let started = Instant::now();
    let repository = Repository::open(&path)?;
    let reopen_ms = ms(started);
    assert_eq!(repository.head("main")?, Some(tip));
    let started = Instant::now();
    let mut cursor = tip;
    for index in (1..revisions.len()).rev() {
        let revision = repository.bounded_revision(cursor)?;
        assert_eq!(cursor, revisions[index]);
        assert_eq!(revision.transaction, tx(index as u128 + 1));
        assert_eq!(revision.parent, Some(revisions[index - 1]));
        cursor = revisions[index - 1];
    }
    assert_eq!(cursor, initial);
    let parent_history_ms = ms(started);
    assert_eq!(witness(&path)?, stable_witness);
    println!(
        "{}",
        serde_json::to_string(
            &json!({"workload":"synthetic-native-comparison-adoption-v1","initial_elements":count,
        "initial_native_records":count+10,"final_native_records":count+11,"retained_versions":6,"setup_fresh_commits":5,
        "timed_comparisons_per_state":SAMPLES,"timed_comparisons":2*SAMPLES,"additional_historical_target_preparations":1,
        "initial_revision":initial,"target_revision":tip,"revisions":revisions,"initial_write_stats":initial_stats,
        "initial_summary":initial_summary,"final_summary":final_summary,"initial_oracle":initial_oracle,"final_oracle":final_oracle,
        "comparisons":cases,"setup_receipts":setup_receipts,"adoption":adopted,"old_model_retry":retry,
        "stages":{"fixture_ms":fixture_ms,"full_import_ms":full_import_ms,"setup_session_open_ms":setup_session_open_ms,
            "setup_targets_ms":setup_targets_ms,"baseline_session_open_ms":baseline_session_open_ms,"old_batch_preparation_ms":old_batch_preparation_ms,
            "historical_target_preparation_ms":historical_target_preparation_ms,"historical_head_refusal_ms":historical_head_refusal_ms,
            "adopt_tip_ms":adopt_tip_ms,"stale_adoption_refusal_ms":stale_adoption_refusal_ms,"old_model_retry_ms":old_model_retry_ms,
            "initial_full_load_ms":initial_full_load_ms,"initial_generated_oracle_ms":initial_generated_oracle_ms,
            "final_full_load_ms":final_full_load_ms,"final_generated_oracle_ms":final_generated_oracle_ms,
            "full_diff_saved_ms":full_diff_samples[0],"full_diff_recovered_ms":full_diff_samples[1],"reopen_ms":reopen_ms,"parent_history_ms":parent_history_ms},
        "checks":{"all_complete_raw_event_preimages":true,"all_reports_and_work_repeat":true,"full_diff_equivalence_all_sizes":true,
            "all_selected_native_payloads_generated_exactly":true,"historical_target_and_stale_tokens_refused":true,
            "explicit_adoption_only":true,"old_model_retry_does_not_rewind":true,"all_pending_leases_released":true,
            "main_head_and_witnesses_preserved":true,"all_five_parent_links":true},
        "database_apparent_file_length_bytes":fs::metadata(path.join("repository.redb"))?.len(),
        "qualification":"One local synthetic native codec-2/projection-1 process per size. Each mode has 101 actual fixed-baseline complete producer calls including its first sample; max_samples=100 affects display only. Initial setup uses five declared native batches, while the measured consumer session keeps its exact earlier baseline. One additional historical-target producer is outside the 202 timed calls. Adoption is in-memory and its head is only the latest observation; subsequent writes still require CAS. Full selected snapshots are materialized and every generated native key/value/count/hash is checked at ALL sizes including 10M. Both full saved/recovered diff oracles also run at ALL sizes, outside producer timers. Whole-process RSS includes fixture/import, two full session openings, caches, materialized selected snapshots and full-diff structures; no steady-state or process-memory bound. No geometry, semantic/dependency validation, editor feed, networking, full retained-history inspection, backup/restore, power-loss or production-capacity claim."})
        )?
    );
    Ok(())
}
