// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Bounded synthetic local integration workload, without geometry/editor validation.
use gitb_bimopen::{
    AdapterLimits, NativeSnapshot, RecordKey,
    merge::ResolutionChoice,
    repository::{ImportRequest, import_snapshot, load_snapshot},
    workflow::{
        self, FinalizeIntegration, IntegrationLimits, ResolveIntegration, StartIntegration,
    },
};
use gitb_core::{ContentId, ProjectId, Repository, TransactionId};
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
fn tx(n: u8) -> TransactionId {
    TransactionId::from_bytes([n; 16])
}
fn import(
    repo: &mut Repository,
    snapshot: &NativeSnapshot,
    branch: &str,
    head: Option<ContentId>,
    n: u8,
) -> Result<ContentId, Box<dyn std::error::Error>> {
    Ok(import_snapshot(
        repo,
        snapshot,
        &ImportRequest {
            branch: branch.into(),
            expected_head: head,
            transaction: tx(n),
            message: format!("Synthetic integration source {n}"),
        },
        AdapterLimits::default(),
    )?
    .revision
    .ok_or("missing imported revision")?)
}
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let path = PathBuf::from(
        args.next()
            .ok_or("expected new repository destination and object count")?,
    );
    let count: u64 = args.next().ok_or("missing object count")?.parse()?;
    if !(2..=100_000).contains(&count) || args.next().is_some() {
        return Err("qualification supports 2..=100000 elements".into());
    }
    let mut base = NativeSnapshot {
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
        base.records.insert(RecordKey::Element(id), element(id, 1));
    }
    let mut repo = Repository::create(path, ProjectId::from_bytes([52; 16]))?;
    let preparation = Instant::now();
    let ancestor = import(&mut repo, &base, "main", None, 1)?;
    repo.create_branch("other", Some(ancestor))?;
    let mut ours = base.clone();
    ours.records.insert(RecordKey::Element(1), element(1, 2));
    let ours_id = import(&mut repo, &ours, "main", Some(ancestor), 2)?;
    let mut theirs = base.clone();
    theirs.records.insert(RecordKey::Element(1), element(1, 3));
    theirs.records.insert(RecordKey::Element(2), element(2, 4));
    let theirs_id = import(&mut repo, &theirs, "other", Some(ancestor), 3)?;
    let preparation_seconds = preparation.elapsed().as_secs_f64();
    let limits = IntegrationLimits::default();
    let start = Instant::now();
    let opened = workflow::start_integration(
        &mut repo,
        &StartIntegration {
            workspace: "review".into(),
            target: "main".into(),
            base: ancestor,
            ours: ours_id,
            theirs: theirs_id,
            expected_target_head: ours_id,
            transaction: tx(4),
        },
        limits,
    )?;
    let start_seconds = start.elapsed().as_secs_f64();
    let start = Instant::now();
    let view = workflow::inspect_integration(&repo, "review", limits)?;
    let inspect_seconds = start.elapsed().as_secs_f64();
    assert_eq!(view.unresolved, 1);
    assert_eq!(repo.head("main")?, Some(ours_id));
    let start = Instant::now();
    let resolved = workflow::resolve_integration(
        &mut repo,
        &ResolveIntegration {
            workspace: "review".into(),
            expected_head: opened.revision,
            conflict: view.plan.conflicts[0].id,
            choice: ResolutionChoice::Ours,
            transaction: tx(5),
        },
        limits,
    )?;
    let resolve_seconds = start.elapsed().as_secs_f64();
    assert_eq!(repo.head("main")?, Some(ours_id));
    let request = FinalizeIntegration {
        workspace: "review".into(),
        expected_head: resolved.revision,
        transaction: tx(6),
        allow_unvalidated: true,
        message: "Synthetic resolved integration".into(),
    };
    let start = Instant::now();
    let result = workflow::finalize_integration(&mut repo, &request, limits)?;
    let finalize_seconds = start.elapsed().as_secs_f64();
    let start = Instant::now();
    let final_view = workflow::inspect_integration(&repo, "review", limits)?;
    let finalized_inspect_seconds = start.elapsed().as_secs_f64();
    assert_eq!(final_view.unresolved, 0);
    let mut expected = ours.clone();
    expected
        .records
        .insert(RecordKey::Element(2), element(2, 4));
    assert_eq!(
        load_snapshot(&repo, result.target.revision, limits.adapter)?,
        expected
    );
    assert_eq!(load_snapshot(&repo, ancestor, limits.adapter)?, base);
    let start = Instant::now();
    let retry = workflow::finalize_integration(&mut repo, &request, limits)?;
    let exact_retry_seconds = start.elapsed().as_secs_f64();
    assert!(retry.target.replayed && retry.workspace.replayed);
    assert_eq!(retry.target.revision, result.target.revision);
    println!(
        "{}",
        serde_json::json!({"objects":count,"native_records":base.records.len(),"source_preparation_seconds":preparation_seconds,
        "start_seconds":start_seconds,"inspect_unresolved_seconds":inspect_seconds,"resolve_seconds":resolve_seconds,"finalize_seconds":finalize_seconds,
        "inspect_finalized_seconds":finalized_inspect_seconds,"exact_finalization_retry_seconds":exact_retry_seconds,
        "conflicts":1,"chosen":"ours","automatic_changes_from_theirs":1,"target_objects_inserted":result.target.stats.objects_inserted,
        "workspace_objects_inserted":result.workspace.stats.objects_inserted,"exact_candidate_and_history_verified":true,"semantically_validated":false})
    );
    Ok(())
}
