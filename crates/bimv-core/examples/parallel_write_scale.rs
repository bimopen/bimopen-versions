// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Same-input protected writer A/B workload; opaque records, no geometry claim.
use bimv_core::{
    Change, CommitRequest, ContentId, CpuExecution, ElementId, Limits, ProjectId, RecordReadLimits,
    Repository, TransactionId,
};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{fs, path::Path, time::Instant};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
fn key(index: usize) -> ElementId {
    ElementId::from_bytes((index as u128).to_be_bytes())
}
fn witness(path: &Path) -> Result<ContentId> {
    Ok(ContentId::hash(&fs::read(
        path.join(".bimv-storage/witness.json"),
    )?))
}
fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.len() != 4 {
        return Err(
            "expected record count, value bytes, workers (auto or1..32), minimum parallel bytes"
                .into(),
        );
    }
    let count: usize = args[0].parse()?;
    let value_bytes: usize = args[1].parse()?;
    let min_parallel_bytes: usize = args[3].parse()?;
    if !(100..=10_000_000).contains(&count) || !(16..=1 << 20).contains(&value_bytes) {
        return Err("record count or value size outside benchmark bounds".into());
    }
    let total_bytes = count
        .checked_mul(value_bytes)
        .ok_or("payload size overflow")?;
    if total_bytes > 1 << 30 {
        return Err("payload exceeds1GiB benchmark ceiling".into());
    }
    let execution = if args[2] == "auto" {
        CpuExecution::automatic()
    } else {
        CpuExecution::bounded(args[2].parse()?)?
    }
    .with_min_parallel_bytes(min_parallel_bytes);
    let parent = std::env::var_os("TMPDIR").ok_or("explicit TMPDIR required")?;
    let mut builder = tempfile::Builder::new();
    builder.prefix("bimv-parallel-write-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    let directory = builder.tempdir_in(parent)?;
    let path = directory.path().join("repository");
    let mut repository = Repository::create(&path, ProjectId::from_bytes([97; 16]))?;
    let limits = Limits {
        max_changes: count,
        max_value_bytes: value_bytes,
        max_commit_bytes: total_bytes,
        ..Limits::default()
    };
    repository.set_limits(limits)?;
    repository.set_cpu_execution(execution);
    eprintln!(
        "phase=fixture records={count} value_bytes={value_bytes} workers={}",
        args[2]
    );
    let started = Instant::now();
    let request = CommitRequest {
        branch: "main".into(),
        transaction: TransactionId::from_bytes([98; 16]),
        expected_head: None,
        message: "Synthetic protected parallel value hashing".into(),
        changes: (0..count)
            .map(|index| {
                let mut value = vec![((index ^ 0x5a) & 255) as u8; value_bytes];
                value[..16].copy_from_slice(key(index).as_bytes());
                Change {
                    element: key(index),
                    expected: None,
                    value: Some(value),
                }
            })
            .collect(),
    };
    let fixture_ms = started.elapsed().as_secs_f64() * 1000.0;
    eprintln!(
        "phase=protected_commit records={count} value_bytes={value_bytes} workers={}",
        args[2]
    );
    let started = Instant::now();
    let receipt = repository.commit(&request)?;
    let protected_commit_ms = started.elapsed().as_secs_f64() * 1000.0;
    assert!(!receipt.replayed);
    assert_eq!(receipt.stats.objects_inserted, 2 * count as u64 + 1);
    let revision = repository.bounded_revision(receipt.revision)?;
    assert_eq!(revision.parent, None);
    assert_eq!(revision.transaction, request.transaction);
    assert_eq!(repository.head("main")?, Some(receipt.revision));
    let floor = witness(&path)?;
    eprintln!(
        "phase=exact_transition records={count} value_bytes={value_bytes} workers={}",
        args[2]
    );
    let started = Instant::now();
    repository.verify_draft_revision(receipt.revision, &request, limits)?;
    let exact_transition_ms = started.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(witness(&path)?, floor);
    eprintln!(
        "phase=retained_retry records={count} value_bytes={value_bytes} workers={}",
        args[2]
    );
    let started = Instant::now();
    let retry = repository.commit(&request)?;
    let retained_retry_ms = started.elapsed().as_secs_f64() * 1000.0;
    assert!(retry.replayed);
    assert_eq!(retry.revision, receipt.revision);
    assert_eq!(retry.stats.objects_inserted, 0);
    assert_eq!(retry.stats.bytes_inserted, 0);
    assert_eq!(retry.stats.cpu_hashing, Default::default());
    assert_eq!(witness(&path)?, floor);
    drop(request);
    eprintln!(
        "phase=full_payload_oracle records={count} value_bytes={value_bytes} workers={}",
        args[2]
    );
    let started = Instant::now();
    let mut rows = 0usize;
    let mut digest = Sha256::new();
    let report = repository.visit_records(
        receipt.revision,
        RecordReadLimits {
            max_records: count,
            max_value_bytes: value_bytes,
            max_total_bytes: total_bytes,
        },
        |id, value| {
            assert_eq!(id, key(rows));
            assert_eq!(value.len(), value_bytes);
            assert_eq!(&value[..16], key(rows).as_bytes());
            assert!(
                value[16..]
                    .iter()
                    .all(|&byte| byte == ((rows ^ 0x5a) & 255) as u8)
            );
            digest.update(id.as_bytes());
            digest.update((value.len() as u64).to_be_bytes());
            digest.update(value);
            rows += 1;
            Ok(())
        },
    )?;
    assert_eq!(rows, count);
    assert_eq!(report.records, count);
    assert_eq!(report.bytes, total_bytes);
    assert_eq!(repository.head("main")?, Some(receipt.revision));
    assert_eq!(witness(&path)?, floor);
    let full_payload_oracle_ms = started.elapsed().as_secs_f64() * 1000.0;
    println!(
        "{}",
        json!({"workload":"protected-independent-blob-hashing-v1","records":count,"value_bytes":value_bytes,"raw_value_bytes":total_bytes,"requested_workers":args[2],"minimum_parallel_bytes":min_parallel_bytes,"revision":receipt.revision,"root":revision.root,"request_commitment":revision.request,"write_stats":receipt.stats,"retry_stats":retry.stats,"oracle":{"records":rows,"raw_value_bytes":report.bytes,"ordered_key_value_sha256":hex::encode(digest.finalize())},"stages":{"fixture_ms":fixture_ms,"protected_commit_ms":protected_commit_ms,"exact_transition_ms":exact_transition_ms,"retained_retry_ms":retained_retry_ms,"full_payload_oracle_ms":full_payload_oracle_ms},"checks":{"exact_transition":true,"complete_payload_oracle":true,"retained_retry":true,"read_only_and_retry_floor_unchanged":true},"timing_scope":"protected commit includes canonical request hashing, tree/native writes and durable storage floors; whole-process RSS includes fixture, commit, proof and oracle"})
    );
    Ok(())
}
