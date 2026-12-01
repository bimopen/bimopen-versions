// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use crate::{
    WorkflowOperationId,
    adapter::{
        native::{RecordEditSession, RecordMergeContext, RecordMergeLimits},
        session::SessionPendingLimits,
    },
    workflow::{
        Endpoints, Inputs, IntegrationPhase, Onto, ReplayInputs, ReplayPhase, Roles,
        SourceRevisions, State, Step,
    },
};

fn operation(mark: u8) -> WorkflowOperationId {
    WorkflowOperationId::from_bytes([mark; 16])
}

#[test]
fn workflow_workspace_listing_handles_empty_repositories() {
    let fixture = Fixture::structured();
    fixture.activate(false);
    let page = fixture
        .repo
        .workflow_workspaces(
            None,
            MAX_WORKFLOW_PAGE_REFS,
            MaintenanceLimits::default(),
            &mut context(OperationLimits::default()),
        )
        .unwrap();
    assert!(page.workspaces.is_empty());
    assert!(page.next_after.is_none());
}

fn structured_bytes(
    fixture: &Fixture,
    operation: WorkflowOperationId,
    inputs: Inputs<'_>,
    roles: Roles<'_>,
) -> Bytes {
    let mut cx = context(OperationLimits::default());
    let inputs = encode(Record::Inputs(inputs), &mut cx).unwrap();
    let context = encode(
        Record::Context(Context {
            project: project(),
            operation,
            declaration: ContentId::hash(&fixture.manifest),
            inputs: ContentId::hash(&inputs),
            roles,
        }),
        &mut cx,
    )
    .unwrap();
    Bytes { context, inputs }
}

fn start(
    fixture: &Fixture,
    operation: WorkflowOperationId,
    inputs: Inputs<'_>,
    roles: Roles<'_>,
    transaction: u8,
) -> WorkspaceAt {
    let bytes = structured_bytes(fixture, operation, inputs, roles);
    let prepared = bytes
        .prepare(
            &fixture.repo,
            GraphLimits::default(),
            OperationLimits::default(),
        )
        .unwrap();
    let revision = fixture
        .repo
        .start_workflow(
            &prepared,
            id(transaction),
            MaintenanceLimits::default(),
            &mut context(OperationLimits::default()),
        )
        .unwrap()
        .revision;
    WorkspaceAt {
        genesis: revision,
        checkpoint: revision,
    }
}

fn integration(fixture: &Fixture, op: u8, transaction: u8) -> WorkspaceAt {
    let operation = operation(op);
    let workspace = format!("workflow/integration/{operation}");
    integration_named(fixture, operation, &workspace, transaction)
}

fn integration_named(
    fixture: &Fixture,
    operation: WorkflowOperationId,
    workspace: &str,
    transaction: u8,
) -> WorkspaceAt {
    start(
        fixture,
        operation,
        Inputs::Integration(Endpoints {
            base: fixture.base,
            ours: fixture.target,
            theirs: fixture.incoming,
        }),
        Roles::Integration {
            target: "main",
            source: "topic",
            workspace,
        },
        transaction,
    )
}

fn replay(fixture: &Fixture, op: u8, transaction: u8) -> WorkspaceAt {
    let operation = operation(op);
    let workspace = format!("workflow/replay/{operation}");
    let candidate = format!("workflow/candidate/{operation}");
    let archive = format!("workflow/archive/{operation}");
    replay_named(
        fixture,
        operation,
        &workspace,
        &candidate,
        &archive,
        transaction,
    )
}

fn replay_named(
    fixture: &Fixture,
    operation: WorkflowOperationId,
    workspace: &str,
    candidate: &str,
    archive: &str,
    transaction: u8,
) -> WorkspaceAt {
    let sources = [fixture.incoming];
    start(
        fixture,
        operation,
        Inputs::LinearReplay(ReplayInputs {
            boundary: fixture.base,
            original_tip: fixture.incoming,
            onto: Onto::Observed {
                branch: "main",
                revision: fixture.target,
            },
            sources: SourceRevisions::new(&sources),
        }),
        Roles::LinearReplay {
            source: "topic",
            candidate,
            archive,
            workspace,
        },
        transaction,
    )
}

fn finalize_integration(fixture: &Fixture, at: WorkspaceAt) -> ContentId {
    let description = fixture
        .repo
        .describe_workflow_workspace(
            at,
            MaintenanceLimits::default(),
            &mut context(OperationLimits::default()),
        )
        .unwrap();
    let Step::Integration(endpoints) = description.inspection.step else {
        panic!("expected integration step");
    };
    let (mut owner, base, incoming) = RecordEditSession::open_merge(
        &fixture.repo,
        description.model_branch.clone(),
        RecordMergeContext {
            project: project(),
            declaration: description.declaration,
            base: endpoints.base,
            ours: endpoints.ours,
            theirs: endpoints.theirs,
        },
        SessionPendingLimits::default(),
        &mut context(OperationLimits::default()),
    )
    .unwrap();
    let plan = owner
        .plan_merge(
            &base,
            &incoming,
            RecordMergeLimits::default(),
            &mut context(OperationLimits::default()),
        )
        .unwrap();
    let candidate = fixture
        .repo
        .prepare_workflow_candidate(
            at,
            &plan,
            id(80),
            "Finalize workspace list fixture",
            WorkflowCandidateLimits::default(),
            &mut context(OperationLimits::default()),
        )
        .unwrap();
    owner
        .finalize_workflow_integration(
            &candidate,
            id(81),
            true,
            WorkflowIntegrationLimits::default(),
            &mut context(OperationLimits::default()),
        )
        .unwrap()
        .workspace
        .revision
}

#[test]
fn workflow_workspace_pages_recover_canonical_active_and_terminal_workspaces_read_only() {
    let fixture = Fixture::structured();
    fixture.activate(true);
    for name in [
        "workflow/archive/unrelated",
        "workflow/candidate/unrelated",
        "workflow/custom/host-owned",
        "workflow/editor/unrelated",
    ] {
        fixture.repo.create_branch(name, None).unwrap();
    }
    let integration_at = integration(&fixture, 12, 82);
    let replay_at = replay(&fixture, 13, 83);
    let integration_checkpoint = finalize_integration(&fixture, integration_at);
    let integration_branch = format!("workflow/integration/{}", operation(12));
    let replay_branch = format!("workflow/replay/{}", operation(13));
    let candidate_branch = format!("workflow/candidate/{}", operation(13));
    let archive_branch = format!("workflow/archive/{}", operation(13));
    let before_witness = fixture.witness();
    let before_database =
        std::fs::read(fixture.dir.path().join("project/repository.redb")).unwrap();
    let before_heads = [
        "main",
        "topic",
        &integration_branch,
        &replay_branch,
        &candidate_branch,
        &archive_branch,
    ]
    .map(|branch| fixture.repo.head(branch).unwrap());

    let first = fixture
        .repo
        .workflow_workspaces(
            None,
            2,
            MaintenanceLimits::default(),
            &mut context(OperationLimits::default()),
        )
        .unwrap();
    assert!(first.workspaces.is_empty());
    assert!(
        first
            .next_after
            .as_deref()
            .is_some_and(|name| name.starts_with(WORKFLOW_REFERENCE_PREFIX))
    );

    let custom_page = fixture
        .repo
        .workflow_workspaces(
            Some("workflow/candidate/unrelated"),
            1,
            MaintenanceLimits::default(),
            &mut context(OperationLimits::default()),
        )
        .unwrap();
    assert!(custom_page.workspaces.is_empty());
    assert_eq!(
        custom_page.next_after.as_deref(),
        Some("workflow/custom/host-owned")
    );

    let mut after = custom_page.next_after;
    let mut descriptions = Vec::new();
    for _ in 0..16 {
        let page = fixture
            .repo
            .workflow_workspaces(
                after.as_deref(),
                2,
                MaintenanceLimits::default(),
                &mut context(OperationLimits::default()),
            )
            .unwrap();
        descriptions.extend(page.workspaces);
        after = page.next_after;
        if after.is_none() {
            break;
        }
    }
    assert!(
        after.is_none(),
        "all workflow reference pages should finish"
    );
    assert_eq!(descriptions.len(), 2);
    let integrated = descriptions
        .iter()
        .find(|description| description.workspace_branch == integration_branch)
        .unwrap();
    assert_eq!(integrated.inspection.at.genesis, integration_at.genesis);
    assert_eq!(integrated.inspection.at.checkpoint, integration_checkpoint);
    assert_eq!(integrated.model_branch, "main");
    assert_eq!(integrated.destination_branch, "main");
    assert!(matches!(
        integrated.inspection.state,
        State::Integration(state) if matches!(state.phase, IntegrationPhase::Finalized(_))
    ));

    let replayed = descriptions
        .iter()
        .find(|description| description.workspace_branch == replay_branch)
        .unwrap();
    assert_eq!(replayed.inspection.at, replay_at);
    assert_eq!(replayed.model_branch, candidate_branch);
    assert_eq!(replayed.destination_branch, "topic");
    assert!(matches!(
        replayed.inspection.state,
        State::LinearReplay(state) if matches!(state.phase, ReplayPhase::Active)
    ));
    assert_eq!(fixture.witness(), before_witness);
    assert_eq!(
        std::fs::read(fixture.dir.path().join("project/repository.redb")).unwrap(),
        before_database
    );
    assert_eq!(
        [
            "main",
            "topic",
            &integration_branch,
            &replay_branch,
            &candidate_branch,
            &archive_branch
        ]
        .map(|branch| fixture.repo.head(branch).unwrap()),
        before_heads
    );
}

#[test]
fn custom_role_workspaces_are_opt_in_and_discovered_from_their_context() {
    let fixture = Fixture::structured();
    fixture.activate(true);
    let ordinary_custom = integration_named(&fixture, operation(21), "host-review/integration", 91);
    let reserved_prefix_custom = integration_named(
        &fixture,
        operation(22),
        "workflow/integration/host-owned",
        92,
    );
    let custom_replay = replay_named(
        &fixture,
        operation(23),
        "host-review/replay",
        "host-review/candidate",
        "host-review/archive",
        93,
    );
    let before_witness = fixture.witness();
    let before_database =
        std::fs::read(fixture.dir.path().join("project/repository.redb")).unwrap();

    let default_page = fixture
        .repo
        .workflow_workspaces(
            None,
            MAX_WORKFLOW_PAGE_REFS,
            MaintenanceLimits::default(),
            &mut context(OperationLimits::default()),
        )
        .unwrap();
    assert!(default_page.workspaces.is_empty());

    let mut after = None;
    let mut descriptions = Vec::new();
    let mut saw_empty_continuation = false;
    for _ in 0..16 {
        let page = fixture
            .repo
            .workflow_workspaces_with_custom(
                after.as_deref(),
                2,
                MaintenanceLimits::default(),
                true,
                &mut context(OperationLimits::default()),
            )
            .unwrap();
        if page.workspaces.is_empty() && page.next_after.is_some() {
            saw_empty_continuation = true;
        }
        descriptions.extend(page.workspaces);
        after = page.next_after;
        if after.is_none() {
            break;
        }
    }
    assert!(after.is_none());
    assert!(saw_empty_continuation);
    assert_eq!(descriptions.len(), 3);
    for (branch, at, kind) in [
        ("host-review/integration", ordinary_custom, true),
        (
            "workflow/integration/host-owned",
            reserved_prefix_custom,
            true,
        ),
        ("host-review/replay", custom_replay, false),
    ] {
        let found = descriptions
            .iter()
            .find(|description| description.workspace_branch == branch)
            .unwrap();
        assert_eq!(found.inspection.at, at);
        assert_eq!(
            matches!(found.inspection.state, State::Integration(_)),
            kind
        );
    }
    assert_eq!(fixture.witness(), before_witness);
    assert_eq!(
        std::fs::read(fixture.dir.path().join("project/repository.redb")).unwrap(),
        before_database
    );
}

#[test]
fn workflow_workspace_listing_fails_closed_on_empty_canonical_target_refs() {
    let fixture = Fixture::structured();
    fixture.activate(false);
    let canonical_target = format!("workflow/integration/{}", operation(14));
    fixture.repo.create_branch(&canonical_target, None).unwrap();
    let witness = fixture.witness();
    let database = std::fs::read(fixture.dir.path().join("project/repository.redb")).unwrap();
    assert!(matches!(
        fixture.repo.workflow_workspaces(
            None,
            4,
            MaintenanceLimits::default(),
            &mut context(OperationLimits::default()),
        ),
        Err(Error::Integrity(message)) if message.contains("workflow reference")
    ));
    assert_eq!(fixture.witness(), witness);
    assert_eq!(
        std::fs::read(fixture.dir.path().join("project/repository.redb")).unwrap(),
        database
    );
}
