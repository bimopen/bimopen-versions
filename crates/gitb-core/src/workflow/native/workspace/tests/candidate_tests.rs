// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use crate::{
    adapter::native::RecordMergeCandidateLimits,
    workflow::{Plan, WorkflowCandidateLimits},
};
use std::collections::BTreeMap;

fn prepare(
    repo: &Repository,
    at: WorkspaceAt,
    plan: &RecordMergePlan<'_, '_>,
    limits: WorkflowCandidateLimits,
) -> Result<crate::workflow::PreparedWorkflowCandidate> {
    repo.prepare_workflow_candidate(
        at,
        plan,
        id(20),
        "Checked workflow candidate",
        limits,
        &mut cx(),
    )
}

fn changes(
    session: &RecordEditSession<'_>,
    prepared: &crate::workflow::PreparedWorkflowCandidate,
) -> BTreeMap<u8, Option<Vec<u8>>> {
    let mut changes = BTreeMap::new();
    session
        .visit_merge_candidate(prepared.model_candidate(), &mut cx(), |change, _| {
            assert_eq!(change.address.namespace, b"elements");
            assert_eq!(change.address.key.len(), 1);
            assert!(
                changes
                    .insert(change.address.key[0], change.value.map(<[u8]>::to_vec))
                    .is_none()
            );
            Ok(())
        })
        .unwrap();
    changes
}

#[test]
fn complete_retained_choices_prepare_exact_sorted_candidate_and_historical_replacement() {
    let fixture = conflict_fixture(false);
    let bytes = fixture.integration(fixture.base, fixture.target, fixture.incoming);
    let genesis = genesis(&fixture, &bytes, 10);
    let mut at = WorkspaceAt {
        genesis,
        checkpoint: genesis,
    };
    let initial = inspect(&fixture.repo, at);
    let base = NativeRecordSnapshot::open(&fixture.repo, fixture.base, &mut cx()).unwrap();
    let theirs = NativeRecordSnapshot::open(&fixture.repo, fixture.incoming, &mut cx()).unwrap();
    let ours = RecordEditSession::open(
        &fixture.repo,
        "main".into(),
        fixture.target,
        SessionPendingLimits::default(),
        &mut cx(),
    )
    .unwrap();
    let plan = ours
        .plan_merge(&base, &theirs, RecordMergeLimits::default(), &mut cx())
        .unwrap();
    let canonical = Plan::decode(&bytes.context, &bytes.inputs, &mut cx()).unwrap();

    let before = fixture.witness();
    assert!(matches!(
        prepare(&fixture.repo, at, &plan, WorkflowCandidateLimits::default()),
        Err(Error::Invalid(message)) if message.contains("every conflict")
    ));
    assert_eq!(fixture.witness(), before);

    // Introduce choices in the opposite order from the canonical digest.
    let choice9 = selected(
        initial.context,
        initial.step,
        genesis,
        &9,
        Selection::Edited(&[]),
    );
    at.checkpoint = fixture
        .repo
        .save_workflow_choice(
            at,
            id(11),
            &choice9,
            &plan,
            MaintenanceLimits::default(),
            &mut cx(),
        )
        .unwrap()
        .revision;
    assert!(prepare(&fixture.repo, at, &plan, WorkflowCandidateLimits::default()).is_err());
    let choice8 = selected(
        initial.context,
        initial.step,
        at.checkpoint,
        &8,
        Selection::Choose(Choice::Theirs),
    );
    at.checkpoint = fixture
        .repo
        .save_workflow_choice(
            at,
            id(12),
            &choice8,
            &plan,
            MaintenanceLimits::default(),
            &mut cx(),
        )
        .unwrap()
        .revision;
    let before_prepare = fixture.witness();
    let pending = ours.pending().unwrap();

    assert!(matches!(
        prepare(
            &fixture.repo,
            at,
            &plan,
            WorkflowCandidateLimits {
                model: RecordMergeCandidateLimits {
                    max_changes: 2,
                    ..RecordMergeCandidateLimits::default()
                },
                ..WorkflowCandidateLimits::default()
            }
        ),
        Err(Error::Limit(_))
    ));
    assert_eq!(ours.pending().unwrap(), pending);

    let prepared = prepare(&fixture.repo, at, &plan, WorkflowCandidateLimits::default()).unwrap();
    assert_eq!(prepared.workspace().at, at);
    assert_eq!(prepared.workspace().choices, 2);
    assert_eq!(prepared.model_candidate().changes(), 3);
    assert!(!prepared.model_candidate().semantically_validated());
    assert_eq!(
        prepared.choice_digest(),
        canonical
            .choice_set_digest(
                initial.step,
                [choice8.as_slice(), choice9.as_slice()],
                &mut cx()
            )
            .unwrap()
    );
    assert_eq!(
        changes(&ours, &prepared),
        BTreeMap::from([(3, Some(vec![3])), (8, Some(vec![8; 3])), (9, Some(vec![])),])
    );
    assert_eq!(fixture.witness(), before_prepare);
    assert_eq!(fixture.repo.head("main").unwrap(), Some(fixture.target));
    assert_eq!(ours.pending().unwrap().leases, pending.leases + 1);

    let replacement = selected(
        initial.context,
        initial.step,
        at.checkpoint,
        &8,
        Selection::Choose(Choice::Delete),
    );
    let latest = fixture
        .repo
        .save_workflow_choice(
            at,
            id(13),
            &replacement,
            &plan,
            MaintenanceLimits::default(),
            &mut cx(),
        )
        .unwrap()
        .revision;
    let rechecked = prepare(&fixture.repo, at, &plan, WorkflowCandidateLimits::default()).unwrap();
    assert_eq!(rechecked.choice_digest(), prepared.choice_digest());
    let updated = prepare(
        &fixture.repo,
        WorkspaceAt {
            checkpoint: latest,
            ..at
        },
        &plan,
        WorkflowCandidateLimits::default(),
    )
    .unwrap();
    assert_ne!(updated.choice_digest(), prepared.choice_digest());
    assert_eq!(changes(&ours, &updated).get(&8), Some(&None));
    drop((prepared, rechecked, updated));
    assert_eq!(ours.pending().unwrap(), pending);
}

#[test]
fn replay_prepares_a_checked_empty_candidate_without_moving_the_mapped_tip() {
    let fixture = Fixture::structured();
    fixture.activate(true);
    let bytes = fixture.replay(&[fixture.incoming], Onto::Pinned(fixture.incoming));
    let genesis = genesis(&fixture, &bytes, 10);
    let mut at = WorkspaceAt {
        genesis,
        checkpoint: genesis,
    };
    let initial = inspect(&fixture.repo, at);
    let base = NativeRecordSnapshot::open(&fixture.repo, fixture.base, &mut cx()).unwrap();
    let theirs = NativeRecordSnapshot::open(&fixture.repo, fixture.incoming, &mut cx()).unwrap();
    let candidate = RecordEditSession::open(
        &fixture.repo,
        "candidate".into(),
        fixture.incoming,
        SessionPendingLimits::default(),
        &mut cx(),
    )
    .unwrap();
    let plan = candidate
        .plan_merge(&base, &theirs, RecordMergeLimits::default(), &mut cx())
        .unwrap();
    assert_eq!(plan.summary().conflicts, 1);
    let choice = selected(
        initial.context,
        initial.step,
        genesis,
        &3,
        Selection::Choose(Choice::Ours),
    );
    at.checkpoint = fixture
        .repo
        .save_workflow_choice(
            at,
            id(11),
            &choice,
            &plan,
            MaintenanceLimits::default(),
            &mut cx(),
        )
        .unwrap()
        .revision;
    let before = fixture.witness();
    let prepared = prepare(&fixture.repo, at, &plan, WorkflowCandidateLimits::default()).unwrap();
    assert_eq!(prepared.model_candidate().changes(), 0);
    assert_eq!(
        prepared.model_candidate().resulting_summary(),
        candidate.summary()
    );
    assert!(changes(&candidate, &prepared).is_empty());
    assert_eq!(fixture.witness(), before);
    assert_eq!(
        fixture.repo.head("candidate").unwrap(),
        Some(fixture.incoming)
    );
    assert_eq!(fixture.repo.head("review").unwrap(), Some(at.checkpoint));
}
