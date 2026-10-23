// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Synthetic native-session API measurement, not geometry or an editor workload.
#![recursion_limit = "256"]
use gitb_bimopen::{
    AdapterLimits, NativeSnapshot, RecordKey,
    repository::{
        ImportRequest, import_snapshot, load_snapshot,
        session::{NativeBatch, NativeEditSession, NativeRecordChange, SessionLimits},
    },
};
use gitb_core::{ContentId, ElementId, ProjectId, Repository, TransactionId};
use serde_json::{Value, json};
use std::{collections::BTreeSet, fs, path::Path, time::Instant};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const EDITS: usize = 101;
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
fn blob_key() -> RecordKey {
    RecordKey::Blob(vec![255, 0, 128, 127])
}
fn empty_key() -> RecordKey {
    RecordKey::Blob(vec![0, 255, 127, 0, 7])
}
fn extras(count: u64) -> Vec<(RecordKey, Vec<u8>)> {
    let mut blob = vec![0x9d; RESOURCE_BYTES];
    blob[..4].copy_from_slice(&[0, 255, 128, 0]);
    vec![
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
        (blob_key(), blob),
        (RecordKey::Family(count + 3), vec![255, 0xc1, 0]),
        (RecordKey::Journal(1), vec![]),
    ]
}
fn fixture(count: u64) -> NativeSnapshot {
    let mut snapshot = NativeSnapshot {
        records: extras(count).into_iter().collect(),
    };
    for id in 1..=count {
        snapshot
            .records
            .insert(RecordKey::Element(id), element(id, 0));
    }
    snapshot
}
fn stats(samples: &[f64]) -> Value {
    let mut sorted = samples.to_vec();
    sorted.sort_by(f64::total_cmp);
    let count = sorted.len();
    json!({"samples":count,"first_ms":samples[0],"minimum_ms":sorted[0],
        "p50_ms":sorted[count/2],"p95_ms":sorted[(count*95).div_ceil(100)-1],
        "p99_ms":sorted[(count*99).div_ceil(100)-1],"maximum_ms":sorted[count-1],
        "total_ms":samples.iter().sum::<f64>()})
}
fn batch(
    project: ProjectId,
    head: ContentId,
    number: u128,
    message: &str,
    changes: Vec<NativeRecordChange>,
) -> NativeBatch {
    NativeBatch {
        projection: 1,
        native_version: 2,
        project,
        branch: "main".into(),
        expected_head: head,
        transaction: tx(number),
        message: message.into(),
        changes,
    }
}
fn witness(path: &Path) -> Result<ContentId> {
    Ok(ContentId::hash(&fs::read(
        path.join(".gitb-storage/witness.json"),
    )?))
}
// Independent spelling of the published projection-v1 key/envelope format for
// historical point assertions. Actual edit preimages come from read_record.
fn projected(key: &RecordKey, value: &[u8]) -> (ElementId, Vec<u8>) {
    let (tag, raw) = match key {
        RecordKey::Meta(value) => (0, value.as_bytes().to_vec()),
        RecordKey::Element(value) => (1, value.to_be_bytes().to_vec()),
        RecordKey::Type(value) => (2, value.to_be_bytes().to_vec()),
        RecordKey::View(value) => (3, value.to_be_bytes().to_vec()),
        RecordKey::Blob(value) => (4, value.clone()),
        RecordKey::Family(value) => (5, value.to_be_bytes().to_vec()),
        RecordKey::Journal(value) => (6, value.to_be_bytes().to_vec()),
    };
    let mut native = vec![tag];
    native.extend(raw);
    let mut name = b"gitb/bimopen-record-id/v1\0".to_vec();
    name.extend(&native);
    let hash = ContentId::hash(&name);
    let id = ElementId::from_bytes(hash.as_bytes()[..16].try_into().expect("fixed hash"));
    let mut envelope = b"gbbr\x01".to_vec();
    envelope.extend(
        u32::try_from(native.len())
            .expect("bounded fixture key")
            .to_be_bytes(),
    );
    envelope.extend(native);
    envelope.extend(value);
    (id, envelope)
}
fn check_record(
    repository: &Repository,
    revision: ContentId,
    key: &RecordKey,
    value: Option<&[u8]>,
    limit: usize,
) -> Result<()> {
    let (id, empty) = projected(key, &[]);
    let actual = repository.value_bounded(revision, id, limit + empty.len())?;
    assert_eq!(actual, value.map(|bytes| projected(key, bytes).1));
    Ok(())
}
fn check_samples(
    repository: &Repository,
    initial: ContentId,
    final_revision: ContentId,
    count: u64,
    edited: u64,
    limit: usize,
) -> Result<usize> {
    let mut ids: BTreeSet<_> = (0..129u64).map(|n| 1 + n * (count - 1) / 128).collect();
    ids.extend([edited, count]);
    let mut checks = 0;
    for id in &ids {
        let key = RecordKey::Element(*id);
        check_record(repository, initial, &key, Some(&element(*id, 0)), limit)?;
        let final_value = if *id == count {
            None
        } else {
            Some(element(*id, if *id == edited { EDITS as u8 } else { 0 }))
        };
        check_record(
            repository,
            final_revision,
            &key,
            final_value.as_deref(),
            limit,
        )?;
        checks += 2;
    }
    for (key, bytes) in extras(count) {
        check_record(repository, initial, &key, Some(&bytes), limit)?;
        check_record(repository, final_revision, &key, Some(&bytes), limit)?;
        checks += 2;
    }
    check_record(repository, initial, &RecordKey::Type(count), None, limit)?;
    check_record(
        repository,
        final_revision,
        &RecordKey::Type(count),
        Some(&element(count, 0)),
        limit,
    )?;
    check_record(repository, initial, &empty_key(), None, limit)?;
    check_record(repository, final_revision, &empty_key(), None, limit)?;
    Ok(checks + 4)
}
fn main() -> Result<()> {
    let arguments: Vec<_> = std::env::args().skip(1).collect();
    if arguments.len() != 1 {
        return Err("expected one synthetic Element count".into());
    }
    let count: u64 = arguments[0].parse()?;
    if !matches!(count, 100_000 | 500_000 | 1_000_000 | 10_000_000) {
        return Err("Element count must be 100000,500000,1000000,or10000000".into());
    }
    let temporary_parent = std::env::var_os("TMPDIR").ok_or("explicit TMPDIR is required")?;
    let mut builder = tempfile::Builder::new();
    builder.prefix("incremental-native-scale-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    let directory = builder.tempdir_in(temporary_parent)?;
    let path = directory.path().join("source");
    let count_usize = usize::try_from(count)?;
    let adapter = AdapterLimits {
        max_records: count_usize.checked_add(16).ok_or("record bound overflow")?,
        max_record_bytes: 2 << 20,
        max_key_bytes: 64,
        max_total_bytes: count_usize
            .checked_mul(128)
            .ok_or("byte bound overflow")?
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
        max_pending_bytes: 64 << 10,
    };
    let project = ProjectId::from_bytes([54; 16]);
    let mut repository = Repository::create(&path, project)?;
    eprintln!("phase=fixture elements={count}");
    let started = Instant::now();
    let before = fixture(count);
    let fixture_ms = ms(started);
    let native_records = before.records.len();
    assert_eq!(native_records, count_usize + 10);
    eprintln!("phase=full_import elements={count}");
    let started = Instant::now();
    let imported = import_snapshot(
        &mut repository,
        &before,
        &ImportRequest {
            branch: "main".into(),
            transaction: tx(1),
            expected_head: None,
            message: "Synthetic native baseline".into(),
        },
        adapter,
    )?;
    let full_import_ms = ms(started);
    let initial = imported.revision.ok_or("initial revision missing")?;
    let initial_stats = imported.receipt.ok_or("initial receipt missing")?.stats;
    // One distinct projected blob and node per native row plus the manifest,
    // then one immutable revision. This guards fixture-size/dedup assumptions.
    assert_eq!(initial_stats.objects_inserted, 2 * count + 23);
    drop(before);
    eprintln!("phase=session_open elements={count}");
    let started = Instant::now();
    let mut session = NativeEditSession::open(&mut repository, "main".into(), initial, limits)?;
    let session_open_ms = ms(started);
    let initial_summary = session.baseline();
    assert_eq!(initial_summary.records, native_records);
    let edited = count / 2;
    let key = RecordKey::Element(edited);
    let mut preview_times = Vec::with_capacity(EDITS);
    let mut preparation_times = Vec::with_capacity(EDITS);
    let mut commit_times = Vec::with_capacity(EDITS);
    let mut retry_times = Vec::with_capacity(EDITS);
    let mut samples = Vec::with_capacity(EDITS);
    let mut revisions = Vec::with_capacity(EDITS + 3);
    let mut first = None;
    let mut previous = element(edited, 0);
    eprintln!("phase=steady_edits elements={count}");
    for index in 0..EDITS {
        let head = session.baseline().revision;
        let started = Instant::now();
        let preview = session
            .read_record(&key, adapter.max_record_bytes)?
            .ok_or("edited record absent")?;
        let preview_ms = ms(started);
        assert_eq!(preview.value, previous);
        let started = Instant::now();
        let value = element(edited, u8::try_from(index + 1)?);
        let prepared = session.prepare(batch(
            project,
            head,
            1000 + index as u128,
            "Synthetic native one-record edit",
            vec![NativeRecordChange {
                key: key.clone(),
                expected_record: Some(preview.expected_record),
                replacement: Some(value.clone()),
            }],
        ))?;
        let preparation_ms = ms(started);
        assert_eq!(prepared.work().point_reads, 3);
        assert!(prepared.work().preimage_bytes < 256);
        let started = Instant::now();
        let fresh = session.commit(&prepared)?;
        let commit_ms = ms(started);
        assert!(!fresh.receipt.replayed);
        revisions.push(fresh.receipt.revision);
        assert_eq!((fresh.declared_records, fresh.changed_records), (1, 1));
        assert_eq!(session.baseline().revision, fresh.receipt.revision);
        let started = Instant::now();
        let retried = session.commit(&prepared)?;
        let retry_ms = ms(started);
        assert!(retried.receipt.replayed);
        assert_eq!(retried.receipt.revision, fresh.receipt.revision);
        assert_eq!(retried.session_revision, fresh.receipt.revision);
        preview_times.push(preview_ms);
        preparation_times.push(preparation_ms);
        commit_times.push(commit_ms);
        retry_times.push(retry_ms);
        samples.push(
            json!({"transaction":prepared.transaction(),"revision":fresh.receipt.revision,
            "preview_ms":preview_ms,"prepare_ms":preparation_ms,"durable_commit_ms":commit_ms,
            "exact_retry_ms":retry_ms,"work":fresh.work,"write_stats":fresh.receipt.stats}),
        );
        if first.is_none() {
            first = Some((prepared, fresh.receipt.revision));
        } else {
            drop(prepared);
        }
        assert_eq!(session.pending()?.batches, 1);
        previous = value;
    }
    eprintln!("phase=supplemental_atomic_move_and_empty elements={count}");
    let supplemental_start = Instant::now();
    let moved = RecordKey::Element(count);
    let preview = session
        .read_record(&moved, adapter.max_record_bytes)?
        .ok_or("move source absent")?;
    assert!(session.read_record(&RecordKey::Type(count), 0)?.is_none());
    let move_request = session.prepare(batch(
        project,
        session.baseline().revision,
        2001,
        "Atomic native placement move",
        vec![
            NativeRecordChange {
                key: RecordKey::Type(count),
                expected_record: None,
                replacement: Some(preview.value),
            },
            NativeRecordChange {
                key: moved.clone(),
                expected_record: Some(preview.expected_record),
                replacement: None,
            },
        ],
    ))?;
    let moved_receipt = session.commit(&move_request)?;
    assert!(!moved_receipt.receipt.replayed);
    revisions.push(moved_receipt.receipt.revision);
    assert_eq!(
        (
            moved_receipt.declared_records,
            moved_receipt.changed_records
        ),
        (2, 2)
    );
    drop(move_request);
    assert!(session.read_record(&moved, 0)?.is_none());
    let opaque = empty_key();
    assert!(session.read_record(&opaque, 0)?.is_none());
    let insert = session.prepare(batch(
        project,
        session.baseline().revision,
        2002,
        "Present empty opaque native value",
        vec![NativeRecordChange {
            key: opaque.clone(),
            expected_record: None,
            replacement: Some(vec![]),
        }],
    ))?;
    let inserted = session.commit(&insert)?;
    assert!(!inserted.receipt.replayed);
    revisions.push(inserted.receipt.revision);
    drop(insert);
    let empty = session
        .read_record(&opaque, 0)?
        .ok_or("present empty value missing")?;
    assert!(empty.value.is_empty());
    let delete = session.prepare(batch(
        project,
        session.baseline().revision,
        2003,
        "Delete opaque native value",
        vec![NativeRecordChange {
            key: opaque.clone(),
            expected_record: Some(empty.expected_record),
            replacement: None,
        }],
    ))?;
    let deleted = session.commit(&delete)?;
    assert!(!deleted.receipt.replayed);
    revisions.push(deleted.receipt.revision);
    drop(delete);
    assert!(session.read_record(&opaque, 0)?.is_none());
    let supplemental_ms = ms(supplemental_start);
    let final_summary = session.baseline();
    assert_eq!(final_summary.records, initial_summary.records);
    assert_eq!(final_summary.bytes, initial_summary.bytes);
    let final_revision = final_summary.revision;
    let before_retry_witness = witness(&path)?;
    let (first_prepared, first_revision) =
        first.as_ref().ok_or("first retained operation missing")?;
    let started = Instant::now();
    let old_retry = session.commit(first_prepared)?;
    let late_retry_ms = ms(started);
    assert!(old_retry.receipt.replayed);
    assert_eq!(old_retry.receipt.revision, *first_revision);
    assert_eq!(old_retry.session_revision, final_revision);
    assert_eq!(session.baseline(), final_summary);
    assert_eq!(witness(&path)?, before_retry_witness);
    drop(first);
    assert_eq!(session.pending()?.batches, 0);
    assert_eq!(session.pending()?.bytes, 0);
    drop(session);
    assert_eq!(repository.head("main")?, Some(final_revision));
    drop(repository);
    eprintln!("phase=reopen_and_history elements={count}");
    let started = Instant::now();
    let mut repository = Repository::open(&path)?;
    let reopen_ms = ms(started);
    let started = Instant::now();
    let mut parent = initial;
    for revision in &revisions {
        assert_eq!(repository.bounded_revision(*revision)?.parent, Some(parent));
        parent = *revision;
    }
    assert_eq!(parent, final_revision);
    assert_eq!(repository.head("main")?, Some(final_revision));
    let parent_chain_ms = ms(started);
    eprintln!("phase=historical_current_points elements={count}");
    let started = Instant::now();
    let checked_points = check_samples(
        &repository,
        initial,
        final_revision,
        count,
        edited,
        adapter.max_record_bytes,
    )?;
    let sample_checks_ms = ms(started);
    eprintln!("phase=oracle elements={count}");
    let oracle = if count <= 1_000_000 {
        let started = Instant::now();
        let mut expected = fixture(count);
        let oracle_fixture_ms = ms(started);
        let started = Instant::now();
        let historical = load_snapshot(&repository, initial, adapter)?;
        assert_eq!(historical, expected);
        drop(historical);
        let historical_full_check_ms = ms(started);
        expected.records.insert(key, element(edited, EDITS as u8));
        expected.records.remove(&RecordKey::Element(count));
        expected
            .records
            .insert(RecordKey::Type(count), element(count, 0));
        let started = Instant::now();
        let actual = load_snapshot(&repository, final_revision, adapter)?;
        assert_eq!(actual, expected);
        drop(actual);
        let final_full_check_ms = ms(started);
        repository.create_branch("full-import-oracle", Some(initial))?;
        let started = Instant::now();
        let reference = import_snapshot(
            &mut repository,
            &expected,
            &ImportRequest {
                branch: "full-import-oracle".into(),
                transaction: tx(3000),
                expected_head: Some(initial),
                message: "Full snapshot reference outside edit timers".into(),
            },
            adapter,
        )?;
        let reference_import_ms = ms(started);
        let reference_revision = reference.revision.ok_or("oracle revision missing")?;
        let actual_root = repository.bounded_revision(final_revision)?.root;
        assert_eq!(
            repository.bounded_revision(reference_revision)?.root,
            actual_root
        );
        assert_eq!(repository.head("main")?, Some(final_revision));
        Some(
            json!({"fixture_ms":oracle_fixture_ms,"historical_full_check_ms":historical_full_check_ms,
            "final_full_check_ms":final_full_check_ms,"reference_full_import_ms":reference_import_ms,
            "reference_revision":reference_revision,"matching_root":actual_root,"raw_snapshot_equality":true,
            "reference_full_import_root_equality":true,"extra_reference_commit":true}),
        )
    } else {
        None
    };
    let elapsed_database_length = fs::metadata(path.join("repository.redb"))?.len();
    let stages = json!({"fixture_ms":fixture_ms,"initial_full_import_ms":full_import_ms,"session_open_full_validation_ms":session_open_ms,
        "supplemental_move_and_empty_total_ms":supplemental_ms,"late_historical_retry_ms":late_retry_ms,"sample_checks_ms":sample_checks_ms,"reopen_ms":reopen_ms,"parent_chain_ms":parent_chain_ms});
    let summaries = json!({"preview":stats(&preview_times),"prepare":stats(&preparation_times),
        "durable_commit":stats(&commit_times),"exact_retry":stats(&retry_times)});
    let configured = json!({"adapter":{"max_records":adapter.max_records,"max_record_bytes":adapter.max_record_bytes,
        "max_total_bytes":adapter.max_total_bytes,"max_key_bytes":adapter.max_key_bytes,"max_file_bytes":adapter.max_file_bytes},
        "session":{"max_batch_changes":limits.max_batch_changes,"max_batch_bytes":limits.max_batch_bytes,
        "max_preimage_bytes":limits.max_preimage_bytes,"max_point_reads":limits.max_point_reads,
        "max_pending_batches":limits.max_pending_batches,"max_pending_bytes":limits.max_pending_bytes}});
    println!(
        "{}",
        json!({"workload":"synthetic-native-session-v1","elements_initial":count,"native_records_initial":native_records,
        "timed_real_one_record_commits":EDITS,"supplemental_real_commits":3,"unchanged_opaque_blob_bytes":RESOURCE_BYTES,
        "initial_revision":initial,"final_main_revision":final_revision,"initial_write_stats":initial_stats,
        "initial_summary":initial_summary,"final_summary":final_summary,"stages":stages,"summaries":summaries,
        "samples":samples,"limits":configured,"historical_and_current_point_checks":checked_points,"full_oracle":oracle,
        "database_apparent_file_length_bytes":elapsed_database_length,
        "checks":{"all_fresh_commits_applied":true,"every_immediate_retry_exact":true,"late_retry_keeps_cursor_head_and_floor":true,
        "pending_reservations_released":true,"atomic_placement_move":true,"empty_vs_absent_roundtrip":true,
        "all_namespace_sample_bytes_preserved":true,"all_parent_links_after_reopen":true,
        "full_oracle_executed":count<=1_000_000},
        "scope":{"steady_timers_include":"native preview; input construction and prepare; actual protected local durability; exact transition replay",
        "steady_timers_exclude":"fixture/full import/session initial validation; assertions/JSON; supplemental operations; full oracles",
        "ten_million":"post-edit sample checks only; no full retained snapshot/oracle validation after editing",
        "memory":"external whole-process RSS includes initial fixture/projection, full baseline and optional full oracle; no steady-session memory claim",
        "file_length":"apparent repository.redb length, not allocated bytes or guard files; includes oracle branch/commit when executed",
        "qualification":"single synthetic structural native record run; no editor, geometry, semantic identity, network, physical power loss or production capacity"}})
    );
    Ok(())
}
