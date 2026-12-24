// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! End-to-end maintenance measurement over synthetic opaque local drafts.
use bimv_core::{
    Change, CommitRequest, ElementId, Limits, MaintenanceLimits, ProjectId, Repository,
    TransactionId,
};
use serde_json::json;
use std::time::Instant;
fn millis(start: Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1000.0
}
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let count: usize = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "10000".into())
        .parse()?;
    if !(100..=1_000_000).contains(&count) {
        return Err("record count must be between 100 and 1000000".into());
    }
    let dir = tempfile::TempDir::new()?;
    let mut repo = Repository::create(dir.path().join("source"), ProjectId::from_bytes([1; 16]))?;
    repo.set_limits(Limits {
        max_changes: count,
        max_commit_bytes: 32 << 20,
        ..Default::default()
    })?;
    let changes = (0..count)
        .map(|n| Change {
            element: ElementId::from_bytes((n as u128).to_be_bytes()),
            expected: None,
            value: Some((n as u128).to_be_bytes().to_vec()),
        })
        .collect();
    let initial = repo
        .commit(&CommitRequest {
            branch: "main".into(),
            transaction: TransactionId::from_bytes([0; 16]),
            expected_head: None,
            changes,
            message: "Synthetic initial state".into(),
        })?
        .revision;
    let mut head = initial;
    for n in 0..10u128 {
        head = repo
            .commit(&CommitRequest {
                branch: "main".into(),
                transaction: TransactionId::from_bytes((n + 1).to_be_bytes()),
                expected_head: Some(head),
                changes: vec![Change {
                    element: ElementId::from_bytes(n.to_be_bytes()),
                    expected: Some(Repository::blob_id(&n.to_be_bytes())),
                    value: Some((n ^ (1 << 127)).to_be_bytes().to_vec()),
                }],
                message: "Synthetic retained change".into(),
            })?
            .revision;
    }
    let limits = MaintenanceLimits::default();
    let start = Instant::now();
    let inspection = repo.verify(limits)?;
    let verify_ms = millis(start);
    let file = dir.path().join("snapshot.backup");
    let start = Instant::now();
    let backup = repo.export_backup(&file, limits)?;
    let backup_ms = millis(start);
    let start = Instant::now();
    let (restored, report) = Repository::restore_backup(
        &file,
        dir.path().join("restored"),
        Some(backup.snapshot),
        limits,
    )?;
    let restore_ms = millis(start);
    assert_eq!(restored.head("main")?, Some(head));
    assert_eq!(inspection.revisions, 11);
    assert_eq!(report.verification.objects, inspection.objects);
    assert_eq!(
        restored.value(initial, ElementId::from_bytes([0; 16]))?,
        Some(vec![0; 16])
    );
    assert_eq!(
        restored.value(head, ElementId::from_bytes([0; 16]))?,
        Some((1u128 << 127).to_be_bytes().to_vec())
    );
    let start = Instant::now();
    let rewrite = restored.write_backup(&mut std::io::sink(), limits)?;
    let reexport_ms = millis(start);
    assert_eq!(rewrite.snapshot, backup.snapshot);
    println!(
        "{}",
        json!({"workload":"synthetic opaque 16-byte records, eleven retained revisions; not full BIM or authenticated collaboration qualification","records":count,"verification_objects":inspection.objects,"retained_revisions":inspection.revisions,"verify_ms":verify_ms,"backup_including_verification_ms":backup_ms,"restore_including_verification_ms":restore_ms,"reexport_including_verification_ms":reexport_ms,"backup_bytes":backup.bytes,"restored_snapshot_matches":true})
    );
    Ok(())
}
