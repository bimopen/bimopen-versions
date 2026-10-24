// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
#![cfg(all(feature = "native-store", not(target_family = "wasm")))]
//! Public-API retained history fixtures. These ordinary drafts establish only
//! generic correspondence, never native semantics or special atomic origin.
use gitb_core::{
    Change, CommitRequest, ContentId, ElementId, Error, IncomingRef, MaintenanceLimits,
    MergeCommitRequest, MergeParentLimits, ProjectId, RebaseAuditLimits, RebaseOperationId,
    Repository, TransactionId,
    rebase_data::{
        self, MappingOutcome, OriginalDeltaEntry, RebaseDecision, RebaseMapping, RebaseMode,
        RebasePhase, RebasePlan, RebaseState, RebaseStepContext, SkipReason,
    },
    rebase_request::{self, DecisionPreimage},
    ref_event::RefOnto,
};
use std::time::Duration;

fn key(n: u128) -> ElementId {
    ElementId::from_bytes(n.to_be_bytes())
}
fn tx(n: u128) -> TransactionId {
    TransactionId::from_bytes(n.to_be_bytes())
}
fn change(n: u128, old: Option<&[u8]>, new: Option<&[u8]>) -> Change {
    Change {
        element: key(n),
        expected: old.map(Repository::blob_id),
        value: new.map(<[u8]>::to_vec),
    }
}
fn commit(
    repo: &Repository,
    branch: &str,
    transaction: u128,
    parent: Option<ContentId>,
    changes: Vec<Change>,
) -> ContentId {
    repo.commit(&CommitRequest {
        branch: branch.into(),
        transaction: tx(transaction),
        expected_head: parent,
        changes,
        message: format!("Retained fixture {transaction}"),
    })
    .unwrap()
    .revision
}
struct Fixture {
    repo: Repository,
    directory: tempfile::TempDir,
    plan: RebasePlan,
    genesis: ContentId,
    head: ContentId,
    state: RebaseState,
    decision: Option<(ContentId, RebaseDecision)>,
    next_tx: u128,
}
impl Fixture {
    fn new(merge_boundary: bool, selected_merge: bool) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let repo = Repository::create(
            directory.path().join("repo"),
            ProjectId::from_bytes([91; 16]),
        )
        .unwrap();
        let base = commit(
            &repo,
            "main",
            1,
            None,
            vec![
                change(1, None, Some(b"base")),
                change(2, None, Some(b"stable")),
            ],
        );
        repo.upgrade_merge_dag(MaintenanceLimits::default())
            .unwrap();
        let mut boundary = base;
        let mut selected = None;
        if merge_boundary || selected_merge {
            repo.create_branch("side", Some(base)).unwrap();
            let side = commit(
                &repo,
                "side",
                2,
                Some(base),
                vec![change(3, None, Some(b"side"))],
            );
            let first = commit(
                &repo,
                "main",
                3,
                Some(base),
                vec![change(4, None, Some(b"first"))],
            );
            let request = MergeCommitRequest {
                branch: "main".into(),
                transaction: tx(4),
                expected_head: first,
                additional_parents: vec![side],
                changes: vec![],
                message: "Retained merge boundary".into(),
            };
            let proof = repo
                .prepare_merge_parents(first, &[side], MergeParentLimits::default())
                .unwrap();
            let merged = repo.commit_merge(&request, &proof).unwrap().revision;
            if selected_merge {
                boundary = first;
                selected = Some(merged);
            } else {
                boundary = merged;
            }
        }
        let sources = if let Some(merged) = selected {
            vec![merged]
        } else {
            let one = commit(
                &repo,
                "main",
                5,
                Some(boundary),
                vec![change(1, Some(b"base"), Some(b"old-one"))],
            );
            let two = commit(
                &repo,
                "main",
                6,
                Some(one),
                vec![change(2, Some(b"stable"), Some(b"old-two"))],
            );
            vec![one, two]
        };
        let project = repo.project();
        let operation = RebaseOperationId::from_bytes([92; 16]);
        let selected_range_commitment =
            rebase_data::range_commitment(project, operation, boundary, &sources).unwrap();
        let plan = RebasePlan {
            project,
            operation,
            adapter_profile: 1,
            native_codec: 2,
            projection: 1,
            replay_mode: RebaseMode::LinearSource,
            source: "logical/source".into(),
            original_tip: *sources.last().unwrap(),
            boundary,
            onto: RefOnto::ObservedHead {
                branch: "logical/onto".into(),
                revision: boundary,
            },
            candidate: "logical/candidate".into(),
            archive: "logical/archive".into(),
            workspace: "logical/workspace".into(),
            sources,
            selected_range_commitment,
        };
        repo.create_branch(&plan.candidate, Some(boundary)).unwrap();
        repo.create_branch(&plan.workspace, None).unwrap();
        let genesis = repo
            .commit(&rebase_request::genesis_request(&plan, tx(10)).unwrap())
            .unwrap()
            .revision;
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
        Self {
            repo,
            directory,
            plan,
            genesis,
            head: genesis,
            state,
            decision: None,
            next_tx: 11,
        }
    }
    fn transaction(&mut self) -> TransactionId {
        let id = tx(self.next_tx);
        self.next_tx += 1;
        id
    }
    fn old_delta(&self) -> ContentId {
        let position = self.state.next_index as usize;
        let original = self.plan.sources[position];
        let parent = if position == 0 {
            self.plan.boundary
        } else {
            self.plan.sources[position - 1]
        };
        let mut rows = Vec::new();
        self.repo
            .visit_changes(parent, original, Default::default(), |element, old, new| {
                rows.push(OriginalDeltaEntry { element, old, new });
                Ok(())
            })
            .unwrap();
        rebase_data::original_delta_commitment(
            self.plan.project,
            parent,
            original,
            &rows,
            rows.len(),
        )
        .unwrap()
    }
    fn new_decision(&self, payload: &[u8]) -> RebaseDecision {
        let index = self.state.next_index;
        RebaseDecision {
            context: RebaseStepContext {
                project: self.plan.project,
                operation: self.plan.operation,
                plan: self.plan.id().unwrap(),
                selected_range_commitment: self.plan.selected_range_commitment,
                index,
                original: self.plan.sources[index as usize],
                original_parent: if index == 0 {
                    self.plan.boundary
                } else {
                    self.plan.sources[index as usize - 1]
                },
                mapped_parent: self.state.mapped_tip,
                workspace_predecessor: self.head,
                old_delta_commitment: self.old_delta(),
                adapter_context_commitment: ContentId::hash(
                    b"Opaque adapter context, not a validity proof",
                ),
            },
            decision_profile: 1,
            payload: payload.to_vec(),
        }
    }
    fn decide(&mut self, payload: &[u8]) {
        let decision = self.new_decision(payload);
        let transaction = self.transaction();
        let previous = self
            .decision
            .as_ref()
            .map(|(predecessor, decision)| DecisionPreimage {
                predecessor: *predecessor,
                decision,
            });
        let request = rebase_request::decision_update_request(
            &self.plan,
            &self.state,
            self.head,
            previous,
            &decision,
            transaction,
        )
        .unwrap();
        let predecessor = self.head;
        self.head = self.repo.commit(&request).unwrap().revision;
        self.decision = Some((predecessor, decision));
    }
    fn mapping(&self, outcome: MappingOutcome) -> RebaseMapping {
        let decision = &self.decision.as_ref().unwrap().1;
        RebaseMapping {
            project: self.plan.project,
            operation: self.plan.operation,
            plan: self.plan.id().unwrap(),
            index: self.state.next_index,
            original: decision.context.original,
            original_parent: decision.context.original_parent,
            mapped_parent: self.state.mapped_tip,
            decision_blob_id: decision.blob_id().unwrap(),
            old_delta_commitment: decision.context.old_delta_commitment,
            outcome,
        }
    }
    fn finish_mapping(&mut self, mapping: RebaseMapping) {
        let transaction = self.transaction();
        let (predecessor, decision) = self.decision.as_ref().unwrap();
        let request = rebase_request::mapping_completion_request(
            &self.plan,
            &self.state,
            self.head,
            DecisionPreimage {
                predecessor: *predecessor,
                decision,
            },
            &mapping,
            transaction,
        )
        .unwrap();
        self.head = self.repo.commit(&request).unwrap().revision;
        self.state = mapping.next_state(&self.plan, &self.state).unwrap();
        self.decision = None;
    }
    fn apply(&mut self, extra_noop: bool) {
        let transaction = self.transaction();
        let mut changes = vec![change(1, Some(b"base"), Some(b"resolved"))];
        if extra_noop {
            changes.push(change(2, Some(b"stable"), Some(b"stable")));
        }
        let request = CommitRequest {
            branch: self.plan.candidate.clone(),
            transaction,
            expected_head: Some(self.state.mapped_tip),
            changes,
            message: "Apply exact resolved raw delta".into(),
        };
        let result = self.repo.commit(&request).unwrap().revision;
        let mapping = self.mapping(MappingOutcome::Applied {
            result_revision: result,
            model_transaction: transaction,
            request_commitment: self.repo.revision(result).unwrap().request,
        });
        self.finish_mapping(mapping);
    }
    fn skip(&mut self) {
        let mapping = self.mapping(MappingOutcome::Skipped {
            equivalent_revision: self.state.mapped_tip,
            reason: SkipReason::EmptyResolvedDelta,
        });
        self.finish_mapping(mapping);
    }
    fn inspect(&self) -> gitb_core::Result<gitb_core::RebaseWorkspaceInspection> {
        self.repo.inspect_rebase_workspace(
            self.genesis,
            self.head,
            RebaseAuditLimits::default(),
            MaintenanceLimits::default(),
        )
    }
    fn backup(&self, name: &str) -> ContentId {
        self.repo
            .export_backup(
                self.directory.path().join(name),
                MaintenanceLimits::default(),
            )
            .unwrap()
            .snapshot
    }
}

#[test]
fn replacement_applied_skipped_history_and_received_aliases_are_auditable() {
    let mut fixture = Fixture::new(false, false);
    fixture.decide(b"first choice");
    fixture.decide(b"replacement choice");
    fixture.apply(false);
    fixture.decide(b"empty resolved outcome is opaque to generic core");
    fixture.skip();
    let before = fixture.backup("before.backup");
    let report = fixture.inspect().unwrap();
    assert_eq!(
        (
            report.decisions,
            report.mappings,
            report.applied,
            report.skipped
        ),
        (3, 2, 1, 1)
    );
    assert_eq!(report.state, fixture.state);
    assert!(matches!(report.state.phase, RebasePhase::Ready));
    assert_eq!(report.work.workspace_revisions, 6);
    assert!(report.selected_closure.revisions >= 10);
    assert_eq!(fixture.backup("after.backup"), before);
    // Import the full immutable closure with an unrelated physical alias. None
    // of the declared logical names exist in the receiving repository.
    let mut received = Repository::create(
        fixture.directory.path().join("received"),
        fixture.plan.project,
    )
    .unwrap();
    received
        .upgrade_merge_dag(MaintenanceLimits::default())
        .unwrap();
    received
        .intake_local_draft(
            &fixture.repo,
            &[IncomingRef {
                alias: "received/history".into(),
                head: Some(fixture.head),
            }],
            None,
            MaintenanceLimits::default(),
        )
        .unwrap();
    for branch in [
        fixture.plan.source.as_str(),
        fixture.plan.archive.as_str(),
        fixture.plan.candidate.as_str(),
        fixture.plan.workspace.as_str(),
        "logical/onto",
    ] {
        assert!(received.head(branch).is_err());
    }
    let imported = received
        .inspect_rebase_workspace(
            fixture.genesis,
            fixture.head,
            RebaseAuditLimits::default(),
            MaintenanceLimits::default(),
        )
        .unwrap();
    assert_eq!(imported.state, report.state);
    assert_eq!(imported.work, report.work);
}

#[test]
fn transient_unknown_workspace_row_is_rejected_after_it_is_removed() {
    let mut fixture = Fixture::new(false, false);
    let extra = key(u128::MAX);
    let inserted = commit(
        &fixture.repo,
        &fixture.plan.workspace,
        70,
        Some(fixture.head),
        vec![Change {
            element: extra,
            expected: None,
            value: Some(b"hidden".to_vec()),
        }],
    );
    fixture.head = commit(
        &fixture.repo,
        &fixture.plan.workspace,
        71,
        Some(inserted),
        vec![Change {
            element: extra,
            expected: Some(Repository::blob_id(b"hidden")),
            value: None,
        }],
    );
    assert_eq!(
        fixture.repo.revision(fixture.genesis).unwrap().root,
        fixture.repo.revision(fixture.head).unwrap().root
    );
    fixture.repo.verify(MaintenanceLimits::default()).unwrap();
    assert!(matches!(fixture.inspect(), Err(Error::Integrity(_))));
}

#[test]
fn actual_old_delta_and_decision_introduction_parent_cannot_be_substituted() {
    for wrong_delta in [false, true] {
        let mut fixture = Fixture::new(false, false);
        let mut decision = fixture.new_decision(b"coherent but wrong context");
        let mut request = rebase_request::decision_update_request(
            &fixture.plan,
            &fixture.state,
            fixture.head,
            None,
            &decision,
            tx(70),
        )
        .unwrap();
        if wrong_delta {
            decision.context.old_delta_commitment = ContentId::hash(b"omitted original row");
        } else {
            decision.context.workspace_predecessor = fixture.plan.boundary;
        }
        // Preserve the fixed typed message and every other exact request field;
        // only the retained DECISION context is forged.
        request.changes[0].value = Some(decision.canonical_bytes().unwrap());
        fixture.head = fixture.repo.commit(&request).unwrap().revision;
        assert!(fixture.inspect().is_err());
    }
}

#[test]
fn complete_model_delta_refuses_an_extra_noop_request_predicate() {
    let mut fixture = Fixture::new(false, false);
    fixture.decide(b"apply");
    fixture.apply(true);
    fixture.repo.verify(MaintenanceLimits::default()).unwrap();
    assert!(matches!(fixture.inspect(), Err(Error::Integrity(_))));
}

#[test]
fn selected_merge_is_refused_but_excluded_merge_boundary_is_valid() {
    let selected = Fixture::new(false, true);
    assert!(selected.inspect().is_err());
    let mut excluded = Fixture::new(true, false);
    excluded.decide(b"skip first opaque outcome");
    excluded.skip();
    excluded.decide(b"skip second opaque outcome");
    excluded.skip();
    let report = excluded.inspect().unwrap();
    assert!(matches!(report.state.phase, RebasePhase::Ready));
    assert_eq!(report.selected_closure.merge_revisions, 1);
}

#[test]
fn aggregate_budgets_do_not_reset_per_transition_or_publish_anything() {
    let mut fixture = Fixture::new(false, false);
    fixture.decide(b"one");
    fixture.decide(b"two");
    fixture.apply(false);
    fixture.decide(b"three");
    fixture.skip();
    let report = fixture.inspect().unwrap();
    let work = report.work;
    let exact = RebaseAuditLimits {
        max_immutable_fetches: work.immutable_fetches,
        max_immutable_bytes: work.immutable_bytes,
        max_workspace_revisions: work.workspace_revisions,
        max_row_work: work.row_work,
        max_delta_work: work.delta_work,
        max_model_edges: work.model_edges,
        max_scratch_bytes: work.peak_scratch_bytes,
        max_decision_bytes: work.peak_decision_bytes,
        max_duration: Duration::from_secs(30),
    };
    let before = fixture.backup("budget-before.backup");
    assert_eq!(
        fixture
            .repo
            .inspect_rebase_workspace(
                fixture.genesis,
                fixture.head,
                exact,
                MaintenanceLimits::default()
            )
            .unwrap()
            .work,
        work
    );
    let limits = [
        RebaseAuditLimits {
            max_immutable_fetches: exact.max_immutable_fetches - 1,
            ..exact
        },
        RebaseAuditLimits {
            max_immutable_bytes: exact.max_immutable_bytes - 1,
            ..exact
        },
        RebaseAuditLimits {
            max_workspace_revisions: exact.max_workspace_revisions - 1,
            ..exact
        },
        RebaseAuditLimits {
            max_row_work: exact.max_row_work - 1,
            ..exact
        },
        RebaseAuditLimits {
            max_delta_work: exact.max_delta_work - 1,
            ..exact
        },
        RebaseAuditLimits {
            max_model_edges: exact.max_model_edges - 1,
            ..exact
        },
        RebaseAuditLimits {
            max_scratch_bytes: exact.max_scratch_bytes - 1,
            ..exact
        },
        RebaseAuditLimits {
            max_decision_bytes: exact.max_decision_bytes - 1,
            ..exact
        },
        RebaseAuditLimits {
            max_duration: Duration::ZERO,
            ..exact
        },
    ];
    for limit in limits {
        assert!(matches!(
            fixture.repo.inspect_rebase_workspace(
                fixture.genesis,
                fixture.head,
                limit,
                MaintenanceLimits::default()
            ),
            Err(Error::Limit(_))
        ));
    }
    assert_eq!(fixture.backup("budget-after.backup"), before);
}

#[test]
fn increasing_aggregate_decision_allowance_preserves_valid_inspection() {
    let mut fixture = Fixture::new(false, false);
    fixture.decide(b"first small choice");
    fixture.decide(b"replacement small choice");
    fixture.apply(false);
    fixture.decide(b"second small choice");
    fixture.skip();
    let ordinary = fixture.inspect().unwrap();
    let larger = fixture
        .repo
        .inspect_rebase_workspace(
            fixture.genesis,
            fixture.head,
            RebaseAuditLimits {
                max_decision_bytes: 32 << 20,
                ..RebaseAuditLimits::default()
            },
            MaintenanceLimits::default(),
        )
        .unwrap();
    assert_eq!(larger.work, ordinary.work);
    assert_eq!(larger.state, ordinary.state);
    assert_eq!((larger.decisions, larger.mappings), (3, 2));
}
