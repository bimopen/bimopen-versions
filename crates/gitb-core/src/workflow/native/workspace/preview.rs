// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Inspect the selected records without preparing a publication request.

use super::*;
use crate::{
    adapter::{
        RecordRef, codec,
        merge::{self, Choice, Decision},
    },
    workflow::Selection,
};

/// Record-level prediction from immutable endpoints and the selected
/// workspace's retained decisions. Unresolved rows carry no prediction.
/// An automatic or explicit decision may select absence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkflowPreviewSelection {
    Automatic(Option<ContentId>),
    Unresolved,
    Chosen {
        choice: Choice,
        value: Option<ContentId>,
    },
    Edited(ContentId),
}

impl Repository {
    /// Inspect an active checkpoint and its affected records in one pinned
    /// read. This verifies the workspace, each model declaration and the
    /// observed records. Equal interiors are skipped. The output does not
    /// prove model closure and cannot prepare a writer.
    pub fn visit_workflow_preview_sparse(
        &self,
        at: WorkspaceAt,
        merge_limits: RecordMergeLimits,
        limits: MaintenanceLimits,
        cx: &mut OperationContext<'_>,
        mut visit: impl FnMut(
            RecordMergeRowRef<'_>,
            WorkflowPreviewSelection,
            &mut OperationContext<'_>,
        ) -> Result<()>,
    ) -> Result<()> {
        self.visit_affected_workflow_records(
            at,
            merge_limits,
            limits,
            cx,
            |store, audit, row, cx| {
                let selected = preview_selection(store, audit, row, cx, |_, _| Ok(()))?;
                visit(row, selected, cx)
            },
        )
    }

    /// Visit the affected rows in projected-ID order, including unresolved
    /// conflicts and automatic or explicit selections that keep ours.
    /// Reported BLOB identities may include edited records not yet stored.
    /// The visitor's rows remain provisional until the audit returns Ok.
    pub fn visit_workflow_preview(
        &self,
        at: WorkspaceAt,
        model: &RecordMergePlan<'_, '_>,
        limits: MaintenanceLimits,
        cx: &mut OperationContext<'_>,
        mut visit: impl FnMut(
            RecordMergeRowRef<'_>,
            WorkflowPreviewSelection,
            &mut OperationContext<'_>,
        ) -> Result<()>,
    ) -> Result<()> {
        let budget = WriterBudget::new(limits, Instant::now())?;
        self.audit_workspace(at, limits, cx, &budget, |store, audit, cx| {
            ensure_active(audit.inspection.state)?;
            check_model(self, &audit, model, cx)?;
            model.visit(cx, |row, cx| {
                let selected = preview_selection(store, &audit, row, cx, |choice, cx| {
                    model.check_workflow_choice(choice, cx)
                })?;
                visit(row, selected, cx)
            })
        })?;
        budget.finish()?;
        Ok(())
    }
}

fn preview_selection(
    store: &Store<'_>,
    audit: &Audit<'_>,
    row: RecordMergeRowRef<'_>,
    cx: &mut OperationContext<'_>,
    check: impl FnOnce(RecordChoice<'_>, &mut OperationContext<'_>) -> Result<()>,
) -> Result<WorkflowPreviewSelection> {
    if let Decision::Selected(value) = row.decision {
        return Ok(WorkflowPreviewSelection::Automatic(value));
    }
    with_retained_choice(store, audit, row.address, cx, |choice, cx| {
        let Some(choice) = choice else {
            return Ok(WorkflowPreviewSelection::Unresolved);
        };
        check(choice, cx)?;
        Ok(match choice.selection {
            Selection::Choose(choice) => WorkflowPreviewSelection::Chosen {
                choice,
                value: merge::choose(row.base, row.ours, row.theirs, choice),
            },
            Selection::Edited(value) => {
                let encoded = codec::encode_record(
                    RecordRef {
                        address: row.address,
                        value,
                    },
                    cx,
                )?;
                if encoded.len() > store.draft_limits.max_value_bytes
                    || encoded.len() > store.draft_limits.max_commit_bytes
                {
                    return Err(Error::Limit("workflow edited record bytes"));
                }
                cx.charge_work(encoded.len() + 4)?;
                WorkflowPreviewSelection::Edited(crate::draft::blob_id(&encoded))
            }
        })
    })
}
