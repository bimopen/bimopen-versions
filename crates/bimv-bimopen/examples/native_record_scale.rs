// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Synthetic native-record adapter qualification; no geometry or editor workload.
use bimv_bimopen::{
    AdapterLimits, NativeSnapshot, NativeState, RecordKey, diff,
    repository::{ImportRequest, import_snapshot, load_snapshot},
};
use bimv_core::{ProjectId, Repository, TransactionId};
use std::{path::PathBuf, time::Instant};
fn element(id: u64, value: u8) -> Vec<u8> {
    let mut bytes = vec![1, 0x83, 0xa2, b'i', b'd', 0xcf];
    bytes.extend(id.to_be_bytes());
    bytes.extend([
        0xa7, b'e', b'l', b'e', b'm', b'e', b'n', b't', 0xa4, b'W', b'a', b'l', b'l', 0xa1, b'x',
        value,
    ]);
    bytes
}
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let path = PathBuf::from(
        args.next()
            .ok_or("expected new output directory and object count")?,
    );
    let count: u64 = args.next().ok_or("missing object count")?.parse()?;
    if count == 0 || count > 100_000 || args.next().is_some() {
        return Err("qualification supports 1..=100000 objects".into());
    }
    let limits = AdapterLimits::default();
    let mut before = NativeSnapshot {
        records: [
            (RecordKey::Meta("format".into()), b"bimopen".to_vec()),
            (
                RecordKey::Meta("version".into()),
                2u32.to_le_bytes().to_vec(),
            ),
            (RecordKey::Meta("header".into()), vec![0x80]),
        ]
        .into(),
    };
    for id in 1..=count {
        before
            .records
            .insert(RecordKey::Element(id), element(id, 1));
    }
    let mut repo = Repository::create(path, ProjectId::from_bytes([37; 16]))?;
    let request = |tx, head| ImportRequest {
        branch: "main".into(),
        transaction: TransactionId::from_bytes([tx; 16]),
        expected_head: head,
        message: format!("Synthetic adapter snapshot {tx}"),
    };
    let start = Instant::now();
    let first = import_snapshot(&mut repo, &before, &request(1, None), limits)?;
    let first_seconds = start.elapsed().as_secs_f64();
    let initial = first.revision.ok_or("missing first revision")?;
    let start = Instant::now();
    let same = import_snapshot(&mut repo, &before, &request(2, Some(initial)), limits)?;
    let unchanged_seconds = start.elapsed().as_secs_f64();
    assert!(same.unchanged);
    let mut after = before.clone();
    after
        .records
        .insert(RecordKey::Element(count), element(count, 2));
    let start = Instant::now();
    let edited = import_snapshot(&mut repo, &after, &request(3, Some(initial)), limits)?;
    let edit_import_seconds = start.elapsed().as_secs_f64();
    assert_eq!(edited.changed_records, 1);
    let start = Instant::now();
    let historical = load_snapshot(&repo, initial, limits)?;
    let current = load_snapshot(
        &repo,
        edited.revision.ok_or("missing edited revision")?,
        limits,
    )?;
    let report = diff(&historical, &current, NativeState::Saved, limits, 10)?;
    let load_and_diff_seconds = start.elapsed().as_secs_f64();
    assert_eq!(historical, before);
    assert_eq!(current, after);
    assert_eq!(report.changed_elements, 1);
    assert_eq!(report.changed_records, 1);
    println!(
        "{{\"objects\":{count},\"native_records\":{},\"initial_import_seconds\":{first_seconds},\"unchanged_import_seconds\":{unchanged_seconds},\"single_edit_import_seconds\":{edit_import_seconds},\"load_two_and_diff_seconds\":{load_and_diff_seconds},\"initial_objects_inserted\":{},\"edit_objects_inserted\":{},\"exact_history_verified\":true}}",
        before.records.len(),
        first
            .receipt
            .ok_or("missing initial receipt")?
            .stats
            .objects_inserted,
        edited
            .receipt
            .ok_or("missing edited receipt")?
            .stats
            .objects_inserted
    );
    Ok(())
}
