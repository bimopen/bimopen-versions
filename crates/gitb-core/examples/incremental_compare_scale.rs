// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Release benchmark for bounded incremental identity traversal.
//! Synthetic opaque records exercise local storage APIs, not BIM geometry or an editor.
#![recursion_limit = "256"]
use gitb_core::{
    Change, CommitRequest, ContentId, ElementId, Limits, ProjectId, RecordReadLimits, Repository,
    TransactionId,
    tree::{ChangeLimits, ChangeReport},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
    time::Instant,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
type Event = (ElementId, Option<ContentId>, Option<ContentId>);
const REPETITIONS: usize = 101;
fn milliseconds(start: Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1000.0
}
fn key(number: u128) -> ElementId {
    ElementId::from_bytes(number.to_be_bytes())
}
fn priority(element: ElementId) -> [u8; 32] {
    // Exact deterministic priority specified by the current immutable tree profile.
    let mut hash = Sha256::new();
    hash.update(b"gitb/treap-priority/v1\0");
    hash.update(element.as_bytes());
    hash.finalize().into()
}
fn statistics(samples: &[f64]) -> Value {
    let mut sorted = samples.to_vec();
    sorted.sort_by(f64::total_cmp);
    let n = sorted.len();
    json!({"samples":n,"minimum_ms":sorted[0],"p50_ms":sorted[n/2],
        "p95_ms":sorted[(n*95).div_ceil(100)-1],"p99_ms":sorted[(n*99).div_ceil(100)-1],
        "maximum_ms":sorted[n-1],"total_ms":samples.iter().sum::<f64>()})
}
fn collect(
    repository: &Repository,
    before: ContentId,
    after: ContentId,
    limits: ChangeLimits,
) -> Result<(Vec<Event>, ChangeReport)> {
    let mut events = Vec::new();
    let report = repository.visit_changes(before, after, limits, |element, old, new| {
        events.push((element, old, new));
        Ok(())
    })?;
    Ok((events, report))
}
fn measure(
    repository: &Repository,
    name: &str,
    before: ContentId,
    after: ContentId,
    expected: &[Event],
    limits: ChangeLimits,
) -> Result<Value> {
    eprintln!("phase=traversal case={name}");
    let started = Instant::now();
    let (events, report) = collect(repository, before, after, limits)?;
    let first_ms = milliseconds(started);
    assert_eq!(events, expected, "first comparison {name}");
    assert_eq!(report.changes, expected.len());
    let mut samples = Vec::with_capacity(REPETITIONS);
    for _ in 0..REPETITIONS {
        let started = Instant::now();
        let (events, repeated) = collect(repository, before, after, limits)?;
        samples.push(milliseconds(started));
        assert_eq!(events, expected, "repeated comparison {name}");
        assert_eq!(
            repeated, report,
            "work must not be replaced by an unreported result cache"
        );
    }
    let reverse: Vec<_> = expected
        .iter()
        .map(|(element, old, new)| (*element, *new, *old))
        .collect();
    assert_eq!(collect(repository, after, before, limits)?.0, reverse);
    if expected.is_empty() {
        assert_eq!(report.nodes_read, 0);
        assert_eq!(report.node_bytes, 0);
    }
    Ok(
        json!({"case":name,"before_revision":before,"after_revision":after,
        "first_call_ms":first_ms,"repeated_raw_ms":samples,"repeated_summary":statistics(&samples),
        "report":report,"expected_events":expected,"reverse_events_checked":true}),
    )
}
fn snapshot(
    repository: &Repository,
    revision: ContentId,
    count: usize,
) -> Result<Vec<(ElementId, ContentId)>> {
    let mut records = Vec::new();
    repository.visit_records(
        revision,
        RecordReadLimits {
            max_records: count + 1,
            max_total_bytes: (count + 1).checked_mul(16).ok_or("oracle byte overflow")?,
            max_value_bytes: 16,
        },
        |element, value| {
            records.push((element, Repository::blob_id(value)));
            Ok(())
        },
    )?;
    assert!(records.windows(2).all(|pair| pair[0].0 < pair[1].0));
    Ok(records)
}
/// Intentionally full sorted-sequence reference, independent of tree shape/CIDs.
fn reference(before: &[(ElementId, ContentId)], after: &[(ElementId, ContentId)]) -> Vec<Event> {
    let mut changes = Vec::new();
    let (mut a, mut b) = (0, 0);
    while a < before.len() || b < after.len() {
        match (before.get(a), after.get(b)) {
            (Some(&(old_key, old)), Some(&(new_key, new))) if old_key == new_key => {
                if old != new {
                    changes.push((old_key, Some(old), Some(new)));
                }
                a += 1;
                b += 1;
            }
            (Some(&(old_key, old)), Some(&(new_key, _))) if old_key < new_key => {
                changes.push((old_key, Some(old), None));
                a += 1;
            }
            (Some(_), Some(&(new_key, new))) => {
                changes.push((new_key, None, Some(new)));
                b += 1;
            }
            (Some(&(old_key, old)), None) => {
                changes.push((old_key, Some(old), None));
                a += 1;
            }
            (None, Some(&(new_key, new))) => {
                changes.push((new_key, None, Some(new)));
                b += 1;
            }
            (None, None) => break,
        }
    }
    changes
}
fn check_history(
    repository: &Repository,
    revisions: [ContentId; 4],
    winner: u128,
    changed: u128,
    count: usize,
) -> Result<usize> {
    let [initial, edited, noop, inserted] = revisions;
    assert_eq!(repository.head("main")?, Some(initial));
    assert_eq!(repository.head("value-edit")?, Some(noop));
    assert_eq!(repository.head("root-insert")?, Some(inserted));
    assert_eq!(repository.revision(initial)?.parent, None);
    assert_eq!(repository.revision(edited)?.parent, Some(initial));
    assert_eq!(repository.revision(noop)?.parent, Some(edited));
    assert_eq!(repository.revision(inserted)?.parent, Some(initial));
    assert_ne!(edited, noop);
    assert_eq!(
        repository.revision(edited)?.root,
        repository.revision(noop)?.root
    );
    let mut indices: BTreeSet<_> = (0..129u128).map(|n| n * (count as u128) / 128).collect();
    indices.insert(changed);
    indices.insert(winner);
    for index in &indices {
        let baseline = (*index != winner).then(|| index.to_be_bytes().to_vec());
        assert_eq!(repository.value(initial, key(*index))?, baseline);
        assert_eq!(
            repository.value(inserted, key(*index))?,
            Some(index.to_be_bytes().to_vec())
        );
        let modified = if *index == changed {
            Some((index ^ (1u128 << 127)).to_be_bytes().to_vec())
        } else {
            baseline
        };
        assert_eq!(repository.value(edited, key(*index))?, modified);
        assert_eq!(repository.value(noop, key(*index))?, modified);
    }
    Ok(indices.len())
}
fn witness_hash(repository: &Path) -> Result<ContentId> {
    Ok(ContentId::hash(&fs::read(
        repository.join(".gitb-storage/witness.json"),
    )?))
}
fn main() -> Result<()> {
    let arguments: Vec<_> = std::env::args().skip(1).collect();
    if arguments.len() != 1 {
        return Err("expected one synthetic record count".into());
    }
    let count: usize = arguments[0].parse()?;
    if !matches!(count, 100_000 | 500_000 | 1_000_000 | 10_000_000) {
        return Err("record count must be 100000,500000,1000000,or10000000".into());
    }
    let temporary_parent = std::env::var_os("TMPDIR").ok_or("explicit TMPDIR is required")?;
    let mut builder = tempfile::Builder::new();
    builder.prefix("incremental-compare-scale-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    let directory = builder.tempdir_in(temporary_parent)?;
    let repository_path = directory.path().join("source");
    let mut repository = Repository::create(&repository_path, ProjectId::from_bytes([1; 16]))?;
    let input_limits = Limits {
        max_changes: count,
        max_commit_bytes: count
            .checked_mul(16)
            .ok_or("input byte overflow")?
            .max(32 << 20)
            .next_power_of_two(),
        ..Limits::default()
    };
    repository.set_limits(input_limits)?;
    eprintln!("phase=priority_selection records={count}");
    let started = Instant::now();
    let (winner_priority, winner_element) = (0..=count as u128)
        .map(|n| {
            let element = key(n);
            (priority(element), element)
        })
        .min()
        .ok_or("empty priority universe")?;
    let winner = u128::from_be_bytes(*winner_element.as_bytes());
    let priority_selection_ms = milliseconds(started);
    eprintln!("phase=initial_input records={count}");
    let started = Instant::now();
    let changes = (0..=count as u128)
        .filter(|n| *n != winner)
        .map(|n| Change {
            element: key(n),
            expected: None,
            value: Some(n.to_be_bytes().to_vec()),
        })
        .collect();
    let initial_request = CommitRequest {
        branch: "main".into(),
        transaction: TransactionId::from_bytes([0; 16]),
        expected_head: None,
        changes,
        message: "Synthetic incremental-comparison baseline".into(),
    };
    let initial_input_ms = milliseconds(started);
    eprintln!("phase=initial_commit records={count}");
    let started = Instant::now();
    let initial = repository.commit(&initial_request)?;
    let initial_commit_ms = milliseconds(started);
    assert_eq!(initial.stats.objects_inserted, 2 * count as u64 + 1);
    drop(initial_request);
    let changed = if (count / 2) as u128 == winner {
        (count / 2 + 1) as u128
    } else {
        (count / 2) as u128
    };
    let old = changed.to_be_bytes();
    let replacement = (changed ^ (1u128 << 127)).to_be_bytes();
    let started = Instant::now();
    repository.create_branch("value-edit", Some(initial.revision))?;
    let value_branch_ms = milliseconds(started);
    let edit_request = CommitRequest {
        branch: "value-edit".into(),
        transaction: TransactionId::from_bytes([1; 16]),
        expected_head: Some(initial.revision),
        changes: vec![Change {
            element: key(changed),
            expected: Some(Repository::blob_id(&old)),
            value: Some(replacement.to_vec()),
        }],
        message: "Synthetic one-value edit".into(),
    };
    let started = Instant::now();
    let edited = repository.commit(&edit_request)?;
    let value_commit_ms = milliseconds(started);
    // A real nonempty request creates a distinct immutable revision with the
    // same model root. Empty requests are rejected by the draft profile.
    let noop_request = CommitRequest {
        branch: "value-edit".into(),
        transaction: TransactionId::from_bytes([2; 16]),
        expected_head: Some(edited.revision),
        changes: vec![Change {
            element: key(changed),
            expected: Some(Repository::blob_id(&replacement)),
            value: Some(replacement.to_vec()),
        }],
        message: "Synthetic explicit equal-value replacement".into(),
    };
    let started = Instant::now();
    let noop = repository.commit(&noop_request)?;
    let noop_commit_ms = milliseconds(started);
    let started = Instant::now();
    repository.create_branch("root-insert", Some(initial.revision))?;
    let insertion_branch_ms = milliseconds(started);
    let insertion_request = CommitRequest {
        branch: "root-insert".into(),
        transaction: TransactionId::from_bytes([3; 16]),
        expected_head: Some(initial.revision),
        changes: vec![Change {
            element: winner_element,
            expected: None,
            value: Some(winner.to_be_bytes().to_vec()),
        }],
        message: "Synthetic insertion of omitted global-priority winner".into(),
    };
    let started = Instant::now();
    let inserted = repository.commit(&insertion_request)?;
    let insertion_commit_ms = milliseconds(started);
    assert_ne!(
        repository.revision(initial.revision)?.root,
        repository.revision(inserted.revision)?.root
    );
    let limits = ChangeLimits {
        max_node_reads: 100_000,
        max_read_bytes: 16 << 20,
        max_changes: 1,
        max_pending_work: 2048,
        max_work: 1_000_000,
    };
    let expected_value = vec![(
        key(changed),
        Some(Repository::blob_id(&old)),
        Some(Repository::blob_id(&replacement)),
    )];
    let expected_insert = vec![(
        winner_element,
        None,
        Some(Repository::blob_id(&winner.to_be_bytes())),
    )];
    let expected_remove = vec![(
        winner_element,
        Some(Repository::blob_id(&winner.to_be_bytes())),
        None,
    )];
    let cases = [
        (
            "nochange_same_revision",
            initial.revision,
            initial.revision,
            vec![],
        ),
        (
            "nochange_distinct_revisions",
            edited.revision,
            noop.revision,
            vec![],
        ),
        (
            "one_value_edit",
            initial.revision,
            edited.revision,
            expected_value,
        ),
        (
            "highest_priority_root_insert",
            initial.revision,
            inserted.revision,
            expected_insert,
        ),
        (
            "root_delete_reverse_comparison",
            inserted.revision,
            initial.revision,
            expected_remove,
        ),
    ];
    let witness_before = witness_hash(&repository_path)?;
    let database_bytes_before = fs::metadata(repository_path.join("repository.redb"))?.len();
    let started = Instant::now();
    let mut measured = Vec::new();
    for (name, before, after, expected) in &cases {
        measured.push(measure(
            &repository,
            name,
            *before,
            *after,
            expected,
            limits,
        )?);
    }
    let all_queries_ms = milliseconds(started);
    eprintln!("phase=reference_oracle records={count}");
    let started = Instant::now();
    let (oracle_mode, oracle_rows) = if count <= 1_000_000 {
        let mut snapshots = BTreeMap::new();
        for revision in [
            initial.revision,
            edited.revision,
            noop.revision,
            inserted.revision,
        ] {
            let records = snapshot(&repository, revision, count)?;
            let expected_rows = count + usize::from(revision == inserted.revision);
            assert_eq!(records.len(), expected_rows);
            snapshots.insert(revision, records);
        }
        for (_, before, after, expected) in &cases {
            assert_eq!(reference(&snapshots[before], &snapshots[after]), *expected);
            let reverse: Vec<_> = expected
                .iter()
                .map(|(element, old, new)| (*element, *new, *old))
                .collect();
            assert_eq!(reference(&snapshots[after], &snapshots[before]), reverse);
        }
        let rows: usize = snapshots.values().map(Vec::len).sum();
        assert_eq!(rows, 4 * count + 1);
        ("full_sorted_snapshot_reference", Some(rows))
    } else {
        ("deterministic_expected_edits_and_points_only", None)
    };
    let oracle_ms = milliseconds(started);
    eprintln!("phase=history_and_retry_checks records={count}");
    let started = Instant::now();
    let points = check_history(
        &repository,
        [
            initial.revision,
            edited.revision,
            noop.revision,
            inserted.revision,
        ],
        winner,
        changed,
        count,
    )?;
    for (request, revision) in [
        (&edit_request, edited.revision),
        (&noop_request, noop.revision),
        (&insertion_request, inserted.revision),
    ] {
        let retained = repository
            .retained_draft_receipt(request)?
            .ok_or("missing historical transaction")?;
        assert!(retained.replayed);
        assert_eq!(retained.revision, revision);
        let replay = repository.commit(request)?;
        assert!(replay.replayed);
        assert_eq!(replay.revision, revision);
    }
    assert_eq!(repository.head("main")?, Some(initial.revision));
    assert_eq!(repository.head("value-edit")?, Some(noop.revision));
    assert_eq!(repository.head("root-insert")?, Some(inserted.revision));
    let witness_after = witness_hash(&repository_path)?;
    let database_bytes_after = fs::metadata(repository_path.join("repository.redb"))?.len();
    assert_eq!(witness_before, witness_after);
    assert_eq!(database_bytes_before, database_bytes_after);
    let history_checks_ms = milliseconds(started);
    println!(
        "{}",
        json!({
            "workload":"bounded native ID-only comparisons over distinct synthetic16-byte opaque records; no geometry/editor/network/shared-admission qualification",
            "records":count,"initial_objects_inserted":initial.stats.objects_inserted,"initial_object_bytes":initial.stats.bytes_inserted,"repetitions_per_case":REPETITIONS,"cases":measured,
            "priority_fixture":{"profile":"gitb/treap-priority/v1","universe_keys":count+1,"omitted_then_inserted_key":winner_element,"winning_priority_sha256":ContentId::from_bytes(winner_priority),"selection_rule":"minimum(priority,key) across N+1; omit winner for N-record baseline; no random/unbounded candidate search","reverse_delete_is_comparison_only":true},
            "revisions":{"baseline":initial.revision,"value_edit":edited.revision,"equal_value_noop":noop.revision,"root_insertion":inserted.revision},
            "milliseconds":{"priority_selection":priority_selection_ms,"initial_input":initial_input_ms,"initial_commit":initial_commit_ms,"value_branch":value_branch_ms,"value_edit_commit":value_commit_ms,"equal_value_noop_commit":noop_commit_ms,"insertion_branch":insertion_branch_ms,"root_insertion_commit":insertion_commit_ms,"all_queries_with_assertions":all_queries_ms,"reference_oracle":oracle_ms,"history_and_retry_checks":history_checks_ms},
            "oracle":{"mode":oracle_mode,"full_enumerated_revision_count":if oracle_rows.is_some(){Some(4usize)}else{None},"full_enumerated_records":oracle_rows,"historical_current_point_keys":points,"reverse_cases_checked":true,"full_reference_skipped_at10m":count==10_000_000,"full_graph_verify_per_query":false},
            "source":{"storage_witness_sha256_before":witness_before,"storage_witness_sha256_after":witness_after,"apparent_database_bytes_before":database_bytes_before,"apparent_database_bytes_after":database_bytes_after,"heads_history_transactions_preserved":true,"witness_unchanged":true},
            "limits":{"initial_changes":input_limits.max_changes,"initial_replacement_bytes":input_limits.max_commit_bytes,"node_reads":limits.max_node_reads,"accepted_encoded_node_bytes":limits.max_read_bytes,"changes":limits.max_changes,"pending_work":limits.max_pending_work,"work":limits.max_work},
            "counter_scope":"Tree nodes only; repeated fetches charged repeatedly. Excludes two bounded revision reads, native caches/pages, witness health checks and callbacks. Equal-root objects and descendants can be skipped, so this is not complete closure/integrity verification.",
            "measurement_notes":"First call plus101 repetitions on one fresh process per size; no OS/native cache flush or cold-storage claim. Query timers include native read/profile/revision validation and event collection, exclude result assertions and full reference enumeration. External driver records binary/source hashes and whole-process elapsed/peak RSS including bulk construction/oracles/cleanup; not steady-state traversal memory. Apparent file lengths are not allocated disk usage. No snapshots are materialized inside timed queries;10M full reference oracle is explicitly skipped. No protected-key provider used."
        })
    );
    Ok(())
}
