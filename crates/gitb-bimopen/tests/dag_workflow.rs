// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
#![cfg(all(feature = "native", not(target_family = "wasm")))]
//! Real model parent edges, independent native result oracles and linear workspaces.
#[path = "support/incremental_workflow_fixtures.rs"]
mod fixtures;
use fixtures::{Fixture, WORKSPACE, base, element, import, tx};
use gitb_bimopen::{
    AdapterLimits, NativeSnapshot, RecordKey,
    merge::{MergeResolution, ResolutionChoice, apply_resolutions, plan_three_way},
    repository::load_snapshot,
    workflow::{
        self, FinalizeIntegration, ResolveIntegration,
        dag::{
            DagIntegrationLimits, DagIntegrationStatus, finalize_dag_integration as finalize,
            inspect_dag_integration as inspect, resolve_dag_integration as resolve,
            start_dag_integration as start,
        },
    },
};
use gitb_core::{MaintenanceLimits, Repository};

fn migrated(fixture: Fixture) -> Fixture {
    fixture
        .repository
        .upgrade_merge_dag(MaintenanceLimits::default())
        .unwrap();
    fixture
}
fn finish(
    fixture: &Fixture,
    choice: ResolutionChoice,
) -> (FinalizeIntegration, workflow::FinalizationReceipt) {
    let limits = DagIntegrationLimits::default();
    let begun = start(&fixture.repository, &fixture.start, limits).unwrap();
    let plan = inspect(&fixture.repository, WORKSPACE, limits).unwrap();
    assert_eq!(plan.metadata.profile, 3);
    let mut head = begun.revision;
    for (i, conflict) in plan.plan.conflicts.iter().enumerate() {
        head = resolve(
            &fixture.repository,
            &ResolveIntegration {
                workspace: WORKSPACE.into(),
                expected_head: head,
                conflict: conflict.id,
                choice,
                transaction: tx(20 + i as u128),
            },
            limits,
        )
        .unwrap()
        .revision;
    }
    let request = FinalizeIntegration {
        workspace: WORKSPACE.into(),
        expected_head: head,
        transaction: tx(50),
        allow_unvalidated: true,
        message: "Retain both integrated model parents".into(),
    };
    let receipt = finalize(&fixture.repository, &request, limits).unwrap();
    (request, receipt)
}
fn full_oracle(fixture: &Fixture, choice: ResolutionChoice) -> NativeSnapshot {
    let limits = AdapterLimits::default();
    let plan = plan_three_way(&fixture.base, &fixture.ours, &fixture.theirs, limits).unwrap();
    let resolutions: Vec<_> = plan
        .conflicts
        .iter()
        .map(|c| MergeResolution {
            conflict: c.id,
            choice,
        })
        .collect();
    apply_resolutions(
        &fixture.base,
        &fixture.ours,
        &fixture.theirs,
        &resolutions,
        limits,
    )
    .unwrap()
}

#[test]
fn legacy_pair_vectors_remain_exact() {
    let fixture = migrated(Fixture::mixed());
    let (_, receipt) = finish(&fixture, ResolutionChoice::Theirs);
    let mut archive = Vec::new();
    fixture
        .repository
        .write_backup(&mut archive, MaintenanceLimits::default())
        .unwrap();
    // Frozen from the retained handlers before atomic-service consolidation.
    assert_eq!(
        (
            receipt.target.revision.to_string(),
            receipt.workspace.revision.to_string(),
            gitb_core::ContentId::hash(&archive).to_string()
        ),
        (
            "cd2bfe661cf016b3b7c5c5bf96a516ed98621fa9dfffa09fa77b306c08f354c3".to_string(),
            "470db19860e10909b256c812b7b949ab24f15681d1fbd7473001640b4b50df68".to_string(),
            "62d58415531adfc1175c39d3aefbeb141177d81dac1bd4c3b3277701cbdbf42c".to_string()
        )
    );
}

#[test]
fn all_choices_preserve_true_parent_edges_and_match_complete_native_oracle() {
    for choice in [
        ResolutionChoice::Base,
        ResolutionChoice::Ours,
        ResolutionChoice::Theirs,
        ResolutionChoice::Delete,
    ] {
        let fixture = migrated(Fixture::mixed());
        let expected = full_oracle(&fixture, choice);
        let (request, result) = finish(&fixture, choice);
        let model = fixture
            .repository
            .bounded_revision_envelope(result.target.revision)
            .unwrap();
        assert!(model.is_merge());
        assert_eq!(model.parents(), &[fixture.start.ours, fixture.start.theirs]);
        assert!(
            fixture
                .repository
                .bounded_revision(result.target.revision)
                .is_err(),
            "linear API must not discard extra parents"
        );
        assert_eq!(
            fixture
                .repository
                .bounded_revision(result.workspace.revision)
                .unwrap()
                .parent,
            Some(request.expected_head)
        );
        assert_eq!(
            load_snapshot(
                &fixture.repository,
                result.target.revision,
                AdapterLimits::default()
            )
            .unwrap(),
            expected
        );
        assert!(
            fixture
                .repository
                .is_ancestor(
                    fixture.start.theirs,
                    result.target.revision,
                    Default::default()
                )
                .unwrap()
                .value
        );
        assert!(
            fixture
                .repository
                .is_ancestor(
                    fixture.start.ours,
                    result.target.revision,
                    Default::default()
                )
                .unwrap()
                .value
        );
        fixture
            .repository
            .verify(MaintenanceLimits::default())
            .unwrap();
    }
}

#[test]
fn unchanged_result_still_retains_two_distinct_histories_without_fake_model_change() {
    let baseline = base();
    let mut shared = baseline.clone();
    shared.records.insert(RecordKey::Element(7), element(7, 1));
    let fixture = migrated(Fixture::new(baseline, shared.clone(), shared));
    assert_ne!(fixture.start.ours, fixture.start.theirs);
    let (_, result) = finish(&fixture, ResolutionChoice::Theirs);
    let merged = fixture
        .repository
        .bounded_revision_envelope(result.target.revision)
        .unwrap();
    let ours = fixture
        .repository
        .bounded_revision_envelope(fixture.start.ours)
        .unwrap();
    assert_eq!(merged.root(), ours.root());
    assert_eq!(
        merged.parents(),
        &[fixture.start.ours, fixture.start.theirs]
    );
    assert_eq!(
        result.target.stats.objects_inserted, 1,
        "zero delta inserts only the merge revision"
    );
    assert_eq!(
        load_snapshot(
            &fixture.repository,
            result.target.revision,
            AdapterLimits::default()
        )
        .unwrap(),
        fixture.ours
    );
}

#[test]
fn explicit_migration_is_required_and_existing_linear_receipts_remain_exact() {
    let fixture = Fixture::mixed();
    let witness = fixture.witness();
    assert!(
        start(
            &fixture.repository,
            &fixture.start,
            DagIntegrationLimits::default()
        )
        .is_err()
    );
    assert_eq!(fixture.witness(), witness);
    let before = fixture
        .repository
        .bounded_revision(fixture.start.ours)
        .unwrap();
    let fixture = migrated(fixture);
    let after = fixture
        .repository
        .bounded_revision(fixture.start.ours)
        .unwrap();
    assert_eq!(before.request, after.request);
    assert_eq!(before.root, after.root);
    assert_eq!(before.parent, after.parent);
    assert!(fixture.repository.supports_merge_dag().unwrap());
}

#[test]
fn exact_finalization_after_new_head_returns_original_pair_without_rewinding() {
    let mut fixture = migrated(Fixture::mixed());
    let (request, first) = finish(&fixture, ResolutionChoice::Theirs);
    let mut later = load_snapshot(
        &fixture.repository,
        first.target.revision,
        AdapterLimits::default(),
    )
    .unwrap();
    later
        .records
        .insert(RecordKey::Meta("later".into()), vec![0, 255]);
    let later_id = import(
        &mut fixture.repository,
        &later,
        "main",
        80,
        Some(first.target.revision),
    );
    let witness = fixture.witness();
    let retry = finalize(
        &fixture.repository,
        &request,
        DagIntegrationLimits::default(),
    )
    .unwrap();
    assert!(retry.target.replayed && retry.workspace.replayed);
    assert_eq!(retry.target.revision, first.target.revision);
    assert_eq!(retry.workspace.revision, first.workspace.revision);
    assert_eq!(fixture.repository.head("main").unwrap(), Some(later_id));
    assert_eq!(fixture.witness(), witness);
    let state = inspect(
        &fixture.repository,
        WORKSPACE,
        DagIntegrationLimits::default(),
    )
    .unwrap();
    assert!(matches!(
        state.metadata.status,
        DagIntegrationStatus::Finalized(_)
    ));
    drop(fixture.repository);
    let reopened = Repository::open(&fixture.path).unwrap();
    assert_eq!(
        finalize(&reopened, &request, DagIntegrationLimits::default())
            .unwrap()
            .target
            .revision,
        first.target.revision
    );
    assert_eq!(reopened.head("main").unwrap(), Some(later_id));
}

#[test]
fn legacy_workflow_model_ancestry_follows_second_parent_but_workspaces_stay_linear() {
    let mut fixture = migrated(Fixture::mixed());
    let (_, result) = finish(&fixture, ResolutionChoice::Theirs);
    let mut request = fixture.start.clone();
    request.base = fixture.start.theirs;
    request.ours = result.target.revision;
    request.expected_target_head = result.target.revision;
    request.workspace = "integration/legacy-after-merge".into();
    request.transaction = tx(90);
    workflow::start_integration(&mut fixture.repository, &request, Default::default()).unwrap();
    assert_eq!(
        workflow::inspect_integration(&fixture.repository, &request.workspace, Default::default())
            .unwrap()
            .metadata
            .profile,
        1
    );
    request.workspace = "integration/incremental-after-merge".into();
    request.transaction = tx(91);
    workflow::incremental::start_incremental_integration(
        &fixture.repository,
        &request,
        Default::default(),
    )
    .unwrap();
    assert_eq!(
        workflow::incremental::inspect_incremental_integration(
            &fixture.repository,
            &request.workspace,
            Default::default()
        )
        .unwrap()
        .metadata
        .profile,
        2
    );
}

#[test]
fn hidden_merge_parent_on_typed_workspace_is_refused_even_when_generic_graph_is_valid() {
    let fixture = migrated(Fixture::mixed());
    let begun = start(&fixture.repository, &fixture.start, Default::default()).unwrap();
    let request = gitb_core::MergeCommitRequest {
        branch: WORKSPACE.into(),
        transaction: tx(110),
        expected_head: begun.revision,
        additional_parents: vec![fixture.start.theirs],
        changes: Vec::new(),
        message: "Attempt hidden typed-history parent".into(),
    };
    let proof = fixture
        .repository
        .prepare_merge_parents(
            request.expected_head,
            &request.additional_parents,
            Default::default(),
        )
        .unwrap();
    fixture.repository.commit_merge(&request, &proof).unwrap();
    fixture
        .repository
        .verify(MaintenanceLimits::default())
        .unwrap();
    assert!(inspect(&fixture.repository, WORKSPACE, Default::default()).is_err());
}

#[test]
fn stale_target_and_changed_retry_context_never_acknowledge_or_move_either_head() {
    let mut fixture = migrated(Fixture::mixed());
    let (request, result) = finish(&fixture, ResolutionChoice::Theirs);
    let mut changed = request.clone();
    changed.message.push_str(" changed");
    let stable = fixture.witness();
    assert!(finalize(&fixture.repository, &changed, Default::default()).is_err());
    assert_eq!(fixture.witness(), stable);
    assert_eq!(
        fixture.repository.head(WORKSPACE).unwrap(),
        Some(result.workspace.revision)
    );
    // A separate active workspace must not finalize over an independently
    // advanced target, even though the original exact source histories remain.
    let mut start_request = fixture.start.clone();
    start_request.workspace = "integration/stale-dag".into();
    start_request.target = "alternate".into();
    start_request.ours = fixture.start.theirs;
    start_request.theirs = fixture.start.ours;
    start_request.expected_target_head = start_request.ours;
    start_request.transaction = tx(120);
    let begun = start(&fixture.repository, &start_request, Default::default()).unwrap();
    let state = inspect(
        &fixture.repository,
        &start_request.workspace,
        Default::default(),
    )
    .unwrap();
    let mut head = begun.revision;
    for (i, c) in state.plan.conflicts.iter().enumerate() {
        head = resolve(
            &fixture.repository,
            &ResolveIntegration {
                workspace: start_request.workspace.clone(),
                expected_head: head,
                conflict: c.id,
                choice: ResolutionChoice::Ours,
                transaction: tx(121 + i as u128),
            },
            Default::default(),
        )
        .unwrap()
        .revision;
    }
    let mut later = fixture.theirs.clone();
    later
        .records
        .insert(RecordKey::Meta("external".into()), vec![1]);
    let latest = import(
        &mut fixture.repository,
        &later,
        "alternate",
        130,
        Some(start_request.ours),
    );
    let witness = fixture.witness();
    let attempted = FinalizeIntegration {
        workspace: start_request.workspace.clone(),
        expected_head: head,
        transaction: tx(131),
        allow_unvalidated: true,
        message: "Refuse stale DAG destination".into(),
    };
    assert!(finalize(&fixture.repository, &attempted, Default::default()).is_err());
    assert_eq!(fixture.repository.head("alternate").unwrap(), Some(latest));
    assert_eq!(
        fixture.repository.head(&start_request.workspace).unwrap(),
        Some(head)
    );
    assert_eq!(fixture.witness(), witness);
}

#[test]
fn source_deleted_backup_restore_preserves_model_dag_typed_state_and_original_retries() {
    let fixture = migrated(Fixture::mixed());
    let (request, result) = finish(&fixture, ResolutionChoice::Theirs);
    let expected = full_oracle(&fixture, ResolutionChoice::Theirs);
    let archive = fixture.directory.path().join("dag.backup");
    fixture
        .repository
        .export_backup(&archive, MaintenanceLimits::default())
        .unwrap();
    let Fixture {
        repository,
        path,
        directory,
        start: original,
        ..
    } = fixture;
    drop(repository);
    std::fs::remove_dir_all(&path).unwrap();
    let destination = directory.path().join("restored");
    Repository::restore_backup(&archive, &destination, None, MaintenanceLimits::default()).unwrap();
    let restored = Repository::open(&destination).unwrap();
    assert!(restored.supports_merge_dag().unwrap());
    assert_eq!(
        restored
            .bounded_revision_envelope(result.target.revision)
            .unwrap()
            .parents(),
        &[original.ours, original.theirs]
    );
    assert_eq!(
        load_snapshot(&restored, result.target.revision, AdapterLimits::default()).unwrap(),
        expected
    );
    let retried = finalize(&restored, &request, Default::default()).unwrap();
    assert_eq!(retried.target.revision, result.target.revision);
    assert_eq!(retried.workspace.revision, result.workspace.revision);
    assert!(retried.target.replayed && retried.workspace.replayed);
    let again = directory.path().join("again.backup");
    restored
        .export_backup(&again, MaintenanceLimits::default())
        .unwrap();
    assert_eq!(
        std::fs::read(archive).unwrap(),
        std::fs::read(again).unwrap()
    );
}

#[test]
fn candidate_commitment_binds_new_profile_exact_merge_request_and_every_parent() {
    use gitb_core::{Change, ContentId, MergeCommitRequest, RecordReadLimits};
    use sha2::{Digest, Sha256};
    use std::collections::BTreeMap;
    let fixture = migrated(Fixture::mixed());
    let (request, result) = finish(&fixture, ResolutionChoice::Theirs);
    let state = inspect(&fixture.repository, WORKSPACE, Default::default()).unwrap();
    let DagIntegrationStatus::Finalized(finalized) = &state.metadata.status else {
        panic!("expected finalized context")
    };
    let before: BTreeMap<_, _> = fixture
        .repository
        .records(fixture.start.ours, RecordReadLimits::default())
        .unwrap()
        .into_iter()
        .collect();
    let after: BTreeMap<_, _> = fixture
        .repository
        .records(result.target.revision, RecordReadLimits::default())
        .unwrap()
        .into_iter()
        .collect();
    let keys: std::collections::BTreeSet<_> = before.keys().chain(after.keys()).copied().collect();
    let changes = keys
        .into_iter()
        .filter(|key| before.get(key) != after.get(key))
        .map(|element| Change {
            element,
            expected: before.get(&element).map(|bytes| Repository::blob_id(bytes)),
            value: after.get(&element).cloned(),
        })
        .collect();
    let merge = MergeCommitRequest {
        branch: fixture.start.target.clone(),
        transaction: finalized.target_transaction,
        expected_head: fixture.start.ours,
        additional_parents: vec![fixture.start.theirs],
        changes,
        message: request.message.clone(),
    };
    let encoded = gitb_core::merge_commit::request_bytes(
        fixture.repository.project(),
        &merge,
        fixture.repository.draft_limits(),
    )
    .unwrap();
    let envelope = fixture
        .repository
        .bounded_revision_envelope(result.target.revision)
        .unwrap();
    assert_eq!(envelope.request(), ContentId::hash(&encoded));
    let mut hash = Sha256::new();
    hash.update(b"gitb/bimopen-dag-candidate/v3\0");
    hash.update(fixture.repository.project().as_bytes());
    hash.update(state.metadata.plan.as_bytes());
    hash.update(&encoded);
    assert_eq!(
        finalized.candidate_request,
        ContentId::from_bytes(hash.finalize().into())
    );
    let mut old_domain = Sha256::new();
    old_domain.update(b"gitb/bimopen-dag-candidate/v2\0");
    old_domain.update(fixture.repository.project().as_bytes());
    old_domain.update(state.metadata.plan.as_bytes());
    old_domain.update(&encoded);
    assert_ne!(
        finalized.candidate_request,
        ContentId::from_bytes(old_domain.finalize().into())
    );
    let stable = fixture.witness();
    let mut rebound = merge;
    rebound.additional_parents = vec![fixture.start.base];
    assert!(matches!(
        fixture.repository.retained_merge_receipt(&rebound),
        Err(gitb_core::Error::TransactionReused)
    ));
    assert!(
        fixture
            .repository
            .verify_merge_revision(
                result.target.revision,
                &rebound,
                fixture.repository.draft_limits()
            )
            .is_err()
    );
    assert_eq!(fixture.witness(), stable);
}

#[test]
fn preview_workspace_history_candidate_and_parent_quotas_refuse_before_publication() {
    let fixture = migrated(Fixture::mixed());
    let mut plan_limit = DagIntegrationLimits::default();
    plan_limit.preview.max_plan_bytes = 1;
    for limits in [
        plan_limit,
        DagIntegrationLimits {
            max_workspace_bytes: 1,
            ..Default::default()
        },
        DagIntegrationLimits {
            max_history_bytes: 1,
            ..Default::default()
        },
    ] {
        let witness = fixture.witness();
        assert!(start(&fixture.repository, &fixture.start, limits).is_err());
        assert_eq!(fixture.witness(), witness);
        assert!(matches!(
            fixture.repository.head(WORKSPACE),
            Err(gitb_core::Error::BranchMissing(_))
        ));
    }
    let begun = start(&fixture.repository, &fixture.start, Default::default()).unwrap();
    let state = inspect(&fixture.repository, WORKSPACE, Default::default()).unwrap();
    let resolution = ResolveIntegration {
        workspace: WORKSPACE.into(),
        expected_head: begun.revision,
        conflict: state.plan.conflicts[0].id,
        choice: ResolutionChoice::Theirs,
        transaction: tx(150),
    };
    for limits in [
        DagIntegrationLimits {
            max_workspace_records: 1,
            ..Default::default()
        },
        DagIntegrationLimits {
            max_ancestry: state.audit_steps,
            ..Default::default()
        },
        DagIntegrationLimits {
            max_history_bytes: state.audit_bytes,
            ..Default::default()
        },
    ] {
        let witness = fixture.witness();
        assert!(resolve(&fixture.repository, &resolution, limits).is_err());
        assert_eq!(
            fixture.repository.head(WORKSPACE).unwrap(),
            Some(begun.revision)
        );
        assert_eq!(fixture.witness(), witness);
    }
    let mut head = begun.revision;
    for (i, conflict) in state.plan.conflicts.iter().enumerate() {
        head = resolve(
            &fixture.repository,
            &ResolveIntegration {
                workspace: WORKSPACE.into(),
                expected_head: head,
                conflict: conflict.id,
                choice: ResolutionChoice::Theirs,
                transaction: tx(160 + i as u128),
            },
            Default::default(),
        )
        .unwrap()
        .revision;
    }
    let request = FinalizeIntegration {
        workspace: WORKSPACE.into(),
        expected_head: head,
        transaction: tx(180),
        allow_unvalidated: true,
        message: "Quota-bound DAG publication".into(),
    };
    let mut candidate = DagIntegrationLimits::default();
    candidate.preview.max_candidate_bytes = 1;
    let diagnostic = inspect(&fixture.repository, WORKSPACE, candidate).unwrap();
    assert!(!diagnostic.candidate_available && diagnostic.candidate_error.is_some());
    let mut closure = DagIntegrationLimits::default();
    closure.parents.closure.max_objects = 1;
    for limits in [candidate, closure] {
        let witness = fixture.witness();
        assert!(finalize(&fixture.repository, &request, limits).is_err());
        assert_eq!(
            fixture.repository.head("main").unwrap(),
            Some(fixture.start.ours)
        );
        assert_eq!(fixture.repository.head(WORKSPACE).unwrap(), Some(head));
        assert_eq!(fixture.witness(), witness);
    }
    // Failed quota attempts must not consume either transaction identity.
    let result = finalize(&fixture.repository, &request, Default::default()).unwrap();
    assert!(!result.target.replayed && !result.workspace.replayed);
}
