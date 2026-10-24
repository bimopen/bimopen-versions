// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
#![cfg(all(feature = "native-store", not(target_family = "wasm")))]
//! Explicit capability migration and complete public reference-event retention.
use gitb_core::{
    BranchBinding, BranchId, Change, CommitRequest, DomainId, ElementId, Error, MaintenanceLimits,
    ProjectId, Repository, TransactionId,
    identity::{
        crypto::{MemorySigner, Signer},
        policy::{ControlChange, PolicyState, TrustAnchor},
    },
};
use std::{
    fs,
    path::{Path, PathBuf},
};

fn authority_role(repository: &Repository, role: usize) {
    authority_role_names(repository, role, &["main"]);
}
fn authority_role_names(repository: &Repository, role: usize, names: &[&str]) {
    if role == 0 {
        return;
    }
    repository.enable_authority_journal().unwrap();
    let mut signer = MemorySigner::from_seed([181; 32]);
    let domain = DomainId::from_bytes([182; 16]);
    let anchor = TrustAnchor::new(repository.project(), domain, signer.public_key());
    repository.register_authority(anchor.clone()).unwrap();
    if role == 1 {
        return;
    }
    let bindings: Vec<_> = names
        .iter()
        .enumerate()
        .map(|(index, name)| BranchBinding {
            name: (*name).into(),
            branch: BranchId::from_bytes([183 + index as u8; 16]),
            domain,
        })
        .collect();
    repository.enable_signed_realization(&bindings).unwrap();
    if role == 2 {
        return;
    }
    let state = PolicyState::new(anchor);
    let change = ControlChange::RequireCredentialProofs;
    let confirmation = state
        .prepare_control(change.clone(), signer.public_key().credential_id())
        .digest()
        .unwrap();
    let activation = state
        .create_control(change, &mut signer, confirmation)
        .unwrap();
    repository
        .enable_credential_lifecycle(&[activation])
        .unwrap();
}
fn archive(repository: &Repository) -> Vec<u8> {
    let mut bytes = Vec::new();
    repository
        .write_backup(&mut bytes, MaintenanceLimits::default())
        .unwrap();
    bytes
}
fn witness(path: &Path) -> Vec<u8> {
    fs::read(path.join(".gitb-storage/witness.json")).unwrap()
}

#[test]
fn quota_rejected_event_upgrade_preserves_each_dag_base_role_and_all_retained_bytes() {
    for role in 0..4 {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("source");
        let repository = Repository::create(&path, ProjectId::from_bytes([180; 16])).unwrap();
        let request = CommitRequest {
            branch: "main".into(),
            transaction: TransactionId::from_bytes([1; 16]),
            expected_head: None,
            changes: vec![Change {
                element: ElementId::from_bytes([2; 16]),
                expected: None,
                value: Some(vec![0, 255, 1]),
            }],
            message: "Retained pre-migration model".into(),
        };
        let receipt = repository.commit(&request).unwrap();
        authority_role(&repository, role);
        repository
            .upgrade_merge_dag(MaintenanceLimits::default())
            .unwrap();
        let before_profile = repository.profile().unwrap();
        let before = archive(&repository);
        let before_floor = witness(&path);
        let before_database = fs::read(path.join("repository.redb")).unwrap();
        let error = repository
            .upgrade_ref_events(MaintenanceLimits {
                max_objects: 0,
                ..MaintenanceLimits::default()
            })
            .unwrap_err();
        assert!(matches!(error, Error::Limit(_)), "{error}");
        assert_eq!(repository.profile().unwrap(), before_profile);
        assert!(repository.supports_merge_dag().unwrap());
        assert!(!repository.supports_ref_events().unwrap());
        assert_eq!(repository.head("main").unwrap(), Some(receipt.revision));
        assert_eq!(
            repository
                .value(receipt.revision, request.changes[0].element)
                .unwrap(),
            Some(vec![0, 255, 1])
        );
        assert_eq!(archive(&repository), before);
        assert_eq!(witness(&path), before_floor);
        assert_eq!(
            fs::read(path.join("repository.redb")).unwrap(),
            before_database
        );
    }
}

#[test]
fn event_upgrade_requires_an_explicit_prior_dag_upgrade() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source");
    let repository = Repository::create(&path, ProjectId::from_bytes([184; 16])).unwrap();
    let before = archive(&repository);
    let floor = witness(&path);
    let error = repository
        .upgrade_ref_events(MaintenanceLimits::default())
        .unwrap_err();
    assert!(matches!(error, Error::Invalid(ref message)
        if message == "reference events require explicit DAG capability"));
    assert!(!repository.supports_merge_dag().unwrap());
    assert_eq!(archive(&repository), before);
    assert_eq!(witness(&path), floor);
}

fn transaction(n: u8) -> TransactionId {
    TransactionId::from_bytes([n; 16])
}

struct Published {
    // Close native storage before removing its temporary parent on Windows.
    repository: Repository,
    path: PathBuf,
    event: gitb_core::ref_event::RefUpdateEvent,
    original: gitb_core::ContentId,
    boundary: gitb_core::ContentId,
    completion: gitb_core::ContentId,
    directory: tempfile::TempDir,
}

fn published() -> Published {
    use gitb_core::rebase_data::{
        self, OriginalDeltaEntry, RebaseDecision, RebaseMode, RebasePlan, RebaseStepContext,
    };
    use gitb_core::ref_event::{RefGuard, RefOnto, RefState, RefUpdateEvent, RefUpdateRequest};
    use gitb_core::{ContentId, RebaseOperationId};
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source");
    let repository = Repository::create(&path, ProjectId::from_bytes([180; 16])).unwrap();
    let element = ElementId::from_bytes([7; 16]);
    let boundary = repository
        .commit(&CommitRequest {
            branch: "main".into(),
            transaction: transaction(1),
            expected_head: None,
            changes: vec![Change {
                element,
                expected: None,
                value: Some(b"boundary".to_vec()),
            }],
            message: "Retained boundary".into(),
        })
        .unwrap()
        .revision;
    let original = repository
        .commit(&CommitRequest {
            branch: "main".into(),
            transaction: transaction(2),
            expected_head: Some(boundary),
            changes: vec![Change {
                element,
                expected: Some(Repository::blob_id(b"boundary")),
                value: Some(b"original".to_vec()),
            }],
            message: "Selected original change".into(),
        })
        .unwrap()
        .revision;
    repository.create_branch("onto", Some(boundary)).unwrap();
    repository
        .upgrade_merge_dag(MaintenanceLimits::default())
        .unwrap();
    repository
        .upgrade_ref_events(MaintenanceLimits::default())
        .unwrap();
    let project = repository.project();
    let operation = RebaseOperationId::from_bytes([190; 16]);
    let sources = vec![original];
    let selected_range_commitment =
        rebase_data::range_commitment(project, operation, boundary, &sources).unwrap();
    let plan = RebasePlan {
        project,
        operation,
        adapter_profile: 1,
        native_codec: 2,
        projection: 1,
        replay_mode: RebaseMode::LinearSource,
        source: "main".into(),
        original_tip: original,
        boundary,
        onto: RefOnto::ObservedHead {
            branch: "onto".into(),
            revision: boundary,
        },
        candidate: "candidate".into(),
        archive: "archive".into(),
        workspace: "workspace".into(),
        sources,
        selected_range_commitment,
    };
    let genesis = {
        let prepared = repository
            .prepare_rebase_start(&plan, MaintenanceLimits::default())
            .unwrap();
        repository
            .start_rebase(&prepared, transaction(10))
            .unwrap()
            .revision
    };
    let old_delta_commitment = rebase_data::original_delta_commitment(
        project,
        boundary,
        original,
        &[OriginalDeltaEntry {
            element,
            old: Some(Repository::blob_id(b"boundary")),
            new: Some(Repository::blob_id(b"original")),
        }],
        1,
    )
    .unwrap();
    let decision = RebaseDecision {
        context: RebaseStepContext {
            project,
            operation,
            plan: plan.id().unwrap(),
            selected_range_commitment,
            index: 0,
            original,
            original_parent: boundary,
            mapped_parent: boundary,
            workspace_predecessor: genesis,
            old_delta_commitment,
            adapter_context_commitment: ContentId::hash(b"explicit opaque declared skip"),
        },
        decision_profile: 1,
        payload: b"Declared generic choice; no native semantic proof".to_vec(),
    };
    let chosen = {
        let prepared = repository
            .prepare_rebase_workspace(genesis, genesis, MaintenanceLimits::default())
            .unwrap();
        repository
            .record_rebase_decision(&prepared, &decision, transaction(11))
            .unwrap()
            .revision
    };
    let ready = {
        let prepared = repository
            .prepare_rebase_workspace(genesis, chosen, MaintenanceLimits::default())
            .unwrap();
        repository
            .skip_rebase_step(&prepared, transaction(12))
            .unwrap()
            .revision
    };
    let mut guards = vec![
        RefGuard {
            branch: "archive".into(),
            state: RefState::Present(original),
        },
        RefGuard {
            branch: "candidate".into(),
            state: RefState::Present(boundary),
        },
        RefGuard {
            branch: "onto".into(),
            state: RefState::Present(boundary),
        },
        RefGuard {
            branch: "workspace".into(),
            state: RefState::Present(ready),
        },
    ];
    guards.sort_by(|a, b| a.branch.cmp(&b.branch));
    let event = RefUpdateEvent::new(RefUpdateRequest {
        project,
        transaction: transaction(90),
        operation,
        source: "main".into(),
        expected_source: RefState::Present(original),
        replacement_source: RefState::Present(boundary),
        plan_checkpoint: genesis,
        mapping_checkpoint: ready,
        ownership_checkpoint: genesis,
        selected_range_commitment,
        archive: "archive".into(),
        archive_head: original,
        onto: plan.onto.clone(),
        candidate: "candidate".into(),
        workspace: "workspace".into(),
        completion_transaction: transaction(91),
        completion_message: "Complete explicit declared publication".into(),
        read_guards: guards,
    })
    .unwrap();
    let receipt = {
        let prepared = repository
            .prepare_rebase_workspace(genesis, ready, MaintenanceLimits::default())
            .unwrap();
        repository
            .publish_rebase(&prepared, &event.request)
            .unwrap()
    };
    assert!(!receipt.replayed);
    assert!(!receipt.completion.replayed);
    assert_eq!(receipt.event_id, event.id().unwrap());
    assert_eq!(repository.head("main").unwrap(), Some(boundary));
    assert_eq!(repository.head("archive").unwrap(), Some(original));
    assert_eq!(
        repository.head("workspace").unwrap(),
        Some(receipt.completion.revision)
    );
    Published {
        repository,
        path,
        event,
        original,
        boundary,
        completion: receipt.completion.revision,
        directory,
    }
}

fn assert_event_tail(bytes: &[u8], event: &gitb_core::ref_event::RefUpdateEvent, role: usize) {
    let value = event.canonical_bytes().unwrap();
    assert_eq!(&bytes[..8], b"GBBACK\x06\0");
    assert_eq!(bytes[8], (role + 1) as u8);
    let width = [57, 81, 121, 137][role];
    assert_eq!(&bytes[width - 8..width], &1u64.to_be_bytes());
    let offset = bytes.len() - 32 - 24 - value.len();
    assert_eq!(
        &bytes[offset..offset + 16],
        event.request.transaction.as_bytes()
    );
    assert_eq!(
        &bytes[offset + 16..offset + 24],
        &(value.len() as u64).to_be_bytes()
    );
    assert_eq!(&bytes[offset + 24..bytes.len() - 32], value);
}

#[test]
fn all_four_roles_preserve_a_publicly_published_event_through_source_deleted_restore_and_recovery()
{
    use gitb_core::RecoveryLimits;
    for role in 0..4 {
        let Published {
            repository,
            path,
            event,
            original,
            boundary,
            completion,
            directory,
        } = published();
        authority_role_names(
            &repository,
            role,
            &["main", "onto", "candidate", "archive", "workspace"],
        );
        let expected_profile = repository.profile().unwrap();
        let report = repository.verify(MaintenanceLimits::default()).unwrap();
        assert_eq!(report.ref_events, 1);
        assert_eq!(
            report.ref_event_bytes,
            16 + event.canonical_bytes().unwrap().len() as u64
        );
        assert!(report.ref_event_audit.workspace_revisions > 0);
        assert!(repository.supports_ref_events().unwrap());
        let bytes = archive(&repository);
        assert_event_tail(&bytes, &event, role);
        let backup = directory.path().join("source.backup");
        fs::write(&backup, &bytes).unwrap();
        drop(repository);
        fs::remove_dir_all(&path).unwrap();
        let restored_path = directory.path().join("restored");
        let (restored, restored_report) =
            Repository::restore_backup(&backup, &restored_path, None, MaintenanceLimits::default())
                .unwrap();
        assert_eq!(restored.profile().unwrap(), expected_profile);
        assert_eq!(restored_report.verification.ref_events, 1);
        assert_eq!(archive(&restored), bytes);
        assert_eq!(restored.head("main").unwrap(), Some(boundary));
        assert_eq!(restored.head("archive").unwrap(), Some(original));
        assert_eq!(restored.head("workspace").unwrap(), Some(completion));
        drop(restored);
        // The independently retained redo must suffice without readable native data.
        let broken = b"deliberately unreadable native image";
        fs::write(restored_path.join("repository.redb"), broken).unwrap();
        let floor = witness(&restored_path);
        let recovered_path = directory.path().join("recovered");
        let (recovered, recovery) = Repository::recover_completed_storage(
            &restored_path,
            &recovered_path,
            RecoveryLimits::default(),
        )
        .unwrap();
        assert!(recovery.replayed_floors > 0);
        assert_eq!(archive(&recovered), bytes);
        assert_eq!(
            recovered
                .verify(MaintenanceLimits::default())
                .unwrap()
                .ref_events,
            1
        );
        assert_eq!(recovered.head("workspace").unwrap(), Some(completion));
        assert_eq!(
            fs::read(restored_path.join("repository.redb")).unwrap(),
            broken
        );
        assert_eq!(witness(&restored_path), floor);
    }
}

#[test]
fn event_intake_retains_evidence_without_executing_remote_reference_movements() {
    use gitb_core::IncomingRef;
    let source = published();
    let directory = tempfile::tempdir().unwrap();
    let target_path = directory.path().join("target");
    let mut target = Repository::create(&target_path, source.repository.project()).unwrap();
    target
        .upgrade_merge_dag(MaintenanceLimits::default())
        .unwrap();
    target
        .upgrade_ref_events(MaintenanceLimits::default())
        .unwrap();
    let incoming = [IncomingRef {
        alias: "received/retained-model".into(),
        head: Some(source.original),
    }];
    let report = target
        .intake_local_draft(
            &source.repository,
            &incoming,
            None,
            MaintenanceLimits::default(),
        )
        .unwrap();
    assert_eq!(report.ref_events_inserted, 1);
    assert_eq!(report.ref_events_deduplicated, 0);
    assert_eq!(
        report.ref_event_bytes_inserted,
        16 + source.event.canonical_bytes().unwrap().len() as u64
    );
    assert_eq!(target.head("main").unwrap(), None);
    assert_eq!(
        target.head(&incoming[0].alias).unwrap(),
        Some(source.original)
    );
    assert!(target.head("workspace").is_err());
    assert_eq!(
        source.repository.head("main").unwrap(),
        Some(source.boundary)
    );
    assert_eq!(
        target
            .verify(MaintenanceLimits::default())
            .unwrap()
            .ref_events,
        1
    );
    assert_event_tail(&archive(&target), &source.event, 0);
    let bytes = archive(&target);
    let floor = witness(&target_path);
    let retry = target
        .intake_local_draft(
            &source.repository,
            &incoming,
            None,
            MaintenanceLimits::default(),
        )
        .unwrap();
    assert_eq!(retry.ref_events_inserted, 0);
    assert_eq!(retry.ref_events_deduplicated, 1);
    assert_eq!(retry.ref_event_bytes_inserted, 0);
    assert_eq!(archive(&target), bytes);
    assert_eq!(witness(&target_path), floor);
}

#[test]
fn event_intake_requires_explicit_target_capability_without_silent_upgrade() {
    let source = published();
    for dag in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("target");
        let mut target = Repository::create(&path, source.repository.project()).unwrap();
        if dag {
            target
                .upgrade_merge_dag(MaintenanceLimits::default())
                .unwrap();
        }
        let bytes = archive(&target);
        let floor = witness(&path);
        let error = target
            .intake_local_draft(&source.repository, &[], None, MaintenanceLimits::default())
            .unwrap_err();
        assert!(matches!(error, Error::Invalid(ref message)
            if message == "reference event intake requires explicit target capability upgrade"));
        assert_eq!(archive(&target), bytes);
        assert_eq!(witness(&path), floor);
        assert_eq!(target.head("main").unwrap(), None);
        assert!(!target.supports_ref_events().unwrap());
    }
}

#[test]
fn empty_event_migration_is_explicit_idempotent_and_role_preserving() {
    for role in 0..4 {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("source");
        let repository = Repository::create(&path, ProjectId::from_bytes([185; 16])).unwrap();
        let retained = repository
            .commit(&CommitRequest {
                branch: "main".into(),
                transaction: transaction(1),
                expected_head: None,
                changes: vec![Change {
                    element: ElementId::from_bytes([3; 16]),
                    expected: None,
                    value: Some(b"unchanged through capability migration".to_vec()),
                }],
                message: "Retained exact original identity".into(),
            })
            .unwrap();
        authority_role(&repository, role);
        repository
            .upgrade_merge_dag(MaintenanceLimits::default())
            .unwrap();
        let expected_profile = repository.profile().unwrap();
        let original_revision = repository.revision(retained.revision).unwrap();
        let old = archive(&repository);
        assert_eq!(&old[..8], b"GBBACK\x05\0");
        let before_floor = witness(&path);
        repository
            .upgrade_ref_events(MaintenanceLimits::default())
            .unwrap();
        assert_ne!(witness(&path), before_floor);
        assert_eq!(repository.profile().unwrap(), expected_profile);
        assert_eq!(
            repository.revision(retained.revision).unwrap(),
            original_revision
        );
        assert!(repository.supports_merge_dag().unwrap());
        assert!(repository.supports_ref_events().unwrap());
        let report = repository.verify(MaintenanceLimits::default()).unwrap();
        assert_eq!(report.ref_events, 0);
        assert_eq!(report.ref_event_bytes, 0);
        let bytes = archive(&repository);
        assert_eq!(&bytes[..8], b"GBBACK\x06\0");
        assert_eq!(bytes[8], (role + 1) as u8);
        let floor = witness(&path);
        repository
            .upgrade_ref_events(MaintenanceLimits::default())
            .unwrap();
        assert_eq!(witness(&path), floor);
        assert_eq!(archive(&repository), bytes);
        let backup = directory.path().join("empty-event.backup");
        fs::write(&backup, &bytes).unwrap();
        drop(repository);
        fs::remove_dir_all(&path).unwrap();
        let (restored, _) = Repository::restore_backup(
            &backup,
            directory.path().join("restored"),
            None,
            MaintenanceLimits::default(),
        )
        .unwrap();
        assert_eq!(restored.profile().unwrap(), expected_profile);
        assert!(restored.supports_ref_events().unwrap());
        assert_eq!(
            restored.revision(retained.revision).unwrap(),
            original_revision
        );
        assert_eq!(archive(&restored), bytes);
        // A genuinely old archive remains independently restorable as old.
        let old_backup = directory.path().join("old.backup");
        fs::write(&old_backup, &old).unwrap();
        let (old_restored, _) = Repository::restore_backup(
            &old_backup,
            directory.path().join("old-restored"),
            None,
            MaintenanceLimits::default(),
        )
        .unwrap();
        assert!(old_restored.supports_merge_dag().unwrap());
        assert!(!old_restored.supports_ref_events().unwrap());
        assert_eq!(archive(&old_restored), old);
    }
}

#[test]
fn legacy_sources_can_enter_event_targets_without_downgrading_or_executing_events() {
    use gitb_core::IncomingRef;
    for source_dag in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let source_path = directory.path().join("source");
        let project = ProjectId::from_bytes([186; 16]);
        let source = Repository::create(&source_path, project).unwrap();
        let revision = source
            .commit(&CommitRequest {
                branch: "main".into(),
                transaction: transaction(40),
                expected_head: None,
                changes: vec![Change {
                    element: ElementId::from_bytes([41; 16]),
                    expected: None,
                    value: Some(vec![42]),
                }],
                message: "Legacy incoming exact content".into(),
            })
            .unwrap()
            .revision;
        if source_dag {
            source
                .upgrade_merge_dag(MaintenanceLimits::default())
                .unwrap();
        }
        let source_before = archive(&source);
        let source_floor = witness(&source_path);
        let target_path = directory.path().join("target");
        let mut target = Repository::create(&target_path, project).unwrap();
        target
            .upgrade_merge_dag(MaintenanceLimits::default())
            .unwrap();
        target
            .upgrade_ref_events(MaintenanceLimits::default())
            .unwrap();
        let report = target
            .intake_local_draft(
                &source,
                &[IncomingRef {
                    alias: "received/legacy".into(),
                    head: Some(revision),
                }],
                None,
                MaintenanceLimits::default(),
            )
            .unwrap();
        assert_eq!(report.ref_events_inserted, 0);
        assert!(target.supports_ref_events().unwrap());
        assert_eq!(target.head("main").unwrap(), None);
        assert_eq!(target.head("received/legacy").unwrap(), Some(revision));
        assert_eq!(
            target
                .value(revision, ElementId::from_bytes([41; 16]))
                .unwrap(),
            Some(vec![42])
        );
        assert_eq!(
            target
                .verify(MaintenanceLimits::default())
                .unwrap()
                .ref_events,
            0
        );
        assert_eq!(archive(&source), source_before);
        assert_eq!(witness(&source_path), source_floor);
    }
}

fn publish_second_operation(fixture: &Published) {
    use gitb_core::rebase_data::{self, RebaseDecision, RebaseMode, RebasePlan};
    use gitb_core::ref_event::{RefGuard, RefState, RefUpdateRequest};
    use gitb_core::{ContentId, RebaseOperationId};
    let repository = &fixture.repository;
    repository
        .create_branch("second-source", Some(fixture.original))
        .unwrap();
    let project = repository.project();
    let operation = RebaseOperationId::from_bytes([202; 16]);
    let sources = vec![fixture.original];
    let selected_range_commitment =
        rebase_data::range_commitment(project, operation, fixture.boundary, &sources).unwrap();
    let plan = RebasePlan {
        project,
        operation,
        adapter_profile: 1,
        native_codec: 2,
        projection: 1,
        replay_mode: RebaseMode::LinearSource,
        source: "second-source".into(),
        original_tip: fixture.original,
        boundary: fixture.boundary,
        onto: fixture.event.request.onto.clone(),
        candidate: "candidate2".into(),
        archive: "archive2".into(),
        workspace: "workspace2".into(),
        sources,
        selected_range_commitment,
    };
    let genesis = {
        let prepared = repository
            .prepare_rebase_start(&plan, MaintenanceLimits::default())
            .unwrap();
        repository
            .start_rebase(&prepared, transaction(30))
            .unwrap()
            .revision
    };
    assert_ne!(genesis, fixture.event.request.plan_checkpoint);
    let chosen = {
        let prepared = repository
            .prepare_rebase_workspace(genesis, genesis, MaintenanceLimits::default())
            .unwrap();
        let decision = RebaseDecision {
            context: prepared
                .step_context(ContentId::hash(b"independent second declared choice"))
                .unwrap(),
            decision_profile: 1,
            payload: b"Second opaque declaration; not native semantic proof".to_vec(),
        };
        repository
            .record_rebase_decision(&prepared, &decision, transaction(31))
            .unwrap()
            .revision
    };
    let ready = {
        let prepared = repository
            .prepare_rebase_workspace(genesis, chosen, MaintenanceLimits::default())
            .unwrap();
        repository
            .skip_rebase_step(&prepared, transaction(32))
            .unwrap()
            .revision
    };
    let mut guards = vec![
        RefGuard {
            branch: "archive2".into(),
            state: RefState::Present(fixture.original),
        },
        RefGuard {
            branch: "candidate2".into(),
            state: RefState::Present(fixture.boundary),
        },
        RefGuard {
            branch: "onto".into(),
            state: RefState::Present(fixture.boundary),
        },
        RefGuard {
            branch: "workspace2".into(),
            state: RefState::Present(ready),
        },
    ];
    guards.sort_by(|a, b| a.branch.cmp(&b.branch));
    let request = RefUpdateRequest {
        project,
        transaction: transaction(92),
        operation,
        source: plan.source.clone(),
        expected_source: RefState::Present(fixture.original),
        replacement_source: RefState::Present(fixture.boundary),
        plan_checkpoint: genesis,
        mapping_checkpoint: ready,
        ownership_checkpoint: genesis,
        selected_range_commitment,
        archive: plan.archive.clone(),
        archive_head: fixture.original,
        onto: plan.onto.clone(),
        candidate: plan.candidate.clone(),
        workspace: plan.workspace.clone(),
        completion_transaction: transaction(93),
        completion_message: "Complete second independent publication".into(),
        read_guards: guards,
    };
    let prepared = repository
        .prepare_rebase_workspace(genesis, ready, MaintenanceLimits::default())
        .unwrap();
    let receipt = repository.publish_rebase(&prepared, &request).unwrap();
    assert!(!receipt.replayed);
    assert_ne!(receipt.event_id, fixture.event.id().unwrap());
    assert_eq!(
        repository.head("second-source").unwrap(),
        Some(fixture.boundary)
    );
}

#[test]
fn two_distinct_events_share_every_typed_and_global_verification_allowance() {
    use std::time::Duration;
    let fixture = published();
    publish_second_operation(&fixture);
    let repository = &fixture.repository;
    let observed = repository.verify(MaintenanceLimits::default()).unwrap();
    assert_eq!(observed.ref_events, 2);
    let work = observed.ref_event_audit;
    let mut exact = MaintenanceLimits::default();
    exact.rebase_audit.max_immutable_fetches = work.immutable_fetches;
    exact.rebase_audit.max_immutable_bytes = work.immutable_bytes;
    exact.rebase_audit.max_workspace_revisions = work.workspace_revisions;
    exact.rebase_audit.max_row_work = work.row_work;
    exact.rebase_audit.max_delta_work = work.delta_work;
    exact.rebase_audit.max_model_edges = work.model_edges;
    exact.rebase_audit.max_scratch_bytes = work.peak_scratch_bytes;
    exact.rebase_audit.max_decision_bytes = work.peak_decision_bytes;
    let before = archive(repository);
    let floor = witness(&fixture.path);
    let checked = repository.verify(exact).unwrap();
    assert_eq!(checked.ref_event_audit, work);
    for field in 0..8 {
        let mut short = exact;
        let maximum = match field {
            0 => &mut short.rebase_audit.max_immutable_fetches,
            1 => &mut short.rebase_audit.max_immutable_bytes,
            2 => &mut short.rebase_audit.max_workspace_revisions,
            3 => &mut short.rebase_audit.max_row_work,
            4 => &mut short.rebase_audit.max_delta_work,
            5 => &mut short.rebase_audit.max_model_edges,
            6 => &mut short.rebase_audit.max_scratch_bytes,
            _ => &mut short.rebase_audit.max_decision_bytes,
        };
        assert!(*maximum > 0, "budget field {field} must be exercised");
        *maximum -= 1;
        assert!(
            matches!(repository.verify(short), Err(Error::Limit(_))),
            "field {field}"
        );
        assert_eq!(archive(repository), before);
        assert_eq!(witness(&fixture.path), floor);
    }
    let mut expired = exact;
    expired.rebase_audit.max_duration = Duration::ZERO;
    assert!(matches!(repository.verify(expired), Err(Error::Limit(_))));
    let mut global = exact;
    global.max_transactions = observed.transactions + observed.ref_events;
    global.max_bytes = observed.object_bytes + observed.ref_event_bytes;
    assert_eq!(repository.verify(global).unwrap().ref_events, 2);
    let mut short_transactions = global;
    short_transactions.max_transactions -= 1;
    assert!(matches!(
        repository.verify(short_transactions),
        Err(Error::Limit(_))
    ));
    let mut short_bytes = global;
    short_bytes.max_bytes -= 1;
    assert!(matches!(
        repository.verify(short_bytes),
        Err(Error::Limit(_))
    ));
    assert_eq!(archive(repository), before);
    assert_eq!(witness(&fixture.path), floor);
}
