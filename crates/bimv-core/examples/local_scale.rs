// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Synthetic storage benchmark. This is not BIM geometry qualification.
use bimv_core::{
    Change, CommitRequest, ElementId, Limits, MaintenanceLimits, ProjectId, Repository,
    TransactionId,
};
use serde_json::json;
use std::time::{Duration, Instant};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let count: usize = args.next().unwrap_or_else(|| "10000".into()).parse()?;
    if !(100..=10_000_000).contains(&count) {
        return Err("record count must be between 100 and 10000000".into());
    }
    let verify = match args.next().as_deref() {
        None => false,
        Some("--verify") if args.next().is_none() => true,
        Some(_) => return Err("usage: local_scale [record-count] [--verify]".into()),
    };
    let dir = tempfile::TempDir::new()?;
    let mut repo = Repository::create(dir.path().join("repo"), ProjectId::from_bytes([1; 16]))?;
    repo.set_limits(Limits {
        max_changes: count,
        max_commit_bytes: count
            .checked_mul(16)
            .ok_or("record bytes overflow")?
            .max(32 << 20),
        ..Default::default()
    })?;
    let changes = (0..count)
        .map(|n| Change {
            element: ElementId::from_bytes((n as u128).to_be_bytes()),
            expected: None,
            value: Some((n as u128).to_be_bytes().to_vec()),
        })
        .collect();
    let start = Instant::now();
    let initial = repo.commit(&CommitRequest {
        branch: "main".into(),
        transaction: TransactionId::from_bytes([0; 16]),
        expected_head: None,
        changes,
        message: "Synthetic initial state".into(),
    })?;
    let initial_ms = start.elapsed().as_secs_f64() * 1000.0;
    let mut head = initial.revision;
    let mut samples = vec![];
    let mut reads = 0;
    let mut bytes = 0;
    for i in 0..20u128 {
        let n = (i * 104729) % (count as u128);
        let previous = n.to_be_bytes();
        let next = (n ^ (1 << 127)).to_be_bytes();
        let start = Instant::now();
        let receipt = repo.commit(&CommitRequest {
            branch: "main".into(),
            transaction: TransactionId::from_bytes((i + 1).to_be_bytes()),
            expected_head: Some(head),
            changes: vec![Change {
                element: ElementId::from_bytes(n.to_be_bytes()),
                expected: Some(Repository::blob_id(&previous)),
                value: Some(next.to_vec()),
            }],
            message: "Synthetic single-record change".into(),
        })?;
        samples.push(start.elapsed().as_secs_f64() * 1000.0);
        reads = reads.max(receipt.stats.objects_read);
        bytes = bytes.max(receipt.stats.bytes_inserted);
        head = receipt.revision;
        assert_eq!(
            repo.value(initial.revision, ElementId::from_bytes(n.to_be_bytes()))?,
            Some(previous.to_vec())
        );
        assert_eq!(
            repo.value(head, ElementId::from_bytes(n.to_be_bytes()))?,
            Some(next.to_vec())
        );
    }
    samples.sort_by(f64::total_cmp);
    let database_bytes = std::fs::metadata(dir.path().join("repo/repository.redb"))?.len();
    let guard = dir.path().join("repo/.bimv-storage");
    let redo_bytes = std::fs::read_dir(guard.join("redo"))?.try_fold(
        0u64,
        |total, entry| -> std::io::Result<u64> {
            total
                .checked_add(entry?.metadata()?.len())
                .ok_or_else(|| std::io::Error::other("redo bytes overflow"))
        },
    )?;
    let floor_bytes = std::fs::read_dir(guard.join("floors"))?.try_fold(
        0u64,
        |total, entry| -> std::io::Result<u64> {
            total
                .checked_add(entry?.metadata()?.len())
                .ok_or_else(|| std::io::Error::other("floor bytes overflow"))
        },
    )?;
    let witness_bytes = std::fs::metadata(guard.join("witness.json"))?.len();
    let full_verification = if verify {
        let start = Instant::now();
        let report = repo.verify(MaintenanceLimits {
            max_objects: 25_000_000,
            max_bytes: 16 << 30,
            max_duration: Duration::from_secs(3_600),
            ..MaintenanceLimits::default()
        })?;
        let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(report.branches, 1);
        assert_eq!(report.transactions, 21);
        assert_eq!(report.revisions, 21);
        assert_eq!(report.revision_parent_edges, 20);
        assert_eq!(report.blobs, count as u64 + 20);
        Some(json!({
            "elapsed_ms": elapsed_ms,
            "objects": report.objects,
            "object_bytes": report.object_bytes,
            "branches": report.branches,
            "transactions": report.transactions,
            "revisions": report.revisions,
            "revision_parent_edges": report.revision_parent_edges,
            "blobs": report.blobs,
            "nodes": report.nodes,
        }))
    } else {
        None
    };
    println!(
        "{}",
        json!({"full_verification":full_verification,"workload":"synthetic 16-byte opaque records; no geometry, network, or signature qualification","records":count,"initial_commit_ms":initial_ms,"single_edit_samples":samples.len(),"single_edit_sorted_ms":samples,"single_edit_median_ms":(samples[9]+samples[10])/2.0,"single_edit_p95_ms":samples[18],"single_edit_max_objects_read":reads,"single_edit_max_bytes_inserted":bytes,"initial_objects_inserted":initial.stats.objects_inserted,"initial_object_bytes":initial.stats.bytes_inserted,"database_bytes":database_bytes,"storage_profile":"independent-floor-v1","retained_redo_bytes":redo_bytes,"retained_floor_bytes":floor_bytes,"witness_bytes":witness_bytes})
    );
    Ok(())
}
