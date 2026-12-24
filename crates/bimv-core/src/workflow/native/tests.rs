// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use crate::{
    Change, CommitRequest, MaintenanceLimits, MergeCommitRequest, MergeParentLimits, ProjectId,
    TransactionId, WorkflowOperationId,
    adapter::{
        AdapterDeclaration, AdapterDescriptor, Clock, NeverCancelled, OperationLimits,
        ReferenceCoverage,
    },
    workflow::{Context, Endpoints, Record, ReplayInputs, SourceRevisions, encode},
};

struct ZeroClock;

impl Clock for ZeroClock {
    fn now(&self) -> Duration {
        Duration::ZERO
    }
}

fn context(limits: OperationLimits) -> OperationContext<'static> {
    OperationContext::new(limits, &ZeroClock, &NeverCancelled).unwrap()
}

fn project() -> ProjectId {
    ProjectId::from_bytes([1; 16])
}

fn id(mark: u8) -> TransactionId {
    TransactionId::from_bytes([mark; 16])
}

fn declaration(project: ProjectId, identity: IdentityKind) -> Vec<u8> {
    adapter_codec::encode_declaration(
        &AdapterDeclaration {
            project,
            lineage: b"workflow-test-lineage".to_vec(),
            descriptor: AdapterDescriptor {
                adapter_id: "it.bimopen.versions.test.workflow".into(),
                implementation_version: "1".into(),
                contract_version: 1,
                projection_version: 1,
                payload_read_version: 1,
                payload_write_version: 1,
                identity,
                identity_scheme: "permanent-test-address".into(),
                identity_version: 1,
                reconstruction: ReconstructionKind::ExactRecords,
                references: ReferenceCoverage::NotInspected,
                reference_schema: None,
                descriptions: false,
                incremental: false,
                candidate_validation: false,
                incremental_validation: false,
                field_merge_proposals: false,
            },
        },
        &mut context(OperationLimits::default()),
    )
    .unwrap()
}

fn model_change(mark: u8, size: usize) -> Change {
    let addr = crate::adapter::RecordAddressRef {
        namespace: b"elements",
        key: &[mark],
    };
    let mut cx = context(OperationLimits::default());
    Change {
        element: adapter_codec::record_id(addr, &mut cx).unwrap(),
        expected: None,
        value: Some(
            adapter_codec::encode_record(
                crate::adapter::RecordRef {
                    address: addr,
                    value: &vec![mark; size],
                },
                &mut cx,
            )
            .unwrap(),
        ),
    }
}

fn commit(repo: &Repository, branch: &str, mark: u8, changes: Vec<Change>) -> ContentId {
    repo.commit(&CommitRequest {
        branch: branch.into(),
        transaction: id(mark),
        expected_head: repo.head(branch).unwrap(),
        changes,
        message: "Workflow fixture".into(),
    })
    .unwrap()
    .revision
}

struct Fixture {
    dir: tempfile::TempDir,
    repo: Repository,
    manifest: Vec<u8>,
    base: ContentId,
    target: ContentId,
    incoming: ContentId,
}

impl Fixture {
    fn new(manifest: Option<Vec<u8>>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let repo = Repository::create(dir.path().join("project"), project()).unwrap();
        let mut changes = vec![model_change(1, 64 << 10)];
        if let Some(manifest) = &manifest {
            changes.push(Change {
                element: adapter_codec::manifest_id(),
                expected: None,
                value: Some(manifest.clone()),
            });
        }
        let base = commit(&repo, "main", 1, changes);
        repo.create_branch("topic", Some(base)).unwrap();
        let target = commit(&repo, "main", 2, vec![model_change(2, 1)]);
        let incoming = commit(&repo, "topic", 3, vec![model_change(3, 1)]);
        Self {
            dir,
            repo,
            manifest: manifest.unwrap_or_default(),
            base,
            target,
            incoming,
        }
    }

    fn structured() -> Self {
        Self::new(Some(declaration(project(), IdentityKind::PermanentBirth)))
    }

    fn activate(&self, references: bool) {
        self.repo
            .upgrade_merge_dag(MaintenanceLimits::default())
            .unwrap();
        if references {
            self.repo
                .upgrade_ref_events(MaintenanceLimits::default())
                .unwrap();
        }
    }

    fn witness(&self) -> Vec<u8> {
        std::fs::read(self.dir.path().join("project/.bimv-storage/witness.json")).unwrap()
    }

    fn integration(&self, base: ContentId, ours: ContentId, theirs: ContentId) -> Bytes {
        plan_bytes(
            Inputs::Integration(Endpoints { base, ours, theirs }),
            Roles::Integration {
                target: "main",
                source: "topic",
                workspace: "review",
            },
            project(),
            ContentId::hash(&self.manifest),
        )
    }

    fn replay(&self, sources: &[ContentId], onto: Onto<'_>) -> Bytes {
        plan_bytes(
            Inputs::LinearReplay(ReplayInputs {
                boundary: self.base,
                original_tip: *sources.last().unwrap(),
                onto,
                sources: SourceRevisions::new(sources),
            }),
            Roles::LinearReplay {
                source: "topic",
                candidate: "candidate",
                archive: "archive",
                workspace: "review",
            },
            project(),
            ContentId::hash(&self.manifest),
        )
    }
}

struct Bytes {
    context: Vec<u8>,
    inputs: Vec<u8>,
}

impl Bytes {
    fn prepare<'repo, 'plan>(
        &'plan self,
        repo: &'repo Repository,
        graph: GraphLimits,
        limits: OperationLimits,
    ) -> Result<PreparedWorkflowStart<'repo, 'plan>> {
        repo.prepare_workflow_start(&self.context, &self.inputs, graph, &mut context(limits))
    }
}

fn plan_bytes(
    inputs: Inputs<'_>,
    roles: Roles<'_>,
    project: ProjectId,
    declaration: ContentId,
) -> Bytes {
    let mut cx = context(OperationLimits::default());
    let inputs = encode(Record::Inputs(inputs), &mut cx).unwrap();
    let context = encode(
        Record::Context(Context {
            project,
            operation: WorkflowOperationId::from_bytes([11; 16]),
            declaration,
            inputs: ContentId::hash(&inputs),
            roles,
        }),
        &mut cx,
    )
    .unwrap();
    Bytes { context, inputs }
}

fn merge(
    repo: &Repository,
    branch: &str,
    transaction: u8,
    first: ContentId,
    other: ContentId,
) -> ContentId {
    let request = MergeCommitRequest {
        branch: branch.into(),
        transaction: id(transaction),
        expected_head: first,
        additional_parents: vec![other],
        changes: Vec::new(),
        message: "Join workflow histories".into(),
    };
    let proof = repo
        .prepare_merge_parents(first, &[other], MergeParentLimits::default())
        .unwrap();
    repo.commit_merge(&request, &proof).unwrap().revision
}

#[test]
fn integration_requires_explicit_capability_and_shared_ancestry_across_all_parents() {
    let fixture = Fixture::structured();
    let bytes = fixture.integration(fixture.base, fixture.target, fixture.incoming);
    assert!(
        bytes
            .prepare(
                &fixture.repo,
                GraphLimits::default(),
                OperationLimits::default()
            )
            .is_err()
    );
    fixture.activate(false);
    let before = fixture.witness();
    let proof = bytes
        .prepare(
            &fixture.repo,
            GraphLimits::default(),
            OperationLimits {
                // The unrelated 64 KiB model payload cannot fit this read allowance.
                max_input_bytes: 8192,
                ..OperationLimits::default()
            },
        )
        .unwrap();
    assert_eq!(
        proof.plan().inputs(),
        Inputs::Integration(Endpoints {
            base: fixture.base,
            ours: fixture.target,
            theirs: fixture.incoming,
        })
    );
    proof.check_fresh(&fixture.repo).unwrap();
    assert_eq!(fixture.witness(), before);

    let wrong = fixture.integration(fixture.incoming, fixture.target, fixture.incoming);
    assert!(matches!(
        wrong.prepare(&fixture.repo, GraphLimits::default(), OperationLimits::default()),
        Err(Error::Invalid(message)) if message.contains("outside the shared ancestry")
    ));
    let merged = merge(&fixture.repo, "main", 4, fixture.target, fixture.incoming);
    assert!(matches!(
        proof.check_fresh(&fixture.repo),
        Err(Error::HeadChanged)
    ));
    let via_second = fixture.integration(fixture.incoming, merged, fixture.incoming);
    via_second
        .prepare(
            &fixture.repo,
            GraphLimits::default(),
            OperationLimits::default(),
        )
        .unwrap();
    assert!(matches!(
        via_second.prepare(
            &fixture.repo,
            GraphLimits {
                max_revisions: 1,
                ..GraphLimits::default()
            },
            OperationLimits::default()
        ),
        Err(Error::Limit("revision graph revisions"))
    ));
}

#[test]
fn start_proof_is_same_handle_exact_profile_and_requires_absent_workspace() {
    let fixture = Fixture::structured();
    fixture.activate(false);
    let bytes = fixture.integration(fixture.base, fixture.target, fixture.incoming);
    let proof = bytes
        .prepare(
            &fixture.repo,
            GraphLimits::default(),
            OperationLimits::default(),
        )
        .unwrap();
    let other = Fixture::structured();
    other.activate(false);
    assert!(proof.check_fresh(&other.repo).is_err());

    fixture
        .repo
        .upgrade_ref_events(MaintenanceLimits::default())
        .unwrap();
    assert!(proof.check_fresh(&fixture.repo).is_err());
    let proof = bytes
        .prepare(
            &fixture.repo,
            GraphLimits::default(),
            OperationLimits::default(),
        )
        .unwrap();
    fixture.repo.create_branch("review", None).unwrap();
    let before = fixture.witness();
    assert!(matches!(
        proof.check_fresh(&fixture.repo),
        Err(Error::HeadChanged)
    ));
    assert!(matches!(
        bytes.prepare(
            &fixture.repo,
            GraphLimits::default(),
            OperationLimits::default()
        ),
        Err(Error::HeadChanged)
    ));
    assert_eq!(fixture.witness(), before);
}

#[test]
fn replay_requires_exact_linear_order_edges_and_observed_head() {
    let fixture = Fixture::structured();
    fixture.activate(false);
    let end = commit(&fixture.repo, "topic", 4, vec![model_change(4, 1)]);
    let sources = [fixture.incoming, end];
    let bytes = fixture.replay(
        &sources,
        Onto::Observed {
            branch: "main",
            revision: fixture.target,
        },
    );
    assert!(
        bytes
            .prepare(
                &fixture.repo,
                GraphLimits::default(),
                OperationLimits::default()
            )
            .is_err()
    );
    fixture
        .repo
        .upgrade_ref_events(MaintenanceLimits::default())
        .unwrap();
    let before = fixture.witness();
    let proof = bytes
        .prepare(
            &fixture.repo,
            GraphLimits::default(),
            OperationLimits {
                max_edges: 2,
                ..OperationLimits::default()
            },
        )
        .unwrap();
    assert_eq!(fixture.witness(), before);
    assert!(matches!(
        bytes.prepare(
            &fixture.repo,
            GraphLimits::default(),
            OperationLimits {
                max_edges: 1,
                ..OperationLimits::default()
            }
        ),
        Err(Error::Limit("adapter edges"))
    ));
    assert!(matches!(
        bytes.prepare(
            &fixture.repo,
            GraphLimits::default(),
            OperationLimits {
                max_staging_bytes: 2 * MAX_REVISION_BYTES - 1,
                ..OperationLimits::default()
            }
        ),
        Err(Error::Limit("adapter staging bytes"))
    ));
    let skipped_source = fixture.replay(&[end], Onto::Pinned(fixture.target));
    assert!(matches!(
        skipped_source.prepare(&fixture.repo, GraphLimits::default(), OperationLimits::default()),
        Err(Error::Invalid(message)) if message.contains("selected linear parent chain")
    ));

    let new_target = commit(&fixture.repo, "main", 5, vec![model_change(5, 1)]);
    assert!(matches!(
        proof.check_fresh(&fixture.repo),
        Err(Error::HeadChanged)
    ));
    let pinned = fixture.replay(&sources, Onto::Pinned(fixture.target));
    pinned
        .prepare(
            &fixture.repo,
            GraphLimits::default(),
            OperationLimits::default(),
        )
        .unwrap();
    let merged = merge(&fixture.repo, "topic", 6, end, new_target);
    let range = fixture.replay(
        &[fixture.incoming, end, merged],
        Onto::Pinned(fixture.target),
    );
    assert!(matches!(
        range.prepare(&fixture.repo, GraphLimits::default(), OperationLimits::default()),
        Err(Error::Invalid(message)) if message.contains("selected linear parent chain")
    ));
}

#[test]
fn every_selected_root_requires_exact_structured_declaration_and_project() {
    for manifest in [
        None,
        Some(b"invalid declaration".to_vec()),
        Some(declaration(
            ProjectId::from_bytes([9; 16]),
            IdentityKind::PermanentBirth,
        )),
        Some(declaration(project(), IdentityKind::RepresentationOnly)),
    ] {
        let fixture = Fixture::new(manifest);
        fixture.activate(false);
        let bytes = fixture.integration(fixture.base, fixture.target, fixture.incoming);
        let before = fixture.witness();
        assert!(matches!(
            bytes.prepare(
                &fixture.repo,
                GraphLimits::default(),
                OperationLimits::default()
            ),
            Err(Error::Invalid(_)) | Err(Error::Integrity(_))
        ));
        assert_eq!(fixture.witness(), before);
    }

    let fixture = Fixture::structured();
    fixture.activate(true);
    let bad_manifest = declaration(project(), IdentityKind::LineageScopedReusable);
    let changed = commit(
        &fixture.repo,
        "topic",
        5,
        vec![Change {
            element: adapter_codec::manifest_id(),
            expected: Some(Repository::blob_id(&fixture.manifest)),
            value: Some(bad_manifest.clone()),
        }],
    );
    let restored = commit(
        &fixture.repo,
        "topic",
        6,
        vec![Change {
            element: adapter_codec::manifest_id(),
            expected: Some(Repository::blob_id(&bad_manifest)),
            value: Some(fixture.manifest.clone()),
        }],
    );
    // Endpoint declarations match. The intermediate selected source differs.
    let bytes = fixture.replay(
        &[fixture.incoming, changed, restored],
        Onto::Pinned(fixture.target),
    );
    assert!(matches!(
        bytes.prepare(&fixture.repo, GraphLimits::default(), OperationLimits::default()),
        Err(Error::Invalid(message)) if message.contains("declarations differ")
    ));

    let inputs = Inputs::Integration(Endpoints {
        base: fixture.base,
        ours: fixture.target,
        theirs: restored,
    });
    let roles = Roles::Integration {
        target: "main",
        source: "topic",
        workspace: "review",
    };
    let wrong_digest = plan_bytes(
        inputs,
        roles,
        project(),
        Repository::blob_id(&fixture.manifest),
    );
    assert!(matches!(
        wrong_digest.prepare(&fixture.repo, GraphLimits::default(), OperationLimits::default()),
        Err(Error::Invalid(message)) if message.contains("declaration commitment mismatch")
    ));
    let foreign = plan_bytes(
        inputs,
        roles,
        ProjectId::from_bytes([9; 16]),
        ContentId::hash(&fixture.manifest),
    );
    assert!(matches!(
        foreign.prepare(&fixture.repo, GraphLimits::default(), OperationLimits::default()),
        Err(Error::Invalid(message)) if message.contains("belongs to another project")
    ));
}

#[test]
fn corrupted_manifest_blob_is_refused_before_a_start_proof() {
    let fixture = Fixture::structured();
    fixture.activate(false);
    let tx = fixture.repo.db.raw_write_for_test().unwrap();
    {
        let mut table = tx.open_table(OBJECTS).unwrap();
        let id = Repository::blob_id(&fixture.manifest);
        let mut bytes = codec::header(codec::BLOB);
        bytes.extend_from_slice(&fixture.manifest);
        *bytes.last_mut().unwrap() ^= 1;
        table
            .insert(id.as_bytes().as_slice(), bytes.as_slice())
            .unwrap();
    }
    tx.commit().unwrap();
    let bytes = fixture.integration(fixture.base, fixture.target, fixture.incoming);
    assert!(matches!(
        bytes.prepare(&fixture.repo, GraphLimits::default(), OperationLimits::default()),
        Err(Error::Integrity(message)) if message.contains("declaration blob hash")
    ));
}

#[path = "genesis/tests.rs"]
mod genesis_tests;

#[path = "workspace/tests.rs"]
mod workspace_tests;

#[path = "workflow_list_tests.rs"]
mod workflow_list_tests;
