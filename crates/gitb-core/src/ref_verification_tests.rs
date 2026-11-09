// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Private typed-protocol correspondence tests, separate from public lifecycle tests.
use super::test_support::{StoredEventFixture, transaction};
use super::*;
use crate::{rebase_guarded::RebasePurpose, repository::REFS};
use std::fs;

fn correspondence(
    fixture: &StoredEventFixture,
    event: &RefUpdateEvent,
    key: TransactionId,
) -> Result<RebaseAuditReport> {
    // This isolated correspondence layer does not substitute for the complete
    // generic proof required by verify_ref_events or public lifecycle tests.
    event.request.validate()?;
    let read = fixture.repository.db.begin_read()?;
    let marker = read.open_table(crate::repository::META)?;
    let profile = Profile::from_marker(marker.get("format")?.unwrap().value())?;
    let start = Instant::now();
    let mut audit = RebaseAudit::new(
        &read,
        fixture.repository.project(),
        Default::default(),
        MaintenanceLimits::default().max_object_bytes,
        start,
    )?;
    check_event_namespace(&read, fixture.repository.project(), profile, key, event)?;
    verify_legacy_event_at(&read, &mut audit, event)?;
    audit.finish()
}
fn original(fixture: &StoredEventFixture) -> Result<RebaseAuditReport> {
    correspondence(fixture, &fixture.event, fixture.event.request.transaction)
}
#[test]
fn all_four_retained_roles_accept_exact_guarded_history_without_ref_execution() {
    for base in [
        Profile::Draft,
        Profile::Journal,
        Profile::Realization,
        Profile::CredentialLifecycle,
    ] {
        let fixture = StoredEventFixture::new(base);
        assert_eq!(fixture.event.request.plan_checkpoint, fixture.genesis);
        assert_eq!(fixture.event.request.mapping_checkpoint, fixture.ready);
        let before = fs::read(fixture.path.join("repository.redb")).unwrap();
        let witness = fs::read(fixture.path.join(".gitb-storage/witness.json")).unwrap();
        let work = original(&fixture).unwrap();
        assert_eq!(work.workspace_revisions, 3);
        assert!(work.delta_work > 0);
        let observed = fixture
            .repository
            .inspect_guarded_rebase_workspace(
                fixture.genesis,
                fixture.completion,
                MaintenanceLimits::default(),
            )
            .unwrap();
        assert_eq!(observed.plan(), &fixture.plan);
        assert_eq!(observed.publication(), Some(&fixture.event));
        assert_eq!(
            fs::read(fixture.path.join("repository.redb")).unwrap(),
            before
        );
        assert_eq!(
            fs::read(fixture.path.join(".gitb-storage/witness.json")).unwrap(),
            witness
        );
    }
}
#[test]
fn matching_legacy_genesis_is_not_a_guarded_start() {
    let fixture = StoredEventFixture::configured(
        Profile::Draft,
        false,
        None,
        RebasePurpose::PublishCompletion,
    );
    assert!(matches!(original(&fixture), Err(Error::Integrity(_))));
}
#[test]
fn exact_inner_publication_with_wrong_purpose_is_refused() {
    let fixture = StoredEventFixture::configured(
        Profile::Draft,
        true,
        None,
        RebasePurpose::SkippedCompletion,
    );
    assert!(matches!(original(&fixture), Err(Error::Integrity(_))));
    assert!(matches!(
        fixture.repository.inspect_guarded_rebase_workspace(
            fixture.genesis,
            fixture.completion,
            MaintenanceLimits::default()
        ),
        Err(Error::Integrity(_))
    ));
}
#[test]
fn additional_present_guard_requires_an_actual_project_revision() {
    let missing = ContentId::hash(b"missing extra guarded immutable revision");
    let fixture = StoredEventFixture::configured(
        Profile::Draft,
        true,
        Some(RefGuard {
            branch: "extra/guard".into(),
            state: RefState::Present(missing),
        }),
        RebasePurpose::PublishCompletion,
    );
    assert!(matches!(original(&fixture),Err(Error::Missing(id)) if id==missing));
    assert!(matches!(
        fixture.repository.inspect_guarded_rebase_workspace(
            fixture.genesis, fixture.completion, MaintenanceLimits::default()
        ),
        Err(Error::Missing(id)) if id == missing
    ));
}

#[test]
fn point_inspection_rejects_missing_event_changed_event_and_missing_receipt() {
    for variant in 0..3 {
        let fixture = StoredEventFixture::new(Profile::Draft);
        let write = fixture.repository.db.begin_write().unwrap();
        let transaction = fixture.event.request.transaction;
        match variant {
            0 => {
                write
                    .open_table(REF_EVENTS)
                    .unwrap()
                    .remove(transaction.as_bytes().as_slice())
                    .unwrap();
            }
            1 => {
                let mut event = fixture.event.clone();
                event.request.completion_message.push('!');
                write
                    .open_table(REF_EVENTS)
                    .unwrap()
                    .insert(
                        transaction.as_bytes().as_slice(),
                        event.canonical_bytes().unwrap().as_slice(),
                    )
                    .unwrap();
            }
            _ => {
                write
                    .open_table(TRANSACTIONS)
                    .unwrap()
                    .remove(
                        fixture
                            .event
                            .request
                            .completion_transaction
                            .as_bytes()
                            .as_slice(),
                    )
                    .unwrap();
            }
        }
        write.commit().unwrap();
        let before = fs::read(fixture.path.join("repository.redb")).unwrap();
        assert!(matches!(
            fixture.repository.inspect_guarded_rebase_workspace(
                fixture.genesis,
                fixture.completion,
                MaintenanceLimits::default()
            ),
            Err(Error::Integrity(_))
        ));
        assert_eq!(
            fs::read(fixture.path.join("repository.redb")).unwrap(),
            before
        );
    }
}
#[test]
fn event_key_project_and_completion_transaction_are_exact() {
    let fixture = StoredEventFixture::new(Profile::Draft);
    assert!(correspondence(&fixture, &fixture.event, transaction(89)).is_err());
    let mut foreign = fixture.event.clone();
    foreign.request.project = ProjectId::from_bytes([99; 16]);
    assert!(correspondence(&fixture, &foreign, foreign.request.transaction).is_err());
    let mut missing = fixture.event.clone();
    missing.request.completion_transaction = transaction(92);
    assert!(correspondence(&fixture, &missing, missing.request.transaction).is_err());
}
#[test]
fn event_and_completion_namespace_collisions_refuse_before_acknowledgment() {
    for model_collision in [true, false] {
        let fixture = StoredEventFixture::new(Profile::Draft);
        let write = fixture.repository.db.begin_write().unwrap();
        if model_collision {
            // Presence itself forbids reference event reuse, independently of
            // the model verifier's own exact revision/transaction checks.
            write
                .open_table(TRANSACTIONS)
                .unwrap()
                .insert(
                    fixture.event.request.transaction.as_bytes().as_slice(),
                    &[0; 64],
                )
                .unwrap();
        } else {
            write
                .open_table(REF_EVENTS)
                .unwrap()
                .insert(
                    fixture
                        .event
                        .request
                        .completion_transaction
                        .as_bytes()
                        .as_slice(),
                    fixture.event.canonical_bytes().unwrap().as_slice(),
                )
                .unwrap();
        }
        write.commit().unwrap();
        assert!(matches!(original(&fixture), Err(Error::Integrity(_))));
    }
}
#[test]
fn received_aliases_do_not_need_original_physical_names_or_heads() {
    let fixture = StoredEventFixture::new(Profile::Draft);
    let write = fixture.repository.db.begin_write().unwrap();
    {
        let mut refs = write.open_table(REFS).unwrap();
        for name in [
            fixture.plan.source.as_str(),
            fixture.plan.archive.as_str(),
            fixture.plan.candidate.as_str(),
            fixture.plan.workspace.as_str(),
            "onto",
        ] {
            refs.remove(name).unwrap();
        }
        refs.insert(
            "received/immutable-publication",
            fixture.completion.as_bytes().as_slice(),
        )
        .unwrap();
    }
    write.commit().unwrap();
    assert!(original(&fixture).is_ok());
    let observed = fixture
        .repository
        .inspect_guarded_rebase_workspace(
            fixture.genesis,
            fixture.completion,
            MaintenanceLimits::default(),
        )
        .unwrap();
    assert_eq!(observed.publication(), Some(&fixture.event));
    assert!(fixture.directory.path().exists());
}
#[test]
fn checked_workspace_cannot_be_used_with_another_pinned_snapshot() {
    let fixture = StoredEventFixture::new(Profile::Draft);
    let one = fixture.repository.db.begin_read().unwrap();
    let two = fixture.repository.db.begin_read().unwrap();
    let mut first = RebaseAudit::new(
        &one,
        fixture.repository.project(),
        Default::default(),
        MaintenanceLimits::default().max_object_bytes,
        Instant::now(),
    )
    .unwrap();
    let checked = first
        .audit_workspace_at(
            fixture.genesis,
            fixture.ready,
            WorkspaceRequestMode::GuardedPurpose,
        )
        .unwrap();
    let mut other = RebaseAudit::new(
        &two,
        fixture.repository.project(),
        Default::default(),
        MaintenanceLimits::default().max_object_bytes,
        Instant::now(),
    )
    .unwrap();
    assert!(
        other
            .verify_published_at(&fixture.event, &checked, fixture.completion)
            .is_err()
    );
    assert!(other.release_workspace(checked).is_err());
}

#[test]
fn same_read_different_audit_cannot_reuse_checked_retention_or_mode() {
    let fixture = StoredEventFixture::new(Profile::Draft);
    let read = fixture.repository.db.begin_read().unwrap();
    let mut issuer = RebaseAudit::new(
        &read,
        fixture.repository.project(),
        Default::default(),
        MaintenanceLimits::default().max_object_bytes,
        Instant::now(),
    )
    .unwrap();
    let checked = issuer
        .audit_workspace_at(
            fixture.genesis,
            fixture.ready,
            WorkspaceRequestMode::GuardedPurpose,
        )
        .unwrap();
    let mut other = RebaseAudit::new(
        &read,
        fixture.repository.project(),
        Default::default(),
        MaintenanceLimits::default().max_object_bytes,
        Instant::now(),
    )
    .unwrap();
    // Same snapshot/project, but only issuer has charged the retained PLAN and
    // actually established this checked prefix under its aggregate work budget.
    assert!(
        other
            .verify_published_at(&fixture.event, &checked, fixture.completion)
            .is_err()
    );
    issuer
        .verify_published_at(&fixture.event, &checked, fixture.completion)
        .unwrap();
    // Keep checked alive across finish: its issuer link is genuinely Weak,
    // and must not prevent Rc::try_unwrap of the budget from succeeding.
    assert!(issuer.finish().is_ok());
    assert!(other.release_workspace(checked).is_err());
    assert!(other.finish().is_ok());
}

#[test]
fn complete_legacy_prefix_does_not_become_a_guarded_publication_proof() {
    // All three prefix revisions are genuine ordinary-v1 requests; only the
    // exact terminal completion has a valid guarded PublishCompletion hash.
    // This would pass terminal row/fingerprint checks without the mode binding.
    let fixture = StoredEventFixture::legacy_history(Profile::Draft);
    let read = fixture.repository.db.begin_read().unwrap();
    let mut audit = RebaseAudit::new(
        &read,
        fixture.repository.project(),
        Default::default(),
        MaintenanceLimits::default().max_object_bytes,
        Instant::now(),
    )
    .unwrap();
    let checked = audit
        .audit_workspace_at(fixture.genesis, fixture.ready, WorkspaceRequestMode::Legacy)
        .unwrap();
    assert_eq!(checked.mappings, 1);
    assert!(matches!(
        checked.state.phase,
        crate::rebase_data::RebasePhase::Ready
    ));
    assert!(
        audit
            .verify_published_at(&fixture.event, &checked, fixture.completion)
            .is_err()
    );
    audit.release_workspace(checked).unwrap();
    assert!(audit.finish().is_ok());
}
