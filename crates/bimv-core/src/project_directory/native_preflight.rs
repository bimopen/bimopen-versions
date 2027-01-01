// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::{DirectoryEncodingLimits, InventoryPackEndpoints, StagedInventoryPack};
use crate::{
    ContentId, Error, LocalDraftCapabilities, Repository, Result,
    adapter::{OperationContext, codec::encode_declaration},
    revision::{MAX_REVISION_BYTES, ProjectInventoryRevision},
    revision_graph::{GraphLimits, GraphReport},
};

/// Limits shared by the read-only staged inventory preflight.
#[derive(Clone, Copy, Debug)]
pub struct InventoryPreflightLimits {
    pub graph: GraphLimits,
    pub directory: DirectoryEncodingLimits,
    pub max_directory_depth: usize,
    pub max_payloads: usize,
}

/// One structurally valid descriptor's claims about its native record tree.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InventoryPayloadCommitment {
    pub identity: ContentId,
    pub record_root: ContentId,
    pub declaration_blob: ContentId,
}

/// An observation of staged metadata against an exact local branch head.
/// Neither authorization nor proof of native record closure or publication.
#[derive(Debug)]
pub struct InventoryMetadataPreflight {
    branch: String,
    endpoints: InventoryPackEndpoints,
    revision: ProjectInventoryRevision,
    graph: GraphReport,
    payloads: Vec<InventoryPayloadCommitment>,
    capabilities: LocalDraftCapabilities,
}

impl InventoryMetadataPreflight {
    pub fn branch(&self) -> &str {
        &self.branch
    }

    pub fn endpoints(&self) -> InventoryPackEndpoints {
        self.endpoints
    }

    pub fn revision(&self) -> &ProjectInventoryRevision {
        &self.revision
    }

    pub fn graph(&self) -> &GraphReport {
        &self.graph
    }

    pub fn payloads(&self) -> &[InventoryPayloadCommitment] {
        &self.payloads
    }

    pub fn capabilities(&self) -> &LocalDraftCapabilities {
        &self.capabilities
    }
}

impl Repository {
    /// Preflight an inventory pack against a local draft branch. The head
    /// envelope must be in the pack. Other experimental metadata may come from
    /// a bounded retained loader when absent; retained native revisions take
    /// precedence in the history walk. No revision, payload, or ref is written.
    ///
    /// The caller must separately verify native record commitments and recheck
    /// the exact branch head and repository capabilities before publication.
    pub fn preflight_experimental_inventory_metadata(
        &self,
        branch: &str,
        endpoints: InventoryPackEndpoints,
        pack: &StagedInventoryPack,
        limits: InventoryPreflightLimits,
        context: &mut OperationContext<'_>,
        load_retained: impl Fn(ContentId, usize) -> Result<Vec<u8>>,
    ) -> Result<InventoryMetadataPreflight> {
        context.check()?;
        self.check_storage_health()?;
        let capabilities = self.local_draft_capabilities()?;
        if pack.endpoints() != endpoints {
            return Err(Error::Integrity(
                "staged inventory pack endpoints disagree".into(),
            ));
        }
        if self.head(branch)? != Some(endpoints.base) {
            return Err(Error::HeadChanged);
        }
        let bytes = pack.read_object(
            endpoints.head,
            (MAX_REVISION_BYTES + 128).min(limits.graph.max_revision_bytes),
        )?;
        context.charge_input(bytes.len())?;
        context.charge_work(bytes.len())?;
        let revision = ProjectInventoryRevision::decode_experimental(&bytes)?;
        if revision.project != self.project() {
            return Err(Error::Integrity(
                "foreign project inventory revision".into(),
            ));
        }
        if revision.parents.first() != Some(&endpoints.base) {
            return Err(Error::Integrity(
                "inventory revision first parent disagrees with branch head".into(),
            ));
        }

        let load = |id, cap| match pack.read_object(id, cap) {
            Err(Error::Missing(missing)) if missing == id => load_retained(id, cap),
            result => result,
        };
        let mut graph_limits = limits.graph;
        graph_limits.max_duration = graph_limits.max_duration.min(context.remaining_duration()?);
        let history =
            self.walk_experimental_inventory_history(endpoints.head, graph_limits, &load)?;
        context.check()?;
        let mut payloads = Vec::new();
        revision.verify_experimental_content(
            limits.directory,
            limits.max_directory_depth,
            context,
            load,
            |artifact, context| {
                let record_root = artifact.record_root.ok_or_else(|| {
                    Error::Integrity("missing project artifact declaration tree".into())
                })?;
                if payloads.len() >= limits.max_payloads {
                    return Err(Error::Limit("inventory preflight payload count"));
                }
                let declaration = encode_declaration(&artifact.declaration, context)?;
                payloads
                    .try_reserve(1)
                    .map_err(|_| Error::Limit("inventory preflight payload allocation"))?;
                payloads.push(InventoryPayloadCommitment {
                    identity: artifact.identity,
                    record_root,
                    declaration_blob: Self::blob_id(&declaration),
                });
                Ok(())
            },
        )?;
        self.check_local_draft_capabilities(capabilities)?;
        self.check_storage_health()?;
        if self.head(branch)? != Some(endpoints.base) {
            return Err(Error::HeadChanged);
        }
        context.check()?;
        Ok(InventoryMetadataPreflight {
            branch: branch.into(),
            endpoints,
            revision,
            graph: history.report,
            payloads,
            capabilities,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Change, CommitRequest, ElementId, ProjectId, TransactionId,
        adapter::{Clock, NeverCancelled, OperationLimits},
        project_directory::{
            InventoryPackLimits, ProjectDirectory, write_experimental_inventory_pack,
        },
    };
    use std::time::Duration;

    struct FixedClock;
    impl Clock for FixedClock {
        fn now(&self) -> Duration {
            Duration::ZERO
        }
    }

    #[test]
    fn preflights_only_the_exact_local_transition_without_publishing() {
        let temp = tempfile::tempdir().unwrap();
        let project = ProjectId::from_bytes([1; 16]);
        let repo = Repository::create(temp.path().join("repo"), project).unwrap();
        let base = repo
            .commit(&CommitRequest {
                branch: "main".into(),
                expected_head: None,
                transaction: TransactionId::from_bytes([1; 16]),
                message: "Initial model".into(),
                changes: vec![Change {
                    element: ElementId::from_bytes([3; 16]),
                    expected: None,
                    value: Some(b"retained contents".to_vec()),
                }],
            })
            .unwrap()
            .revision;
        let limits = InventoryPreflightLimits {
            graph: GraphLimits::default(),
            directory: DirectoryEncodingLimits {
                max_entries: 4,
                max_name_bytes: 64,
                max_encoded_bytes: 512,
            },
            max_directory_depth: 4,
            max_payloads: 4,
        };
        let directory = ProjectDirectory::new(Vec::new(), 4, 64)
            .unwrap()
            .encode_experimental(limits.directory)
            .unwrap();
        let directory_root = ContentId::hash(&directory);
        let stage = |parent| {
            let bytes = ProjectInventoryRevision {
                project,
                transaction: TransactionId::from_bytes([2; 16]),
                parents: vec![parent],
                directory_root,
                request: ContentId::hash(b"inventory request"),
                message: "First inventory".into(),
            }
            .encode_experimental()
            .unwrap();
            let endpoints = InventoryPackEndpoints {
                base,
                head: ContentId::hash(&bytes),
            };
            let pack_limits = InventoryPackLimits {
                max_objects: 2,
                max_object_bytes: 1024,
                max_total_bytes: 2048,
            };
            let mut frames = [
                (endpoints.head, bytes.as_slice()),
                (directory_root, directory.as_slice()),
            ];
            frames.sort_by_key(|frame| frame.0);
            let mut wire = Vec::new();
            write_experimental_inventory_pack(&mut wire, endpoints, &frames, pack_limits).unwrap();
            (
                endpoints,
                StagedInventoryPack::stage(wire.as_slice(), endpoints, pack_limits).unwrap(),
            )
        };
        let mut context =
            OperationContext::new(OperationLimits::default(), &FixedClock, &NeverCancelled)
                .unwrap();
        let (endpoints, pack) = stage(base);
        let report = repo
            .preflight_experimental_inventory_metadata(
                "main",
                endpoints,
                &pack,
                limits,
                &mut context,
                |_, _| panic!("unexpected retained lookup"),
            )
            .unwrap();
        assert_eq!(report.graph().revisions, 2);
        assert!(report.payloads().is_empty());
        let maintenance = crate::MaintenanceLimits::default();
        assert_eq!(
            repo.verify_experimental_inventory_preflight(&report, &pack, maintenance)
                .unwrap()
                .objects,
            0
        );
        assert_eq!(repo.head("main").unwrap(), Some(base));
        assert!(
            matches!(repo.revision(endpoints.head), Err(Error::Missing(id)) if id == endpoints.head)
        );

        let (wrong, wrong_pack) = stage(ContentId::hash(b"wrong parent"));
        assert!(matches!(
            repo.preflight_experimental_inventory_metadata(
                "main", wrong, &wrong_pack, limits, &mut context, |_, _| panic!("unexpected retained lookup"),
            ),
            Err(Error::Integrity(message)) if message.contains("first parent")
        ));
        repo.commit(&CommitRequest {
            branch: "main".into(),
            expected_head: Some(base),
            transaction: TransactionId::from_bytes([3; 16]),
            message: "Move local head after preflight".into(),
            changes: vec![Change {
                element: ElementId::from_bytes([7; 16]),
                expected: None,
                value: Some(b"new local work".to_vec()),
            }],
        })
        .unwrap();
        assert!(matches!(
            repo.verify_experimental_inventory_preflight(&report, &pack, maintenance),
            Err(Error::HeadChanged)
        ));
    }
}
