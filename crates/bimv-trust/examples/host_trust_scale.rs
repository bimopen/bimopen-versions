// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Synthetic signed realization through independent host-trust coordination.
//! Profile-3 opaque edits, public in-memory fixtures, and independent model recovery.
//! Public deterministic fixture seeds are never production credentials.
#![recursion_limit = "256"]
use bimv_core::{
    ActionId, BranchBinding, BranchId, Change, CommitRequest, ContentId, DomainId, ElementId,
    Limits, MaintenanceLimits, NodeId, ProjectId, RealizationContext, Repository,
    RepositoryProfile, SessionId, SignedEditRequest, TransactionId, UserId,
    edit::{EditPackage, ReadExpectation, Resource, ResourceDependency, ResourceKind},
    identity::{
        action::{ActionBody, Operation, SigningIntent, sign_action},
        crypto::{MemorySigner, Signer},
        policy::{ControlChange, Permission, PolicyState, Subject, TrustAnchor},
        trust::{TRUST_PROFILE, TrustEnrollment},
    },
};
use bimv_trust::{TrustStore, repository as coordinated};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::Path,
    time::{Duration, Instant},
};
const EDITS: usize = 100;
const RETRIES: usize = 20;
const SHARED_PAYLOAD_BYTES: usize = 1 << 20;
fn elapsed_ms(start: Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1000.0
}
fn summary(samples: &[f64]) -> Value {
    let mut sorted = samples.to_vec();
    sorted.sort_by(f64::total_cmp);
    let n = sorted.len();
    json!({"samples":n,"total_ms":sorted.iter().sum::<f64>(),"p50_ms":if n.is_multiple_of(2) {(sorted[n/2-1]+sorted[n/2])/2.0} else {sorted[n/2]},
        "p95_ms":sorted[(n*95).div_ceil(100)-1],"min_ms":sorted[0],"max_ms":sorted[n-1]})
}
fn resident_kib() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    status.lines().find_map(|line| {
        line.strip_prefix("VmRSS:")
            .and_then(|value| value.split_whitespace().next()?.parse().ok())
    })
}
fn database_bytes(directory: &Path) -> std::io::Result<u64> {
    Ok(std::fs::metadata(directory.join("repository.redb"))?.len())
}
fn context(anchor: &TrustAnchor, policy: ContentId) -> RealizationContext<'_> {
    RealizationContext {
        anchor,
        remembered_policy: Some(policy),
        expected_policy: policy,
    }
}
fn check_values(
    repository: &Repository,
    initial: ContentId,
    final_revision: ContentId,
    expected: &BTreeMap<u128, [u8; 16]>,
) -> bimv_core::Result<()> {
    assert_eq!(repository.head("main")?, Some(final_revision));
    for (record, replacement) in expected {
        let element = ElementId::from_bytes(record.to_be_bytes());
        assert_eq!(
            repository.value(initial, element)?,
            Some(record.to_be_bytes().to_vec())
        );
        assert_eq!(
            repository.value(final_revision, element)?,
            Some(replacement.to_vec())
        );
    }
    Ok(())
}
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let arguments: Vec<_> = std::env::args().skip(1).collect();
    let count: usize = arguments
        .first()
        .map(String::as_str)
        .unwrap_or("100000")
        .parse()?;
    let edits_only = match arguments.get(1).map(String::as_str) {
        None => false,
        Some("--edits-only") => true,
        _ => return Err("expected optional --edits-only after record count".into()),
    };
    if arguments.len() > 2 {
        return Err("unexpected benchmark arguments".into());
    }
    if !(100..=10_000_000).contains(&count) {
        return Err("record count must be between 100 and 10000000".into());
    }
    let directory = tempfile::TempDir::new()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700))?;
    }
    eprintln!("phase=initial_input records={count}");
    let repository_path = directory.path().join("source");
    let mut repository = Repository::create(&repository_path, ProjectId::from_bytes([1; 16]))?;
    let initial_limits = Limits {
        max_changes: count,
        max_commit_bytes: (count * 16).max(32 << 20).next_power_of_two(),
        ..Limits::default()
    };
    repository.set_limits(initial_limits)?;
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
    eprintln!("phase=initial_commit records={count}");
    let initial = repository.commit(&request)?;
    let initial_commit_ms = elapsed_ms(started);
    drop(request);
    let initial_database_bytes = database_bytes(&repository_path)?;
    let rss_after_initial_kib = resident_kib();
    let mut authority = MemorySigner::from_seed([11; 32]);
    let mut user = MemorySigner::from_seed([22; 32]);
    let anchor = TrustAnchor::new(
        repository.project(),
        DomainId::from_bytes([3; 16]),
        authority.public_key(),
    );
    let host_setup_started = Instant::now();
    let store = TrustStore::create_new(directory.path().join("independent-account-trust"))?;
    let enrollment = TrustEnrollment {
        profile: TRUST_PROFILE,
        project: anchor.project(),
        domain: anchor.domain(),
        root: *anchor.root(),
    };
    // Independent expected fixture key is known to this harness before any
    // project declaration or backup is consumed. This is not human enrollment.
    store.bootstrap(&enrollment, enrollment.fingerprint(), enrollment.digest()?)?;
    let independent_host_setup_ms = elapsed_ms(host_setup_started);
    assert!(!store.path().starts_with(&repository_path));
    eprintln!("phase=coordinated_authority_setup records={count}");
    let binding = BranchBinding {
        name: "main".into(),
        branch: BranchId::from_bytes([2; 16]),
        domain: anchor.domain(),
    };
    let started = Instant::now();
    repository.enable_authority_journal()?;
    let registration = coordinated::register_authority(&store, &repository, &anchor)?;
    assert!(registration.local_durable_host_trust);
    assert_eq!(
        registration.operation_targets[0].checkpoint.head,
        anchor.head()
    );
    let mut policy = PolicyState::new(anchor.clone());
    let change = ControlChange::Enroll {
        subject: Subject::User(UserId::from_bytes([5; 16])),
        public_key: user.public_key(),
        permissions: vec![Permission::Edit],
    };
    let control = policy.prepare_control(change.clone(), authority.public_key().credential_id());
    let signed = policy.create_control(change, &mut authority, control.digest()?)?;
    let appended = coordinated::append_control(
        &store,
        &repository,
        &anchor,
        Some(policy.head()),
        policy.head(),
        signed.clone(),
    )?;
    assert!(appended.local_durable_host_trust);
    assert_eq!(
        appended.operation_targets[0].checkpoint.head,
        policy.apply(signed)?
    );
    repository.enable_signed_realization(std::slice::from_ref(&binding))?;
    assert_eq!(repository.profile()?, RepositoryProfile::SignedRealization);
    let authority_and_binding_setup_ms = elapsed_ms(started);
    let resource_setup_started = Instant::now();
    let blob = Resource {
        kind: ResourceKind::Blob,
        bytes: vec![7; SHARED_PAYLOAD_BYTES],
        dependencies: vec![],
    };
    let manifest = Resource {
        kind: ResourceKind::Manifest,
        bytes: vec![],
        dependencies: vec![ResourceDependency {
            id: blob.content_id()?,
            kind: ResourceKind::Blob,
        }],
    };
    let resource_map: BTreeMap<_, _> = [blob, manifest]
        .into_iter()
        .map(|resource| Ok((resource.content_id()?, resource)))
        .collect::<bimv_core::Result<_>>()?;
    let templates: Vec<_> = resource_map.values().cloned().collect();
    let unique_resource_canonical_bytes =
        templates.iter().try_fold(0usize, |total, resource| {
            Ok::<_, bimv_core::Error>(total + resource.canonical_bytes()?.len())
        })?;
    let shared_resource_fixture_setup_ms = elapsed_ms(resource_setup_started);
    let mut preparation_ms = Vec::with_capacity(EDITS);
    let mut signing_ms = Vec::with_capacity(EDITS);
    let mut realization_ms = Vec::with_capacity(EDITS);
    let mut expected = BTreeMap::new();
    let mut records = Vec::with_capacity(EDITS);
    let mut first_request = None;
    let mut head = initial.revision;
    eprintln!("phase=signed_edits records={count}");
    for index in 0..EDITS {
        let started = Instant::now();
        let logical_id = index as u128 + 1;
        let record = (index as u128 * 104729) % count as u128;
        assert!(
            !expected.contains_key(&record),
            "benchmark edits must target distinct records"
        );
        let previous = record.to_be_bytes();
        let replacement = (record ^ (1u128 << 127) ^ (logical_id << 64)).to_be_bytes();
        let element = ElementId::from_bytes(previous);
        let previous_blob = Some(Repository::blob_id(&previous));
        let package = EditPackage {
            project: repository.project(),
            branch: binding.branch,
            request: CommitRequest {
                branch: binding.name.clone(),
                transaction: TransactionId::from_bytes(logical_id.to_be_bytes()),
                expected_head: Some(head),
                changes: vec![Change {
                    element,
                    expected: previous_blob,
                    value: Some(replacement.to_vec()),
                }],
                message: "Synthetic signed small edit".into(),
            },
            reads: vec![ReadExpectation {
                element,
                expected: previous_blob,
            }],
            resources: templates.clone(),
        };
        let intent = package.edit_intent(Limits::default())?;
        let body = ActionBody {
            version: 1,
            profile: 1,
            project: repository.project(),
            domain: anchor.domain(),
            id: ActionId::from_bytes(logical_id.to_be_bytes()),
            actor: Subject::User(UserId::from_bytes([5; 16])),
            credential: user.public_key().credential_id(),
            node: NodeId::from_bytes([6; 16]),
            session: SessionId::from_bytes([7; 16]),
            policy: policy.head(),
            claimed_timestamp: None,
            sources: vec![],
            operation: Operation::Edit(intent),
        };
        preparation_ms.push(elapsed_ms(started));
        let started = Instant::now();
        let action = sign_action(body, &mut user, SigningIntent::Routine)?;
        signing_ms.push(elapsed_ms(started));
        let signed = SignedEditRequest { action, package };
        let started = Instant::now();
        let receipt = coordinated::realize_edit(
            &store,
            &repository,
            context(&anchor, policy.head()),
            &signed,
        )?;
        realization_ms.push(elapsed_ms(started));
        assert!(
            !receipt.replayed
                && receipt.model_applied
                && receipt.declared_content_closure_verified
                && !receipt.semantic_dependencies_inferred
                && !receipt.shared_admission
        );
        head = receipt.revision;
        expected.insert(record, replacement);
        records.push((
            signed.action.body.id,
            receipt.revision,
            receipt.descriptor_id,
        ));
        if first_request.is_none() {
            first_request = Some(signed);
        }
    }
    let rss_after_edits_kib = resident_kib();
    let first_request = first_request.expect("nonempty signed edit history");
    let mut retry_ms = Vec::with_capacity(RETRIES);
    for _ in 0..RETRIES {
        let started = Instant::now();
        let replay = coordinated::realize_edit(
            &store,
            &repository,
            context(&anchor, policy.head()),
            &first_request,
        )?;
        retry_ms.push(elapsed_ms(started));
        assert!(replay.replayed);
        assert_eq!(replay.revision, records[0].1);
        assert_eq!(repository.head("main")?, Some(head));
    }
    check_values(&repository, initial.revision, head, &expected)?;
    let limits = if count > 1_000_000 {
        MaintenanceLimits {
            max_objects: 25_000_000,
            max_bytes: 16 * 1024 * 1024 * 1024,
            max_duration: Duration::from_secs(3600),
            ..MaintenanceLimits::default()
        }
    } else {
        MaintenanceLimits::default()
    };
    let descriptor_canonical_bytes = records.iter().try_fold(0usize, |total, (_, _, id)| {
        Ok::<_, bimv_core::Error>(total + repository.edit_descriptor(*id)?.canonical_bytes()?.len())
    })?;
    for (id, resource) in &resource_map {
        assert_eq!(repository.edit_resource(*id)?, *resource);
    }

    let mut previous = initial.revision;
    for (action, revision, descriptor) in &records {
        let realized = repository.realization(anchor.domain(), *action)?;
        assert_eq!(
            (realized.revision, realized.descriptor_id),
            (*revision, *descriptor)
        );
        let revision_record = repository.revision(*revision)?;
        assert_eq!(revision_record.project, repository.project());
        assert_eq!(
            revision_record.transaction,
            TransactionId::from_bytes(*action.as_bytes())
        );
        assert_eq!(revision_record.parent, Some(previous));
        previous = *revision;
    }
    assert_eq!(previous, head);
    let final_database_bytes = database_bytes(&repository_path)?;
    let mut verification = None;
    let (mut verification_ms, mut backup_ms, mut restore_ms, mut restored_retry_ms) =
        (None, None, None, None);
    let (mut backup_bytes, mut backup_snapshot, mut restored_database_bytes) = (None, None, None);
    if !edits_only {
        let started = Instant::now();
        eprintln!("phase=full_verification records={count}");
        let verified = repository.verify(limits)?;
        verification_ms = Some(elapsed_ms(started));
        assert_eq!(
            (verified.revisions, verified.transactions, verified.branches),
            (EDITS as u64 + 1, EDITS as u64 + 1, 1)
        );
        assert_eq!(
            (
                verified.edit_descriptors,
                verified.edit_resources,
                verified.edit_realizations,
                verified.realization_transactions
            ),
            (EDITS as u64, 2, EDITS as u64, EDITS as u64)
        );
        assert_eq!(
            (
                verified.authorities,
                verified.authority_controls,
                verified.retained_actions
            ),
            (1, 1, EDITS as u64)
        );
        let backup_path = directory.path().join("signed.backup");
        let started = Instant::now();
        eprintln!("phase=backup_export records={count}");
        let backup = repository.export_backup(&backup_path, limits)?;
        backup_ms = Some(elapsed_ms(started));
        assert_eq!(backup.verification.edit_resources, 2);
        drop(repository);
        std::fs::remove_dir_all(&repository_path)?;
        assert!(!repository_path.exists());
        assert!(store.path().exists());
        eprintln!("phase=source_removed_independent_restore records={count}");
        let restored_path = directory.path().join("restored");
        let started = Instant::now();
        let (restored, restoration) = Repository::restore_backup(
            &backup_path,
            &restored_path,
            Some(backup.snapshot),
            limits,
        )?;
        restore_ms = Some(elapsed_ms(started));
        assert_eq!(restored.profile()?, RepositoryProfile::SignedRealization);
        assert_eq!(
            (
                restoration.verification.edit_resources,
                restoration.verification.edit_descriptors,
                restoration.verification.edit_realizations
            ),
            (2, EDITS as u64, EDITS as u64)
        );
        check_values(&restored, initial.revision, head, &expected)?;
        for (action, revision, descriptor) in &records {
            let realization = restored.realization(anchor.domain(), *action)?;
            assert_eq!(realization.revision, *revision);
            assert_eq!(realization.descriptor_id, *descriptor);
            assert_eq!(
                restored.edit_descriptor(*descriptor)?.content_id()?,
                *descriptor
            );
        }
        for (id, resource) in &resource_map {
            assert_eq!(restored.edit_resource(*id)?, *resource);
        }
        let started = Instant::now();
        let replay = coordinated::realize_edit(
            &store,
            &restored,
            context(&anchor, policy.head()),
            &first_request,
        )?;
        restored_retry_ms = Some(elapsed_ms(started));
        assert!(replay.replayed);
        assert_eq!(replay.revision, records[0].1);
        assert_eq!(restored.head("main")?, Some(head));
        verification = Some(verified);
        backup_bytes = Some(backup.bytes);
        backup_snapshot = Some(backup.snapshot);
        restored_database_bytes = Some(database_bytes(&restored_path)?);
    } else {
        eprintln!("phase=full_maintenance_explicitly_skipped records={count}");
    }
    let host_status = store.status()?;
    assert!(host_status.pending.is_empty());
    let saved = store.pin(anchor.project(), anchor.domain())?;
    assert_eq!(saved.checkpoint().head, policy.head());
    assert_eq!(host_status.pins.len(), 1);
    eprintln!("phase=complete records={count}");
    println!(
        "{}",
        json!({"records":count,"opaque_record_payload_bytes":16,"signed_edits":EDITS,"retries":RETRIES,
        "mode":if edits_only{"edits-only"}else{"full"},"full_maintenance_executed":!edits_only,
        "native_model_profile":"bimv-signed-realization-v3","host_trust_profile":"bimv-independent-host-trust-v1",
        "independent_host_setup_ms":independent_host_setup_ms,
        "host_trust_database_file_length_bytes":std::fs::metadata(store.path().join("trust.redb"))?.len(),
        "host_witness_file_length_bytes":std::fs::metadata(store.path().join("head-witness.json"))?.len(),
        "host_store_generation":host_status.generation,"host_pins":host_status.pins.len(),"host_pending_operations":host_status.pending.len(),
        "host_policy_floor_preserved_across_model_restore":(!edits_only).then_some(true),"host_store_excluded_from_model_backup":(!edits_only).then_some(true),
        "host_store_outside_model_repository":true,"point_and_signed_history_checks_passed":true,"checked_realizations":records.len(),"checked_resource_ids":resource_map.len(),
        "authority_registration_control_and_all_realizations_use_host_coordinator":true,
        "initial_load_budgets":{"max_changes":initial_limits.max_changes,"max_commit_bytes":initial_limits.max_commit_bytes,"max_value_bytes":initial_limits.max_value_bytes},
        "maintenance_budgets":if edits_only{Value::Null}else{json!({"max_objects":limits.max_objects,"max_bytes":limits.max_bytes,"max_duration_seconds":limits.max_duration.as_secs(),"max_scratch_bytes":limits.max_scratch_bytes,
            "max_pending_work":limits.max_pending_work,"max_object_bytes":limits.max_object_bytes,"max_resource_bytes":limits.max_resource_bytes,"max_descriptor_bytes":limits.max_descriptor_bytes,
            "max_transactions":limits.max_transactions,"max_branches":limits.max_branches})},
        "initial_input_generation_ms":initial_input_ms,"initial_commit_ms":initial_commit_ms,"authority_and_binding_setup_ms":authority_and_binding_setup_ms,
        "shared_resource_fixture_setup_ms":shared_resource_fixture_setup_ms,"initial_revision_attribution":"unattributed-draft",
        "input_and_preimage_preparation":summary(&preparation_ms),"signing_including_canonicalization_and_provider_verification":summary(&signing_ms),
        "full_realization_including_supplied_resource_revalidation":summary(&realization_ms),"full_retry_including_supplied_resource_revalidation":summary(&retry_ms),
        "unique_shared_resource_payload_bytes":SHARED_PAYLOAD_BYTES,"unique_resource_canonical_bytes":unique_resource_canonical_bytes,
        "package_resource_canonical_bytes_supplied_across_new_edits":unique_resource_canonical_bytes*EDITS,
        "package_resource_canonical_bytes_supplied_across_retries":unique_resource_canonical_bytes*RETRIES,
        "descriptor_canonical_bytes":descriptor_canonical_bytes,"verified_realization_logical_bytes":verification.as_ref().map(|report|report.realization_bytes),"verified_authority_logical_bytes":verification.as_ref().map(|report|report.authority_bytes),
        "verified_unique_resources":verification.as_ref().map(|report|report.edit_resources),"verified_descriptors":verification.as_ref().map(|report|report.edit_descriptors),"verified_realizations":verification.as_ref().map(|report|report.edit_realizations),
        "verified_native_revisions":verification.as_ref().map(|report|report.revisions),"verified_native_objects":verification.as_ref().map(|report|report.objects),"verified_native_object_bytes":verification.as_ref().map(|report|report.object_bytes),
        "verify_full_native_authority_and_realizations_ms":verification_ms,"backup_including_full_verification_ms":backup_ms,"restore_including_full_verification_ms":restore_ms,
        "restored_first_retry_with_cold_authority_cache_ms":restored_retry_ms,"backup_bytes":backup_bytes,"backup_snapshot":backup_snapshot,"initial_database_bytes":initial_database_bytes,"final_database_bytes":final_database_bytes,
        "restored_database_bytes":restored_database_bytes,"initial_values_preserved":true,"all_100_current_values_match_signed_edits":true,
        "retry_head_and_revision_preserved":true,"source_removed_before_restore":(!edits_only).then_some(true),"restored_signed_history_and_resources_match":(!edits_only).then_some(true),
        "linux_current_resident_kib":{"after_initial_load":rss_after_initial_kib,"after_signed_edits":rss_after_edits_kib},
        "scope":if edits_only{"synthetic signed local edits and point/history checks only; full verification, backup, restore and restored retry explicitly skipped; no V4 provider, semantic BIM/CAD, network, shared admission, or physical power-loss qualification"}else{"synthetic local signed opaque edits through independent host-trust coordination and source-deleted model backup/restore; profile3 uses legacy enrollment plus known in-memory public fixture key, not V4 credential lifecycle or native vault; no semantic BIM/CAD, network, shared quorum, protected credential-provider or physical power-loss qualification"}})
    );
    Ok(())
}
