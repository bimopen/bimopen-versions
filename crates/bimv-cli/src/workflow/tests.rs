// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use bimv_core::{
    Change, CommitRequest, ProjectId, TransactionId, WorkflowOperationId,
    adapter::{
        AdapterDeclaration, AdapterDescriptor, IdentityKind, NeverCancelled, ReconstructionKind,
        RecordRef, ReferenceCoverage,
    },
    workflow::{Onto, ReplayInputs, SourceRevisions},
};
use std::time::Duration;

struct ZeroClock;

impl Clock for ZeroClock {
    fn now(&self) -> Duration {
        Duration::ZERO
    }
}

fn context() -> OperationContext<'static> {
    static CLOCK: ZeroClock = ZeroClock;
    static CANCELLATION: NeverCancelled = NeverCancelled;
    OperationContext::new(OperationLimits::default(), &CLOCK, &CANCELLATION).unwrap()
}

fn transaction(mark: u8) -> TransactionId {
    TransactionId::from_bytes([mark; 16])
}

fn model_change(key: &[u8], value: &[u8], expected: Option<&[u8]>) -> Change {
    let address = RecordAddressRef {
        namespace: b"elements",
        key,
    };
    let mut cx = context();
    Change {
        element: codec::record_id(address, &mut cx).unwrap(),
        expected: expected.map(Repository::blob_id),
        value: Some(codec::encode_record(RecordRef { address, value }, &mut cx).unwrap()),
    }
}

fn commit(
    repository: &Repository,
    branch: &str,
    transaction: TransactionId,
    changes: Vec<Change>,
) -> ContentId {
    repository
        .commit(&CommitRequest {
            branch: branch.into(),
            expected_head: repository.head(branch).unwrap(),
            transaction,
            changes,
            message: "Replay session reuse fixture".into(),
        })
        .unwrap()
        .revision
}

#[test]
fn adjacent_replay_steps_reuse_the_checked_candidate_and_previous_source_snapshot() {
    let directory = tempfile::tempdir().unwrap();
    let project = ProjectId::from_bytes([61; 16]);
    let repository = Repository::create(directory.path().join("project"), project).unwrap();
    repository
        .upgrade_merge_dag(MaintenanceLimits::default())
        .unwrap();
    repository
        .upgrade_ref_events(MaintenanceLimits::default())
        .unwrap();

    let declaration = AdapterDeclaration {
        project,
        lineage: b"workflow-session-reuse-test".to_vec(),
        descriptor: AdapterDescriptor {
            adapter_id: "it.bimopen.versions.test.workflow-session-reuse".into(),
            implementation_version: "1".into(),
            contract_version: 1,
            projection_version: 1,
            payload_read_version: 1,
            payload_write_version: 1,
            identity: IdentityKind::PermanentBirth,
            identity_scheme: "test-key-v1".into(),
            identity_version: 1,
            reconstruction: ReconstructionKind::ExactRecords,
            reference_schema: None,
            references: ReferenceCoverage::NotInspected,
            descriptions: false,
            incremental: false,
            candidate_validation: false,
            incremental_validation: false,
            field_merge_proposals: false,
        },
    };
    let manifest = codec::encode_declaration(&declaration, &mut context()).unwrap();
    let manifest_change = Change {
        element: codec::manifest_id(),
        expected: None,
        value: Some(manifest),
    };
    let mut initial = vec![manifest_change, model_change(b"base", b"base", None)];
    initial.sort_unstable_by_key(|change| change.element);
    let base = commit(&repository, "main", transaction(1), initial);
    repository.create_branch("topic", Some(base)).unwrap();
    let target = commit(
        &repository,
        "main",
        transaction(2),
        vec![model_change(b"target", b"target", None)],
    );
    let first = commit(
        &repository,
        "topic",
        transaction(3),
        vec![model_change(b"first", b"first", None)],
    );
    let second = commit(
        &repository,
        "topic",
        transaction(4),
        vec![model_change(b"second", b"second", None)],
    );
    let sources = [first, second];
    let operation = WorkflowOperationId::from_bytes([62; 16]);
    let candidate = format!("workflow/candidate/{operation}");
    let archive = format!("workflow/archive/{operation}");
    let workspace = format!("workflow/replay/{operation}");
    let start = start_selected(
        &repository,
        operation,
        Roles::LinearReplay {
            source: "topic",
            candidate: &candidate,
            archive: &archive,
            workspace: &workspace,
        },
        Inputs::LinearReplay(ReplayInputs {
            boundary: base,
            original_tip: second,
            onto: Onto::Observed {
                branch: "main",
                revision: target,
            },
            sources: SourceRevisions::new(&sources),
        }),
        transaction(5),
        MaintenanceLimits::default(),
        &mut context(),
    )
    .unwrap();
    let at = WorkspaceAt {
        genesis: start.revision,
        checkpoint: start.revision,
    };
    let mut models = ModelCache::new(&repository);
    let mut operation_context = context();
    let description = repository
        .describe_workflow_workspace(at, MaintenanceLimits::default(), &mut operation_context)
        .unwrap();
    let (checkpoint, expected_open_records) = {
        let model = models.open(&description, &mut operation_context).unwrap();
        let plan = model.plan(&mut operation_context).unwrap();
        let prepared = repository
            .prepare_workflow_candidate(
                at,
                &plan,
                transaction(6),
                "Replay step one",
                WorkflowCandidateLimits::default(),
                &mut operation_context,
            )
            .unwrap();
        drop(plan);
        let receipt = model
            .session
            .advance_workflow_replay(
                &prepared,
                transaction(7),
                true,
                MaintenanceLimits::default(),
                &mut operation_context,
            )
            .unwrap();
        let mut single_open = context();
        NativeRecordSnapshot::open(&repository, second, &mut single_open).unwrap();
        (receipt.workspace.revision, single_open.work().records)
    };
    let next_at = WorkspaceAt { checkpoint, ..at };
    let next = repository
        .describe_workflow_workspace(
            next_at,
            MaintenanceLimits::default(),
            &mut operation_context,
        )
        .unwrap();
    let before = operation_context.work().records;
    let model = models.open(&next, &mut operation_context).unwrap();
    let opened_records = operation_context.work().records - before;
    assert_eq!(opened_records, expected_open_records);
    let Step::LinearReplay { mapped_parent, .. } = next.inspection.step else {
        panic!("expected a LinearReplay step");
    };
    assert_eq!(model.session.revision(), mapped_parent);
    assert_eq!(model.base.revision(), first);
    assert_eq!(model.incoming.revision(), second);
}
