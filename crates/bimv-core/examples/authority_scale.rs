// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Synthetic proposal-retention measurements, not applied-edit or BIM qualification.
//! Seeds are public deterministic fixtures; never use them as real credentials.
use bimv_core::{
    ActionId, BranchId, Change, CommitRequest, ContentId, DomainId, ElementId, Limits,
    MaintenanceLimits, NodeId, ProjectId, Repository, SessionId, TransactionId, UserId,
    edit::{EditPackage, ReadExpectation},
    identity::{
        action::{ActionBody, Operation, SignedAction, SigningIntent, sign_action},
        crypto::{MemorySigner, Signer},
        policy::{ControlChange, Permission, PolicyState, Subject, TrustAnchor},
    },
};
use serde_json::{Value, json};
use std::{path::Path, time::Instant};

const SINGLE_SAMPLES: usize = 100;
const BATCH_SAMPLES: usize = 1_000;
const CONTROL_COUNT: usize = 64;
fn elapsed_ms(start: Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1000.0
}
fn summary(samples: &[f64]) -> Value {
    let mut sorted = samples.to_vec();
    sorted.sort_by(f64::total_cmp);
    let n = sorted.len();
    json!({"samples":n,"total_ms":sorted.iter().sum::<f64>(),
        "p50_ms":if n.is_multiple_of(2) {(sorted[n/2-1]+sorted[n/2])/2.0} else {sorted[n/2]},
        "p95_ms":sorted[(n*95).div_ceil(100)-1],"min_ms":sorted[0],"max_ms":sorted[n-1]})
}
fn resident_kib() -> Option<u64> {
    // Linux-only observation; unsupported hosts report a null measurement.
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    status.lines().find_map(|line| {
        line.strip_prefix("VmRSS:")
            .and_then(|value| value.split_whitespace().next()?.parse().ok())
    })
}
fn database_bytes(directory: &Path) -> std::io::Result<u64> {
    Ok(std::fs::metadata(directory.join("repository.redb"))?.len())
}
struct Prepared {
    actions: Vec<SignedAction>,
    preimage_ms: Vec<f64>,
    signing_ms: Vec<f64>,
}
fn prepare(
    count: usize,
    first_id: u128,
    record_count: usize,
    base: ContentId,
    policies: &[PolicyState],
    signer: &mut MemorySigner,
) -> Result<Prepared, Box<dyn std::error::Error>> {
    let mut prepared = Prepared {
        actions: Vec::with_capacity(count),
        preimage_ms: Vec::with_capacity(count),
        signing_ms: Vec::with_capacity(count),
    };
    for index in 0..count {
        let started = Instant::now();
        let action_id = first_id + index as u128;
        let record = (action_id * 104729) % record_count as u128;
        let previous = record.to_be_bytes();
        let replacement = (record ^ (1u128 << 127) ^ (action_id << 64)).to_be_bytes();
        let element = ElementId::from_bytes(record.to_be_bytes());
        let expected = Some(Repository::blob_id(&previous));
        let policy = &policies[index % policies.len()];
        let package = EditPackage {
            project: policy.project(),
            branch: BranchId::from_bytes([2; 16]),
            request: CommitRequest {
                branch: "main".into(),
                transaction: TransactionId::from_bytes(action_id.to_be_bytes()),
                expected_head: Some(base),
                changes: vec![Change {
                    element,
                    expected,
                    value: Some(replacement.to_vec()),
                }],
                message: "Synthetic signed proposal".into(),
            },
            reads: vec![ReadExpectation { element, expected }],
            resources: vec![],
        };
        let body = ActionBody {
            version: 1,
            profile: 1,
            project: policy.project(),
            domain: policy.domain(),
            id: ActionId::from_bytes(action_id.to_be_bytes()),
            actor: Subject::User(UserId::from_bytes([5; 16])),
            credential: signer.public_key().credential_id(),
            node: NodeId::from_bytes([6; 16]),
            session: SessionId::from_bytes([7; 16]),
            policy: policy.head(),
            claimed_timestamp: None,
            sources: vec![],
            operation: Operation::Edit(package.edit_intent(Limits::default())?),
        };
        prepared.preimage_ms.push(elapsed_ms(started));
        let started = Instant::now();
        let action = sign_action(body, signer, SigningIntent::Routine)?;
        prepared.signing_ms.push(elapsed_ms(started));
        prepared.actions.push(action);
    }
    Ok(prepared)
}
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let count: usize = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "100000".into())
        .parse()?;
    if !(100..=1_000_000).contains(&count) {
        return Err("record count must be between 100 and 1000000".into());
    }
    let directory = tempfile::TempDir::new()?;
    let repository_path = directory.path().join("repository");
    let mut repository = Repository::create(&repository_path, ProjectId::from_bytes([1; 16]))?;
    repository.set_limits(Limits {
        max_changes: count,
        max_commit_bytes: 32 << 20,
        ..Limits::default()
    })?;
    let started = Instant::now();
    let changes = (0..count)
        .map(|index| Change {
            element: ElementId::from_bytes((index as u128).to_be_bytes()),
            expected: None,
            value: Some((index as u128).to_be_bytes().to_vec()),
        })
        .collect();
    let initial_input_ms = elapsed_ms(started);
    let request = CommitRequest {
        branch: "main".into(),
        transaction: TransactionId::from_bytes([0; 16]),
        expected_head: None,
        changes,
        message: "Synthetic initial model state".into(),
    };
    let started = Instant::now();
    let initial = repository.commit(&request)?;
    let initial_commit_ms = elapsed_ms(started);
    drop(request);
    let initial_database_bytes = database_bytes(&repository_path)?;
    let resident_after_initial_kib = resident_kib();
    let mut authority = MemorySigner::from_seed([11; 32]);
    let mut signer = MemorySigner::from_seed([22; 32]);
    let anchor = TrustAnchor::new(
        repository.project(),
        DomainId::from_bytes([3; 16]),
        authority.public_key(),
    );
    let started = Instant::now();
    repository.enable_authority_journal()?;
    repository.register_authority(anchor.clone())?;
    let mut policy = PolicyState::new(anchor.clone());
    let mut policies = Vec::with_capacity(CONTROL_COUNT);
    for index in 0..CONTROL_COUNT {
        let change = if index == 0 {
            ControlChange::Enroll {
                subject: Subject::User(UserId::from_bytes([5; 16])),
                public_key: signer.public_key(),
                permissions: vec![Permission::Edit],
            }
        } else {
            ControlChange::SetPermissions {
                credential: signer.public_key().credential_id(),
                permissions: vec![Permission::Edit],
            }
        };
        let control =
            policy.prepare_control(change.clone(), authority.public_key().credential_id());
        let confirmation = control.digest()?;
        let signed = policy.create_control(change, &mut authority, confirmation)?;
        let expected = policy.head();
        let head = repository.append_control(&anchor, expected, signed.clone())?;
        assert_eq!(head, policy.apply(signed)?);
        policies.push(policy.clone());
    }
    let authority_setup_ms = elapsed_ms(started);
    let current = policies.last().expect("nonempty control history");
    let single = prepare(
        SINGLE_SAMPLES,
        1,
        count,
        initial.revision,
        std::slice::from_ref(current),
        &mut signer,
    )?;
    let single_preimages = summary(&single.preimage_ms);
    let single_signing = summary(&single.signing_ms);
    let mut single_retention_ms = Vec::with_capacity(SINGLE_SAMPLES);
    for action in single.actions {
        let started = Instant::now();
        let receipt = repository.retain_action(&anchor, action)?;
        single_retention_ms.push(elapsed_ms(started));
        assert!(
            !receipt.replayed && !receipt.shared_admission && !receipt.content_closure_verified
        );
        assert_eq!(receipt.durability, "local-durable-proposal");
        assert!(matches!(
            &receipt.presented_policy_decision,
            bimv_core::identity::dossier::PresentedPolicyDecision::Eligible { .. }
        ));
        assert_eq!(receipt.retained_policy, current.head());
    }
    let resident_before_batch_kib = resident_kib();
    let batch = prepare(
        BATCH_SAMPLES,
        1 + SINGLE_SAMPLES as u128,
        count,
        initial.revision,
        &policies,
        &mut signer,
    )?;
    let batch_preimages = summary(&batch.preimage_ms);
    let batch_signing = summary(&batch.signing_ms);
    let started = Instant::now();
    let receipts = repository.retain_actions(&anchor, batch.actions)?;
    let batch_retention_ms = elapsed_ms(started);
    assert_eq!(receipts.len(), BATCH_SAMPLES);
    for (index, receipt) in receipts.iter().enumerate() {
        assert_eq!(
            receipt.action,
            ActionId::from_bytes((1 + SINGLE_SAMPLES as u128 + index as u128).to_be_bytes())
        );
        assert!(
            !receipt.replayed && !receipt.shared_admission && !receipt.content_closure_verified
        );
    }
    assert!(receipts.iter().all(|receipt| matches!(
        &receipt.presented_policy_decision,
        bimv_core::identity::dossier::PresentedPolicyDecision::Eligible { .. }
    ) && receipt.retained_policy == current.head()));
    let resident_after_batch_kib = resident_kib();
    let started = Instant::now();
    let report = repository.verify(MaintenanceLimits::default())?;
    let verification_ms = elapsed_ms(started);
    assert_eq!(
        (
            report.authorities,
            report.authority_controls,
            report.retained_actions
        ),
        (
            1,
            CONTROL_COUNT as u64,
            (SINGLE_SAMPLES + BATCH_SAMPLES) as u64
        )
    );
    assert_eq!(
        (report.revisions, report.branches, report.transactions),
        (1, 1, 1)
    );
    assert_eq!(report.objects, initial.stats.objects_inserted);
    assert_eq!(report.object_bytes, initial.stats.bytes_inserted);
    assert_eq!(repository.head("main")?, Some(initial.revision));
    for index in [0, count / 2, count - 1] {
        assert_eq!(
            repository.value(
                initial.revision,
                ElementId::from_bytes((index as u128).to_be_bytes())
            )?,
            Some((index as u128).to_be_bytes().to_vec())
        );
    }
    let final_database_bytes = database_bytes(&repository_path)?;
    println!(
        "{}",
        json!({
            "records":count,"record_payload_bytes":16,"controls":CONTROL_COUNT,
            "initial_input_generation_ms":initial_input_ms,"initial_commit_ms":initial_commit_ms,
            "initial_objects":initial.stats.objects_inserted,"initial_object_bytes":initial.stats.bytes_inserted,
            "initial_database_bytes":initial_database_bytes,"final_database_bytes":final_database_bytes,
            "authority_setup_ms":authority_setup_ms,
            "single_preimage_preparation":single_preimages,"single_signing_including_canonicalization_and_provider_verification":single_signing,
            "single_durable_retention":summary(&single_retention_ms),
            "single_retention_cache":"current policy warmed by 64 preceding durable control appends",
            "batch_preimage_preparation":batch_preimages,"batch_signing_including_canonicalization_and_provider_verification":batch_signing,
            "batch_actions":BATCH_SAMPLES,"batch_distinct_signing_checkpoints":CONTROL_COUNT,
            "batch_historical_checkpoints":CONTROL_COUNT-1,"batch_latest_checkpoint_included":true,
            "batch_retention_ms":batch_retention_ms,"batch_actions_per_second":BATCH_SAMPLES as f64*1000.0/batch_retention_ms,
            "batch_atomic_transactions":1,"verify_including_native_model_and_authority_ms":verification_ms,
            "verified_native_objects":report.objects,"verified_authority_bytes":report.authority_bytes,
            "model_head_and_sample_values_unchanged":true,"verified_native_counts_and_bytes_unchanged":true,
            "linux_current_resident_kib":{"after_initial_load":resident_after_initial_kib,"before_batch_preparation":resident_before_batch_kib,"after_batch_retention":resident_after_batch_kib},
            "scope":"synthetic local signed-proposal retention; not applied edits, semantic resource validation, network collaboration, protected credential providers, or BIM qualification"
        })
    );
    Ok(())
}
