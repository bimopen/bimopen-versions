// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Private fixtures for complete selected closure beyond identity-skipped trees.
use crate::{
    Change, CommitRequest, ContentId, ElementId, Error, MaintenanceLimits, ProjectId,
    RebaseAuditLimits, RebaseOperationId, Repository, TransactionId,
    rebase_data::{self, RebaseMode, RebasePhase, RebasePlan},
    ref_event::RefOnto,
    repository::OBJECTS,
    storage_floor::{GuardFiles, Witness},
};
use std::{fs, path::PathBuf};

const SHARED_VALUE: &[u8] = b"unchanged retained model payload";
const ORIGINAL_VALUE: &[u8] = b"original changed-key value";
const CHANGED_VALUE: &[u8] = b"changed original-transition value";
fn element(mark: u8) -> ElementId {
    ElementId::from_bytes([mark; 16])
}
fn transaction(mark: u8) -> TransactionId {
    TransactionId::from_bytes([mark; 16])
}
struct Fixture {
    // Close the native backend before dropping its temporary parent, including
    // systems with mandatory database file locks.
    repository: Repository,
    path: PathBuf,
    genesis: ContentId,
    boundary: ContentId,
    original: ContentId,
    shared_blob: ContentId,
    _directory: tempfile::TempDir,
}
impl Fixture {
    fn new(noop_original: bool) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("retained-rebase");
        let repository = Repository::create(&path, ProjectId::from_bytes([91; 16])).unwrap();
        repository
            .upgrade_merge_dag(MaintenanceLimits::default())
            .unwrap();
        let boundary = repository
            .commit(&CommitRequest {
                branch: "main".into(),
                transaction: transaction(1),
                expected_head: None,
                changes: vec![
                    Change {
                        element: element(1),
                        expected: None,
                        value: Some(ORIGINAL_VALUE.to_vec()),
                    },
                    Change {
                        element: element(2),
                        expected: None,
                        value: Some(SHARED_VALUE.to_vec()),
                    },
                ],
                message: "Original model boundary".into(),
            })
            .unwrap()
            .revision;
        repository.create_branch("source", Some(boundary)).unwrap();
        let original = repository
            .commit(&CommitRequest {
                branch: "source".into(),
                transaction: transaction(2),
                expected_head: Some(boundary),
                changes: vec![Change {
                    element: element(1),
                    expected: Some(Repository::blob_id(ORIGINAL_VALUE)),
                    value: Some(if noop_original {
                        ORIGINAL_VALUE.to_vec()
                    } else {
                        CHANGED_VALUE.to_vec()
                    }),
                }],
                message: "Retained original transition".into(),
            })
            .unwrap()
            .revision;
        assert_ne!(boundary, original);
        let boundary_root = repository.bounded_revision(boundary).unwrap().root;
        let original_root = repository.bounded_revision(original).unwrap().root;
        assert_eq!(boundary_root == original_root, noop_original);
        repository
            .create_branch("candidate/rebase", Some(boundary))
            .unwrap();
        repository
            .create_branch("archive/rebase", Some(original))
            .unwrap();
        repository.create_branch("workspace/rebase", None).unwrap();
        let project = repository.project();
        let operation = RebaseOperationId::from_bytes([92; 16]);
        let sources = vec![original];
        let plan = RebasePlan {
            project,
            operation,
            adapter_profile: 1,
            native_codec: 2,
            projection: 1,
            replay_mode: RebaseMode::LinearSource,
            source: "source".into(),
            original_tip: original,
            boundary,
            onto: RefOnto::PinnedRevision { revision: boundary },
            candidate: "candidate/rebase".into(),
            archive: "archive/rebase".into(),
            workspace: "workspace/rebase".into(),
            selected_range_commitment: rebase_data::range_commitment(
                project, operation, boundary, &sources,
            )
            .unwrap(),
            sources,
        };
        // This is ordinary generic typed data, not an atomic ownership start or
        // proof that these opaque model payloads satisfy any native adapter.
        let genesis = repository
            .commit(&crate::rebase_request::genesis_request(&plan, transaction(3)).unwrap())
            .unwrap()
            .revision;
        Self {
            repository,
            path,
            genesis,
            boundary,
            original,
            shared_blob: Repository::blob_id(SHARED_VALUE),
            _directory: directory,
        }
    }
    fn heads(&self) -> Vec<Option<ContentId>> {
        [
            "main",
            "source",
            "candidate/rebase",
            "archive/rebase",
            "workspace/rebase",
        ]
        .into_iter()
        .map(|branch| self.repository.head(branch).unwrap())
        .collect()
    }
    fn inspect(&self) -> crate::Result<crate::rebase_verification::RebaseWorkspaceInspection> {
        self.repository.inspect_rebase_workspace(
            self.genesis,
            self.genesis,
            RebaseAuditLimits::default(),
            MaintenanceLimits::default(),
        )
    }
    fn remove_shared_blob_without_invalidating_storage_floor(&self) {
        // The protected recorder retains this deliberate private corruption as
        // an exact mutation and updates counts/floor. Structural storage health
        // must therefore remain coherent, while model closure becomes invalid.
        let write = self.repository.db.begin_write().unwrap();
        {
            let mut objects = write.open_table(OBJECTS).unwrap();
            let removed = objects
                .remove(self.shared_blob.as_bytes().as_slice())
                .unwrap();
            assert!(removed.is_some());
        }
        write.commit().unwrap();
        self.repository.check_storage_health().unwrap();
        let (_, witness) = GuardFiles::load(&self.path).unwrap();
        let Witness::Completed { floor } = witness else {
            panic!("the private recorded mutation must have completed");
        };
        let pinned = self.repository.db.begin_read().unwrap();
        crate::native_write::validate_read(&pinned, &floor, true).unwrap();
    }
}
fn selected_closure_detects_the_removed_blob(noop_original: bool) {
    let fixture = Fixture::new(noop_original);
    let before = fixture.inspect().unwrap();
    assert!(matches!(before.state.phase, RebasePhase::Active));
    assert_eq!(before.state.next_index, 0);
    assert_eq!(before.decisions, 0);
    assert_eq!(before.mappings, 0);
    assert_eq!(before.applied, 0);
    assert_eq!(before.skipped, 0);
    assert!(before.selected_closure.objects > 0);
    assert_eq!(
        fixture.repository.head("main").unwrap(),
        Some(fixture.boundary)
    );
    assert_eq!(
        fixture.repository.head("source").unwrap(),
        Some(fixture.original)
    );
    let old_heads = fixture.heads();
    fixture.remove_shared_blob_without_invalidating_storage_floor();
    assert_eq!(fixture.heads(), old_heads);
    let witness_path = fixture.path.join(".gitb-storage/witness.json");
    let witness_before = fs::read(&witness_path).unwrap();
    // No public verify is called first. At an Active genesis there is no model
    // delta/decision to inspect; only the final full selected closure can find
    // a missing unchanged value, including the entirely equal-root case.
    let error = fixture.inspect().unwrap_err();
    assert!(
        matches!(error, Error::Missing(id) if id == fixture.shared_blob),
        "{error}"
    );
    assert_eq!(fixture.heads(), old_heads);
    assert_eq!(fs::read(&witness_path).unwrap(), witness_before);
    fixture.repository.check_storage_health().unwrap();
}

#[test]
fn complete_selected_closure_checks_an_unchanged_model_value() {
    selected_closure_detects_the_removed_blob(false);
}
#[test]
fn complete_selected_closure_checks_a_same_root_original_noop() {
    selected_closure_detects_the_removed_blob(true);
}
