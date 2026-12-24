// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
#![cfg(all(feature = "native", not(target_family = "wasm")))]
//! Structurally valid core history is not sufficient typed-workflow evidence.
#[path = "support/incremental_workflow_fixtures.rs"]
#[allow(dead_code)]
mod fixtures;
use bimv_bimopen::{
    merge::{MergeResolution, ResolutionChoice},
    repository::session::NativeEditSession,
    workflow::{
        FinalizeIntegration, ResolveIntegration,
        incremental::{
            IncrementalFinalizedIntegration, IncrementalIntegrationLimits,
            IncrementalIntegrationMetadata, IncrementalIntegrationStatus,
            finalize_incremental_integration as finalize,
            inspect_incremental_integration as inspect, resolve_incremental_integration as resolve,
            start_incremental_integration as start,
        },
    },
};
use bimv_core::{
    Change, CommitRequest, ContentId, ElementId, MaintenanceLimits, Repository, TransactionId,
};
use fixtures::{Fixture, WORKSPACE, base, element, tx};
use serde::Serialize;
const HEADER: &[u8] = b"bimv/bimopen-integration/v2\0";
const DECISION: &[u8] = b"bimv/bimopen-resolution/v2\0";
const START: &str = "Begin incremental native integration draft";
const RESOLVE: &str = "Record incremental native integration resolution";
#[derive(Serialize)]
struct Decision {
    profile: u16,
    plan: ContentId,
    resolution: MergeResolution,
}
fn encoded<T: Serialize>(prefix: &[u8], value: &T) -> Vec<u8> {
    let mut bytes = prefix.to_vec();
    bytes.extend(serde_json::to_vec(value).unwrap());
    bytes
}
fn id(domain: &[u8], suffix: &[u8]) -> ElementId {
    let mut bytes = domain.to_vec();
    bytes.extend(suffix);
    ElementId::from_bytes(ContentId::hash(&bytes).as_bytes()[..16].try_into().unwrap())
}
fn decision_id(conflict: ContentId) -> ElementId {
    id(
        b"bimv/bimopen-workflow-decision-id/v2\0",
        conflict.as_bytes(),
    )
}
fn target_tx(project: bimv_core::ProjectId, transaction: TransactionId) -> TransactionId {
    let mut bytes = project.as_bytes().to_vec();
    bytes.extend(transaction.as_bytes());
    TransactionId::from_bytes(*id(b"bimv/bimopen-workflow-target-tx/v2\0", &bytes).as_bytes())
}
fn state(
    repository: &Repository,
    revision: ContentId,
) -> (ElementId, Vec<u8>, IncrementalIntegrationMetadata) {
    let rows = repository.records(revision, Default::default()).unwrap();
    let (key, bytes) = rows
        .into_iter()
        .find(|(_, bytes)| bytes.starts_with(HEADER))
        .unwrap();
    let metadata = serde_json::from_slice(bytes.strip_prefix(HEADER).unwrap()).unwrap();
    (key, bytes, metadata)
}
fn one_conflict() -> Fixture {
    let baseline = base();
    let mut ours = baseline.clone();
    let mut theirs = baseline.clone();
    ours.records
        .insert(bimv_bimopen::RecordKey::Element(7), element(7, 1));
    theirs
        .records
        .insert(bimv_bimopen::RecordKey::Element(7), element(7, 2));
    Fixture::new(baseline, ours, theirs)
}
fn final_request(head: ContentId) -> FinalizeIntegration {
    FinalizeIntegration {
        workspace: WORKSPACE.into(),
        expected_head: head,
        transaction: tx(50),
        allow_unvalidated: true,
        message: "Adversarial incremental candidate".into(),
    }
}
fn generic(
    repository: &Repository,
    branch: &str,
    head: Option<ContentId>,
    changes: Vec<Change>,
    message: String,
) -> ContentId {
    repository
        .commit(&CommitRequest {
            branch: branch.into(),
            transaction: tx(90),
            expected_head: head,
            changes,
            message,
        })
        .unwrap()
        .revision
}
#[test]
fn unknown_workspace_rows_are_rejected_without_mutation() {
    let fixture = Fixture::mixed();
    let limits = IncrementalIntegrationLimits::default();
    let begun = start(&fixture.repository, &fixture.start, limits).unwrap();
    let head = generic(
        &fixture.repository,
        WORKSPACE,
        Some(begun.revision),
        vec![Change {
            element: ElementId::from_bytes([231; 16]),
            expected: None,
            value: Some(b"unknown typed row".to_vec()),
        }],
        "Unknown workflow transition".into(),
    );
    fixture
        .repository
        .verify(MaintenanceLimits::default())
        .unwrap();
    let witness = fixture.witness();
    assert!(inspect(&fixture.repository, WORKSPACE, limits).is_err());
    assert_eq!(fixture.repository.head(WORKSPACE).unwrap(), Some(head));
    assert_eq!(fixture.witness(), witness);
}
#[test]
fn a_later_source_context_rewrite_is_not_a_new_initial_declaration() {
    let fixture = Fixture::mixed();
    let limits = IncrementalIntegrationLimits::default();
    let begun = start(&fixture.repository, &fixture.start, limits).unwrap();
    let (key, previous, mut metadata) = state(&fixture.repository, begun.revision);
    metadata.target = "alternate".into();
    generic(
        &fixture.repository,
        WORKSPACE,
        Some(begun.revision),
        vec![Change {
            element: key,
            expected: Some(Repository::blob_id(&previous)),
            value: Some(encoded(HEADER, &metadata)),
        }],
        START.into(),
    );
    fixture
        .repository
        .verify(MaintenanceLimits::default())
        .unwrap();
    let witness = fixture.witness();
    assert!(inspect(&fixture.repository, WORKSPACE, limits).is_err());
    assert_eq!(fixture.witness(), witness);
}
#[test]
fn forged_initial_root_cannot_hide_an_actual_conflict_decision() {
    let fixture = Fixture::mixed();
    let limits = IncrementalIntegrationLimits::default();
    let begun = start(&fixture.repository, &fixture.start, limits).unwrap();
    let plan = inspect(&fixture.repository, WORKSPACE, limits)
        .unwrap()
        .plan;
    let (key, _, mut metadata) = state(&fixture.repository, begun.revision);
    metadata.workspace = "integration/forged".into();
    let resolution = MergeResolution {
        conflict: plan.conflicts[0].id,
        choice: ResolutionChoice::Theirs,
    };
    fixture
        .repository
        .create_branch(&metadata.workspace, None)
        .unwrap();
    generic(
        &fixture.repository,
        &metadata.workspace,
        None,
        vec![
            Change {
                element: key,
                expected: None,
                value: Some(encoded(HEADER, &metadata)),
            },
            Change {
                element: decision_id(resolution.conflict),
                expected: None,
                value: Some(encoded(
                    DECISION,
                    &Decision {
                        profile: 2,
                        plan: plan.id,
                        resolution,
                    },
                )),
            },
        ],
        START.into(),
    );
    fixture
        .repository
        .verify(MaintenanceLimits::default())
        .unwrap();
    let witness = fixture.witness();
    assert!(inspect(&fixture.repository, &metadata.workspace, limits).is_err());
    assert_eq!(fixture.witness(), witness);
}
#[test]
fn legitimate_resolution_message_cannot_hide_two_actual_decision_changes() {
    let fixture = Fixture::mixed();
    let limits = IncrementalIntegrationLimits::default();
    let begun = start(&fixture.repository, &fixture.start, limits).unwrap();
    let plan = inspect(&fixture.repository, WORKSPACE, limits)
        .unwrap()
        .plan;
    assert!(plan.conflicts.len() >= 2);
    let changes = plan
        .conflicts
        .iter()
        .take(2)
        .map(|conflict| Change {
            element: decision_id(conflict.id),
            expected: None,
            value: Some(encoded(
                DECISION,
                &Decision {
                    profile: 2,
                    plan: plan.id,
                    resolution: MergeResolution {
                        conflict: conflict.id,
                        choice: ResolutionChoice::Ours,
                    },
                },
            )),
        })
        .collect();
    generic(
        &fixture.repository,
        WORKSPACE,
        Some(begun.revision),
        changes,
        format!("{RESOLVE} {}", plan.conflicts[0].id),
    );
    fixture
        .repository
        .verify(MaintenanceLimits::default())
        .unwrap();
    let witness = fixture.witness();
    assert!(inspect(&fixture.repository, WORKSPACE, limits).is_err());
    assert_eq!(fixture.witness(), witness);
}
#[test]
fn future_history_bytes_are_preflighted_exactly_and_historical_resolution_retry_needs_no_new_room()
{
    let fixture = one_conflict();
    let mut limits = IncrementalIntegrationLimits::default();
    let begun = start(&fixture.repository, &fixture.start, limits).unwrap();
    let plan = inspect(&fixture.repository, WORKSPACE, limits)
        .unwrap()
        .plan;
    let (_, state_bytes, _) = state(&fixture.repository, begun.revision);
    let request = ResolveIntegration {
        workspace: WORKSPACE.into(),
        expected_head: begun.revision,
        conflict: plan.conflicts[0].id,
        choice: ResolutionChoice::Theirs,
        transaction: tx(20),
    };
    let decision = encoded(
        DECISION,
        &Decision {
            profile: 2,
            plan: plan.id,
            resolution: MergeResolution {
                conflict: request.conflict,
                choice: request.choice,
            },
        },
    );
    let exact = 3 * state_bytes.len() + decision.len();
    limits.max_history_bytes = exact - 1;
    let witness = fixture.witness();
    assert!(resolve(&fixture.repository, &request, limits).is_err());
    assert_eq!(
        fixture.repository.head(WORKSPACE).unwrap(),
        Some(begun.revision)
    );
    assert_eq!(fixture.witness(), witness);
    limits.max_history_bytes = exact;
    let resolved = resolve(&fixture.repository, &request, limits).unwrap();
    assert!(
        inspect(&fixture.repository, WORKSPACE, limits)
            .unwrap()
            .candidate_available
    );
    let witness = fixture.witness();
    limits.max_history_bytes = state_bytes.len();
    let replay = resolve(&fixture.repository, &request, limits).unwrap();
    assert!(replay.replayed);
    assert_eq!(replay.revision, resolved.revision);
    assert_eq!(fixture.witness(), witness);
}
#[test]
fn final_history_boundary_is_exact_and_retained_pair_retry_does_not_need_append_room() {
    let fixture = one_conflict();
    let mut limits = IncrementalIntegrationLimits::default();
    let begun = start(&fixture.repository, &fixture.start, limits).unwrap();
    let inspected = inspect(&fixture.repository, WORKSPACE, limits).unwrap();
    let (_, state_bytes, _) = state(&fixture.repository, begun.revision);
    let resolution = ResolveIntegration {
        workspace: WORKSPACE.into(),
        expected_head: begun.revision,
        conflict: inspected.plan.conflicts[0].id,
        choice: ResolutionChoice::Theirs,
        transaction: tx(20),
    };
    let resolved = resolve(&fixture.repository, &resolution, limits).unwrap();
    let decision = encoded(
        DECISION,
        &Decision {
            profile: 2,
            plan: inspected.plan.id,
            resolution: MergeResolution {
                conflict: resolution.conflict,
                choice: resolution.choice,
            },
        },
    );
    let before = 3 * state_bytes.len() + decision.len();
    let request = final_request(resolved.revision);
    let (_, _, mut final_metadata) = state(&fixture.repository, resolved.revision);
    final_metadata.status =
        IncrementalIntegrationStatus::Finalized(IncrementalFinalizedIntegration {
            result: ContentId::from_bytes([0; 32]),
            candidate_request: ContentId::from_bytes([0; 32]),
            resolved_head: resolved.revision,
            target_transaction: tx(0),
            transaction: request.transaction,
            message: request.message.clone(),
        });
    let exact = before + state_bytes.len() + encoded(HEADER, &final_metadata).len();
    limits.max_history_bytes = exact - 1;
    let witness = fixture.witness();
    assert!(finalize(&fixture.repository, &request, limits).is_err());
    assert_eq!(
        fixture.repository.head("main").unwrap(),
        Some(fixture.start.ours)
    );
    assert_eq!(
        fixture.repository.head(WORKSPACE).unwrap(),
        Some(resolved.revision)
    );
    assert_eq!(fixture.witness(), witness);
    limits.max_history_bytes = exact;
    let finalized = finalize(&fixture.repository, &request, limits).unwrap();
    assert!(matches!(
        inspect(&fixture.repository, WORKSPACE, limits)
            .unwrap()
            .metadata
            .status,
        IncrementalIntegrationStatus::Finalized(_)
    ));
    let witness = fixture.witness();
    limits.max_history_bytes = before;
    let replay = finalize(&fixture.repository, &request, limits).unwrap();
    assert!(replay.target.replayed && replay.workspace.replayed);
    assert_eq!(replay.target.revision, finalized.target.revision);
    assert_eq!(replay.workspace.revision, finalized.workspace.revision);
    assert_eq!(fixture.witness(), witness);
}
#[test]
fn combined_pair_caps_reject_candidate_that_alone_fits_without_publishing_either_head() {
    let mut fixture = one_conflict();
    let limits = IncrementalIntegrationLimits::default();
    let begun = start(&fixture.repository, &fixture.start, limits).unwrap();
    let plan = inspect(&fixture.repository, WORKSPACE, limits)
        .unwrap()
        .plan;
    let resolved = resolve(
        &fixture.repository,
        &ResolveIntegration {
            workspace: WORKSPACE.into(),
            expected_head: begun.revision,
            conflict: plan.conflicts[0].id,
            choice: ResolutionChoice::Theirs,
            transaction: tx(20),
        },
        limits,
    )
    .unwrap();
    let mut caps = fixture.repository.draft_limits();
    caps.max_changes = 1;
    fixture.repository.set_limits(caps).unwrap();
    let witness = fixture.witness();
    assert!(
        finalize(
            &fixture.repository,
            &final_request(resolved.revision),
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
        Some(resolved.revision)
    );
    assert_eq!(fixture.witness(), witness);
}
#[test]
fn a_retained_model_half_without_workspace_half_is_not_a_successful_pair_or_a_fresh_followup() {
    let fixture = one_conflict();
    let limits = IncrementalIntegrationLimits::default();
    let begun = start(&fixture.repository, &fixture.start, limits).unwrap();
    let plan = inspect(&fixture.repository, WORKSPACE, limits)
        .unwrap()
        .plan;
    let choice = MergeResolution {
        conflict: plan.conflicts[0].id,
        choice: ResolutionChoice::Theirs,
    };
    let resolved = resolve(
        &fixture.repository,
        &ResolveIntegration {
            workspace: WORKSPACE.into(),
            expected_head: begun.revision,
            conflict: choice.conflict,
            choice: choice.choice,
            transaction: tx(20),
        },
        limits,
    )
    .unwrap();
    let request = final_request(resolved.revision);
    let session = NativeEditSession::open(
        &fixture.repository,
        "main".into(),
        fixture.start.base,
        limits.session,
    )
    .unwrap();
    let preview = session
        .prepare_integration(fixture.start.ours, fixture.start.theirs, limits.preview)
        .unwrap();
    let candidate = session
        .prepare_integration_candidate(
            &preview,
            &[choice],
            target_tx(fixture.repository.project(), request.transaction),
            &request.message,
        )
        .unwrap();
    let model_only = fixture
        .repository
        .commit_in_local_draft_profile(candidate.request())
        .unwrap();
    let witness = fixture.witness();
    assert!(finalize(&fixture.repository, &request, limits).is_err());
    assert_eq!(
        fixture.repository.head("main").unwrap(),
        Some(model_only.revision)
    );
    assert_eq!(
        fixture.repository.head(WORKSPACE).unwrap(),
        Some(resolved.revision)
    );
    assert_eq!(fixture.witness(), witness);
    fixture
        .repository
        .verify(MaintenanceLimits::default())
        .unwrap();
}
