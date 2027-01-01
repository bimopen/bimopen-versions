// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Pinned native admission of workflow inputs and creation-time references.

use super::{Inputs, Kind, Onto, Plan, Roles, invalid};
use crate::{
    ContentId, Error, LocalDraftCapabilities, Repository, Result, RevisionEnvelope,
    adapter::{IdentityKind, OperationContext, ReconstructionKind, codec as adapter_codec},
    codec,
    merge_store::revision_bytes_preflight,
    ref_event::RefState,
    repository::{META, OBJECTS, REFS, read_head},
    revision::MAX_REVISION_BYTES,
    revision_graph::{self, GraphLimits, RevisionStore},
    schema::{self, Profile},
    tree,
};
use redb::{ReadOnlyTable, ReadTransaction, ReadableTable};
use std::time::{Duration, Instant};

mod genesis;
mod workspace;
pub use workspace::{
    EDITOR_REPLAY_PREFIX, EDITOR_WORKSPACE_PREFIX, EditorWorkspacePage,
    MAX_EDITOR_WORKSPACE_PAGE_REFS, MAX_WORKFLOW_PAGE_REFS, PreparedWorkflowCandidate,
    WORKFLOW_REFERENCE_PREFIX, WorkflowCandidateLimits, WorkflowGenesisFormat,
    WorkflowIntegrationLimits, WorkflowIntegrationReceipt, WorkflowPreviewSelection,
    WorkflowReplayPublicationReceipt, WorkflowReplayReceipt, WorkflowReplayRunFailure,
    WorkflowReplayRunOutcome, WorkflowReplayRunProgress, WorkflowStepCompletion,
    WorkflowStepReceipt, WorkflowWorkspaceDescription, WorkflowWorkspaceInspection,
    WorkflowWorkspacePage, WorkspaceAt,
};

pub(crate) use workspace::verify_workflow_reference_event;

/// Creation-time references and immutable model inputs checked in one read.
/// Later writes need their own current guards and workspace/record evidence.
pub struct PreparedWorkflowStart<'repo, 'plan> {
    repository: &'repo Repository,
    capabilities: LocalDraftCapabilities,
    plan: Plan<'plan>,
    context_bytes: &'plan [u8],
    inputs_bytes: &'plan [u8],
}

impl<'plan> PreparedWorkflowStart<'_, 'plan> {
    pub fn plan(&self) -> Plan<'plan> {
        self.plan
    }

    /// Repeat the exact format and branch predicates on the same handle.
    /// A later transaction must evaluate those predicates again.
    pub fn check_fresh(&self, repository: &Repository) -> Result<()> {
        self.check_handle(repository)?;
        let tx = repository.db.begin_read()?;
        let capabilities = capture(&tx, repository, self.plan)?;
        self.capabilities
            .check(capabilities.project, capabilities.profile)?;
        check_start_refs(&tx.open_table(REFS)?, self.plan)
    }
    fn check_handle(&self, repository: &Repository) -> Result<()> {
        if !std::ptr::eq(self.repository, repository) {
            return Err(invalid(
                "workflow start belongs to another repository handle",
            ));
        }
        Ok(())
    }
}

impl Repository {
    /// Select the exact linear range after an excluded boundary, oldest first.
    /// Only the selected range is read. This returns immutable IDs for plan
    /// encoding. The ordinary workflow writer still checks the model
    /// declarations, branch guards and retained receipt.
    pub fn workflow_replay_sources(
        &self,
        boundary: ContentId,
        tip: ContentId,
        cx: &mut OperationContext<'_>,
    ) -> Result<Vec<ContentId>> {
        if boundary == tip {
            return Err(invalid("empty workflow source range"));
        }
        cx.check()?;
        let read = self.db.begin_read()?;
        let profile = schema::read_profile(&read)?;
        crate::merge_store::project(&read.open_table(META)?, self)?;
        let objects = read.open_table(OBJECTS)?;
        let scratch =
            2 * MAX_REVISION_BYTES + super::MAX_REPLAY_SOURCES * std::mem::size_of::<ContentId>();
        cx.reserve_staging(scratch)?;
        let result = (|| {
            let mut sources = Vec::new();
            let mut current = tip;
            while current != boundary {
                if sources.len() == super::MAX_REPLAY_SOURCES {
                    return Err(Error::Limit("workflow source revisions"));
                }
                cx.charge_edges(1)?;
                let bytes = revision_bytes_preflight(
                    &objects,
                    current,
                    profile.has_dag(),
                    MAX_REVISION_BYTES,
                    |size| {
                        cx.charge_input(size)?;
                        cx.charge_work(size * 2)
                    },
                )?;
                let revision = RevisionEnvelope::decode(&bytes)?;
                if revision.project() != self.project() {
                    return Err(Error::Integrity("foreign project workflow revision".into()));
                }
                let RevisionEnvelope::Linear(revision) = revision else {
                    return Err(invalid("workflow replay range contains a merge revision"));
                };
                sources
                    .try_reserve(1)
                    .map_err(|_| Error::Limit("workflow source allocation"))?;
                sources.push(current);
                current = revision.parent.ok_or_else(|| {
                    invalid("workflow replay boundary is outside the source history")
                })?;
            }
            sources.reverse();
            Ok(sources)
        })();
        cx.release_staging(scratch)?;
        cx.check()?;
        result
    }

    /// Verify a proposed integration or linear replay against one native read
    /// transaction. Integration uses a shared all-parent graph budget. Replay
    /// checks only the selected linear edges under the portable range bound
    /// and the same operation budget as the pinned manifest reads.
    ///
    /// This verifies the exact declaration at each selected model root and
    /// leaves complete record/receipt closure to later native preparation.
    pub fn prepare_workflow_start<'repo, 'plan>(
        &'repo self,
        context_bytes: &'plan [u8],
        inputs_bytes: &'plan [u8],
        integration_graph: GraphLimits,
        cx: &mut OperationContext<'_>,
    ) -> Result<PreparedWorkflowStart<'repo, 'plan>> {
        let started = Instant::now();
        let plan = Plan::decode(context_bytes, inputs_bytes, cx)?;
        let tx = self.db.begin_read()?;
        let capabilities = capture(&tx, self, plan)?;
        check_start_refs(&tx.open_table(REFS)?, plan)?;
        let mut models = SelectedModels {
            table: tx.open_table(OBJECTS)?,
            capabilities,
            cx,
            started,
            expected_declaration: plan.context().declaration,
            verified_manifest: None,
            audit: None,
        };
        match plan.inputs() {
            Inputs::Integration(endpoints) => {
                let project = capabilities.project;
                if !revision_graph::is_common_ancestor(
                    &mut models,
                    project,
                    endpoints.base,
                    [endpoints.ours, endpoints.theirs],
                    integration_graph,
                )? {
                    return Err(invalid(
                        "workflow integration base is outside the shared ancestry",
                    ));
                }
                for id in [endpoints.base, endpoints.ours, endpoints.theirs] {
                    models.verify_model(id)?;
                }
            }
            Inputs::LinearReplay(replay) => models.verify_replay(replay)?,
        }
        models.cx.check()?;
        Ok(PreparedWorkflowStart {
            repository: self,
            capabilities,
            plan,
            context_bytes,
            inputs_bytes,
        })
    }
}

fn capture(
    tx: &ReadTransaction,
    repository: &Repository,
    plan: Plan<'_>,
) -> Result<LocalDraftCapabilities> {
    repository.db.require_write_access()?;
    capture_at(tx, repository.project(), plan, false)
}

fn capture_at(
    tx: &ReadTransaction,
    project: crate::ProjectId,
    plan: Plan<'_>,
    retained_event: bool,
) -> Result<LocalDraftCapabilities> {
    if plan.context().project != project {
        return Err(invalid("workflow plan belongs to another project"));
    }
    let profile = if retained_event {
        schema::read_verification_profile(tx)?
    } else {
        schema::read_profile(tx)?
    };
    let required = match plan.inputs().kind() {
        Kind::Integration => matches!(profile, Profile::DagDraft | Profile::RefDraft),
        Kind::LinearReplay if retained_event => profile.has_ref_events(),
        Kind::LinearReplay => profile == Profile::RefDraft,
    };
    if !required {
        return Err(invalid(
            "workflow preparation requires explicit local repository capabilities",
        ));
    }
    if tx
        .open_table(META)?
        .get("project")?
        .is_none_or(|value| value.value() != project.as_bytes())
    {
        return Err(Error::Integrity(
            "workflow repository project mismatch".into(),
        ));
    }
    Ok(LocalDraftCapabilities { project, profile })
}

fn check_start_refs(
    refs: &impl ReadableTable<&'static str, &'static [u8]>,
    plan: Plan<'_>,
) -> Result<()> {
    let check = |branch: &str, expected: RefState| -> Result<()> {
        let actual = match refs.get(branch)? {
            None => RefState::Absent,
            Some(value) => {
                read_head(value.value())?.map_or(RefState::PresentEmpty, RefState::Present)
            }
        };
        if actual != expected {
            return Err(Error::HeadChanged);
        }
        Ok(())
    };
    match (plan.context().roles, plan.inputs()) {
        (
            Roles::Integration {
                target,
                source,
                workspace,
            },
            Inputs::Integration(endpoints),
        ) => {
            check(target, RefState::Present(endpoints.ours))?;
            check(source, RefState::Present(endpoints.theirs))?;
            check(workspace, RefState::Absent)
        }
        (
            Roles::LinearReplay {
                source,
                candidate,
                archive,
                workspace,
            },
            Inputs::LinearReplay(replay),
        ) => {
            check(source, RefState::Present(replay.original_tip))?;
            check(candidate, RefState::Absent)?;
            check(archive, RefState::Absent)?;
            check(workspace, RefState::Absent)?;
            if let Onto::Observed { branch, revision } = replay.onto {
                check(branch, RefState::Present(revision))?;
            }
            Ok(())
        }
        _ => Err(invalid("workflow start roles do not match selected inputs")),
    }
}

struct SelectedModels<'operation, 'clock> {
    table: ReadOnlyTable<&'static [u8], &'static [u8]>,
    capabilities: LocalDraftCapabilities,
    cx: &'operation mut OperationContext<'clock>,
    started: Instant,
    expected_declaration: ContentId,
    verified_manifest: Option<ContentId>,
    audit: Option<(&'operation crate::rebase_writer_limits::WriterBudget, u64)>,
}

impl RevisionStore for SelectedModels<'_, '_> {
    fn read_revision(&mut self, id: ContentId, max_bytes: usize) -> Result<Vec<u8>> {
        if let Some((budget, _)) = self.audit {
            budget.fetch(0)?;
        }
        let cap = self.audit.map_or(max_bytes, |(_, cap)| {
            max_bytes.min(usize::try_from(cap).unwrap_or(usize::MAX))
        });
        revision_bytes_preflight(
            &self.table,
            id,
            self.capabilities.profile.has_dag(),
            cap,
            |bytes| {
                if let Some((budget, _)) = self.audit {
                    budget.immutable_bytes(bytes as u64)?;
                }
                self.cx.charge_input(bytes)?;
                self.cx.charge_work(bytes * 2)
            },
        )
    }

    fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }

    fn check(&self) -> Result<()> {
        self.cx.check()
    }
}

struct SelectedRevision {
    root: Option<ContentId>,
    linear_parent: Option<ContentId>,
}

impl SelectedModels<'_, '_> {
    fn revision(&mut self, id: ContentId) -> Result<SelectedRevision> {
        // A direct inspection has no graph scratch budget. Admit one encoded
        // revision and its decoded fields for the duration of the inspection.
        let scratch = 2 * MAX_REVISION_BYTES;
        self.cx.reserve_staging(scratch)?;
        let result = (|| {
            let revision = RevisionEnvelope::decode(&self.read_revision(id, MAX_REVISION_BYTES)?)?;
            if revision.project() != self.capabilities.project {
                return Err(Error::Integrity("foreign project workflow revision".into()));
            }
            let root = revision.root();
            let linear_parent = match revision {
                RevisionEnvelope::Linear(linear) => linear.parent,
                RevisionEnvelope::Merge(_) => None,
            };
            Ok(SelectedRevision {
                root,
                linear_parent,
            })
        })();
        self.cx.release_staging(scratch)?;
        result
    }

    fn verify_replay(&mut self, replay: super::ReplayInputs<'_>) -> Result<()> {
        self.verify_model(replay.boundary)?;
        if replay.onto.revision() != replay.boundary {
            self.verify_model(replay.onto.revision())?;
        }
        let mut parent = replay.boundary;
        for id in replay.sources.iter() {
            let revision = self.revision(id)?;
            if let Some((budget, _)) = self.audit {
                budget.model_edges(1)?;
            }
            self.cx.charge_edges(1)?;
            if revision.linear_parent != Some(parent) {
                return Err(invalid(
                    "workflow replay requires the selected linear parent chain",
                ));
            }
            self.verify_manifest(revision.root)?;
            parent = id;
        }
        Ok(())
    }

    fn verify_model(&mut self, id: ContentId) -> Result<()> {
        let revision = self.revision(id)?;
        self.verify_manifest(revision.root)
    }

    fn verify_manifest(&mut self, root: Option<ContentId>) -> Result<()> {
        let blob = tree::get_with(root, adapter_codec::manifest_id(), |id| {
            self.cx.check()?;
            if let Some((budget, _)) = self.audit {
                budget.fetch(0)?;
            }
            let row = self
                .table
                .get(id.as_bytes().as_slice())?
                .ok_or(Error::Missing(id))?;
            let bytes = row.value();
            if bytes.len() > tree::MAX_NODE_BYTES {
                return Err(Error::Limit("workflow tree node bytes"));
            }
            if let Some((budget, cap)) = self.audit {
                if bytes.len() as u64 > cap {
                    return Err(Error::Limit("workflow tree node bytes"));
                }
                budget.immutable_bytes(bytes.len() as u64)?;
            }
            self.cx.charge_input(bytes.len())?;
            self.cx.charge_work(bytes.len())?;
            if ContentId::hash(bytes) != id {
                return Err(Error::Integrity("workflow tree node hash mismatch".into()));
            }
            tree::Node::decode(bytes)
        })?
        .ok_or_else(|| invalid("workflow model has no adapter declaration"))?;
        if let Some(verified) = self.verified_manifest {
            // In one pinned table the same verified BLOB can be shared by any
            // number of selected roots, while each path is checked separately.
            if blob != verified {
                return Err(invalid("workflow model adapter declarations differ"));
            }
            return Ok(());
        }
        if let Some((budget, _)) = self.audit {
            budget.fetch(0)?;
        }
        let row = self
            .table
            .get(blob.as_bytes().as_slice())?
            .ok_or(Error::Missing(blob))?;
        let bytes = row.value();
        if let Some((budget, cap)) = self.audit {
            if bytes.len() as u64 > cap {
                return Err(Error::Limit("workflow adapter declaration bytes"));
            }
            budget.immutable_bytes(bytes.len() as u64)?;
        }
        codec::Reader::new(bytes, codec::BLOB)?;
        let value = &bytes[4..];
        if value.len() > self.cx.remaining_input_bytes()
            || value.len() > self.cx.remaining_metadata_bytes()
        {
            return Err(Error::Limit("workflow adapter declaration bytes"));
        }
        self.cx.charge_work(bytes.len())?;
        if ContentId::hash(bytes) != blob {
            return Err(Error::Integrity(
                "workflow adapter declaration blob hash mismatch".into(),
            ));
        }
        self.cx.charge_work(value.len())?;
        if ContentId::hash(value) != self.expected_declaration {
            return Err(invalid("workflow adapter declaration commitment mismatch"));
        }
        let declaration = adapter_codec::decode_declaration(value, self.cx)?;
        if declaration.project != self.capabilities.project
            || declaration.descriptor.reconstruction != ReconstructionKind::ExactRecords
            || declaration.descriptor.identity == IdentityKind::RepresentationOnly
        {
            return Err(invalid(
                "workflow requires an identity-bearing structured declaration for this project",
            ));
        }
        self.verified_manifest = Some(blob);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
