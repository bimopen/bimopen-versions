// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
#![cfg(all(feature = "native-store", not(target_family = "wasm")))]

use bimv_core::{
    Change, CommitRequest, ContentId, ElementId, Error, Limits, MaintenanceLimits, ProjectId,
    RebaseOperationId, Repository, TransactionId,
    rebase_data::{
        self, RebaseDecision, RebaseMode, RebasePhase, RebasePlan, RebasePublication, RebaseState,
    },
    ref_event::{RefGuard, RefOnto, RefState, RefUpdateEvent, RefUpdateRequest},
};
use std::{fs, path::PathBuf};

fn tx(mark: u8) -> TransactionId {
    TransactionId::from_bytes([mark; 16])
}
fn element(mark: u8) -> ElementId {
    ElementId::from_bytes([mark; 16])
}
fn commit(
    repository: &Repository,
    branch: &str,
    transaction: u8,
    parent: Option<ContentId>,
    key: ElementId,
    expected: Option<ContentId>,
    value: &[u8],
) -> ContentId {
    repository
        .commit(&CommitRequest {
            branch: branch.into(),
            transaction: tx(transaction),
            expected_head: parent,
            changes: vec![Change {
                element: key,
                expected,
                value: Some(value.to_vec()),
            }],
            message: "Publication fixture draft".into(),
        })
        .unwrap()
        .revision
}
struct Fixture {
    // Close the native handle before the directory on locking platforms.
    repository: Repository,
    path: PathBuf,
    plan: RebasePlan,
    genesis: ContentId,
    ready: ContentId,
    original: ContentId,
    onto: ContentId,
    _directory: tempfile::TempDir,
}
impl Fixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("publication");
        let repository = Repository::create(&path, ProjectId::from_bytes([71; 16])).unwrap();
        let boundary = commit(&repository, "main", 1, None, element(7), None, b"base");
        let original = commit(
            &repository,
            "main",
            2,
            Some(boundary),
            element(7),
            Some(Repository::blob_id(b"base")),
            b"selected",
        );
        repository
            .create_branch("upstream", Some(boundary))
            .unwrap();
        let onto = commit(
            &repository,
            "upstream",
            3,
            Some(boundary),
            element(7),
            Some(Repository::blob_id(b"base")),
            b"selected",
        );
        assert_ne!(original, onto);
        repository
            .upgrade_merge_dag(MaintenanceLimits::default())
            .unwrap();
        repository
            .upgrade_ref_events(MaintenanceLimits::default())
            .unwrap();
        let project = repository.project();
        let operation = RebaseOperationId::from_bytes([72; 16]);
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
                branch: "upstream".into(),
                revision: onto,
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
            let prepared = repository
                .prepare_rebase_start(&plan, MaintenanceLimits::default())
                .unwrap();
            repository.start_rebase(&prepared, tx(20)).unwrap().revision
        };
        let decision_head = {
            let prepared = repository
                .prepare_rebase_workspace(genesis, genesis, MaintenanceLimits::default())
                .unwrap();
            let decision = RebaseDecision {
                context: prepared
                    .step_context(ContentId::hash(b"resolve already present selected value"))
                    .unwrap(),
                decision_profile: 1,
                payload: b"generic selected result equals mapped state".to_vec(),
            };
            repository
                .record_rebase_decision(&prepared, &decision, tx(21))
                .unwrap()
                .revision
        };
        let ready = {
            let prepared = repository
                .prepare_rebase_workspace(genesis, decision_head, MaintenanceLimits::default())
                .unwrap();
            repository
                .skip_rebase_step(&prepared, tx(22))
                .unwrap()
                .revision
        };
        Self {
            repository,
            path,
            plan,
            genesis,
            ready,
            original,
            onto,
            _directory: directory,
        }
    }
    fn request(&self) -> RefUpdateRequest {
        let mut guards = vec![
            RefGuard {
                branch: "archive".into(),
                state: RefState::Present(self.original),
            },
            RefGuard {
                branch: "candidate".into(),
                state: RefState::Present(self.onto),
            },
            RefGuard {
                branch: "workspace".into(),
                state: RefState::Present(self.ready),
            },
            RefGuard {
                branch: "upstream".into(),
                state: RefState::Present(self.onto),
            },
        ];
        guards.sort_unstable_by(|a, b| a.branch.cmp(&b.branch));
        RefUpdateRequest {
            project: self.repository.project(),
            transaction: tx(40),
            operation: self.plan.operation,
            source: "main".into(),
            expected_source: RefState::Present(self.original),
            replacement_source: RefState::Present(self.onto),
            plan_checkpoint: self.genesis,
            mapping_checkpoint: self.ready,
            ownership_checkpoint: self.genesis,
            selected_range_commitment: self.plan.selected_range_commitment,
            archive: "archive".into(),
            archive_head: self.original,
            onto: self.plan.onto.clone(),
            candidate: "candidate".into(),
            workspace: "workspace".into(),
            completion_transaction: tx(41),
            completion_message: "Publish exact local mapped result".into(),
            read_guards: guards,
        }
    }
    fn snapshot(&self) -> (Vec<u8>, Vec<u8>) {
        let mut backup = Vec::new();
        self.repository
            .write_backup(&mut backup, MaintenanceLimits::default())
            .unwrap();
        (
            backup,
            fs::read(self.path.join(".bimv-storage/witness.json")).unwrap(),
        )
    }
    fn extra(&self, request: &mut RefUpdateRequest, state: RefState) {
        request.read_guards.push(RefGuard {
            branch: "extra".into(),
            state,
        });
        request
            .read_guards
            .sort_unstable_by(|a, b| a.branch.cmp(&b.branch));
    }
}

#[test]
fn publication_moves_only_source_and_exact_completion_with_all_history_retained() {
    let f = Fixture::new();
    let request = f.request();
    let prepared = f
        .repository
        .prepare_rebase_workspace(f.genesis, f.ready, MaintenanceLimits::default())
        .unwrap();
    let receipt = f.repository.publish_rebase(&prepared, &request).unwrap();
    assert!(!receipt.replayed);
    assert!(!receipt.completion.replayed);
    assert_eq!(receipt.event_transaction, request.transaction);
    assert_eq!(
        receipt.event_id,
        RefUpdateEvent::new(request).unwrap().id().unwrap()
    );
    assert_eq!(f.repository.head("main").unwrap(), Some(f.onto));
    assert_eq!(f.repository.head("archive").unwrap(), Some(f.original));
    assert_eq!(f.repository.head("candidate").unwrap(), Some(f.onto));
    assert_eq!(f.repository.head("upstream").unwrap(), Some(f.onto));
    assert_eq!(
        f.repository.head("workspace").unwrap(),
        Some(receipt.completion.revision)
    );
    assert_eq!(
        f.repository
            .bounded_revision(receipt.completion.revision)
            .unwrap()
            .parent,
        Some(f.ready)
    );
    let publication = f
        .repository
        .value_bounded(
            receipt.completion.revision,
            rebase_data::publication_key(),
            16 << 10,
        )
        .unwrap()
        .unwrap();
    let publication = RebasePublication::decode(&publication).unwrap();
    assert_eq!(publication.event_id, receipt.event_id);
    assert_eq!(publication.event_transaction, receipt.event_transaction);
    let state = f
        .repository
        .value_bounded(
            receipt.completion.revision,
            rebase_data::state_key(),
            16 << 10,
        )
        .unwrap()
        .unwrap();
    assert!(
        matches!(RebaseState::decode(&state).unwrap().phase,RebasePhase::Published{event_id,..} if event_id==receipt.event_id)
    );
    assert_eq!(
        f.repository
            .value_bounded(f.original, element(7), 64)
            .unwrap(),
        Some(b"selected".to_vec())
    );
    assert_eq!(
        f.repository
            .verify(MaintenanceLimits::default())
            .unwrap()
            .ref_events,
        1
    );
}

#[test]
fn exact_retry_after_later_source_and_workspace_heads_never_rewinds_or_commits() {
    let f = Fixture::new();
    let request = f.request();
    let prepared = f
        .repository
        .prepare_rebase_workspace(f.genesis, f.ready, MaintenanceLimits::default())
        .unwrap();
    let first = f.repository.publish_rebase(&prepared, &request).unwrap();
    let source = commit(
        &f.repository,
        "main",
        50,
        Some(f.onto),
        element(8),
        None,
        b"later source",
    );
    let workspace = commit(
        &f.repository,
        "workspace",
        51,
        Some(first.completion.revision),
        element(9),
        None,
        b"later workspace",
    );
    let before = f.snapshot();
    let limits = MaintenanceLimits::default();
    let observed = f
        .repository
        .inspect_guarded_rebase_workspace(f.genesis, first.completion.revision, limits)
        .unwrap();
    assert_eq!(observed.genesis(), f.genesis);
    assert_eq!(observed.checkpoint(), first.completion.revision);
    assert_eq!(observed.plan(), &f.plan);
    assert_eq!(
        observed.state().phase,
        RebasePhase::Published {
            event_transaction: first.event_transaction,
            event_id: first.event_id,
            source_old_tip: f.original,
            source_new_tip: f.onto,
        }
    );
    assert_eq!(observed.publication().unwrap().request, request);
    assert!(observed.retained_decision().is_none());
    let ready = f
        .repository
        .inspect_guarded_rebase_workspace(f.genesis, f.ready, limits)
        .unwrap();
    assert_eq!(ready.state().phase, RebasePhase::Ready);
    assert!(ready.publication().is_none());
    assert!(
        f.repository
            .prepare_rebase_workspace(f.genesis, first.completion.revision, limits)
            .is_err()
    );
    let mut limited = limits;
    limited.rebase_audit.max_workspace_revisions = 3;
    assert!(matches!(
        f.repository.inspect_guarded_rebase_workspace(
            f.genesis,
            first.completion.revision,
            limited
        ),
        Err(Error::Limit(_))
    ));
    assert_eq!(f.snapshot(), before);
    let retry = f.repository.publish_rebase(&prepared, &request).unwrap();
    assert!(retry.replayed && retry.completion.replayed);
    assert_eq!(retry.event_id, first.event_id);
    assert_eq!(retry.completion.revision, first.completion.revision);
    assert_eq!(f.repository.head("main").unwrap(), Some(source));
    assert_eq!(f.repository.head("workspace").unwrap(), Some(workspace));
    assert_eq!(f.snapshot(), before);
    let mut changed = request;
    changed.completion_message.push_str(" changed");
    assert!(matches!(
        f.repository.publish_rebase(&prepared, &changed),
        Err(Error::TransactionReused)
    ));
    assert_eq!(f.snapshot(), before);
}

#[test]
fn each_required_live_reference_guard_refuses_without_any_publication_effect() {
    for (index, branch) in ["main", "archive", "candidate", "upstream", "workspace"]
        .iter()
        .enumerate()
    {
        let f = Fixture::new();
        let request = f.request();
        let prepared = f
            .repository
            .prepare_rebase_workspace(f.genesis, f.ready, MaintenanceLimits::default())
            .unwrap();
        let old = f.repository.head(branch).unwrap();
        commit(
            &f.repository,
            branch,
            60 + index as u8,
            old,
            element(90),
            None,
            b"competing local work",
        );
        let before = f.snapshot();
        assert!(
            matches!(
                f.repository.publish_rebase(&prepared, &request),
                Err(Error::HeadChanged)
            ),
            "guard {branch}"
        );
        assert_eq!(f.snapshot(), before, "guard {branch}");
    }
}

#[test]
fn additional_absent_and_occupied_empty_predicates_remain_distinct() {
    for occupied in [false, true] {
        let f = Fixture::new();
        if occupied {
            f.repository.create_branch("extra", None).unwrap();
        }
        let mut request = f.request();
        f.extra(
            &mut request,
            if occupied {
                RefState::Absent
            } else {
                RefState::PresentEmpty
            },
        );
        let prepared = f
            .repository
            .prepare_rebase_workspace(f.genesis, f.ready, MaintenanceLimits::default())
            .unwrap();
        let before = f.snapshot();
        assert!(matches!(
            f.repository.publish_rebase(&prepared, &request),
            Err(Error::HeadChanged)
        ));
        assert_eq!(f.snapshot(), before);
    }
}

#[test]
fn occupied_event_or_completion_model_identity_refuses_without_mixed_acknowledgment() {
    for event_transaction in [false, true] {
        let f = Fixture::new();
        let request = f.request();
        f.repository.create_branch("occupied", None).unwrap();
        let mark = if event_transaction { 40 } else { 41 };
        commit(
            &f.repository,
            "occupied",
            mark,
            None,
            element(91),
            None,
            b"different original operation",
        );
        let prepared = f
            .repository
            .prepare_rebase_workspace(f.genesis, f.ready, MaintenanceLimits::default())
            .unwrap();
        let before = f.snapshot();
        assert!(matches!(
            f.repository.publish_rebase(&prepared, &request),
            Err(Error::TransactionReused)
        ));
        assert_eq!(f.snapshot(), before);
    }
}

#[test]
fn additional_present_requires_actual_revision_closure_before_any_write() {
    for expected in [
        ContentId::hash(b"missing guard revision"),
        Repository::blob_id(b"selected"),
    ] {
        let f = Fixture::new();
        let mut request = f.request();
        f.extra(&mut request, RefState::Present(expected));
        let prepared = f
            .repository
            .prepare_rebase_workspace(f.genesis, f.ready, MaintenanceLimits::default())
            .unwrap();
        let before = f.snapshot();
        assert!(matches!(
            f.repository.publish_rebase(&prepared, &request),
            Err(Error::Missing(_)) | Err(Error::Integrity(_))
        ));
        assert_eq!(f.snapshot(), before);
    }
}

#[test]
fn private_ready_association_is_not_replaceable_by_identical_public_ids() {
    let first = Fixture::new();
    let second = Fixture::new();
    assert_eq!(first.genesis, second.genesis);
    assert_eq!(first.ready, second.ready);
    let prepared = first
        .repository
        .prepare_rebase_workspace(first.genesis, first.ready, MaintenanceLimits::default())
        .unwrap();
    let before = second.snapshot();
    assert!(matches!(
        second
            .repository
            .publish_rebase(&prepared, &second.request()),
        Err(Error::Invalid(_))
    ));
    assert_eq!(second.snapshot(), before);
    let active = first
        .repository
        .prepare_rebase_workspace(first.genesis, first.genesis, MaintenanceLimits::default())
        .unwrap();
    let before = first.snapshot();
    assert!(matches!(
        first.repository.publish_rebase(&active, &first.request()),
        Err(Error::Invalid(_))
    ));
    assert_eq!(first.snapshot(), before);
}

#[test]
fn configured_writer_caps_and_additional_guard_closure_caps_do_not_widen() {
    for limits in [
        Limits {
            max_changes: 1,
            ..Limits::default()
        },
        Limits {
            max_value_bytes: 0,
            ..Limits::default()
        },
        Limits {
            max_commit_bytes: 0,
            ..Limits::default()
        },
        Limits {
            max_message_bytes: 0,
            ..Limits::default()
        },
    ] {
        let mut f = Fixture::new();
        f.repository.set_limits(limits).unwrap();
        let request = f.request();
        let prepared = f
            .repository
            .prepare_rebase_workspace(f.genesis, f.ready, MaintenanceLimits::default())
            .unwrap();
        let before = f.snapshot();
        assert!(matches!(
            f.repository.publish_rebase(&prepared, &request),
            Err(Error::Limit(_))
        ));
        assert_eq!(f.snapshot(), before);
    }
    let f = Fixture::new();
    f.repository.create_branch("extra", None).unwrap();
    let changes = (100u128..200)
        .map(|index| Change {
            element: ElementId::from_bytes(index.to_be_bytes()),
            expected: None,
            value: Some(index.to_be_bytes().to_vec()),
        })
        .collect();
    let large = f
        .repository
        .commit(&CommitRequest {
            branch: "extra".into(),
            transaction: tx(75),
            expected_head: None,
            changes,
            message: "Larger independent guarded closure".into(),
        })
        .unwrap()
        .revision;
    let mut request = f.request();
    f.extra(&mut request, RefState::Present(large));
    let limits = MaintenanceLimits {
        max_objects: 64,
        ..MaintenanceLimits::default()
    };
    let prepared = f
        .repository
        .prepare_rebase_workspace(f.genesis, f.ready, limits)
        .unwrap();
    let before = f.snapshot();
    assert!(matches!(
        f.repository.publish_rebase(&prepared, &request),
        Err(Error::Limit(_))
    ));
    assert_eq!(f.snapshot(), before);
}
