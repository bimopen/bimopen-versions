// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
#![cfg(all(feature = "native-store", not(target_family = "wasm")))]
//! Operational namespace and complete-format retirement through public APIs.
use gitb_core::{
    Change, CommitRequest, ContentId, ElementId, Error, IncomingRef, MaintenanceLimits,
    MergeCommitRequest, MergeParentLimits, ProjectId, RebaseOperationId, Repository, Result,
    TransactionId,
    rebase_data::{self, RebaseDecision, RebaseMode, RebasePlan},
    ref_event::{RefGuard, RefOnto, RefState, RefUpdateRequest},
};
use std::{cell::Cell, fs, path::PathBuf};

fn tx(mark: u8) -> TransactionId {
    TransactionId::from_bytes([mark; 16])
}
fn element(mark: u8) -> ElementId {
    ElementId::from_bytes([mark; 16])
}
fn request(branch: &str, mark: u8, parent: Option<ContentId>) -> CommitRequest {
    CommitRequest {
        branch: branch.into(),
        transaction: tx(mark),
        expected_head: parent,
        changes: vec![Change {
            element: element(90),
            expected: None,
            value: Some(b"independent new record".to_vec()),
        }],
        message: "Namespace operation probe".into(),
    }
}
fn reused<T>(result: Result<T>) {
    assert!(matches!(result, Err(Error::TransactionReused)));
}
fn retired<T>(result: Result<T>) {
    assert!(matches!(result, Err(Error::Invalid(_))));
}
struct Fixture {
    repository: Repository,
    path: PathBuf,
    plan: RebasePlan,
    genesis: ContentId,
    decision_head: ContentId,
    ready: ContentId,
    published: ContentId,
    mapped: ContentId,
    decision: RebaseDecision,
    model: Option<CommitRequest>,
    publication: RefUpdateRequest,
    _directory: tempfile::TempDir,
}
impl Fixture {
    fn new(applied: bool) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("namespace");
        let repository = Repository::create(&path, ProjectId::from_bytes([111; 16])).unwrap();
        let base_request = CommitRequest {
            branch: "main".into(),
            transaction: tx(1),
            expected_head: None,
            changes: vec![Change {
                element: element(7),
                expected: None,
                value: Some(b"base".to_vec()),
            }],
            message: "Original boundary".into(),
        };
        let boundary = repository.commit(&base_request).unwrap().revision;
        let original = repository
            .commit(&CommitRequest {
                branch: "main".into(),
                transaction: tx(2),
                expected_head: Some(boundary),
                changes: vec![Change {
                    element: element(7),
                    expected: Some(Repository::blob_id(b"base")),
                    value: Some(b"selected".to_vec()),
                }],
                message: "Original selected step".into(),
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
        let operation = RebaseOperationId::from_bytes([112; 16]);
        let sources = vec![original];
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
            selected_range_commitment: rebase_data::range_commitment(
                project, operation, boundary, &sources,
            )
            .unwrap(),
            sources,
        };
        let genesis = {
            let p = repository
                .prepare_rebase_start(&plan, MaintenanceLimits::default())
                .unwrap();
            repository.start_rebase(&p, tx(10)).unwrap().revision
        };
        let decision = {
            let p = repository
                .prepare_rebase_workspace(genesis, genesis, MaintenanceLimits::default())
                .unwrap();
            RebaseDecision {
                context: p
                    .step_context(ContentId::hash(b"opaque namespace fixture choice"))
                    .unwrap(),
                decision_profile: 1,
                payload: b"explicit generic local choice".to_vec(),
            }
        };
        let decision_head = {
            let p = repository
                .prepare_rebase_workspace(genesis, genesis, MaintenanceLimits::default())
                .unwrap();
            repository
                .record_rebase_decision(&p, &decision, tx(11))
                .unwrap()
                .revision
        };
        let model = applied.then(|| CommitRequest {
            branch: "candidate".into(),
            transaction: tx(13),
            expected_head: Some(boundary),
            changes: vec![Change {
                element: element(7),
                expected: Some(Repository::blob_id(b"base")),
                value: Some(b"selected".to_vec()),
            }],
            message: "Actual changed-only generic reapplication".into(),
        });
        let (mapped, ready) = {
            let p = repository
                .prepare_rebase_workspace(genesis, decision_head, MaintenanceLimits::default())
                .unwrap();
            if let Some(model) = &model {
                let (model, completion) = repository.apply_rebase_step(&p, model, tx(12)).unwrap();
                (model.revision, completion.revision)
            } else {
                (
                    boundary,
                    repository.skip_rebase_step(&p, tx(12)).unwrap().revision,
                )
            }
        };
        let mut read_guards = vec![
            RefGuard {
                branch: "archive".into(),
                state: RefState::Present(original),
            },
            RefGuard {
                branch: "candidate".into(),
                state: RefState::Present(mapped),
            },
            RefGuard {
                branch: "workspace".into(),
                state: RefState::Present(ready),
            },
            RefGuard {
                branch: "onto".into(),
                state: RefState::Present(boundary),
            },
        ];
        read_guards.sort_unstable_by(|a, b| a.branch.cmp(&b.branch));
        let publication = RefUpdateRequest {
            project,
            transaction: tx(20),
            operation,
            source: "main".into(),
            expected_source: RefState::Present(original),
            replacement_source: RefState::Present(mapped),
            plan_checkpoint: genesis,
            mapping_checkpoint: ready,
            ownership_checkpoint: genesis,
            selected_range_commitment: plan.selected_range_commitment,
            archive: "archive".into(),
            archive_head: original,
            onto: plan.onto.clone(),
            candidate: "candidate".into(),
            workspace: "workspace".into(),
            completion_transaction: tx(21),
            completion_message: "Publish exact namespace fixture".into(),
            read_guards,
        };
        let published = {
            let p = repository
                .prepare_rebase_workspace(genesis, ready, MaintenanceLimits::default())
                .unwrap();
            repository
                .publish_rebase(&p, &publication)
                .unwrap()
                .completion
                .revision
        };
        Self {
            repository,
            path,
            plan,
            genesis,
            decision_head,
            ready,
            published,
            mapped,
            decision,
            model,
            publication,
            _directory: directory,
        }
    }
    fn snapshot(&self) -> (Vec<u8>, Vec<u8>) {
        let mut bytes = Vec::new();
        self.repository
            .write_backup(&mut bytes, MaintenanceLimits::default())
            .unwrap();
        (
            bytes,
            fs::read(self.path.join(".gitb-storage/witness.json")).unwrap(),
        )
    }
    fn merge(&self, mark: u8) -> MergeCommitRequest {
        MergeCommitRequest {
            branch: "main".into(),
            transaction: tx(mark),
            expected_head: self.mapped,
            additional_parents: vec![self.plan.original_tip],
            changes: vec![],
            message: "Exact additional parent namespace probe".into(),
        }
    }
}

#[test]
fn event_identity_cannot_acknowledge_any_draft_writer_or_retained_lookup() {
    let f = Fixture::new(false);
    let before = f.snapshot();
    let request = request("main", 20, Some(f.mapped));
    let capabilities = f.repository.local_draft_capabilities().unwrap();
    reused(f.repository.retained_draft_receipt(&request));
    reused(
        f.repository
            .retained_draft_receipt_capability(&request, true),
    );
    reused(
        f.repository
            .retained_draft_receipt_capabilities(&request, capabilities),
    );
    reused(f.repository.commit(&request));
    reused(f.repository.commit_in_local_draft_profile(&request));
    reused(
        f.repository
            .commit_in_local_draft_capability(&request, true),
    );
    reused(
        f.repository
            .commit_in_local_draft_capabilities(&request, capabilities),
    );
    assert_eq!(f.repository.head("main").unwrap(), Some(f.mapped));
    assert_eq!(f.repository.head("workspace").unwrap(), Some(f.published));
    assert_eq!(f.snapshot(), before);
}

#[test]
fn event_identity_refuses_merge_receipts_and_merge_writer_before_acknowledgment() {
    let f = Fixture::new(false);
    let before = f.snapshot();
    let merge_request = f.merge(20);
    let capabilities = f.repository.local_draft_capabilities().unwrap();
    let proof = f
        .repository
        .prepare_merge_parents(
            merge_request.expected_head,
            &merge_request.additional_parents,
            MergeParentLimits::default(),
        )
        .unwrap();
    reused(f.repository.retained_merge_receipt(&merge_request));
    reused(
        f.repository
            .retained_merge_receipt_capabilities(&merge_request, capabilities),
    );
    reused(f.repository.commit_merge(&merge_request, &proof));
    let called = Cell::new(false);
    reused(f.repository.commit_merge_pair(&merge_request, &proof, |_| {
        called.set(true);
        Ok(request("workspace", 80, Some(f.published)))
    }));
    assert!(!called.get());
    assert_eq!(f.snapshot(), before);
}

#[test]
fn both_atomic_pair_positions_reject_event_identity_without_publishing_the_other_side() {
    let f = Fixture::new(false);
    let before = f.snapshot();
    let capabilities = f.repository.local_draft_capabilities().unwrap();
    let occupied = request("main", 20, Some(f.mapped));
    let called = Cell::new(false);
    reused(f.repository.commit_pair(&occupied, |_| {
        called.set(true);
        Ok(request("workspace", 80, Some(f.published)))
    }));
    assert!(!called.get());
    reused(
        f.repository
            .commit_pair_in_local_draft_capabilities(&occupied, capabilities, |_| {
                panic!("event identity must refuse before callback")
            }),
    );
    let first = request("main", 81, Some(f.mapped));
    reused(
        f.repository
            .commit_pair(&first, |_| Ok(request("workspace", 20, Some(f.published)))),
    );
    reused(
        f.repository
            .commit_pair_in_local_draft_capabilities(&first, capabilities, |_| {
                Ok(request("workspace", 20, Some(f.published)))
            }),
    );
    let merge = f.merge(82);
    let proof = f
        .repository
        .prepare_merge_parents(
            merge.expected_head,
            &merge.additional_parents,
            MergeParentLimits::default(),
        )
        .unwrap();
    reused(f.repository.commit_merge_pair(&merge, &proof, |_| {
        Ok(request("workspace", 20, Some(f.published)))
    }));
    assert_eq!(f.repository.head("main").unwrap(), Some(f.mapped));
    assert_eq!(f.repository.head("workspace").unwrap(), Some(f.published));
    assert_eq!(f.snapshot(), before);
    assert!(
        f.repository
            .retained_draft_receipt(&first)
            .unwrap()
            .is_none()
    );
    assert!(
        f.repository
            .retained_merge_receipt(&merge)
            .unwrap()
            .is_none()
    );
}

#[test]
fn complete_format_change_retires_start_decision_skip_applied_and_publication_tokens() {
    for applied in [false, true] {
        let f = Fixture::new(applied);
        let start = f
            .repository
            .prepare_rebase_start(&f.plan, MaintenanceLimits::default())
            .unwrap();
        let active = f
            .repository
            .prepare_rebase_workspace(f.genesis, f.genesis, MaintenanceLimits::default())
            .unwrap();
        let decided = f
            .repository
            .prepare_rebase_workspace(f.genesis, f.decision_head, MaintenanceLimits::default())
            .unwrap();
        let ready = f
            .repository
            .prepare_rebase_workspace(f.genesis, f.ready, MaintenanceLimits::default())
            .unwrap();
        f.repository.enable_authority_journal().unwrap();
        let before = f.snapshot();
        retired(f.repository.start_rebase(&start, tx(10)));
        retired(
            f.repository
                .record_rebase_decision(&active, &f.decision, tx(11)),
        );
        if applied {
            retired(
                f.repository
                    .apply_rebase_step(&decided, f.model.as_ref().unwrap(), tx(12)),
            );
        } else {
            retired(f.repository.skip_rebase_step(&decided, tx(12)));
        }
        retired(f.repository.skip_rebase_step(&decided, tx(83)));
        let fresh_model = CommitRequest {
            branch: "candidate".into(),
            transaction: tx(84),
            expected_head: Some(f.plan.boundary),
            changes: vec![Change {
                element: element(7),
                expected: Some(Repository::blob_id(b"base")),
                value: Some(b"other selected value".to_vec()),
            }],
            message: "Fresh operation must also retire".into(),
        };
        retired(
            f.repository
                .apply_rebase_step(&decided, &fresh_model, tx(85)),
        );
        retired(f.repository.publish_rebase(&ready, &f.publication));
        assert_eq!(f.repository.head("main").unwrap(), Some(f.mapped));
        assert_eq!(f.repository.head("workspace").unwrap(), Some(f.published));
        assert_eq!(
            f.repository
                .verify(MaintenanceLimits::default())
                .unwrap()
                .ref_events,
            1
        );
        assert_eq!(f.snapshot(), before);
    }
}

struct IndependentModel {
    repository: Repository,
    path: PathBuf,
    head: ContentId,
    _directory: tempfile::TempDir,
}
impl IndependentModel {
    // 0=plain, 1=DAG, 2=event capability. The matching project is deliberate;
    // histories/physical replicas are otherwise independent and healthy.
    fn new(capability: u8) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("independent");
        let repository = Repository::create(&path, ProjectId::from_bytes([111; 16])).unwrap();
        if capability >= 1 {
            repository
                .upgrade_merge_dag(MaintenanceLimits::default())
                .unwrap();
        }
        if capability >= 2 {
            repository
                .upgrade_ref_events(MaintenanceLimits::default())
                .unwrap();
        }
        let head = repository
            .commit(&request("main", 20, None))
            .unwrap()
            .revision;
        Self {
            repository,
            path,
            head,
            _directory: directory,
        }
    }
    fn snapshot(&self) -> (Vec<u8>, Vec<u8>) {
        let mut bytes = Vec::new();
        self.repository
            .write_backup(&mut bytes, MaintenanceLimits::default())
            .unwrap();
        (
            bytes,
            fs::read(self.path.join(".gitb-storage/witness.json")).unwrap(),
        )
    }
}

#[test]
fn incoming_event_refuses_independent_target_model_occupancy_before_alias_or_catalog_effects() {
    let source = Fixture::new(false);
    let mut target = IndependentModel::new(2);
    assert_eq!(
        source
            .repository
            .verify(MaintenanceLimits::default())
            .unwrap()
            .ref_events,
        1
    );
    assert_eq!(
        target
            .repository
            .verify(MaintenanceLimits::default())
            .unwrap()
            .ref_events,
        0
    );
    target.repository.create_branch("catalog", None).unwrap();
    let catalog = request("catalog", 201, None);
    let before_target = target.snapshot();
    let before_source = source.snapshot();
    let incoming = [IncomingRef {
        alias: "received/probe".into(),
        head: Some(source.mapped),
    }];
    assert!(matches!(
        target.repository.intake_local_draft(
            &source.repository,
            &incoming,
            Some(&catalog),
            MaintenanceLimits::default()
        ),
        Err(Error::TransactionReused) | Err(Error::Integrity(_))
    ));
    assert_eq!(target.repository.head("main").unwrap(), Some(target.head));
    assert_eq!(target.repository.head("catalog").unwrap(), None);
    assert!(matches!(
        target.repository.head("received/probe"),
        Err(Error::BranchMissing(_))
    ));
    assert!(
        target
            .repository
            .retained_draft_receipt(&catalog)
            .unwrap()
            .is_none()
    );
    assert_eq!(target.snapshot(), before_target);
    assert_eq!(source.snapshot(), before_source);
}

#[test]
fn incoming_plain_or_dag_model_refuses_existing_target_event_before_union_side_effects() {
    for capability in [0, 1] {
        let source = IndependentModel::new(capability);
        let mut target = Fixture::new(false);
        assert_eq!(
            source
                .repository
                .verify(MaintenanceLimits::default())
                .unwrap()
                .ref_events,
            0
        );
        assert_eq!(
            target
                .repository
                .verify(MaintenanceLimits::default())
                .unwrap()
                .ref_events,
            1
        );
        target.repository.create_branch("catalog", None).unwrap();
        let catalog = request("catalog", 201, None);
        let before_target = target.snapshot();
        let before_source = source.snapshot();
        let incoming = [IncomingRef {
            alias: "received/probe".into(),
            head: Some(source.head),
        }];
        assert!(matches!(
            target.repository.intake_local_draft(
                &source.repository,
                &incoming,
                Some(&catalog),
                MaintenanceLimits::default()
            ),
            Err(Error::TransactionReused) | Err(Error::Integrity(_))
        ));
        assert_eq!(target.repository.head("main").unwrap(), Some(target.mapped));
        assert_eq!(
            target.repository.head("workspace").unwrap(),
            Some(target.published)
        );
        assert_eq!(target.repository.head("catalog").unwrap(), None);
        assert!(matches!(
            target.repository.head("received/probe"),
            Err(Error::BranchMissing(_))
        ));
        assert!(
            target
                .repository
                .retained_draft_receipt(&catalog)
                .unwrap()
                .is_none()
        );
        assert_eq!(target.snapshot(), before_target);
        assert_eq!(source.snapshot(), before_source);
    }
}
