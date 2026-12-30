// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Audit retained workspace revisions and save an exact whole-record choice.

use super::{genesis, *};
use crate::{
    Change, CommitRequest, ElementId, MaintenanceLimits, Receipt, Revision, TransactionId,
    WriteStats,
    adapter::{
        RecordAddressRef, RecordRef,
        merge::{self, Conflict, Decision},
        native::{RecordMergeContext, RecordMergeLimits, RecordMergePlan, RecordMergeRowRef},
    },
    rebase_store::{check_guards, check_ref_table, stage_workspace, verify_workspace_update},
    rebase_writer_limits::{WriterBudget, request_encoder_scratch},
    ref_event::RefGuard,
    repository::TRANSACTIONS,
    workflow::{Record, RecordChoice, State, Step, decode},
};
use redb::{AccessGuard, Durability};
use sha2::{Digest, Sha256};
use std::ops::Bound::{Excluded, Included, Unbounded};

mod affected_records;
mod cancel;
mod candidate;
mod integration;
mod model_points;
mod preview;
mod replay;
mod step;
pub use candidate::{PreparedWorkflowCandidate, WorkflowCandidateLimits};
pub use integration::{WorkflowIntegrationLimits, WorkflowIntegrationReceipt};
pub use preview::WorkflowPreviewSelection;
pub(crate) use replay::verify_workflow_reference_event;
pub use replay::{
    WorkflowReplayPublicationReceipt, WorkflowReplayReceipt, WorkflowReplayRunFailure,
    WorkflowReplayRunOutcome, WorkflowReplayRunProgress,
};
pub use step::{WorkflowStepCompletion, WorkflowStepReceipt};

const CHOICE_MESSAGE: &str = "Select workflow record ";
const REVISION_SCRATCH: u64 = (4 * MAX_REVISION_BYTES) as u64;
const GUARD_SCRATCH: u64 = (5 * (128 + std::mem::size_of::<RefGuard>())) as u64;
// Header, project and operation IDs, two digests, and three branch fields.
const EDITOR_CONTEXT_BYTES: usize = 8 + 2 * 16 + 2 * 32 + 3 * (8 + 128);
pub const EDITOR_WORKSPACE_PREFIX: &str = "workflow/editor/";
pub const EDITOR_REPLAY_PREFIX: &str = "workflow/editor-replay/";
pub const MAX_EDITOR_WORKSPACE_PAGE_REFS: u16 = 16;
/// Prefix shared by all references owned by the local workflow subsystem.
pub const WORKFLOW_REFERENCE_PREFIX: &str = "workflow/";
pub const MAX_WORKFLOW_PAGE_REFS: u16 = 16;
const INTEGRATION_WORKSPACE_PREFIX: &str = "workflow/integration/";
const REPLAY_WORKSPACE_PREFIX: &str = "workflow/replay/";
// Context includes up to four branch roles for canonical LinearReplay names.
const WORKFLOW_CONTEXT_BYTES: usize = EDITOR_CONTEXT_BYTES + 8 + 128;

#[derive(Debug)]
pub struct EditorWorkspacePage {
    pub workspaces: Vec<WorkflowWorkspaceDescription>,
    /// Exclusive cursor over scanned names, including those outside the target.
    pub next_after: Option<String>,
}

/// A bounded page over references scanned while discovering structured workflows.
#[derive(Debug)]
pub struct WorkflowWorkspacePage {
    pub workspaces: Vec<WorkflowWorkspaceDescription>,
    /// Exclusive cursor over scanned branch names, including non-workspaces.
    pub next_after: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkspaceAt {
    pub genesis: ContentId,
    pub checkpoint: ContentId,
}

/// The on-disk record family selected at an exact workflow genesis.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkflowGenesisFormat {
    Structured,
    LegacyReplay,
}

/// Observations of the exact selected workspace, independent of live heads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkflowWorkspaceInspection {
    pub at: WorkspaceAt,
    pub context: ContentId,
    pub state: State,
    /// The active step or the step selected before a terminal transition.
    pub step: Step,
    pub choices: u64,
}

/// An audited checkpoint and the branch roles used to open its exact model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkflowWorkspaceDescription {
    pub inspection: WorkflowWorkspaceInspection,
    pub declaration: ContentId,
    pub workspace_branch: String,
    pub model_branch: String,
    /// Branch advanced by the terminal action (finalize or publish).
    pub destination_branch: String,
    /// Number of exact source steps still required by an active linear replay.
    /// `None` for integration, cancelled and published workspaces.
    pub remaining_replay_steps: Option<u32>,
}

struct Audit<'a> {
    plan: Plan<'a>,
    capabilities: LocalDraftCapabilities,
    inspection: WorkflowWorkspaceInspection,
    root: Option<ContentId>,
}

struct Store<'a> {
    read: &'a ReadTransaction,
    objects: ReadOnlyTable<&'static [u8], &'static [u8]>,
    budget: &'a WriterBudget,
    limits: MaintenanceLimits,
    project: crate::ProjectId,
    draft_limits: crate::Limits,
}

impl Repository {
    /// Rediscover canonical CLI-managed Integration and LinearReplay workspaces.
    /// Pages are bounded by scanned workflow refs, not only matches; all
    /// returned checkpoints are audited under one pinned read.
    pub fn workflow_workspaces(
        &self,
        after: Option<&str>,
        limit: u16,
        limits: MaintenanceLimits,
        cx: &mut OperationContext<'_>,
    ) -> Result<WorkflowWorkspacePage> {
        self.workflow_workspaces_with_custom(after, limit, limits, false, cx)
    }

    /// Also discover W-01 workspaces whose host-selected role names are not
    /// canonical. This scans the bounded page across all live refs.
    pub fn workflow_workspaces_with_custom(
        &self,
        after: Option<&str>,
        limit: u16,
        limits: MaintenanceLimits,
        include_custom: bool,
        cx: &mut OperationContext<'_>,
    ) -> Result<WorkflowWorkspacePage> {
        if !(1..=MAX_WORKFLOW_PAGE_REFS).contains(&limit) {
            return Err(Error::Limit("workflow workspace page size"));
        }
        if let Some(after) = after {
            crate::draft::branch_name(after)?;
            if !include_custom && !after.starts_with(WORKFLOW_REFERENCE_PREFIX) {
                return Err(invalid("cursor must name a workflow reference"));
            }
        }
        cx.check()?;
        let budget = WriterBudget::new(limits, Instant::now())?;
        let read = self.db.begin_read()?;
        let profile = schema::read_profile(&read)?;
        if profile.base() != Profile::Draft || !profile.has_dag() {
            return Err(invalid(
                "workflow workspaces require a local draft merge DAG",
            ));
        }
        crate::merge_store::project(&read.open_table(META)?, self)?;
        let store = Store {
            read: &read,
            objects: read.open_table(OBJECTS)?,
            budget: &budget,
            limits,
            project: self.project(),
            draft_limits: self.draft_limits(),
        };
        let refs = read.open_table(REFS)?;
        let (start, end) = if include_custom {
            (after.map_or(Unbounded, Excluded), Unbounded)
        } else {
            (
                after.map_or(Included(WORKFLOW_REFERENCE_PREFIX), Excluded),
                Excluded("workflow0"),
            )
        };
        let mut rows = refs.range::<&str>((start, end))?;
        let mut workspaces = Vec::with_capacity(usize::from(limit));
        let mut last = None;
        for row in rows.by_ref().take(usize::from(limit)) {
            cx.check()?;
            budget.rows(1)?;
            let (key, value) = row?;
            let name = key.value();
            last = Some(name.to_owned());
            let canonical = canonical_workflow_reference(name)?;
            let reserved = is_canonical_workflow_namespace(name);
            let checkpoint = read_head(value.value())?;
            match (canonical, checkpoint) {
                (Some((kind, operation)), Some(checkpoint)) => {
                    let description = discover_structured_workflow(
                        &store,
                        Some(name),
                        Some((kind, operation)),
                        checkpoint,
                        cx,
                    )?
                    .ok_or_else(|| corrupt("canonical structured workflow was not found"))?;
                    workspaces.push(description);
                }
                (Some(_), None) => {
                    return Err(corrupt("empty structured workflow reference"));
                }
                (None, Some(checkpoint)) if include_custom || reserved => {
                    if let Some(description) =
                        discover_structured_workflow(&store, Some(name), None, checkpoint, cx)?
                    {
                        if include_custom {
                            workspaces.push(description);
                        }
                    } else if reserved {
                        return Err(corrupt("invalid structured workflow reference"));
                    }
                }
                (None, None) if reserved => {
                    return Err(corrupt("empty structured workflow reference"));
                }
                (None, Some(_)) | (None, None) => {}
            }
        }
        // Charge the bounded lookahead used to distinguish a final page from
        // one with a continuation before reading its row.
        cx.check()?;
        budget.rows(1)?;
        let next_after = if rows.next().transpose()?.is_some() {
            last
        } else {
            None
        };
        cx.check()?;
        budget.finish()?;
        Ok(WorkflowWorkspacePage {
            workspaces,
            next_after,
        })
    }

    /// Rediscover retained editor integrations for one working branch. Each
    /// page bounds the names visited, and matching workspaces are audited
    /// under one shared budget and pinned read. Model payloads are left unread.
    pub fn editor_workspaces(
        &self,
        target: &str,
        after: Option<&str>,
        limit: u16,
        limits: MaintenanceLimits,
        cx: &mut OperationContext<'_>,
    ) -> Result<EditorWorkspacePage> {
        self.editor_workspaces_of_kind(Kind::Integration, target, after, limit, limits, cx)
    }

    /// Discover retained editor rebase workspaces for the exact source branch.
    pub fn editor_replay_workspaces(
        &self,
        source: &str,
        after: Option<&str>,
        limit: u16,
        limits: MaintenanceLimits,
        cx: &mut OperationContext<'_>,
    ) -> Result<EditorWorkspacePage> {
        self.editor_workspaces_of_kind(Kind::LinearReplay, source, after, limit, limits, cx)
    }

    fn editor_workspaces_of_kind(
        &self,
        kind: Kind,
        target: &str,
        after: Option<&str>,
        limit: u16,
        limits: MaintenanceLimits,
        cx: &mut OperationContext<'_>,
    ) -> Result<EditorWorkspacePage> {
        let (prefix, exclusive_end) = match kind {
            Kind::Integration => (EDITOR_WORKSPACE_PREFIX, "workflow/editor0"),
            Kind::LinearReplay => (EDITOR_REPLAY_PREFIX, "workflow/editor-replay0"),
        };
        if !(1..=MAX_EDITOR_WORKSPACE_PAGE_REFS).contains(&limit) {
            return Err(Error::Limit("editor workspace page size"));
        }
        crate::draft::branch_name(target)?;
        if let Some(after) = after {
            crate::draft::branch_name(after)?;
            if !after.starts_with(prefix) {
                return Err(invalid("cursor must name an editor workspace"));
            }
        }
        cx.check()?;
        let budget = WriterBudget::new(limits, Instant::now())?;
        let read = self.db.begin_read()?;
        let profile = schema::read_profile(&read)?;
        if profile.base() != Profile::Draft || !profile.has_dag() {
            return Err(invalid("editor workspaces require a local draft merge DAG"));
        }
        crate::merge_store::project(&read.open_table(META)?, self)?;
        let store = Store {
            read: &read,
            objects: read.open_table(OBJECTS)?,
            budget: &budget,
            limits,
            project: self.project(),
            draft_limits: self.draft_limits(),
        };
        let refs = read.open_table(REFS)?;
        // '0' follows '/' in the key order, so this range ends at the prefix.
        let start = after.map_or(Included(prefix), Excluded);
        let mut rows = refs.range::<&str>((start, Excluded(exclusive_end)))?;
        let mut workspaces = Vec::with_capacity(usize::from(limit));
        let mut last = None;
        for row in rows.by_ref().take(usize::from(limit)) {
            cx.check()?;
            budget.rows(1)?;
            let (key, value) = row?;
            let name = key.value();
            crate::draft::branch_name(name).map_err(|_| corrupt("invalid editor workspace ref"))?;
            last = Some(name.to_owned());
            let Some(operation) = name
                .strip_prefix(prefix)
                .and_then(|suffix| suffix.parse::<crate::WorkflowOperationId>().ok())
            else {
                continue;
            };
            let Some(checkpoint) = read_head(value.value())? else {
                continue;
            };
            if let Some(description) =
                discover_editor_workspace(&store, name, operation, kind, target, checkpoint, cx)?
            {
                workspaces.push(description);
            }
        }
        let next_after = if rows.next().transpose()?.is_some() {
            last
        } else {
            None
        };
        cx.check()?;
        budget.finish()?;
        Ok(EditorWorkspacePage {
            workspaces,
            next_after,
        })
    }

    /// Route a genesis to its original typed reader using reserved record
    /// keys. This checks at most two bounded tree paths in one pinned read.
    /// The selected reader must still verify the complete typed history.
    pub fn workflow_genesis_format(&self, genesis: ContentId) -> Result<WorkflowGenesisFormat> {
        let tx = self.db.begin_read()?;
        let profile = schema::read_profile(&tx)?;
        crate::merge_store::project(&tx.open_table(META)?, self)?;
        let table = tx.open_table(OBJECTS)?;
        let revision = crate::merge_store::envelope(&table, genesis, profile.has_dag())?;
        if revision.project() != self.project() {
            return Err(corrupt("foreign workflow genesis"));
        }
        let mut store = crate::record_read::BoundedReadObjects {
            table,
            max_value_bytes: 0,
        };
        let root = revision.root();
        let structured = tree::get(&mut store, root, genesis::workspace_key(b"context"))?.is_some();
        let legacy = tree::get(&mut store, root, crate::rebase_data::plan_key())?.is_some();
        match (structured, legacy) {
            (true, false) => Ok(WorkflowGenesisFormat::Structured),
            (false, true) => Ok(WorkflowGenesisFormat::LegacyReplay),
            (true, true) => Err(invalid("ambiguous workflow genesis format")),
            (false, false) => Err(invalid("unknown workflow genesis format")),
        }
    }

    /// Verify the guarded genesis and supported workflow transitions from one
    /// pinned read. Historical checkpoints may be inspected after ref movement.
    pub fn inspect_workflow_workspace(
        &self,
        at: WorkspaceAt,
        limits: MaintenanceLimits,
        cx: &mut OperationContext<'_>,
    ) -> Result<WorkflowWorkspaceInspection> {
        let budget = WriterBudget::new(limits, Instant::now())?;
        let report =
            self.audit_workspace(at, limits, cx, &budget, |_, audit, _| Ok(audit.inspection))?;
        budget.finish()?;
        Ok(report)
    }

    /// Inspect an exact checkpoint and return its workspace and model branches.
    pub fn describe_workflow_workspace(
        &self,
        at: WorkspaceAt,
        limits: MaintenanceLimits,
        cx: &mut OperationContext<'_>,
    ) -> Result<WorkflowWorkspaceDescription> {
        let budget = WriterBudget::new(limits, Instant::now())?;
        let description =
            self.audit_workspace(at, limits, cx, &budget, |_, audit, _| describe(audit))?;
        budget.finish()?;
        Ok(description)
    }

    /// Discover and audit the W-01 workspace owning an exact checkpoint.
    /// No current workspace ref is required. A non-W-01 revision returns None.
    pub fn describe_workflow_checkpoint(
        &self,
        checkpoint: ContentId,
        limits: MaintenanceLimits,
        cx: &mut OperationContext<'_>,
    ) -> Result<Option<WorkflowWorkspaceDescription>> {
        cx.check()?;
        let budget = WriterBudget::new(limits, Instant::now())?;
        let read = self.db.begin_read()?;
        let profile = schema::read_profile(&read)?;
        if profile.base() != Profile::Draft || !profile.has_dag() {
            return Ok(None);
        }
        crate::merge_store::project(&read.open_table(META)?, self)?;
        let store = Store {
            read: &read,
            objects: read.open_table(OBJECTS)?,
            budget: &budget,
            limits,
            project: self.project(),
            draft_limits: self.draft_limits(),
        };
        let description = discover_structured_workflow(&store, None, None, checkpoint, cx)?;
        budget.finish()?;
        Ok(description)
    }

    /// Visit current whole-record conflicts and whether each has a retained
    /// choice. Results are provisional until the pinned inspection succeeds.
    pub fn visit_workflow_conflicts(
        &self,
        at: WorkspaceAt,
        model: &RecordMergePlan<'_, '_>,
        limits: MaintenanceLimits,
        cx: &mut OperationContext<'_>,
        mut visit: impl FnMut(RecordMergeRowRef<'_>, bool, &mut OperationContext<'_>) -> Result<()>,
    ) -> Result<()> {
        let budget = WriterBudget::new(limits, Instant::now())?;
        self.audit_workspace(at, limits, cx, &budget, |store, audit, cx| {
            ensure_active(audit.inspection.state)?;
            check_model(self, &audit, model, cx)?;
            model.visit(cx, |row, cx| {
                visit_retained_conflict(store, &audit, row, cx, &mut visit)
            })
        })?;
        budget.finish()?;
        Ok(())
    }

    /// List conflicts and retained choice presence after checking both deltas,
    /// the endpoint declarations and affected records. Identical subtrees
    /// are skipped. Rows are diagnostic and provisional until success.
    pub fn visit_workflow_conflicts_sparse(
        &self,
        at: WorkspaceAt,
        merge_limits: RecordMergeLimits,
        limits: MaintenanceLimits,
        cx: &mut OperationContext<'_>,
        mut visit: impl FnMut(RecordMergeRowRef<'_>, bool, &mut OperationContext<'_>) -> Result<()>,
    ) -> Result<()> {
        self.visit_affected_workflow_records(
            at,
            merge_limits,
            limits,
            cx,
            |store, audit, row, cx| visit_retained_conflict(store, audit, row, cx, &mut visit),
        )
    }

    /// Read exact base, ours and theirs payloads of one verified conflict.
    /// The callback result is provisional until the pinned audit completes.
    pub fn inspect_workflow_conflict<T>(
        &self,
        at: WorkspaceAt,
        address: RecordAddressRef<'_>,
        limits: MaintenanceLimits,
        cx: &mut OperationContext<'_>,
        visit: impl FnOnce(Conflict, [Option<RecordRef<'_>>; 3], &mut OperationContext<'_>) -> Result<T>,
    ) -> Result<T> {
        let budget = WriterBudget::new(limits, Instant::now())?;
        let result = self.audit_workspace(at, limits, cx, &budget, |store, audit, cx| {
            ensure_active(audit.inspection.state)?;
            let element = crate::adapter::codec::record_id(address, cx)?;
            let roots = model_points::model_roots(store, &audit, cx)?;
            let versions = model_points::point_versions(store, roots, element, cx)?;
            let [base, ours, theirs] = versions;
            let Decision::Conflict(conflict) = merge::classify(base, ours, theirs) else {
                return Err(invalid(
                    "workflow inspection requires an exact conflict address",
                ));
            };
            model_points::with_records(store, element, versions, cx, |actual, records, cx| {
                if address != actual {
                    return Err(invalid(
                        "workflow inspection requires an exact conflict address",
                    ));
                }
                visit(conflict, records, cx)
            })
        })?;
        budget.finish()?;
        cx.check()?;
        Ok(result)
    }

    /// Record a checked conflict decision. Exact retained success precedes live
    /// reference guards, including when a competing writer has finished first.
    pub fn save_workflow_choice(
        &self,
        at: WorkspaceAt,
        transaction: TransactionId,
        bytes: &[u8],
        model: &RecordMergePlan<'_, '_>,
        limits: MaintenanceLimits,
        cx: &mut OperationContext<'_>,
    ) -> Result<Receipt> {
        self.save_workflow_choice_checked(
            at,
            transaction,
            bytes,
            limits,
            cx,
            |_, audit, choice, cx| {
                check_model(self, audit, model, cx)?;
                model.check_workflow_choice(choice, cx)
            },
        )
    }

    /// Record one choice after verifying its exact conflict at the three
    /// immutable endpoints. This writes only the workspace. Publication
    /// still requires a complete checked model and candidate.
    pub fn save_workflow_point_choice(
        &self,
        at: WorkspaceAt,
        transaction: TransactionId,
        bytes: &[u8],
        limits: MaintenanceLimits,
        cx: &mut OperationContext<'_>,
    ) -> Result<Receipt> {
        self.save_workflow_choice_checked(
            at,
            transaction,
            bytes,
            limits,
            cx,
            model_points::check_choice,
        )
    }

    fn save_workflow_choice_checked(
        &self,
        at: WorkspaceAt,
        transaction: TransactionId,
        bytes: &[u8],
        limits: MaintenanceLimits,
        cx: &mut OperationContext<'_>,
        check: impl FnOnce(
            &Store<'_>,
            &Audit<'_>,
            RecordChoice<'_>,
            &mut OperationContext<'_>,
        ) -> Result<()>,
    ) -> Result<Receipt> {
        let budget = WriterBudget::new(limits, Instant::now())?;
        let operation = self.audit_workspace(at, limits, cx, &budget, |store, audit, cx| {
            let choice = decode_choice(bytes, cx)?;
            let request = build_choice(store, &audit, transaction, bytes, choice, cx)?;
            if let Some(receipt) = retained_choice(store, &audit, &request)? {
                request.release(&budget)?;
                return Ok(ChoiceOperation::Retained(receipt));
            }
            check(store, &audit, choice, cx)?;
            budget.reserve(GUARD_SCRATCH)?;
            let guards = active_guards(audit.plan, audit.inspection);
            budget.rows(guards.len() as u64)?;
            check_ref_table(&store.read.open_table(REFS)?, &guards)?;
            Ok(ChoiceOperation::Fresh {
                request,
                root: audit.root,
                guards,
                capabilities: audit.capabilities,
            })
        })?;
        match operation {
            ChoiceOperation::Retained(receipt) => {
                budget.finish()?;
                Ok(receipt)
            }
            ChoiceOperation::Fresh {
                request,
                root,
                guards,
                capabilities,
            } => {
                cx.check()?;
                let mut write = self.db.begin_write()?;
                write.set_durability(Durability::Immediate)?;
                write.set_two_phase_commit(true);
                let profile = genesis::check_writer(self, &write, capabilities)?;
                crate::ref_namespace::ensure_model_write(&write, profile, transaction)?;
                if let Some(id) = genesis::receipt_id(
                    &write.open_table(TRANSACTIONS)?,
                    request.request.transaction,
                    request.fingerprint,
                    &budget,
                )? {
                    let receipt = verify_workspace_receipt(
                        self.project(),
                        write.open_table(OBJECTS)?,
                        id,
                        root,
                        (&request.request, request.fingerprint),
                        (limits, &budget),
                        1,
                    )?;
                    request.release(&budget)?;
                    drop(guards);
                    budget.release(GUARD_SCRATCH)?;
                    budget.finish()?;
                    return Ok(receipt);
                }
                budget.rows(guards.len() as u64)?;
                check_guards(&write, &guards)?;
                drop(guards);
                budget.release(GUARD_SCRATCH)?;
                let receipt = stage_workspace(
                    self,
                    &write,
                    &request.request,
                    request.fingerprint,
                    &budget,
                    &mut tree::EditBudget::default(),
                )?;
                if receipt.replayed {
                    return Err(corrupt("workflow choice receipt changed in writer"));
                }
                request.release(&budget)?;
                budget.finish()?;
                write.commit()?;
                Ok(receipt)
            }
        }
    }

    /// Look up an exact previously saved choice using its original predecessor.
    /// A retained receipt is independently reconstructed without model or ref writes.
    pub fn retained_workflow_choice(
        &self,
        at: WorkspaceAt,
        transaction: TransactionId,
        bytes: &[u8],
        limits: MaintenanceLimits,
        cx: &mut OperationContext<'_>,
    ) -> Result<Option<Receipt>> {
        let budget = WriterBudget::new(limits, Instant::now())?;
        let receipt = self.audit_workspace(at, limits, cx, &budget, |store, audit, cx| {
            let choice = decode_choice(bytes, cx)?;
            let request = build_choice(store, &audit, transaction, bytes, choice, cx)?;
            let receipt = retained_choice(store, &audit, &request)?;
            request.release(&budget)?;
            Ok(receipt)
        })?;
        budget.finish()?;
        Ok(receipt)
    }

    fn audit_workspace<T>(
        &self,
        at: WorkspaceAt,
        limits: MaintenanceLimits,
        cx: &mut OperationContext<'_>,
        budget: &WriterBudget,
        consume: impl FnOnce(&Store<'_>, Audit<'_>, &mut OperationContext<'_>) -> Result<T>,
    ) -> Result<T> {
        self.db.require_write_access()?;
        let read = self.db.begin_read()?;
        let store = Store {
            read: &read,
            objects: read.open_table(OBJECTS)?,
            budget,
            limits,
            project: self.project(),
            draft_limits: self.draft_limits(),
        };
        audit_workspace_at(&store, at, false, cx, consume)
    }
}

fn describe(audit: Audit<'_>) -> Result<WorkflowWorkspaceDescription> {
    let (branch, _) = model_endpoints(audit.plan, audit.inspection.step)?;
    let destination = match audit.plan.context().roles {
        Roles::Integration { target, .. } => target,
        Roles::LinearReplay { source, .. } => source,
    };
    let remaining_replay_steps = match (audit.plan.inputs(), audit.inspection.state) {
        (Inputs::LinearReplay(replay), State::LinearReplay(state))
            if matches!(
                state.phase,
                crate::workflow::ReplayPhase::Active | crate::workflow::ReplayPhase::Ready
            ) =>
        {
            let source_count = u32::try_from(replay.sources.len())
                .map_err(|_| corrupt("workflow replay source count exceeds its index"))?;
            Some(
                source_count
                    .checked_sub(state.next_index)
                    .ok_or_else(|| corrupt("workflow replay cursor exceeds its source count"))?,
            )
        }
        _ => None,
    };
    Ok(WorkflowWorkspaceDescription {
        inspection: audit.inspection,
        declaration: audit.plan.context().declaration,
        workspace_branch: workspace(audit.plan).into(),
        model_branch: branch.into(),
        destination_branch: destination.into(),
        remaining_replay_steps,
    })
}

fn discover_editor_workspace(
    store: &Store<'_>,
    name: &str,
    operation: crate::WorkflowOperationId,
    kind: Kind,
    target: &str,
    checkpoint: ContentId,
    cx: &mut OperationContext<'_>,
) -> Result<Option<WorkflowWorkspaceDescription>> {
    store.budget.reserve(REVISION_SCRATCH)?;
    let mut genesis = checkpoint;
    let mut revision = store.revision(checkpoint)?;
    store.budget.workspace_revision()?;
    let context = store.required_value(
        revision.root,
        genesis::workspace_key(b"context"),
        cx.remaining_input_bytes().min(WORKFLOW_CONTEXT_BYTES),
    )?;
    let Record::Context(context) = decode(&context.value()[4..], cx)? else {
        return Err(corrupt("editor workspace context record has another kind"));
    };
    let (model, branch) = match (kind, context.roles) {
        (
            Kind::Integration,
            Roles::Integration {
                target, workspace, ..
            },
        ) => (target, workspace),
        (
            Kind::LinearReplay,
            Roles::LinearReplay {
                source, workspace, ..
            },
        ) => (source, workspace),
        _ => return Err(corrupt("editor workspace has another operation kind")),
    };
    if context.project != store.project || context.operation != operation || branch != name {
        return Err(corrupt("editor workspace context differs from its ref"));
    }
    if model != target {
        store.budget.release(REVISION_SCRATCH)?;
        return Ok(None);
    }
    while let Some(parent) = revision.parent {
        cx.check()?;
        store.budget.workspace_revision()?;
        store.budget.model_edges(1)?;
        genesis = parent;
        revision = store.revision(parent)?;
    }
    drop(revision);
    store.budget.release(REVISION_SCRATCH)?;
    let at = WorkspaceAt {
        genesis,
        checkpoint,
    };
    audit_workspace_at(store, at, false, cx, |_, audit, _| {
        if audit.plan.context() != context {
            return Err(corrupt(
                "editor workspace checkpoint context differs from genesis",
            ));
        }
        describe(audit).map(Some)
    })
}

fn canonical_workflow_reference(name: &str) -> Result<Option<(Kind, crate::WorkflowOperationId)>> {
    for (prefix, kind) in [
        (INTEGRATION_WORKSPACE_PREFIX, Kind::Integration),
        (REPLAY_WORKSPACE_PREFIX, Kind::LinearReplay),
    ] {
        let Some(suffix) = name.strip_prefix(prefix) else {
            continue;
        };
        let Ok(operation) = suffix.parse::<crate::WorkflowOperationId>() else {
            return Ok(None);
        };
        let canonical = format!("{prefix}{operation}");
        if canonical != name {
            return Ok(None);
        }
        return Ok(Some((kind, operation)));
    }
    // Editor, candidate, archive and other workflow-owned refs are scanned for
    // pagination but are not structured CLI workflow workspaces.
    Ok(None)
}

fn is_canonical_workflow_namespace(name: &str) -> bool {
    name == "workflow/integration"
        || name.starts_with(INTEGRATION_WORKSPACE_PREFIX)
        || name == "workflow/replay"
        || name.starts_with(REPLAY_WORKSPACE_PREFIX)
}

fn discover_structured_workflow(
    store: &Store<'_>,
    name: Option<&str>,
    canonical: Option<(Kind, crate::WorkflowOperationId)>,
    checkpoint: ContentId,
    cx: &mut OperationContext<'_>,
) -> Result<Option<WorkflowWorkspaceDescription>> {
    let skip_unrecognized_ref = name.is_some() && canonical.is_none();
    store.budget.reserve(REVISION_SCRATCH)?;
    let mut revision = match store.revision(checkpoint) {
        Ok(revision) => revision,
        Err(Error::Integrity(message))
            if (skip_unrecognized_ref || name.is_none())
                && message == "unsupported object profile or kind" =>
        {
            store.budget.release(REVISION_SCRATCH)?;
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    store.budget.workspace_revision()?;
    let context_id = store.lookup(revision.root, genesis::workspace_key(b"context"))?;
    let Some(context_id) = context_id else {
        drop(revision);
        store.budget.release(REVISION_SCRATCH)?;
        if canonical.is_some() {
            return Err(corrupt("canonical structured workflow has no context"));
        }
        return Ok(None);
    };
    let context_value = match store.blob(
        context_id,
        cx.remaining_input_bytes().min(WORKFLOW_CONTEXT_BYTES),
    ) {
        Ok(value) => value,
        Err(Error::Limit("workflow history object bytes")) if skip_unrecognized_ref => {
            drop(revision);
            store.budget.release(REVISION_SCRATCH)?;
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    let decoded = decode(&context_value.value()[4..], cx);
    let record = match decoded {
        Ok(record) => record,
        Err(Error::Invalid(_)) if skip_unrecognized_ref => {
            drop(context_value);
            drop(revision);
            store.budget.release(REVISION_SCRATCH)?;
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    let context = match record {
        Record::Context(context) => context,
        _ if skip_unrecognized_ref => {
            drop(context_value);
            drop(revision);
            store.budget.release(REVISION_SCRATCH)?;
            return Ok(None);
        }
        _ => {
            return Err(corrupt(
                "structured workflow context record has another kind",
            ));
        }
    };
    if context.project != store.project {
        return Err(corrupt("structured workflow context has a foreign project"));
    }
    let (kind, workspace) = match context.roles {
        Roles::Integration { workspace, .. } => (Kind::Integration, workspace),
        Roles::LinearReplay { workspace, .. } => (Kind::LinearReplay, workspace),
    };
    if name.is_some_and(|name| workspace != name) {
        drop(context_value);
        drop(revision);
        store.budget.release(REVISION_SCRATCH)?;
        if canonical.is_some() {
            return Err(corrupt(
                "structured workflow role differs from its reference",
            ));
        }
        return Ok(None);
    }
    if canonical.is_some_and(|(expected_kind, operation)| {
        expected_kind != kind || operation != context.operation
    }) {
        return Err(corrupt(
            "structured workflow reference differs from its context",
        ));
    }
    let mut genesis = checkpoint;
    while let Some(parent) = revision.parent {
        cx.check()?;
        store.budget.workspace_revision()?;
        store.budget.model_edges(1)?;
        genesis = parent;
        revision = store.revision(parent)?;
    }
    drop(revision);
    store.budget.release(REVISION_SCRATCH)?;
    let at = WorkspaceAt {
        genesis,
        checkpoint,
    };
    audit_workspace_at(store, at, false, cx, |_, audit, _| {
        if audit.plan.context() != context {
            return Err(corrupt(
                "structured workflow checkpoint context differs from genesis",
            ));
        }
        describe(audit).map(Some)
    })
}

fn visit_retained_conflict(
    store: &Store<'_>,
    audit: &Audit<'_>,
    row: RecordMergeRowRef<'_>,
    cx: &mut OperationContext<'_>,
    visit: impl FnOnce(RecordMergeRowRef<'_>, bool, &mut OperationContext<'_>) -> Result<()>,
) -> Result<()> {
    if !matches!(row.decision, crate::adapter::merge::Decision::Conflict(_)) {
        return Ok(());
    }
    with_retained_choice(store, audit, row.address, cx, |choice, cx| {
        visit(row, choice.is_some(), cx)
    })
}

fn with_retained_choice<T>(
    store: &Store<'_>,
    audit: &Audit<'_>,
    address: RecordAddressRef<'_>,
    cx: &mut OperationContext<'_>,
    read: impl FnOnce(Option<RecordChoice<'_>>, &mut OperationContext<'_>) -> Result<T>,
) -> Result<T> {
    let step = audit.inspection.step;
    let context = audit.inspection.context;
    let key = choice_key(context, step, address, cx)?;
    let Some(id) = store.lookup(audit.root, key)? else {
        return read(None, cx);
    };
    let value = store.blob(id, cx.remaining_input_bytes())?;
    let choice = decode_choice(&value.value()[4..], cx)?;
    if choice.context != context || choice.step != step || choice.address != address {
        return Err(corrupt("workflow conflict choice differs from its address"));
    }
    read(Some(choice), cx)
}

fn audit_workspace_at<T>(
    store: &Store<'_>,
    at: WorkspaceAt,
    retained_event: bool,
    cx: &mut OperationContext<'_>,
    consume: impl FnOnce(&Store<'_>, Audit<'_>, &mut OperationContext<'_>) -> Result<T>,
) -> Result<T> {
    cx.check()?;
    let budget = store.budget;
    budget.reserve(REVISION_SCRATCH)?;
    let first = store.revision(at.genesis)?;
    budget.workspace_revision()?;
    let context = store.required_value(
        first.root,
        genesis::workspace_key(b"context"),
        cx.remaining_input_bytes(),
    )?;
    let inputs = store.required_value(
        first.root,
        genesis::workspace_key(b"inputs"),
        cx.remaining_input_bytes(),
    )?;
    let plan = Plan::decode(&context.value()[4..], &inputs.value()[4..], cx)?;
    let capabilities = capture_at(store.read, store.project, plan, retained_event)?;
    let start = genesis::Genesis::prepare(
        (store.project, store.draft_limits),
        plan,
        [&context.value()[4..], &inputs.value()[4..]],
        first.transaction,
        store.limits,
        cx,
        budget,
    )?;
    let retained = genesis::retained_at(
        store.project,
        store.read,
        capabilities.profile,
        &start,
        budget,
        store.limits,
    )?;
    if retained.is_none_or(|receipt| receipt.revision != at.genesis) {
        return Err(corrupt(
            "workflow genesis does not match its guarded receipt",
        ));
    }
    start.release(budget)?;
    let first_root = first.root;
    drop(first);
    let state = plan.initial_state();
    let step = match plan.inputs() {
        Inputs::Integration(endpoints) => Step::Integration(endpoints),
        Inputs::LinearReplay(replay) => plan.replay_step(0, replay.onto.revision())?,
    };
    let mut audit = Audit {
        plan,
        capabilities,
        inspection: WorkflowWorkspaceInspection {
            at: WorkspaceAt {
                checkpoint: at.genesis,
                ..at
            },
            context: plan.context_id(),
            state,
            step,
            choices: 0,
        },
        root: first_root,
    };
    if at.checkpoint != at.genesis {
        match plan.inputs() {
            Inputs::Integration(_) => {
                audit.inspection.at = at;
                let checkpoint = store.revision(at.checkpoint)?;
                if matches!(
                    checkpoint.message.as_str(),
                    integration::COMPLETION_MESSAGE | cancel::MESSAGE
                ) {
                    let predecessor = checkpoint
                        .parent
                        .ok_or_else(|| corrupt("terminal workflow is missing its predecessor"))?;
                    audit.inspection.at.checkpoint = predecessor;
                    if predecessor != at.genesis {
                        audit.root = audit_choices(store, &mut audit, cx)?;
                    }
                    if checkpoint.message == cancel::MESSAGE {
                        budget.workspace_revision()?;
                        budget.model_edges(1)?;
                        cancel::audit_cancelled(store, &mut audit, at.checkpoint, &checkpoint, cx)?;
                        audit.inspection.at = at;
                        audit.root = checkpoint.root;
                    } else {
                        integration::audit_completion(store, &mut audit, at, &checkpoint, cx)?;
                    }
                } else {
                    audit.root = audit_choices(store, &mut audit, cx)?;
                }
            }
            Inputs::LinearReplay(_) => {
                replay::audit_history(store, &mut audit, at.checkpoint, cx)?;
            }
        }
    }
    let value = consume(store, audit, cx)?;
    budget.release(REVISION_SCRATCH)?;
    cx.check()?;
    Ok(value)
}

fn audit_choices(
    store: &Store<'_>,
    audit: &mut Audit<'_>,
    cx: &mut OperationContext<'_>,
) -> Result<Option<ContentId>> {
    let at = audit.inspection.at;
    let mut id = at.checkpoint;
    let mut revision = store.revision(id)?;
    let tip_root = revision.root;
    loop {
        store.budget.workspace_revision()?;
        let parent = revision
            .parent
            .ok_or_else(|| corrupt("workflow history missed the selected genesis"))?;
        let previous = store.revision(parent)?;
        store.budget.model_edges(1)?;
        let transition = Audit {
            root: previous.root,
            inspection: WorkflowWorkspaceInspection {
                at: WorkspaceAt {
                    genesis: at.genesis,
                    checkpoint: parent,
                },
                ..audit.inspection
            },
            plan: audit.plan,
            capabilities: audit.capabilities,
        };
        if audit_choice_transition(store, &transition, id, &revision, cx)?.1 {
            audit.inspection.choices += 1;
        }
        if parent == at.genesis {
            return Ok(tip_root);
        }
        id = parent;
        revision = previous;
    }
}

fn audit_choice_transition(
    store: &Store<'_>,
    audit: &Audit<'_>,
    id: ContentId,
    revision: &Revision,
    cx: &mut OperationContext<'_>,
) -> Result<(ElementId, bool)> {
    let key: ElementId = revision
        .message
        .strip_prefix(CHOICE_MESSAGE)
        .ok_or_else(|| corrupt("unsupported workspace transition"))?
        .parse()?;
    let value = store.required_value(revision.root, key, cx.remaining_input_bytes())?;
    let bytes = &value.value()[4..];
    let choice = decode_choice(bytes, cx)?;
    let request = build_choice(store, audit, revision.transaction, bytes, choice, cx)?;
    if request.key != key
        || request.fingerprint != revision.request
        || request.request.message != revision.message
    {
        return Err(corrupt("workflow choice revision context mismatch"));
    }
    let receipt = retained_choice(store, audit, &request)?;
    if receipt.is_none_or(|receipt| receipt.revision != id) {
        return Err(corrupt(
            "workflow choice receipt does not identify the revision",
        ));
    }
    let introduced = request.request.changes[0].expected.is_none();
    request.release(store.budget)?;
    Ok((key, introduced))
}

enum ChoiceOperation {
    Retained(Receipt),
    Fresh {
        request: ChoiceRequest,
        root: Option<ContentId>,
        guards: Vec<RefGuard>,
        capabilities: LocalDraftCapabilities,
    },
}

struct ChoiceRequest {
    request: CommitRequest,
    fingerprint: ContentId,
    key: ElementId,
    charge: u64,
}
impl ChoiceRequest {
    fn release(self, budget: &WriterBudget) -> Result<()> {
        let charge = self.charge;
        drop(self);
        budget.release(charge)
    }
}

fn build_choice(
    store: &Store<'_>,
    audit: &Audit<'_>,
    transaction: TransactionId,
    bytes: &[u8],
    choice: RecordChoice<'_>,
    cx: &mut OperationContext<'_>,
) -> Result<ChoiceRequest> {
    ensure_active(audit.inspection.state)?;
    let at = audit.inspection.at;
    audit
        .plan
        .check_choice(choice, audit.inspection.step, at.checkpoint)?;
    let key = choice_key(choice.context, choice.step, choice.address, cx)?;
    let expected = store.lookup(audit.root, key)?;
    if let Some(id) = expected {
        let value = store.blob(id, cx.remaining_input_bytes())?;
        let old = decode_choice(&value.value()[4..], cx)?;
        if old.context != choice.context || old.step != choice.step || old.address != choice.address
        {
            return Err(corrupt("workspace choice key collision"));
        }
    }
    let limits = store.draft_limits;
    let message = format!("{CHOICE_MESSAGE}{key}");
    let branch = workspace(audit.plan);
    if bytes.len() > limits.max_value_bytes
        || bytes.len() > limits.max_commit_bytes
        || (bytes.len() as u64) + 4 > store.limits.max_object_bytes
        || limits.max_changes == 0
        || message.len() > limits.max_message_bytes
    {
        return Err(Error::Limit("workflow choice request bytes"));
    }
    let charge = bytes.len()
        + branch.len()
        + message.len()
        + std::mem::size_of::<ChoiceRequest>()
        + std::mem::size_of::<Change>();
    store.budget.reserve(charge as u64)?;
    cx.charge_output(bytes.len())?;
    cx.charge_work(bytes.len())?;
    cx.reserve_staging(bytes.len())?;
    let mut value = Vec::new();
    let allocated = value
        .try_reserve_exact(bytes.len())
        .map_err(|_| Error::Limit("workflow choice allocation"));
    if allocated.is_ok() {
        value.extend_from_slice(bytes);
    }
    cx.release_staging(bytes.len())?;
    allocated?;
    let request = CommitRequest {
        branch: branch.into(),
        transaction,
        expected_head: Some(at.checkpoint),
        changes: vec![Change {
            element: key,
            expected,
            value: Some(value),
        }],
        message,
    };
    let scratch = request_encoder_scratch(&request, limits)?;
    store.budget.reserve(scratch)?;
    cx.charge_work(scratch as usize)?;
    let encoded = crate::draft::request_bytes(store.project, &request, limits)?;
    let fingerprint =
        guarded_fingerprint(1, choice.step.kind(), choice.context, at.genesis, &encoded);
    drop(encoded);
    store.budget.release(scratch)?;
    Ok(ChoiceRequest {
        request,
        fingerprint,
        key,
        charge: charge as u64,
    })
}

fn guarded_fingerprint(
    purpose: u8,
    kind: Kind,
    context: ContentId,
    genesis: ContentId,
    request: &[u8],
) -> ContentId {
    let mut hash = Sha256::new();
    hash.update(b"bimv/workflow-guarded-request/v1\0");
    hash.update([purpose, kind.tag()]);
    hash.update(context.as_bytes());
    hash.update(genesis.as_bytes());
    hash.update((request.len() as u64).to_be_bytes());
    hash.update(request);
    ContentId::from_bytes(hash.finalize().into())
}

fn choice_set_digest(
    audit: &Audit<'_>,
    values: &[(ElementId, AccessGuard<'_, &'static [u8]>)],
    cx: &mut OperationContext<'_>,
) -> Result<ContentId> {
    let mut choices = Vec::new();
    choices
        .try_reserve_exact(values.len())
        .map_err(|_| Error::Limit("workflow retained choice staging"))?;
    let mut max_address = 1usize;
    for (key, value) in values {
        let bytes = &value.value()[4..];
        let choice = decode_choice(bytes, cx)?;
        if choice_key(choice.context, choice.step, choice.address, cx)? != *key {
            return Err(corrupt("workflow retained choice address differs"));
        }
        max_address = max_address.max(choice.address.namespace.len() + choice.address.key.len());
        choices.push((choice, bytes));
    }
    let count = values.len();
    let work = count
        .checked_mul(count.max(1).ilog2() as usize + 1)
        .and_then(|n| n.checked_mul(16))
        .and_then(|n| n.checked_mul(max_address))
        .ok_or(Error::Limit("workflow choice ordering work"))?;
    cx.charge_work(work)?;
    choices.sort_unstable_by_key(|(choice, _)| choice.address);
    let mut digest =
        crate::workflow::lifecycle::ChoiceSetHasher::new(audit.plan, audit.inspection.step, cx)?;
    for (choice, bytes) in choices {
        digest.push(choice, bytes, cx)?;
    }
    digest.finish(cx)
}

fn choice_key(
    context: ContentId,
    step: Step,
    address: RecordAddressRef<'_>,
    cx: &mut OperationContext<'_>,
) -> Result<ElementId> {
    let RecordAddressRef { namespace, key } = address;
    cx.charge_work(namespace.len() + key.len())?;
    let mut hash = Sha256::new();
    hash.update(b"bimv/workflow-choice-key/v1\0");
    hash.update(context.as_bytes());
    hash.update([step.kind().tag()]);
    step.write(|bytes| hash.update(bytes));
    for bytes in [namespace, key] {
        hash.update((bytes.len() as u64).to_be_bytes());
        hash.update(bytes);
    }
    let id = ElementId::from_bytes(
        hash.finalize()[..16]
            .try_into()
            .expect("fixed digest prefix"),
    );
    if [b"context".as_slice(), b"inputs", b"state"]
        .map(genesis::workspace_key)
        .contains(&id)
    {
        return Err(corrupt("workspace choice collides with reserved key"));
    }
    Ok(id)
}

fn decode_choice<'a>(bytes: &'a [u8], cx: &mut OperationContext<'_>) -> Result<RecordChoice<'a>> {
    let Record::Choice(choice) = decode(bytes, cx)? else {
        return Err(invalid("expected workflow choice record"));
    };
    Ok(choice)
}

fn ensure_active(state: State) -> Result<()> {
    use crate::workflow::{IntegrationPhase, IntegrationState, ReplayPhase, ReplayState};
    match state {
        State::Integration(IntegrationState {
            phase: IntegrationPhase::Active,
            ..
        })
        | State::LinearReplay(ReplayState {
            phase: ReplayPhase::Active,
            ..
        }) => Ok(()),
        _ => Err(invalid("workflow workspace is not active")),
    }
}

fn workspace(plan: Plan<'_>) -> &str {
    match plan.context().roles {
        Roles::Integration { workspace, .. } | Roles::LinearReplay { workspace, .. } => workspace,
    }
}

fn check_model(
    repository: &Repository,
    audit: &Audit<'_>,
    model: &RecordMergePlan<'_, '_>,
    cx: &OperationContext<'_>,
) -> Result<()> {
    let (branch, [base, ours, theirs]) = model_endpoints(audit.plan, audit.inspection.step)?;
    model.check_workflow_model(
        repository,
        branch,
        RecordMergeContext {
            project: audit.capabilities.project,
            declaration: audit.plan.context().declaration,
            base,
            ours,
            theirs,
        },
        cx,
    )
}

fn model_endpoints(plan: Plan<'_>, step: Step) -> Result<(&str, [ContentId; 3])> {
    match (plan.context().roles, step) {
        (Roles::Integration { target, .. }, Step::Integration(e)) => {
            Ok((target, [e.base, e.ours, e.theirs]))
        }
        (
            Roles::LinearReplay { candidate, .. },
            Step::LinearReplay {
                original_parent,
                mapped_parent,
                original_revision,
                ..
            },
        ) => Ok((
            candidate,
            [original_parent, mapped_parent, original_revision],
        )),
        _ => Err(corrupt("workflow roles do not match step")),
    }
}

fn active_guards(plan: Plan<'_>, inspection: WorkflowWorkspaceInspection) -> Vec<RefGuard> {
    let mut guards = Vec::with_capacity(5);
    let mut push = |branch: &str, id| {
        guards.push(RefGuard {
            branch: branch.into(),
            state: RefState::Present(id),
        })
    };
    push(workspace(plan), inspection.at.checkpoint);
    match (plan.context().roles, plan.inputs()) {
        (Roles::Integration { target, source, .. }, Inputs::Integration(e)) => {
            push(target, e.ours);
            push(source, e.theirs);
        }
        (
            Roles::LinearReplay {
                source,
                candidate,
                archive,
                ..
            },
            Inputs::LinearReplay(r),
        ) => {
            push(source, r.original_tip);
            let State::LinearReplay(state) = inspection.state else {
                unreachable!("bound replay state");
            };
            push(candidate, state.mapped_tip);
            push(archive, r.original_tip);
            if let Onto::Observed { branch, revision } = r.onto {
                push(branch, revision);
            }
        }
        _ => unreachable!("bound workflow plan"),
    }
    guards
}

impl Store<'_> {
    fn revision(&self, id: ContentId) -> Result<Revision> {
        read_workspace_revision(&self.objects, id, self.project, self.limits, self.budget)
    }

    fn lookup(&self, root: Option<ContentId>, key: ElementId) -> Result<Option<ContentId>> {
        self.budget.rows(1)?;
        tree::get_with(root, key, |id| {
            let row = self.object(id, tree::MAX_NODE_BYTES)?;
            tree::Node::decode(row.value())
        })
    }

    fn object(&self, id: ContentId, cap: usize) -> Result<AccessGuard<'_, &'static [u8]>> {
        self.budget.fetch(0)?;
        let row = self
            .objects
            .get(id.as_bytes().as_slice())?
            .ok_or(Error::Missing(id))?;
        let bytes = row.value();
        if bytes.len() > cap || bytes.len() as u64 > self.limits.max_object_bytes {
            return Err(Error::Limit("workflow history object bytes"));
        }
        self.budget.immutable_bytes(bytes.len() as u64)?;
        if ContentId::hash(bytes) != id {
            return Err(corrupt("workflow history object hash mismatch"));
        }
        Ok(row)
    }

    fn blob(&self, id: ContentId, cap: usize) -> Result<AccessGuard<'_, &'static [u8]>> {
        let row = self.object(id, cap.saturating_add(4))?;
        codec::Reader::new(row.value(), codec::BLOB)?;
        Ok(row)
    }

    fn required_value(
        &self,
        root: Option<ContentId>,
        key: ElementId,
        cap: usize,
    ) -> Result<AccessGuard<'_, &'static [u8]>> {
        let id = self
            .lookup(root, key)?
            .ok_or_else(|| corrupt("missing workflow workspace value"))?;
        self.blob(id, cap)
    }
}

fn read_workspace_revision(
    objects: &impl ReadableTable<&'static [u8], &'static [u8]>,
    id: ContentId,
    project: crate::ProjectId,
    limits: MaintenanceLimits,
    budget: &WriterBudget,
) -> Result<Revision> {
    budget.fetch(0)?;
    let row = objects
        .get(id.as_bytes().as_slice())?
        .ok_or(Error::Missing(id))?;
    let bytes = row.value();
    if bytes.len() > crate::revision::MAX_LINEAR_REVISION_BYTES
        || bytes.len() as u64 > limits.max_object_bytes
    {
        return Err(Error::Limit("workflow workspace revision bytes"));
    }
    budget.immutable_bytes(bytes.len() as u64)?;
    if ContentId::hash(bytes) != id {
        return Err(corrupt("workflow workspace revision hash mismatch"));
    }
    let revision = Revision::decode(bytes)?;
    if revision.project != project {
        return Err(corrupt("foreign project workspace revision"));
    }
    Ok(revision)
}

fn retained_choice(
    store: &Store<'_>,
    audit: &Audit<'_>,
    request: &ChoiceRequest,
) -> Result<Option<Receipt>> {
    crate::ref_namespace::ensure_model_read(
        store.read,
        audit.capabilities.profile,
        request.request.transaction,
    )?;
    let Some(id) = genesis::receipt_id(
        &store.read.open_table(TRANSACTIONS)?,
        request.request.transaction,
        request.fingerprint,
        store.budget,
    )?
    else {
        return Ok(None);
    };
    verify_workspace_receipt(
        store.project,
        store.read.open_table(OBJECTS)?,
        id,
        audit.root,
        (&request.request, request.fingerprint),
        (store.limits, store.budget),
        1,
    )
    .map(Some)
}

fn verify_workspace_receipt<T: ReadableTable<&'static [u8], &'static [u8]>>(
    project: crate::ProjectId,
    table: T,
    id: ContentId,
    parent_root: Option<ContentId>,
    (request, fingerprint): (&CommitRequest, ContentId),
    (limits, budget): (MaintenanceLimits, &WriterBudget),
    width: usize,
) -> Result<Receipt> {
    let scratch = 2 * MAX_REVISION_BYTES as u64;
    budget.reserve(scratch)?;
    let revision = read_workspace_revision(&table, id, project, limits, budget)?;
    check_workspace_revision(&revision, request, fingerprint)?;
    let root = revision.root;
    drop(revision);
    budget.release(scratch)?;
    verify_workspace_update(table, parent_root, root, request, budget, width)?;
    Ok(replayed_receipt(id))
}

fn check_workspace_revision(
    revision: &Revision,
    request: &CommitRequest,
    fingerprint: ContentId,
) -> Result<()> {
    if revision.parent != request.expected_head
        || revision.transaction != request.transaction
        || revision.message != request.message
        || revision.request != fingerprint
    {
        return Err(corrupt("workflow receipt has another revision"));
    }
    Ok(())
}

fn replayed_receipt(revision: ContentId) -> Receipt {
    Receipt {
        revision,
        replayed: true,
        durability: "local-durable",
        attribution: "unattributed-draft",
        stats: WriteStats::default(),
    }
}

fn corrupt(message: &'static str) -> Error {
    Error::Integrity(message.into())
}
