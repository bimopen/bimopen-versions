// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Synthetic protected native root reshaping with a private handle-local height cache.
#![recursion_limit = "256"]
use gitb_core::{
    Change, CommitRequest, ContentId, ElementId, Limits, ProjectId, RecordReadLimits, Repository,
    TransactionId, tree,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{fs, path::Path, time::Instant};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const CYCLES: usize = 3;
fn ms(start: Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1000.0
}
fn key(index: usize) -> ElementId {
    ElementId::from_bytes((index as u128).to_be_bytes())
}
fn transaction(number: u128) -> TransactionId {
    TransactionId::from_bytes(number.to_be_bytes())
}
fn priority(index: usize) -> ([u8; 32], ElementId) {
    let identifier = key(index);
    let mut hash = Sha256::new();
    hash.update(b"gitb/treap-priority/v1\0");
    hash.update(identifier.as_bytes());
    (hash.finalize().into(), identifier)
}
fn witness(path: &Path) -> Result<ContentId> {
    Ok(ContentId::hash(&fs::read(
        path.join(".gitb-storage/witness.json"),
    )?))
}
// Full ordered key/value oracle without retaining a second model map. Exact
// index values make an omitted, substituted or reordered row fail immediately.
fn full_oracle(
    repository: &Repository,
    revision: ContentId,
    count: usize,
    omitted: usize,
) -> Result<Value> {
    let mut expected = 0usize;
    let mut digest = Sha256::new();
    let report = repository.visit_records(
        revision,
        RecordReadLimits {
            max_records: count,
            max_total_bytes: count.checked_mul(16).ok_or("oracle bytes overflow")?,
            max_value_bytes: 16,
        },
        |identifier, bytes| {
            if expected == omitted {
                expected += 1;
            }
            assert!(expected <= count);
            assert_eq!(identifier, key(expected));
            assert_eq!(bytes, key(expected).as_bytes());
            digest.update(identifier.as_bytes());
            digest.update((bytes.len() as u64).to_be_bytes());
            digest.update(bytes);
            expected += 1;
            Ok(())
        },
    )?;
    if expected == omitted {
        expected += 1;
    }
    assert_eq!(expected, count + 1);
    assert_eq!(report.records, count);
    assert_eq!(report.bytes, count * 16);
    Ok(
        json!({"records":report.records,"raw_value_bytes":report.bytes,
        "ordered_key_value_sha256":hex::encode(digest.finalize())}),
    )
}
fn main() -> Result<()> {
    let arguments: Vec<_> = std::env::args().skip(1).collect();
    if arguments.len() != 1 {
        return Err("expected exactly one record count".into());
    }
    let count: usize = arguments[0].parse()?;
    if ![100_000, 500_000, 1_000_000, 10_000_000].contains(&count) {
        return Err("count must be 100000, 500000, 1000000 or 10000000".into());
    }
    let parent = std::env::var_os("TMPDIR").ok_or("explicit TMPDIR is required")?;
    let mut builder = tempfile::Builder::new();
    builder.prefix("gitb-cached-structural-edit-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    let directory = builder.tempdir_in(parent)?;
    let path = directory.path().join("repository");
    let project = ProjectId::from_bytes([69; 16]);
    let limits = Limits {
        max_changes: count,
        max_value_bytes: 16,
        max_commit_bytes: count.checked_mul(16).ok_or("initial bytes overflow")?,
        ..Limits::default()
    };
    let mut repository = Repository::create(&path, project)?;
    repository.set_limits(limits)?;
    eprintln!("phase=fixture records={count}");
    let started = Instant::now();
    let omitted = (0..=count)
        .min_by_key(|&index| priority(index))
        .ok_or("empty candidate range")?;
    // A strict interior global winner has both smaller and larger keys. Its
    // insertion must promote it to the root and its deletion must join two
    // nonempty children under the canonical published priority function.
    assert!(
        omitted > 0 && omitted < count,
        "global priority winner must be interior"
    );
    let initial_request = CommitRequest {
        branch: "main".into(),
        transaction: transaction(1),
        expected_head: None,
        message: "Synthetic structural-edit baseline".into(),
        changes: (0..=count)
            .filter(|&index| index != omitted)
            .map(|index| Change {
                element: key(index),
                expected: None,
                value: Some(key(index).as_bytes().to_vec()),
            })
            .collect(),
    };
    assert_eq!(initial_request.changes.len(), count);
    let fixture_ms = ms(started);
    eprintln!("phase=initial_import records={count}");
    let started = Instant::now();
    let initial = repository.commit(&initial_request)?;
    let initial_commit_ms = ms(started);
    assert!(!initial.replayed);
    assert_eq!(initial.stats.objects_inserted, 2 * count as u64 + 1);
    drop(initial_request);
    let initial_root = repository
        .bounded_revision(initial.revision)?
        .root
        .ok_or("initial root missing")?;
    assert_eq!(repository.head("main")?, Some(initial.revision));
    eprintln!("phase=initial_full_oracle records={count}");
    let before_oracle_witness = witness(&path)?;
    let started = Instant::now();
    let initial_oracle = full_oracle(&repository, initial.revision, count, omitted)?;
    let initial_full_oracle_ms = ms(started);
    assert_eq!(witness(&path)?, before_oracle_witness);
    let mut head = initial.revision;
    let mut requests = Vec::with_capacity(2 * CYCLES);
    let mut revisions = Vec::with_capacity(2 * CYCLES);
    let mut samples = Vec::with_capacity(2 * CYCLES);
    let mut promoted_root = None;
    eprintln!("phase=alternating_structural_edits records={count}");
    for cycle in 0..CYCLES {
        for insertion in [true, false] {
            let number = 2 + (cycle * 2 + usize::from(!insertion)) as u128;
            let request = CommitRequest {
                branch: "main".into(),
                transaction: transaction(number),
                expected_head: Some(head),
                message: if insertion {
                    "Promote global priority winner"
                } else {
                    "Delete two-child root"
                }
                .into(),
                changes: vec![Change {
                    element: key(omitted),
                    expected: if insertion {
                        None
                    } else {
                        Some(Repository::blob_id(key(omitted).as_bytes()))
                    },
                    value: insertion.then(|| key(omitted).as_bytes().to_vec()),
                }],
            };
            let old_witness = witness(&path)?;
            let started = Instant::now();
            let receipt = repository.commit(&request)?;
            let durable_commit_ms = ms(started);
            assert!(!receipt.replayed);
            assert!(
                receipt.stats.objects_read < (count / 8) as u64,
                "warm reshape must reuse verified intrinsic heights"
            );
            assert_eq!(repository.head("main")?, Some(receipt.revision));
            let next = repository.bounded_revision(receipt.revision)?;
            assert_eq!(next.parent, Some(head));
            assert_eq!(next.transaction, request.transaction);
            let root = next.root.ok_or("edited root missing")?;
            if insertion {
                assert_ne!(root, initial_root);
                assert_eq!(*promoted_root.get_or_insert(root), root);
                assert_eq!(
                    repository.value_bounded(receipt.revision, key(omitted), 16)?,
                    Some(key(omitted).as_bytes().to_vec())
                );
            } else {
                assert_eq!(
                    root, initial_root,
                    "deletion must restore the exact canonical root"
                );
                assert_eq!(
                    repository.value_bounded(receipt.revision, key(omitted), 16)?,
                    None
                );
            }
            let acknowledged_witness = witness(&path)?;
            assert_ne!(acknowledged_witness, old_witness);
            let started = Instant::now();
            repository.verify_draft_revision(receipt.revision, &request, limits)?;
            let exact_transition_verification_ms = ms(started);
            assert_eq!(witness(&path)?, acknowledged_witness);
            let started = Instant::now();
            let retry = repository.commit(&request)?;
            let exact_receipt_retry_ms = ms(started);
            assert!(retry.replayed);
            assert_eq!(retry.revision, receipt.revision);
            assert_eq!(repository.head("main")?, Some(receipt.revision));
            assert_eq!(witness(&path)?, acknowledged_witness);
            samples.push(json!({"cycle":cycle,"operation":if insertion {"root_promotion"} else {"two_child_root_deletion"},
                "transaction":request.transaction,"parent":head,"revision":receipt.revision,"root":root,
                "durable_commit_ms":durable_commit_ms,"write_stats":receipt.stats,
                "exact_transition_verification_ms":exact_transition_verification_ms,
                "exact_receipt_retry_ms":exact_receipt_retry_ms,"retry_stats":retry.stats}));
            head = receipt.revision;
            revisions.push(head);
            requests.push(request);
        }
    }
    drop(repository);
    eprintln!("phase=reopen_main_history records={count}");
    let started = Instant::now();
    let repository = Repository::open(&path)?;
    let reopen_ms = ms(started);
    assert_eq!(repository.head("main")?, Some(head));
    assert_eq!(repository.bounded_revision(head)?.root, Some(initial_root));
    let stable_witness = witness(&path)?;
    let started = Instant::now();
    let mut cursor = head;
    for index in (0..revisions.len()).rev() {
        assert_eq!(cursor, revisions[index]);
        let revision = repository.bounded_revision(cursor)?;
        assert_eq!(revision.transaction, requests[index].transaction);
        assert_eq!(revision.parent, requests[index].expected_head);
        cursor = revision.parent.ok_or("missing parent")?;
    }
    assert_eq!(cursor, initial.revision);
    let parent_history_ms = ms(started);
    let started = Instant::now();
    repository.verify_draft_revision(revisions[0], &requests[0], limits)?;
    let late_first_transition_verification_ms = ms(started);
    let started = Instant::now();
    let late = repository.commit(&requests[0])?;
    let late_first_receipt_retry_ms = ms(started);
    assert!(late.replayed);
    assert_eq!(late.revision, revisions[0]);
    assert_eq!(repository.head("main")?, Some(head));
    assert_eq!(witness(&path)?, stable_witness);
    let started = Instant::now();
    repository.create_branch("cold", Some(head))?;
    let cold_branch_creation_ms = ms(started);
    assert_eq!(repository.head("main")?, Some(head));
    assert_eq!(repository.head("cold")?, Some(head));
    drop(repository);
    eprintln!("phase=cold_branch_reopen records={count}");
    let started = Instant::now();
    let repository = Repository::open(&path)?;
    let cold_branch_reopen_ms = ms(started);
    let mut cold_head = head;
    let mut cold_samples = Vec::with_capacity(2);
    let mut cold_requests = Vec::with_capacity(2);
    let mut cold_revisions = Vec::with_capacity(2);
    for insertion in [true, false] {
        eprintln!(
            "phase={} records={count}",
            if insertion {
                "cold_root_promotion"
            } else {
                "warm_cold_branch_deletion"
            }
        );
        let request = CommitRequest {
            branch: "cold".into(),
            transaction: transaction(if insertion { 100 } else { 101 }),
            expected_head: Some(cold_head),
            message: if insertion {
                "Cold-handle global root promotion"
            } else {
                "Warm-handle two-child root deletion"
            }
            .into(),
            changes: vec![Change {
                element: key(omitted),
                expected: if insertion {
                    None
                } else {
                    Some(Repository::blob_id(key(omitted).as_bytes()))
                },
                value: insertion.then(|| key(omitted).as_bytes().to_vec()),
            }],
        };
        let prior_witness = witness(&path)?;
        let started = Instant::now();
        let receipt = repository.commit(&request)?;
        let durable_commit_ms = ms(started);
        assert!(!receipt.replayed);
        if insertion {
            assert!(
                receipt.stats.objects_read >= count as u64,
                "new handle must prove the cold inherited subtree"
            );
        } else {
            assert!(
                receipt.stats.objects_read < (count / 8) as u64,
                "deletion must reuse the cold promotion's completed facts"
            );
        }
        assert_eq!(repository.head("main")?, Some(head));
        assert_eq!(repository.head("cold")?, Some(receipt.revision));
        let revision = repository.bounded_revision(receipt.revision)?;
        assert_eq!(revision.parent, Some(cold_head));
        assert_eq!(revision.transaction, request.transaction);
        let root = revision.root.ok_or("cold branch result root missing")?;
        assert_eq!(
            root,
            if insertion {
                promoted_root.ok_or("promoted root missing")?
            } else {
                initial_root
            }
        );
        let acknowledged_witness = witness(&path)?;
        assert_ne!(prior_witness, acknowledged_witness);
        let started = Instant::now();
        repository.verify_draft_revision(receipt.revision, &request, limits)?;
        let exact_transition_verification_ms = ms(started);
        assert_eq!(witness(&path)?, acknowledged_witness);
        let started = Instant::now();
        let retry = repository.commit(&request)?;
        let exact_receipt_retry_ms = ms(started);
        assert!(retry.replayed);
        assert_eq!(retry.revision, receipt.revision);
        assert_eq!(repository.head("main")?, Some(head));
        assert_eq!(repository.head("cold")?, Some(receipt.revision));
        assert_eq!(witness(&path)?, acknowledged_witness);
        cold_samples.push(json!({"operation":if insertion {"cold_root_promotion"} else {"warm_two_child_root_deletion"},
            "transaction":request.transaction,"parent":cold_head,"revision":receipt.revision,"root":root,
            "durable_commit_ms":durable_commit_ms,"write_stats":receipt.stats,
            "exact_transition_verification_ms":exact_transition_verification_ms,
            "exact_receipt_retry_ms":exact_receipt_retry_ms,"retry_stats":retry.stats}));
        cold_head = receipt.revision;
        cold_revisions.push(cold_head);
        cold_requests.push(request);
    }
    eprintln!("phase=final_oracle_and_cold_history records={count}");
    let final_witness = witness(&path)?;
    let started = Instant::now();
    let mut cursor = cold_head;
    for index in (0..cold_revisions.len()).rev() {
        assert_eq!(cursor, cold_revisions[index]);
        let revision = repository.bounded_revision(cursor)?;
        assert_eq!(revision.transaction, cold_requests[index].transaction);
        assert_eq!(revision.parent, cold_requests[index].expected_head);
        cursor = revision.parent.ok_or("cold history parent missing")?;
    }
    assert_eq!(cursor, head);
    let cold_parent_history_ms = ms(started);
    let started = Instant::now();
    let cold_late_retry = repository.commit(&cold_requests[0])?;
    let cold_late_first_receipt_retry_ms = ms(started);
    assert!(cold_late_retry.replayed);
    assert_eq!(cold_late_retry.revision, cold_revisions[0]);
    assert_eq!(repository.head("main")?, Some(head));
    assert_eq!(repository.head("cold")?, Some(cold_head));
    assert_eq!(
        repository.bounded_revision(cold_head)?.root,
        Some(initial_root)
    );
    let started = Instant::now();
    let final_oracle = full_oracle(&repository, head, count, omitted)?;
    let final_full_oracle_ms = ms(started);
    assert_eq!(final_oracle, initial_oracle);
    assert_eq!(witness(&path)?, final_witness);
    assert_eq!(repository.head("main")?, Some(head));
    assert_eq!(repository.head("cold")?, Some(cold_head));
    let database_length = fs::metadata(path.join("repository.redb"))?.len();
    let stages = json!({"fixture_ms":fixture_ms,"initial_commit_ms":initial_commit_ms,
        "initial_full_oracle_ms":initial_full_oracle_ms,"reopen_ms":reopen_ms,
        "parent_history_ms":parent_history_ms,"late_first_transition_verification_ms":late_first_transition_verification_ms,
        "late_first_receipt_retry_ms":late_first_receipt_retry_ms,"final_full_oracle_ms":final_full_oracle_ms,
        "cold_branch_creation_ms":cold_branch_creation_ms,"cold_branch_reopen_ms":cold_branch_reopen_ms,
        "cold_parent_history_ms":cold_parent_history_ms,"cold_late_first_receipt_retry_ms":cold_late_first_receipt_retry_ms});
    let checks = json!({"initial_and_final_full_oracles":true,"all_fresh_commits":true,
        "all_immediate_receipt_retries":true,"late_retry_does_not_rewind":true,
        "all_parent_links":true,"root_restored_after_every_deletion":true,
        "all_readonly_and_retry_witnesses_unchanged":true,"main_six_warm_commits_below_read_threshold":true,
        "cold_promotion_scans_at_least_n":true,"cold_branch_delete_reuses_completed_facts":true,
        "cold_branch_never_changes_main_head":true,"cold_branch_history_and_late_retry":true});
    println!(
        "{}",
        serde_json::to_string(
            &json!({"workload":"synthetic-protected-cached-root-reshaping-v1",
        "initial_records":count,"promoted_records":count+1,"cycles":CYCLES,
        "main_fresh_commits":samples.len(),"cold_branch_fresh_commits":cold_samples.len(),"fresh_commits":samples.len()+cold_samples.len(),
        "warm_commit_max_exclusive_object_reads":count/8,"cold_promotion_min_object_reads":count,
        "omitted_global_priority_winner_index":omitted,"interior_priority_winner":true,
        "tree_max_depth":tree::MAX_DEPTH,"max_shape_reads_per_commit_or_transition":tree::DEFAULT_MAX_SHAPE_READS,
        "limits":{"max_changes":limits.max_changes,"max_value_bytes":limits.max_value_bytes,"max_commit_bytes":limits.max_commit_bytes},
        "initial_revision":initial.revision,"initial_root":initial_root,"promoted_root":promoted_root,
        "initial_write_stats":initial.stats,"final_revision":head,"samples":samples,"stages":stages,
        "cold_branch_base":head,"cold_branch_final_revision":cold_head,"cold_branch_samples":cold_samples,
        "initial_oracle":initial_oracle,"final_oracle":final_oracle,"checks":checks,
        "database_apparent_file_length_bytes":database_length,
        "qualification":"Single local synthetic native run; no geometry, editor, shared admission, networking, complete retained-history verification or power-loss qualification. Three alternating main cycles and one cold-branch pair are raw observations, not latency percentiles. Initial bulk construction populates the private native height cache; the six main edits assert fewer than N/8 object reads. A separate branch is reopened through a fresh physical handle before its first promotion, which asserts at least N reads; the following deletion asserts fewer than N/8. Reopen clears private height facts, not native/OS page caches. Complete initial and final payload oracles cover all sizes; final main and cold branch roots are identical. Main and cold requests have separate UNCACHED verify_draft_revision timers; those checks and payload oracles warm ordinary caches without warming the private mutation-proof cache. Receipt retries are distinct from full transition proofs. Retry checks cover eight structural requests, not the dropped bulk request. Whole-process memory includes fixture/import/proof/oracle/cache work, not steady cache overhead. Later cycles and the cold branch reuse canonical objects retained by the first cycle. No equal-harness or causal timing claim against the historical uncached report is made."})
        )?
    );
    Ok(())
}
