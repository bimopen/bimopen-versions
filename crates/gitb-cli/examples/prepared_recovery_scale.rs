// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Synthetic prepared-recovery qualification, not an actual crash or BIM model.
//! The public fixture changes only the envelope of retained canonical floors.
#![recursion_limit = "256"]
use gitb_core::{
    Change, CommitRequest, ContentId, ElementId, Limits, MaintenanceLimits, PreparedActualState,
    PreparedRecoveryLimits, ProjectId, RecoveryLimits, Repository, TransactionId,
};
use gitb_trust::{TrustStore, storage_recovery::recover_prepared};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::Read,
    path::Path,
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
fn milliseconds(start: Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1000.0
}
fn digest(path: &Path) -> Result<ContentId> {
    let mut file = File::open(path)?;
    let mut hash = Sha256::new();
    let mut buffer = [0u8; 65536];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hash.update(&buffer[..count]);
    }
    Ok(ContentId::from_bytes(hash.finalize().into()))
}
#[derive(Default, Serialize)]
struct FileLengths {
    files: u64,
    total_file_length_bytes: u64,
    database_file_length_bytes: u64,
    redo_files: u64,
    redo_file_length_bytes: u64,
    floor_files: u64,
    floor_file_length_bytes: u64,
    witness_file_length_bytes: u64,
    recovery_report_file_length_bytes: u64,
}
fn file_lengths(path: &Path) -> Result<FileLengths> {
    fn visit(root: &Path, path: &Path, out: &mut FileLengths) -> Result<()> {
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            let metadata = entry.metadata()?;
            if metadata.is_dir() {
                visit(root, &entry.path(), out)?;
            } else if metadata.is_file() {
                let relative = entry.path().strip_prefix(root)?.to_path_buf();
                let bytes = metadata.len();
                out.files += 1;
                out.total_file_length_bytes += bytes;
                if relative == Path::new("repository.redb") {
                    out.database_file_length_bytes = bytes;
                } else if relative.starts_with(".gitb-storage/redo") {
                    out.redo_files += 1;
                    out.redo_file_length_bytes += bytes;
                } else if relative.starts_with(".gitb-storage/floors") {
                    out.floor_files += 1;
                    out.floor_file_length_bytes += bytes;
                } else if relative == Path::new(".gitb-storage/witness.json") {
                    out.witness_file_length_bytes = bytes;
                } else if relative == Path::new(".gitb-storage/prepared-recovery.json") {
                    out.recovery_report_file_length_bytes = bytes;
                }
            } else {
                return Err("unexpected synthetic fixture file type".into());
            }
        }
        Ok(())
    }
    let mut out = FileLengths::default();
    visit(path, path, &mut out)?;
    Ok(out)
}

/// Construct the canonical Prepared envelope from the exact immutable floor
/// files created by real native commits. No database bytes or redo are changed.
fn construct_prepared(path: &Path) -> Result<Value> {
    let guard = path.join(".gitb-storage");
    let completed: Value = serde_json::from_slice(&fs::read(guard.join("witness.json"))?)?;
    if completed["witness"]["state"] != "completed" {
        return Err("fixture requires a completed source".into());
    }
    let next_value = &completed["witness"]["floor"];
    let sequence = next_value["sequence"]
        .as_u64()
        .ok_or("missing floor sequence")?;
    let previous = next_value["previous"]
        .as_str()
        .ok_or("missing preceding floor")?;
    let prior = fs::read(guard.join("floors").join(format!("{previous}.json")))?;
    let mut next = None;
    for entry in fs::read_dir(guard.join("floors"))? {
        let bytes = fs::read(entry?.path())?;
        let value: Value = serde_json::from_slice(&bytes)?;
        if value["sequence"].as_u64() == Some(sequence)
            && value == *next_value
            && next.replace(bytes).is_some()
        {
            return Err("duplicate synthetic next floor".into());
        }
    }
    let next = next.ok_or("missing exact next floor bytes")?;
    let witness = format!(
        "{{\"state\":\"prepared\",\"prior\":{},\"next\":{}}}",
        std::str::from_utf8(&prior)?,
        std::str::from_utf8(&next)?
    );
    let body = format!("{{\"version\":1,\"witness\":{witness}}}");
    let mut hash = Sha256::new();
    hash.update(b"gitb/storage-witness/v1\0");
    hash.update(body.as_bytes());
    let checksum = ContentId::from_bytes(hash.finalize().into());
    let envelope = format!("{{\"version\":1,\"witness\":{witness},\"checksum\":\"{checksum}\"}}");
    fs::write(guard.join("witness.json"), envelope)?;
    File::options()
        .read(true)
        .write(true)
        .open(guard.join("witness.json"))?
        .sync_all()?;
    #[cfg(unix)]
    File::open(&guard)?.sync_all()?;
    Ok(
        json!({"profile":"constructed-prepared-floor-envelope-v1","prior_sequence":sequence-1,"proposed_sequence":sequence,"database_modified_by_fixture":false,"actual_process_crash":false}),
    )
}
fn check_samples(
    repository: &Repository,
    initial: ContentId,
    proposed: ContentId,
    edited: u128,
    count: usize,
) -> gitb_core::Result<usize> {
    assert_eq!(repository.head("main")?, Some(proposed));
    let mut indices: BTreeSet<u128> = (0..64u128)
        .map(|index| index * ((count - 1) as u128) / 63)
        .collect();
    indices.insert(edited);
    for index in &indices {
        let element = ElementId::from_bytes(index.to_be_bytes());
        assert_eq!(
            repository.value(initial, element)?,
            Some(index.to_be_bytes().to_vec())
        );
        let expected = if *index == edited {
            index ^ (1u128 << 127)
        } else {
            *index
        };
        assert_eq!(
            repository.value(proposed, element)?,
            Some(expected.to_be_bytes().to_vec())
        );
    }
    assert_eq!(repository.revision(initial)?.parent, None);
    assert_eq!(repository.revision(proposed)?.parent, Some(initial));
    Ok(indices.len())
}
fn main() -> Result<()> {
    let arguments: Vec<_> = std::env::args().skip(1).collect();
    if arguments.len() != 1 {
        return Err("expected one synthetic record count".into());
    }
    let count: usize = arguments[0].parse()?;
    if !matches!(count, 100_000 | 1_000_000 | 10_000_000) {
        return Err("record count must be 100000, 1000000, or 10000000".into());
    }
    let temporary_parent = std::env::var_os("TMPDIR").ok_or("explicit TMPDIR is required")?;
    let mut builder = tempfile::Builder::new();
    builder.prefix("prepared-recovery-scale-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    let directory = builder.tempdir_in(temporary_parent)?;
    let source = directory.path().join("source");
    let destination = directory.path().join("recovered");
    let started = Instant::now();
    let account = TrustStore::create_new(directory.path().join("independent-account"))?;
    let account_setup_ms = milliseconds(started);
    let mut repository = Repository::create(&source, ProjectId::from_bytes([1; 16]))?;
    let input_limits = Limits {
        max_changes: count,
        max_commit_bytes: count
            .checked_mul(16)
            .ok_or("record byte overflow")?
            .max(32 << 20)
            .next_power_of_two(),
        ..Limits::default()
    };
    repository.set_limits(input_limits)?;
    eprintln!("phase=initial_input records={count}");
    let started = Instant::now();
    let changes = (0..count)
        .map(|index| Change {
            element: ElementId::from_bytes((index as u128).to_be_bytes()),
            expected: None,
            value: Some((index as u128).to_be_bytes().to_vec()),
        })
        .collect();
    let request = CommitRequest {
        branch: "main".into(),
        transaction: TransactionId::from_bytes([0; 16]),
        expected_head: None,
        changes,
        message: "Synthetic prepared-recovery initial state".into(),
    };
    let initial_input_ms = milliseconds(started);
    eprintln!("phase=initial_commit records={count}");
    let started = Instant::now();
    let initial = repository.commit(&request)?;
    let initial_commit_ms = milliseconds(started);
    drop(request);
    let edited = (count / 2) as u128;
    let edit = CommitRequest {
        branch: "main".into(),
        transaction: TransactionId::from_bytes([1; 16]),
        expected_head: Some(initial.revision),
        changes: vec![Change {
            element: ElementId::from_bytes(edited.to_be_bytes()),
            expected: Some(Repository::blob_id(&edited.to_be_bytes())),
            value: Some((edited ^ (1u128 << 127)).to_be_bytes().to_vec()),
        }],
        message: "Synthetic prepared-recovery single-record edit".into(),
    };
    let started = Instant::now();
    let proposed = repository.commit(&edit)?;
    let one_edit_ms = milliseconds(started);
    drop(repository);
    let started = Instant::now();
    let source_database_before = digest(&source.join("repository.redb"))?;
    let fixture = construct_prepared(&source)?;
    assert_eq!(
        digest(&source.join("repository.redb"))?,
        source_database_before
    );
    let source_witness_before = digest(&source.join(".gitb-storage/witness.json"))?;
    let source_lengths_before = file_lengths(&source)?;
    let fixture_setup_ms = milliseconds(started);
    assert!(matches!(
        Repository::open(&source),
        Err(gitb_core::Error::StorageQuarantined(_))
    ));
    let maintenance = MaintenanceLimits {
        max_objects: 30_000_000,
        max_bytes: 16u64 << 30,
        max_duration: Duration::from_secs(3600),
        ..MaintenanceLimits::default()
    };
    let recovery_limits = PreparedRecoveryLimits {
        recovery: RecoveryLimits {
            max_floors: 50_000,
            max_redo_bytes: 8u64 << 30,
            maintenance,
        },
        max_database_bytes: 8u64 << 30,
    };
    eprintln!("phase=prepare_recovery records={count}");
    let started = Instant::now();
    let mut prepared = Repository::prepare_storage_recovery(&source, recovery_limits)?;
    let preparation_ms = milliseconds(started);
    assert_eq!(prepared.summary().actual, PreparedActualState::Proposed);
    assert_eq!(
        prepared.summary().source_database_digest,
        Some(source_database_before)
    );
    assert_eq!(
        prepared.summary().source_database_bytes,
        Some(source_lengths_before.database_file_length_bytes)
    );
    let summary = prepared.summary().clone();
    eprintln!("phase=private_publication_staging records={count}");
    let started = Instant::now();
    prepared.stage_publication_for(&destination)?;
    let private_staging_ms = milliseconds(started);
    assert!(!destination.exists());
    eprintln!("phase=policy_coordinated_publication records={count}");
    let started = Instant::now();
    let receipt = recover_prepared(&account, prepared, &destination, summary.confirmation)?;
    let coordinated_publication_ms = milliseconds(started);
    assert!(receipt.independent_policy_verified);
    assert!(!receipt.shared_admission);
    assert!(!receipt.recovery.authorization_verified);
    assert!(receipt.policy_operation.is_none());
    assert_eq!(receipt.recovery.snapshot, summary.proposed_snapshot);
    assert_ne!(receipt.recovery.destination_replica, summary.replica);
    eprintln!("phase=post_publication_checks records={count}");
    let started = Instant::now();
    let recovered = Repository::open(&destination)?;
    let sample_count = check_samples(
        &recovered,
        initial.revision,
        proposed.revision,
        edited,
        count,
    )?;
    let original_transaction = recovered
        .retained_draft_receipt(&edit)?
        .ok_or("missing exact retained transaction")?;
    assert!(original_transaction.replayed);
    assert_eq!(original_transaction.revision, proposed.revision);
    let retry = recovered.commit(&edit)?;
    assert!(retry.replayed);
    assert_eq!(retry.revision, proposed.revision);
    assert_eq!(recovered.head("main")?, Some(proposed.revision));
    drop(recovered);
    let source_database_after = digest(&source.join("repository.redb"))?;
    let source_witness_after = digest(&source.join(".gitb-storage/witness.json"))?;
    assert_eq!(source_database_after, source_database_before);
    assert_eq!(source_witness_after, source_witness_before);
    assert!(matches!(
        Repository::open(&source),
        Err(gitb_core::Error::StorageQuarantined(_))
    ));
    let source_lengths_after = file_lengths(&source)?;
    let destination_lengths = file_lengths(&destination)?;
    assert_eq!(
        serde_json::to_value(&source_lengths_before)?,
        serde_json::to_value(&source_lengths_after)?
    );
    let post_validation_ms = milliseconds(started);
    println!(
        "{}",
        json!({
            "workload":"constructed Prepared recovery over distinct synthetic 16-byte opaque records; one ordinary edit; no geometry, network, credentials or real crash",
            "records":count,"value_bytes":16,"initial_revision":initial.revision,"proposed_revision":proposed.revision,
            "initial_objects_inserted":initial.stats.objects_inserted,"initial_object_bytes":initial.stats.bytes_inserted,
            "edit_objects_inserted":proposed.stats.objects_inserted,"edit_object_bytes":proposed.stats.bytes_inserted,
            "fixture":fixture,"prepared_summary":summary,"recovery_receipt":receipt,
            "milliseconds":{"account_setup":account_setup_ms,"initial_input":initial_input_ms,"initial_commit":initial_commit_ms,"one_edit":one_edit_ms,"fixture_setup_with_source_hashes":fixture_setup_ms,"preparation":preparation_ms,"private_destination_staging":private_staging_ms,"policy_coordinated_publication_of_ready_candidate":coordinated_publication_ms,"post_validation_with_source_hashes":post_validation_ms},
            "phase_boundaries":{"preparation":"full retained redo reconstruction of prior/proposed plus copied native-state classification; isolated full verification","private_destination_staging":"full proposed canonical export, independent restore/verification and synced ready report before host guard","policy_coordinated_publication":"already-staged candidate; two fresh independent account-policy passes and bounded source fingerprint rechecks; container publication and reopen","post_validation":"historical/current point samples, exact small-edit transaction replay, source raw SHA256/length preservation and quarantine; no redundant full verify"},
            "source_file_lengths_before":source_lengths_before,"source_file_lengths_after":source_lengths_after,"destination_file_lengths":destination_lengths,
            "source_database_sha256_before":source_database_before,"source_database_sha256_after":source_database_after,"source_witness_sha256_before":source_witness_before,"source_witness_sha256_after":source_witness_after,
            "checks":{"historical_and_current_sample_records":sample_count,"parent_chain_preserved":true,"exact_transaction_retry":true,"source_database_unchanged":true,"source_witness_unchanged":true,"source_still_quarantined":true,"destination_matches_proposed_snapshot":true,"fresh_physical_replica":true,"full_graph_verification_inside_preparation_and_staging":true,"extra_full_verify_after_publication":false,"protected_key_provider_used":false},
            "limits":{"initial_changes":input_limits.max_changes,"initial_replacement_bytes":input_limits.max_commit_bytes,"maintenance_objects":maintenance.max_objects,"maintenance_authoritative_bytes":maintenance.max_bytes,"maintenance_scratch_bytes":maintenance.max_scratch_bytes,"maintenance_pending_work":maintenance.max_pending_work,"seconds_per_maintenance_operation":maintenance.max_duration.as_secs(),"recovery_floors":recovery_limits.recovery.max_floors,"recovery_redo_bytes":recovery_limits.recovery.max_redo_bytes,"source_database_bytes":recovery_limits.max_database_bytes},
            "measurement_notes":"One fresh process per selected size; OS caches are not flushed. File lengths are apparent lengths, not allocated blocks. External driver records whole-process RSS/elapsed and provenance. The unsigned LocalDraft case has no imported authority pins and does not qualify signed-policy recovery. Temporary files are removed on successful process exit."
        })
    );
    Ok(())
}
