// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
#![cfg(all(feature = "native", not(target_family = "wasm")))]
//! Differential whole-record integration and retained paired-publication safety.
#[path = "support/incremental_workflow_fixtures.rs"]
mod fixtures;
use fixtures::{Fixture, HIGH, WORKSPACE, base, element, import, tx};
use gitb_bimopen::{
    AdapterLimits, NativeSnapshot, RecordKey,
    delta_merge::DeltaMergePlan,
    merge::{
        ConflictKind, MergeKey, MergePlan, MergeResolution, ResolutionChoice, apply_resolutions,
        plan_three_way,
    },
    native,
    repository::load_snapshot,
    workflow::{
        FinalizeIntegration, ResolveIntegration,
        incremental::{
            IncrementalIntegrationLimits, IncrementalIntegrationStatus,
            finalize_incremental_integration as finalize,
            inspect_incremental_integration as inspect, resolve_incremental_integration as resolve,
            start_incremental_integration as start,
        },
    },
};
use gitb_core::{ContentId, Limits, MaintenanceLimits, Repository};
use std::fs;

fn final_request(head: ContentId) -> FinalizeIntegration {
    FinalizeIntegration {
        workspace: WORKSPACE.into(),
        expected_head: head,
        transaction: tx(50),
        allow_unvalidated: true,
        message: "Explicit incremental whole-record integration".into(),
    }
}

#[test]
fn linear_pair_vectors_remain_exact() {
    for (index, choice) in [ResolutionChoice::Ours, ResolutionChoice::Theirs]
        .into_iter()
        .enumerate()
    {
        let f = Fixture::mixed();
        let limits = IncrementalIntegrationLimits::default();
        let begun = start(&f.repository, &f.start, limits).unwrap();
        let (head, _) = decide_all(&f, begun.revision, choice, limits);
        let result = finalize(&f.repository, &final_request(head), limits).unwrap();
        let model = f
            .repository
            .bounded_revision_envelope(result.target.revision)
            .unwrap();
        assert_eq!(model.parents(), &[f.start.ours]);
        let mut archive = Vec::new();
        f.repository
            .write_backup(&mut archive, MaintenanceLimits::default())
            .unwrap();
        // Frozen from the original handlers before shared-writer consolidation.
        let expected = [
            (
                "39ac604f56b9deb2828cd51f6c9487309d12dabdab0858b017ee0235e5fa771d",
                "c4534d1ca7b0d99bfd0b795d406442522c038c5c71a8818c59990634c2b674e8",
                "731a1cbbe242a3d4081164ac4710dc2ceef45cda26346d839ad944d5956cb141",
            ),
            (
                "3f2900af9cabd5b387b394d0520a1caa2a9695efc9914bc00d708f6dc7216751",
                "571f11ad9f2ce8f829cc6e7e45cfc26120a08f22b3e3d09dd15c6b4c3d138bc7",
                "519ff672742718278969372d7ab19d180d462ad0ee8dfcff724e48d63c098f65",
            ),
        ];
        let actual = (
            result.target.revision.to_string(),
            result.workspace.revision.to_string(),
            ContentId::hash(&archive).to_string(),
        );
        assert_eq!(
            (actual.0.as_str(), actual.1.as_str(), actual.2.as_str()),
            expected[index]
        );
    }
}
fn assert_plan_equivalent(actual: &DeltaMergePlan, expected: &MergePlan) {
    assert_eq!(actual.profile, 2);
    assert!(!actual.semantically_validated);
    assert_ne!(
        actual.id, expected.id,
        "distinct profiles retain distinct commitments"
    );
    assert_eq!(actual.automatic_changes, expected.automatic_changes);
    assert_eq!(actual.conflicts.len(), expected.conflicts.len());
    for conflict in &actual.conflicts {
        let original = expected
            .conflicts
            .iter()
            .find(|other| other.key == conflict.key)
            .unwrap();
        assert_eq!(conflict.kind, original.kind);
        assert_eq!(conflict.base, original.base);
        assert_eq!(conflict.ours, original.ours);
        assert_eq!(conflict.theirs, original.theirs);
        assert_ne!(conflict.id, original.id);
    }
}
fn decide_all(
    fixture: &Fixture,
    initial: ContentId,
    choice: ResolutionChoice,
    limits: IncrementalIntegrationLimits,
) -> (ContentId, Vec<ResolveIntegration>) {
    let plan = inspect(&fixture.repository, WORKSPACE, limits)
        .unwrap()
        .plan;
    let mut head = initial;
    let mut requests = Vec::new();
    for (index, conflict) in plan.conflicts.iter().enumerate() {
        let request = ResolveIntegration {
            workspace: WORKSPACE.into(),
            expected_head: head,
            conflict: conflict.id,
            choice,
            transaction: tx(20 + index as u128),
        };
        head = resolve(&fixture.repository, &request, limits)
            .unwrap()
            .revision;
        requests.push(request);
    }
    (head, requests)
}
fn oracle(fixture: &Fixture, choice: ResolutionChoice) -> NativeSnapshot {
    let plan = plan_three_way(
        &fixture.base,
        &fixture.ours,
        &fixture.theirs,
        AdapterLimits::default(),
    )
    .unwrap();
    let choices: Vec<_> = plan
        .conflicts
        .iter()
        .map(|conflict| MergeResolution {
            conflict: conflict.id,
            choice,
        })
        .collect();
    apply_resolutions(
        &fixture.base,
        &fixture.ours,
        &fixture.theirs,
        &choices,
        AdapterLimits::default(),
    )
    .unwrap()
}

#[test]
fn mixed_namespaces_and_all_resolution_choices_match_full_planner_and_native_oracle() {
    for choice in [
        ResolutionChoice::Base,
        ResolutionChoice::Ours,
        ResolutionChoice::Theirs,
        ResolutionChoice::Delete,
    ] {
        let fixture = Fixture::mixed();
        let limits = IncrementalIntegrationLimits::default();
        let expected_plan = plan_three_way(
            &fixture.base,
            &fixture.ours,
            &fixture.theirs,
            AdapterLimits::default(),
        )
        .unwrap();
        let begun = start(&fixture.repository, &fixture.start, limits).unwrap();
        let initial = inspect(&fixture.repository, WORKSPACE, limits).unwrap();
        assert_eq!(initial.metadata.profile, 2);
        assert_eq!(
            (initial.plan.base, initial.plan.ours, initial.plan.theirs),
            (fixture.start.base, fixture.start.ours, fixture.start.theirs)
        );
        assert_plan_equivalent(&initial.plan, &expected_plan);
        assert!(
            initial
                .plan
                .conflicts
                .iter()
                .any(|conflict| conflict.key == MergeKey::Element(101)
                    && conflict.kind == ConflictKind::ConcurrentAdd)
        );
        let (head, _) = decide_all(&fixture, begun.revision, choice, limits);
        let resolved = inspect(&fixture.repository, WORKSPACE, limits).unwrap();
        assert_eq!(resolved.unresolved, 0);
        assert!(resolved.candidate_available);
        let expected = oracle(&fixture, choice);
        let result = finalize(&fixture.repository, &final_request(head), limits).unwrap();
        assert!(!result.semantically_validated);
        let actual = load_snapshot(
            &fixture.repository,
            result.target.revision,
            AdapterLimits::default(),
        )
        .unwrap();
        assert_eq!(actual, expected);
        let exported = fixture.directory.path().join("integrated.bimopen");
        native::write_new(&actual, &exported, AdapterLimits::default()).unwrap();
        assert_eq!(
            native::read_exported_copy(&exported, AdapterLimits::default()).unwrap(),
            expected
        );
        assert_eq!(
            fixture
                .repository
                .revision(result.target.revision)
                .unwrap()
                .parent,
            Some(fixture.start.ours)
        );
        assert_eq!(
            fixture
                .repository
                .revision(result.workspace.revision)
                .unwrap()
                .parent,
            Some(head)
        );
    }
}

#[test]
fn competing_element_type_view_moves_and_endpoint_order_match_full_record_choices() {
    let placements = [
        RecordKey::Element(HIGH),
        RecordKey::Type(HIGH),
        RecordKey::View(HIGH),
    ];
    for original in 0..3 {
        for swapped in [false, true] {
            let mut baseline = base();
            baseline.records.remove(&RecordKey::Type(HIGH));
            baseline
                .records
                .insert(placements[original].clone(), element(HIGH, 0));
            let mut ours = baseline.clone();
            let mut theirs = baseline.clone();
            ours.records.remove(&placements[original]);
            theirs.records.remove(&placements[original]);
            ours.records
                .insert(placements[(original + 1) % 3].clone(), element(HIGH, 1));
            theirs
                .records
                .insert(placements[(original + 2) % 3].clone(), element(HIGH, 2));
            if swapped {
                std::mem::swap(&mut ours, &mut theirs);
            }
            let fixture = Fixture::new(baseline, ours, theirs);
            let limits = IncrementalIntegrationLimits::default();
            let begun = start(&fixture.repository, &fixture.start, limits).unwrap();
            let inspected = inspect(&fixture.repository, WORKSPACE, limits).unwrap();
            let full = plan_three_way(
                &fixture.base,
                &fixture.ours,
                &fixture.theirs,
                AdapterLimits::default(),
            )
            .unwrap();
            assert_plan_equivalent(&inspected.plan, &full);
            assert_eq!(inspected.plan.conflicts.len(), 1);
            assert_eq!(inspected.plan.conflicts[0].kind, ConflictKind::Placement);
            let (head, _) = decide_all(&fixture, begun.revision, ResolutionChoice::Theirs, limits);
            let result = finalize(&fixture.repository, &final_request(head), limits).unwrap();
            assert_eq!(
                load_snapshot(
                    &fixture.repository,
                    result.target.revision,
                    AdapterLimits::default()
                )
                .unwrap(),
                oracle(&fixture, ResolutionChoice::Theirs)
            );
        }
    }
}

#[test]
fn unchanged_hidden_journals_tombstones_and_headers_refuse_clean_incremental_integration() {
    for journal in [
        (RecordKey::Journal(7), Vec::new()),
        (RecordKey::Journal(7), element(7, 3)),
        (RecordKey::Meta("journal_header".into()), vec![0x80]),
    ] {
        let mut baseline = base();
        baseline.records.insert(journal.0, journal.1);
        let mut ours = baseline.clone();
        let mut theirs = baseline.clone();
        ours.records.insert(RecordKey::Element(7), element(7, 1));
        theirs.records.insert(RecordKey::Element(7), element(7, 2));
        let fixture = Fixture::new(baseline, ours, theirs);
        let stable = fixture.witness();
        assert!(
            start(
                &fixture.repository,
                &fixture.start,
                IncrementalIntegrationLimits::default()
            )
            .is_err()
        );
        assert_eq!(
            fixture.repository.head("main").unwrap(),
            Some(fixture.start.ours)
        );
        assert_eq!(fixture.witness(), stable);
    }
    let baseline = base();
    let ours = baseline.clone();
    let mut theirs = baseline.clone();
    theirs.records.insert(RecordKey::Journal(99), Vec::new());
    let fixture = Fixture::new(baseline, ours, theirs);
    let stable = fixture.witness();
    assert!(
        start(
            &fixture.repository,
            &fixture.start,
            IncrementalIntegrationLimits::default()
        )
        .is_err()
    );
    assert_eq!(fixture.witness(), stable);
}

#[test]
fn invalid_header_resolution_remains_inspectable_and_repairable_without_target_publication() {
    let baseline = base();
    let mut ours = baseline.clone();
    let mut theirs = baseline.clone();
    ours.records
        .insert(RecordKey::Meta("header".into()), vec![0x81, 0xa1, b'x', 2]);
    theirs
        .records
        .insert(RecordKey::Meta("header".into()), vec![0x81, 0xa1, b'x', 3]);
    let fixture = Fixture::new(baseline, ours, theirs);
    let limits = IncrementalIntegrationLimits::default();
    let begun = start(&fixture.repository, &fixture.start, limits).unwrap();
    let conflict = inspect(&fixture.repository, WORKSPACE, limits)
        .unwrap()
        .plan
        .conflicts[0]
        .id;
    let remove = ResolveIntegration {
        workspace: WORKSPACE.into(),
        expected_head: begun.revision,
        conflict,
        choice: ResolutionChoice::Delete,
        transaction: tx(20),
    };
    let removed = resolve(&fixture.repository, &remove, limits).unwrap();
    let invalid = inspect(&fixture.repository, WORKSPACE, limits).unwrap();
    assert_eq!(invalid.unresolved, 0);
    assert!(!invalid.candidate_available);
    assert!(invalid.candidate_error.is_some());
    let stable = fixture.witness();
    assert!(
        finalize(
            &fixture.repository,
            &final_request(removed.revision),
            limits
        )
        .is_err()
    );
    assert_eq!(
        fixture.repository.head("main").unwrap(),
        Some(fixture.start.ours)
    );
    assert_eq!(
        fixture.repository.head(WORKSPACE).unwrap(),
        Some(removed.revision)
    );
    assert_eq!(fixture.witness(), stable);
    let repair = ResolveIntegration {
        expected_head: removed.revision,
        choice: ResolutionChoice::Theirs,
        transaction: tx(21),
        ..remove
    };
    let repaired = resolve(&fixture.repository, &repair, limits).unwrap();
    let result = finalize(
        &fixture.repository,
        &final_request(repaired.revision),
        limits,
    )
    .unwrap();
    assert_eq!(
        load_snapshot(
            &fixture.repository,
            result.target.revision,
            AdapterLimits::default()
        )
        .unwrap(),
        fixture.theirs
    );
}

#[test]
fn individually_valid_endpoints_cannot_publish_an_over_quota_combined_candidate() {
    let baseline = base();
    let mut ours = baseline.clone();
    let mut theirs = baseline.clone();
    ours.records.insert(RecordKey::Family(100), vec![0]);
    theirs.records.insert(RecordKey::Family(101), vec![255]);
    let fixture = Fixture::new(baseline, ours, theirs);
    let mut limits = IncrementalIntegrationLimits::default();
    limits.session.adapter.max_records = fixture.base.records.len() + 1;
    let begun = start(&fixture.repository, &fixture.start, limits).unwrap();
    let inspected = inspect(&fixture.repository, WORKSPACE, limits).unwrap();
    assert_eq!(inspected.unresolved, 0);
    assert!(!inspected.candidate_available);
    let stable = fixture.witness();
    assert!(finalize(&fixture.repository, &final_request(begun.revision), limits).is_err());
    assert_eq!(
        fixture.repository.head("main").unwrap(),
        Some(fixture.start.ours)
    );
    assert_eq!(
        fixture.repository.head(WORKSPACE).unwrap(),
        Some(begun.revision)
    );
    assert_eq!(fixture.witness(), stable);
}

#[test]
fn unresolved_choices_and_missing_unvalidated_opt_in_never_publish_a_model_result() {
    let fixture = Fixture::mixed();
    let limits = IncrementalIntegrationLimits::default();
    let begun = start(&fixture.repository, &fixture.start, limits).unwrap();
    let stable = fixture.witness();
    assert!(finalize(&fixture.repository, &final_request(begun.revision), limits).is_err());
    assert_eq!(fixture.witness(), stable);
    let (head, _) = decide_all(&fixture, begun.revision, ResolutionChoice::Ours, limits);
    let stable = fixture.witness();
    let mut request = final_request(head);
    request.allow_unvalidated = false;
    assert!(finalize(&fixture.repository, &request, limits).is_err());
    assert_eq!(
        fixture.repository.head("main").unwrap(),
        Some(fixture.start.ours)
    );
    assert_eq!(fixture.repository.head(WORKSPACE).unwrap(), Some(head));
    assert_eq!(fixture.witness(), stable);
}

#[test]
fn stale_workspace_and_target_heads_preserve_both_sides_of_the_pair() {
    for stale_target in [false, true] {
        let mut fixture = Fixture::mixed();
        let limits = IncrementalIntegrationLimits::default();
        let begun = start(&fixture.repository, &fixture.start, limits).unwrap();
        let (head, requests) =
            decide_all(&fixture, begun.revision, ResolutionChoice::Theirs, limits);
        let request = final_request(head);
        let mut target = fixture.start.ours;
        let mut workspace = head;
        if stale_target {
            let mut later = fixture.ours.clone();
            later.records.insert(RecordKey::Family(8), vec![3]);
            target = import(&mut fixture.repository, &later, "main", 70, Some(target));
        } else {
            let previous = &requests[0];
            workspace = resolve(
                &fixture.repository,
                &ResolveIntegration {
                    expected_head: head,
                    choice: ResolutionChoice::Ours,
                    transaction: tx(70),
                    ..previous.clone()
                },
                limits,
            )
            .unwrap()
            .revision;
        }
        let stable = fixture.witness();
        assert!(finalize(&fixture.repository, &request, limits).is_err());
        assert_eq!(fixture.repository.head("main").unwrap(), Some(target));
        assert_eq!(fixture.repository.head(WORKSPACE).unwrap(), Some(workspace));
        assert_eq!(fixture.witness(), stable);
    }
}

#[test]
fn configured_native_value_cap_failure_does_not_partially_publish_target_or_completion() {
    let mut fixture = Fixture::mixed();
    let limits = IncrementalIntegrationLimits::default();
    let begun = start(&fixture.repository, &fixture.start, limits).unwrap();
    let (head, _) = decide_all(&fixture, begun.revision, ResolutionChoice::Theirs, limits);
    fixture
        .repository
        .set_limits(Limits {
            max_value_bytes: 256,
            ..fixture.repository.draft_limits()
        })
        .unwrap();
    let stable = fixture.witness();
    assert!(finalize(&fixture.repository, &final_request(head), limits).is_err());
    assert_eq!(
        fixture.repository.head("main").unwrap(),
        Some(fixture.start.ours)
    );
    assert_eq!(fixture.repository.head(WORKSPACE).unwrap(), Some(head));
    assert_eq!(fixture.witness(), stable);
}

#[test]
fn profile_upgrade_prevents_new_incremental_operations_and_does_not_rewrite_workspace() {
    let fixture = Fixture::mixed();
    let limits = IncrementalIntegrationLimits::default();
    let begun = start(&fixture.repository, &fixture.start, limits).unwrap();
    fixture.repository.enable_authority_journal().unwrap();
    let stable = fixture.witness();
    assert!(inspect(&fixture.repository, WORKSPACE, limits).is_err());
    assert!(finalize(&fixture.repository, &final_request(begun.revision), limits).is_err());
    assert_eq!(
        fixture.repository.head("main").unwrap(),
        Some(fixture.start.ours)
    );
    assert_eq!(
        fixture.repository.head(WORKSPACE).unwrap(),
        Some(begun.revision)
    );
    assert_eq!(fixture.witness(), stable);
}

#[test]
fn historical_start_resolve_finalize_retries_after_reopen_never_rewind_a_later_target() {
    let mut fixture = Fixture::mixed();
    let limits = IncrementalIntegrationLimits::default();
    let begun = start(&fixture.repository, &fixture.start, limits).unwrap();
    let (head, requests) = decide_all(&fixture, begun.revision, ResolutionChoice::Theirs, limits);
    let request = final_request(head);
    let result = finalize(&fixture.repository, &request, limits).unwrap();
    let mut later = oracle(&fixture, ResolutionChoice::Theirs);
    later
        .records
        .insert(RecordKey::Family(404), vec![0xc1, 255]);
    let latest = import(
        &mut fixture.repository,
        &later,
        "main",
        70,
        Some(result.target.revision),
    );
    let stable = fixture.witness();
    let Fixture {
        repository,
        path,
        directory,
        start: start_request,
        ..
    } = fixture;
    drop(repository);
    let reopened = Repository::open(&path).unwrap();
    let replayed_start = start(&reopened, &start_request, limits).unwrap();
    assert!(replayed_start.replayed);
    assert_eq!(replayed_start.revision, begun.revision);
    for original in requests {
        assert!(resolve(&reopened, &original, limits).unwrap().replayed);
    }
    let replay = finalize(&reopened, &request, limits).unwrap();
    assert!(replay.target.replayed && replay.workspace.replayed);
    assert_eq!(replay.target.revision, result.target.revision);
    assert_eq!(replay.workspace.revision, result.workspace.revision);
    assert_eq!(reopened.head("main").unwrap(), Some(latest));
    assert_eq!(
        reopened.head(WORKSPACE).unwrap(),
        Some(result.workspace.revision)
    );
    assert_eq!(
        ContentId::hash(&fs::read(path.join(".gitb-storage/witness.json")).unwrap()),
        stable
    );
    let mut changed = request;
    changed.message.push('!');
    assert!(finalize(&reopened, &changed, limits).is_err());
    assert!(matches!(
        inspect(&reopened, WORKSPACE, limits)
            .unwrap()
            .metadata
            .status,
        IncrementalIntegrationStatus::Finalized(_)
    ));
    drop(reopened);
    drop(directory);
}

#[test]
fn complete_backup_source_deleted_restore_retains_both_workflow_profiles_and_exact_retries() {
    let mut fixture = Fixture::mixed();
    let limits = IncrementalIntegrationLimits::default();
    let begun = start(&fixture.repository, &fixture.start, limits).unwrap();
    let (head, _) = decide_all(&fixture, begun.revision, ResolutionChoice::Theirs, limits);
    let request = final_request(head);
    let result = finalize(&fixture.repository, &request, limits).unwrap();
    let expected = oracle(&fixture, ResolutionChoice::Theirs);
    // Retain an independent legacy-profile workspace over the original inputs.
    let mut old_request = fixture.start.clone();
    old_request.workspace = "integration/profile-one".into();
    old_request.transaction = tx(80);
    old_request.target = "alternate".into();
    old_request.ours = fixture.start.theirs;
    old_request.theirs = fixture.start.ours;
    old_request.expected_target_head = old_request.ours;
    gitb_bimopen::workflow::start_integration(
        &mut fixture.repository,
        &old_request,
        gitb_bimopen::workflow::IntegrationLimits::default(),
    )
    .unwrap();
    let archive = fixture.directory.path().join("retained.backup");
    fixture
        .repository
        .export_backup(&archive, MaintenanceLimits::default())
        .unwrap();
    let Fixture {
        repository,
        path,
        directory,
        start: start_request,
        ..
    } = fixture;
    drop(repository);
    fs::remove_dir_all(&path).unwrap();
    let destination = directory.path().join("restored");
    Repository::restore_backup(&archive, &destination, None, MaintenanceLimits::default()).unwrap();
    let restored = Repository::open(&destination).unwrap();
    let state = inspect(&restored, WORKSPACE, limits).unwrap();
    assert!(matches!(
        state.metadata.status,
        IncrementalIntegrationStatus::Finalized(_)
    ));
    assert_eq!(state.metadata.base, start_request.base);
    assert_eq!(
        load_snapshot(&restored, result.target.revision, AdapterLimits::default()).unwrap(),
        expected
    );
    for revision in [start_request.base, start_request.ours, start_request.theirs] {
        load_snapshot(&restored, revision, AdapterLimits::default()).unwrap();
    }
    gitb_bimopen::workflow::inspect_integration(
        &restored,
        "integration/profile-one",
        gitb_bimopen::workflow::IntegrationLimits::default(),
    )
    .unwrap();
    let replay = finalize(&restored, &request, limits).unwrap();
    assert!(replay.target.replayed && replay.workspace.replayed);
    assert_eq!(replay.target.revision, result.target.revision);
    let again = directory.path().join("again.backup");
    restored
        .export_backup(&again, MaintenanceLimits::default())
        .unwrap();
    assert_eq!(fs::read(archive).unwrap(), fs::read(again).unwrap());
}

#[test]
fn equal_endpoints_still_retain_explicit_integration_provenance_without_changing_native_rows() {
    let baseline = base();
    let fixture = Fixture::new(baseline.clone(), baseline.clone(), baseline.clone());
    let limits = IncrementalIntegrationLimits::default();
    let begun = start(&fixture.repository, &fixture.start, limits).unwrap();
    let state = inspect(&fixture.repository, WORKSPACE, limits).unwrap();
    assert!(state.plan.conflicts.is_empty());
    assert_eq!(state.unresolved, 0);
    let result = finalize(&fixture.repository, &final_request(begun.revision), limits).unwrap();
    assert_ne!(result.target.revision, fixture.start.ours);
    assert_eq!(
        fixture
            .repository
            .revision(result.target.revision)
            .unwrap()
            .root,
        fixture
            .repository
            .revision(fixture.start.ours)
            .unwrap()
            .root
    );
    assert_eq!(
        load_snapshot(
            &fixture.repository,
            result.target.revision,
            AdapterLimits::default()
        )
        .unwrap(),
        baseline
    );
}

#[test]
fn reusable_session_rejects_wrong_base_and_target_context_without_publication() {
    use gitb_bimopen::workflow::incremental::IncrementalIntegrationSession;
    let fixture = Fixture::mixed();
    let stable = fixture.witness();
    let integration = IncrementalIntegrationSession::open(
        &fixture.repository,
        "main".into(),
        fixture.start.base,
        IncrementalIntegrationLimits::default(),
    )
    .unwrap();
    let mut wrong = fixture.start.clone();
    wrong.base = fixture.start.ours;
    assert!(integration.start(&wrong).is_err());
    wrong = fixture.start.clone();
    wrong.target = "alternate".into();
    assert!(integration.start(&wrong).is_err());
    assert_eq!(
        fixture.repository.head("main").unwrap(),
        Some(fixture.start.ours)
    );
    assert_eq!(
        fixture.repository.head("alternate").unwrap(),
        Some(fixture.start.theirs)
    );
    assert_eq!(fixture.witness(), stable);
    let begun = integration.start(&fixture.start).unwrap();
    let other = IncrementalIntegrationSession::open(
        &fixture.repository,
        "alternate".into(),
        fixture.start.base,
        IncrementalIntegrationLimits::default(),
    )
    .unwrap();
    let stable = fixture.witness();
    assert!(other.inspect(WORKSPACE).is_err());
    assert!(other.finalize(&final_request(begun.revision)).is_err());
    let different_base = IncrementalIntegrationSession::open(
        &fixture.repository,
        "main".into(),
        fixture.start.ours,
        IncrementalIntegrationLimits::default(),
    )
    .unwrap();
    assert!(different_base.inspect(WORKSPACE).is_err());
    assert_eq!(
        fixture.repository.head(WORKSPACE).unwrap(),
        Some(begun.revision)
    );
    assert_eq!(fixture.witness(), stable);
}

#[test]
fn reusable_session_handles_multiple_workspaces_but_preserves_stale_target_guards() {
    use gitb_bimopen::workflow::incremental::IncrementalIntegrationSession;
    let fixture = Fixture::mixed();
    let limits = IncrementalIntegrationLimits::default();
    let integration = IncrementalIntegrationSession::open(
        &fixture.repository,
        "main".into(),
        fixture.start.base,
        limits,
    )
    .unwrap();
    let first = integration.start(&fixture.start).unwrap();
    let mut second_start = fixture.start.clone();
    second_start.workspace = "integration/second".into();
    second_start.transaction = tx(11);
    let second = integration.start(&second_start).unwrap();
    let mut heads = [first.revision, second.revision];
    let mut all_requests = Vec::new();
    for (which, workspace) in [WORKSPACE, "integration/second"].into_iter().enumerate() {
        let plan = integration.inspect(workspace).unwrap().plan;
        for (index, conflict) in plan.conflicts.iter().enumerate() {
            let request = ResolveIntegration {
                workspace: workspace.into(),
                expected_head: heads[which],
                conflict: conflict.id,
                choice: ResolutionChoice::Theirs,
                transaction: tx(100 + which as u128 * 20 + index as u128),
            };
            heads[which] = integration.resolve(&request).unwrap().revision;
            all_requests.push(request);
        }
        assert_eq!(integration.inspect(workspace).unwrap().unresolved, 0);
    }
    let first_final = final_request(heads[0]);
    let result = integration.finalize(&first_final).unwrap();
    let stable = fixture.witness();
    let second_final = FinalizeIntegration {
        workspace: "integration/second".into(),
        expected_head: heads[1],
        transaction: tx(60),
        ..first_final.clone()
    };
    assert!(integration.finalize(&second_final).is_err());
    assert_eq!(
        fixture.repository.head("main").unwrap(),
        Some(result.target.revision)
    );
    assert_eq!(
        fixture.repository.head("integration/second").unwrap(),
        Some(heads[1])
    );
    assert_eq!(fixture.witness(), stable);
    assert!(integration.start(&fixture.start).unwrap().replayed);
    let retry = integration.start(&second_start).unwrap();
    assert!(retry.replayed);
    assert_eq!(retry.revision, second.revision);
    for request in all_requests {
        assert!(integration.resolve(&request).unwrap().replayed);
    }
    let repeated = integration.finalize(&first_final).unwrap();
    assert!(repeated.target.replayed && repeated.workspace.replayed);
    assert_eq!(repeated.target.revision, result.target.revision);
    assert_eq!(fixture.witness(), stable);
}

#[test]
fn reusable_session_returns_original_success_after_an_external_native_publisher_advances() {
    use gitb_bimopen::{
        repository::session::{NativeBatch, NativeEditSession, NativeRecordChange, SessionLimits},
        workflow::incremental::IncrementalIntegrationSession,
    };
    let fixture = Fixture::mixed();
    let limits = IncrementalIntegrationLimits::default();
    let integration = IncrementalIntegrationSession::open(
        &fixture.repository,
        "main".into(),
        fixture.start.base,
        limits,
    )
    .unwrap();
    let begun = integration.start(&fixture.start).unwrap();
    let conflicts = integration.inspect(WORKSPACE).unwrap().plan.conflicts;
    let mut head = begun.revision;
    let mut decisions = Vec::new();
    for (index, conflict) in conflicts.iter().enumerate() {
        let request = ResolveIntegration {
            workspace: WORKSPACE.into(),
            expected_head: head,
            conflict: conflict.id,
            choice: ResolutionChoice::Theirs,
            transaction: tx(20 + index as u128),
        };
        head = integration.resolve(&request).unwrap().revision;
        decisions.push(request);
    }
    let request = final_request(head);
    let result = integration.finalize(&request).unwrap();
    let mut publisher = NativeEditSession::open(
        &fixture.repository,
        "main".into(),
        result.target.revision,
        SessionLimits::default(),
    )
    .unwrap();
    let key = RecordKey::Family(8);
    let prior = publisher.read_record(&key, 1024).unwrap().unwrap();
    let publication = publisher
        .prepare(NativeBatch {
            projection: 1,
            native_version: 2,
            project: fixture.repository.project(),
            branch: "main".into(),
            expected_head: result.target.revision,
            transaction: tx(90),
            message: "Independent publisher after integration".into(),
            changes: vec![NativeRecordChange {
                key,
                expected_record: Some(prior.expected_record),
                replacement: Some(vec![0, 255, 0xc1]),
            }],
        })
        .unwrap();
    let latest = publisher.commit(&publication).unwrap().receipt.revision;
    assert_ne!(latest, result.target.revision);
    let stable = fixture.witness();
    assert!(integration.start(&fixture.start).unwrap().replayed);
    for decision in decisions {
        assert!(integration.resolve(&decision).unwrap().replayed);
    }
    let replay = integration.finalize(&request).unwrap();
    assert!(replay.target.replayed && replay.workspace.replayed);
    assert_eq!(replay.target.revision, result.target.revision);
    assert_eq!(fixture.repository.head("main").unwrap(), Some(latest));
    assert_eq!(
        fixture.repository.head(WORKSPACE).unwrap(),
        Some(result.workspace.revision)
    );
    assert_eq!(fixture.witness(), stable);
    assert_eq!(publisher.baseline().revision, latest);
}

#[test]
fn unchanged_large_opaque_resource_does_not_enter_bounded_integration_staging() {
    use gitb_bimopen::workflow::incremental::IncrementalIntegrationSession;
    let mut baseline = base();
    let blob = RecordKey::Blob(vec![255, 0, 255, 128]);
    baseline.records.insert(blob.clone(), vec![0xc1; 1 << 20]);
    let mut ours = baseline.clone();
    let mut theirs = baseline.clone();
    ours.records.insert(RecordKey::Element(7), element(7, 1));
    theirs.records.insert(RecordKey::Family(8), vec![0, 255]);
    let fixture = Fixture::new(baseline, ours, theirs);
    let mut limits = IncrementalIntegrationLimits::default();
    limits.preview.comparison.max_point_reads = 64;
    limits.preview.comparison.max_envelope_bytes = 16 << 10;
    limits.preview.comparison.max_staged_bytes = 32 << 10;
    limits.preview.max_plan_bytes = 16 << 10;
    limits.preview.max_candidate_changes = 8;
    limits.preview.max_candidate_bytes = 16 << 10;
    // The full opening scans the resource; the strict delta caps apply only
    // to subsequent preview/candidate construction and exclude unchanged bytes.
    let integration = IncrementalIntegrationSession::open(
        &fixture.repository,
        "main".into(),
        fixture.start.base,
        limits,
    )
    .unwrap();
    let begun = integration.start(&fixture.start).unwrap();
    let state = integration.inspect(WORKSPACE).unwrap();
    assert!(state.plan.conflicts.is_empty());
    assert_eq!(state.unresolved, 0);
    assert!(state.candidate_available);
    let result = integration
        .finalize(&final_request(begun.revision))
        .unwrap();
    let expected = oracle(&fixture, ResolutionChoice::Theirs);
    let actual = load_snapshot(
        &fixture.repository,
        result.target.revision,
        AdapterLimits::default(),
    )
    .unwrap();
    assert_eq!(actual, expected);
    assert_eq!(actual.records[&blob], vec![0xc1; 1 << 20]);
}
