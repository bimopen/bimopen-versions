// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Synthetic full-history exchange, with explicit whole-operation timing.
use gitb_core::{
    Change, CommitRequest, ContentId, ElementId, Limits, NodeId, ProjectId, Repository,
    TransactionId,
};
use gitb_exchange::{ExchangeLimits, ImportRequest, PublishRequest};
use serde_json::json;
use std::{path::PathBuf, time::Instant};
fn tx(n: u8) -> TransactionId {
    TransactionId::from_bytes([n; 16])
}
fn element(n: u64) -> ElementId {
    ElementId::from_bytes(u128::from(n).to_be_bytes())
}
fn edit(
    repo: &Repository,
    head: ContentId,
    key: u64,
    n: u8,
) -> Result<ContentId, Box<dyn std::error::Error>> {
    Ok(repo
        .commit(&CommitRequest {
            branch: "main".into(),
            transaction: tx(n),
            expected_head: Some(head),
            changes: vec![Change {
                element: element(key),
                expected: Some(Repository::blob_id(&key.to_be_bytes())),
                value: Some((u64::MAX - u64::from(n)).to_be_bytes().to_vec()),
            }],
            message: "Synthetic independent model edit".into(),
        })?
        .revision)
}
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let root = PathBuf::from(args.next().ok_or("expected new output directory")?);
    let count: u64 = args
        .next()
        .ok_or("expected logical record count")?
        .parse()?;
    if !(2..=1_000_000).contains(&count) || args.next().is_some() {
        return Err("supports 2..=1000000 opaque records".into());
    }
    std::fs::create_dir(&root)?;
    let limits = ExchangeLimits::default();
    let prepare = Instant::now();
    let mut a = Repository::create(root.join("a"), ProjectId::from_bytes([61; 16]))?;
    a.set_limits(Limits {
        max_changes: count as usize,
        ..Limits::default()
    })?;
    let base = a
        .commit(&CommitRequest {
            branch: "main".into(),
            transaction: tx(1),
            expected_head: None,
            changes: (1..=count)
                .map(|n| Change {
                    element: element(n),
                    expected: None,
                    value: Some(n.to_be_bytes().to_vec()),
                })
                .collect(),
            message: "Synthetic opaque baseline".into(),
        })?
        .revision;
    let baseline = root.join("baseline.backup");
    let backup = a.export_backup(&baseline, limits.maintenance)?;
    let (mut b, _) = Repository::restore_backup(
        &baseline,
        root.join("b"),
        Some(backup.snapshot),
        limits.maintenance,
    )?;
    let ours = edit(&a, base, 1, 2)?;
    let theirs = edit(&b, base, 2, 3)?;
    let ca = gitb_exchange::initialize(&mut a, tx(4), limits)?;
    let cb = gitb_exchange::initialize(&mut b, tx(5), limits)?;
    let ca = gitb_exchange::publish(
        &mut a,
        &PublishRequest {
            branch: "main".into(),
            origin: NodeId::from_bytes([1; 16]),
            expected_head: Some(ours),
            expected_catalog_head: ca.head,
            transaction: tx(6),
        },
        limits,
    )?
    .catalog;
    let cb = gitb_exchange::publish(
        &mut b,
        &PublishRequest {
            branch: "main".into(),
            origin: NodeId::from_bytes([2; 16]),
            expected_head: Some(theirs),
            expected_catalog_head: cb.head,
            transaction: tx(7),
        },
        limits,
    )?
    .catalog;
    let preparation_seconds = prepare.elapsed().as_secs_f64();
    let mut phases = Vec::new();
    let mut ca = ca;
    let mut cb = cb;
    for round in 0..2 {
        let path = root.join(format!("a-{round}.bundle"));
        let start = Instant::now();
        let report = gitb_exchange::export(&mut a, &path, &root, limits)?;
        phases.push(json!({"phase":"export_a","round":round,"seconds":start.elapsed().as_secs_f64(),"report":report}));
        let start = Instant::now();
        let report = gitb_exchange::import(
            &mut b,
            &path,
            &root,
            &ImportRequest {
                transaction: tx(8 + round * 2),
                expected_catalog_head: cb.head,
                expected_bundle: Some(report.checksum),
            },
            limits,
        )?;
        if round == 1 {
            assert!(report.intake.catalog.is_none());
        }
        cb = report.catalog.clone();
        phases.push(json!({"phase":"import_b","round":round,"seconds":start.elapsed().as_secs_f64(),"report":report}));
        let path = root.join(format!("b-{round}.bundle"));
        let start = Instant::now();
        let report = gitb_exchange::export(&mut b, &path, &root, limits)?;
        phases.push(json!({"phase":"export_b","round":round,"seconds":start.elapsed().as_secs_f64(),"report":report}));
        let start = Instant::now();
        let report = gitb_exchange::import(
            &mut a,
            &path,
            &root,
            &ImportRequest {
                transaction: tx(9 + round * 2),
                expected_catalog_head: ca.head,
                expected_bundle: Some(report.checksum),
            },
            limits,
        )?;
        if round == 1 {
            assert!(report.intake.catalog.is_none());
            assert_eq!(report.intake.objects_inserted, 0);
            assert_eq!(report.intake.transactions_inserted, 0);
            assert_eq!(report.intake.refs_inserted, 0);
        }
        ca = report.catalog.clone();
        phases.push(json!({"phase":"import_a","round":round,"seconds":start.elapsed().as_secs_f64(),"report":report}));
    }
    assert_eq!(a.head("main")?, Some(ours));
    assert_eq!(b.head("main")?, Some(theirs));
    for repo in [&a, &b] {
        assert_eq!(
            repo.value(base, element(1))?,
            Some(1u64.to_be_bytes().to_vec())
        );
        assert_eq!(
            repo.value(ours, element(1))?,
            Some((u64::MAX - 2).to_be_bytes().to_vec())
        );
        assert_eq!(
            repo.value(theirs, element(2))?,
            Some((u64::MAX - 3).to_be_bytes().to_vec())
        );
    }
    let av = a.verify(limits.maintenance)?;
    let bv = b.verify(limits.maintenance)?;
    assert_eq!(av.objects, bv.objects);
    assert_eq!(av.transactions, bv.transactions);
    assert_eq!(av.branches, bv.branches);
    println!(
        "{}",
        serde_json::to_string_pretty(
            &json!({"workload":"full-history-offline-exchange-v1","logical_model_records":count,"value_bytes":8,"distinct_baseline_values":count,"preparation_seconds":preparation_seconds,"phases":phases,"replica_a_verification":av,"replica_b_verification":bv,"replica_a_database_bytes":std::fs::metadata(root.join("a/repository.redb"))?.len(),"replica_b_database_bytes":std::fs::metadata(root.join("b/repository.redb"))?.len(),"checks":{"owned_model_heads_unchanged":true,"both_independent_histories_retained":true,"logical_advertisements":2,"final_import_inserts_no_objects_transactions_refs_or_catalog_revisions":true,"semantic_or_native_format_qualification":false}})
        )?
    );
    Ok(())
}
