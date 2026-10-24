// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Generated retained protocol data only, not a guarded/native writer proof.
use crate::{
    BranchId, Change, CommitRequest, ContentId, DomainId, ElementId, MaintenanceLimits, ProjectId,
    RebaseOperationId, Repository, TransactionId,
    identity::{
        crypto::{MemorySigner, Signer},
        policy::{ControlChange, PolicyState, SignedControlRecord, TrustAnchor},
    },
    realization_data::BranchBinding,
    rebase_data::{
        self, MappingOutcome, OriginalDeltaEntry, RebaseDecision, RebaseMapping, RebaseMode,
        RebasePhase, RebasePlan, RebaseState, RebaseStepContext, SkipReason,
    },
    rebase_guarded::{GuardedRebaseContext, RebasePurpose, guarded_request_commitment},
    rebase_request::{self, DecisionPreimage},
    ref_event::{RefGuard, RefOnto, RefState, RefUpdateEvent, RefUpdateRequest},
    repository::META,
    schema::{Profile, REF_EVENTS},
    tree::EditBudget,
};
use std::path::PathBuf;

pub(crate) fn transaction(mark: u8) -> TransactionId {
    TransactionId::from_bytes([mark; 16])
}
fn element() -> ElementId {
    ElementId::from_bytes([7; 16])
}
fn guarded_commit(
    repo: &Repository,
    request: &CommitRequest,
    plan: &RebasePlan,
    purpose: RebasePurpose,
    genesis: Option<ContentId>,
) -> ContentId {
    let context = GuardedRebaseContext {
        purpose,
        project: plan.project,
        operation: plan.operation,
        plan: plan.id().unwrap(),
        genesis,
        workspace_predecessor: request.expected_head,
    };
    let fingerprint = guarded_request_commitment(&context, request, repo.draft_limits()).unwrap();
    let write = repo.db.begin_write().unwrap();
    let receipt = repo
        .draft_in_transaction(&write, request, fingerprint, &mut EditBudget::default())
        .unwrap();
    assert!(!receipt.replayed);
    write.commit().unwrap();
    receipt.revision
}

pub(crate) struct StoredEventFixture {
    // Close the backend before removing private files on locking platforms.
    pub(crate) repository: Repository,
    pub(crate) path: PathBuf,
    pub(crate) event: RefUpdateEvent,
    pub(crate) genesis: ContentId,
    pub(crate) ready: ContentId,
    pub(crate) completion: ContentId,
    pub(crate) plan: RebasePlan,
    pub(crate) directory: tempfile::TempDir,
}
impl StoredEventFixture {
    pub(crate) fn new(base: Profile) -> Self {
        Self::configured(base, true, None, RebasePurpose::PublishCompletion)
    }
    pub(crate) fn configured(
        base: Profile,
        guarded_start: bool,
        extra_guard: Option<RefGuard>,
        completion_purpose: RebasePurpose,
    ) -> Self {
        Self::configured_history(base, guarded_start, false, extra_guard, completion_purpose)
    }
    pub(crate) fn legacy_history(base: Profile) -> Self {
        Self::configured_history(base, false, true, None, RebasePurpose::PublishCompletion)
    }
    fn configured_history(
        base: Profile,
        guarded_start: bool,
        legacy_steps: bool,
        extra_guard: Option<RefGuard>,
        completion_purpose: RebasePurpose,
    ) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("reference-events");
        let repository = Repository::create(&path, ProjectId::from_bytes([71; 16])).unwrap();
        let boundary = repository
            .commit(&CommitRequest {
                branch: "main".into(),
                transaction: transaction(1),
                expected_head: None,
                changes: vec![Change {
                    element: element(),
                    expected: None,
                    value: Some(b"boundary".to_vec()),
                }],
                message: "Original boundary".into(),
            })
            .unwrap()
            .revision;
        let original = repository
            .commit(&CommitRequest {
                branch: "main".into(),
                transaction: transaction(2),
                expected_head: Some(boundary),
                changes: vec![Change {
                    element: element(),
                    expected: Some(Repository::blob_id(b"boundary")),
                    value: Some(b"original".to_vec()),
                }],
                message: "Original selected step".into(),
            })
            .unwrap()
            .revision;
        repository
            .upgrade_merge_dag(MaintenanceLimits::default())
            .unwrap();
        repository
            .create_branch("candidate", Some(boundary))
            .unwrap();
        repository.create_branch("archive", Some(original)).unwrap();
        repository.create_branch("workspace", None).unwrap();
        repository.create_branch("onto", Some(boundary)).unwrap();
        let project = repository.project();
        let operation = RebaseOperationId::from_bytes([72; 16]);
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
        let start = rebase_request::genesis_request(&plan, transaction(10)).unwrap();
        let genesis = if guarded_start {
            guarded_commit(&repository, &start, &plan, RebasePurpose::Start, None)
        } else {
            repository.commit(&start).unwrap().revision
        };
        let state = RebaseState {
            project,
            operation,
            plan: plan.id().unwrap(),
            selected_range_commitment,
            next_index: 0,
            mapped_tip: boundary,
            mapping_digest: rebase_data::empty_mapping_digest(plan.id().unwrap()),
            phase: RebasePhase::Active,
        };
        let old_delta_commitment = rebase_data::original_delta_commitment(
            project,
            boundary,
            original,
            &[OriginalDeltaEntry {
                element: element(),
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
                adapter_context_commitment: ContentId::hash(b"opaque generated choice"),
            },
            decision_profile: 1,
            payload: b"Opaque Skipped correspondence, not a native no-op proof".to_vec(),
        };
        let decision_request = rebase_request::decision_update_request(
            &plan,
            &state,
            genesis,
            None,
            &decision,
            transaction(11),
        )
        .unwrap();
        let chosen = if legacy_steps {
            repository.commit(&decision_request).unwrap().revision
        } else {
            guarded_commit(
                &repository,
                &decision_request,
                &plan,
                RebasePurpose::Decision,
                Some(genesis),
            )
        };
        let mapping = RebaseMapping {
            project,
            operation,
            plan: plan.id().unwrap(),
            index: 0,
            original,
            original_parent: boundary,
            mapped_parent: boundary,
            decision_blob_id: decision.blob_id().unwrap(),
            old_delta_commitment,
            outcome: MappingOutcome::Skipped {
                equivalent_revision: boundary,
                reason: SkipReason::EmptyResolvedDelta,
            },
        };
        let mapping_request = rebase_request::mapping_completion_request(
            &plan,
            &state,
            chosen,
            DecisionPreimage {
                predecessor: genesis,
                decision: &decision,
            },
            &mapping,
            transaction(12),
        )
        .unwrap();
        let ready = if legacy_steps {
            repository.commit(&mapping_request).unwrap().revision
        } else {
            guarded_commit(
                &repository,
                &mapping_request,
                &plan,
                RebasePurpose::SkippedCompletion,
                Some(genesis),
            )
        };
        let ready_state = mapping.next_state(&plan, &state).unwrap();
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
        if let Some(guard) = extra_guard {
            guards.push(guard);
        }
        guards.sort_by(|a, b| a.branch.cmp(&b.branch));
        let event = RefUpdateEvent::new(RefUpdateRequest {
            project,
            transaction: transaction(90),
            operation,
            source: plan.source.clone(),
            expected_source: RefState::Present(original),
            replacement_source: RefState::Present(boundary),
            plan_checkpoint: genesis,
            mapping_checkpoint: ready,
            ownership_checkpoint: genesis,
            selected_range_commitment,
            archive: plan.archive.clone(),
            archive_head: original,
            onto: plan.onto.clone(),
            candidate: plan.candidate.clone(),
            workspace: plan.workspace.clone(),
            completion_transaction: transaction(91),
            completion_message: "Complete guarded reference publication".into(),
            read_guards: guards,
        })
        .unwrap();
        let completion_request = rebase_data::publication_completion_request(
            &plan,
            genesis,
            &ready_state,
            ready,
            &event,
        )
        .unwrap();
        let completion = guarded_commit(
            &repository,
            &completion_request,
            &plan,
            completion_purpose,
            Some(genesis),
        );
        if base.has_journal() {
            repository.enable_authority_journal().unwrap();
        }
        if base.has_realizations() {
            let mut root = MemorySigner::from_seed([74; 32]);
            let anchor =
                TrustAnchor::new(project, DomainId::from_bytes([73; 16]), root.public_key());
            repository.register_authority(anchor.clone()).unwrap();
            let bindings: Vec<_> = ["main", "candidate", "archive", "workspace", "onto"]
                .into_iter()
                .enumerate()
                .map(|(index, name)| BranchBinding {
                    name: name.into(),
                    branch: BranchId::from_bytes([80 + index as u8; 16]),
                    domain: anchor.domain(),
                })
                .collect();
            repository.enable_signed_realization(&bindings).unwrap();
            if base.has_credential_lifecycle() {
                let policy = PolicyState::new(anchor);
                let record = policy.prepare_control(
                    ControlChange::RequireCredentialProofs,
                    root.public_key().credential_id(),
                );
                let confirmation = record.digest().unwrap();
                let activation =
                    SignedControlRecord::sign_record(record, &mut root, confirmation).unwrap();
                repository
                    .enable_credential_lifecycle(&[activation])
                    .unwrap();
            }
        }
        // A private protected fixture may retain a future declared family. This
        // does not replace the public migration or full lifecycle qualification.
        let write = repository.db.begin_write().unwrap();
        write
            .open_table(REF_EVENTS)
            .unwrap()
            .insert(
                event.request.transaction.as_bytes().as_slice(),
                event.canonical_bytes().unwrap().as_slice(),
            )
            .unwrap();
        write
            .open_table(META)
            .unwrap()
            .insert(
                "format",
                base.with_dag().with_ref_events().unwrap().marker(),
            )
            .unwrap();
        write.commit().unwrap();
        Self {
            repository,
            path,
            event,
            genesis,
            ready,
            completion,
            plan,
            directory,
        }
    }
}
