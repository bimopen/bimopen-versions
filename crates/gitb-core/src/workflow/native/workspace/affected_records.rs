// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Pinned comparison and affected record checks for workflow diagnostics.

use super::{
    model_points::{ModelNodes, model_roots, point_versions, with_record_address},
    *,
};
use crate::adapter::{codec, merge, native::RecordMergeLimits};
use std::{collections::BTreeMap, mem::size_of};

type Delta = (Option<ContentId>, Option<ContentId>);
type EndpointDeltas = [Option<Delta>; 2];
// Conservative logical allocation for the ordered map entry and its overhead.
const AFFECTED_ROW_BYTES: usize = size_of::<(ElementId, EndpointDeltas)>() + 128;

impl Repository {
    /// Inspect an active checkpoint and its affected records in one pinned read.
    pub(super) fn visit_affected_workflow_records(
        &self,
        at: WorkspaceAt,
        merge_limits: RecordMergeLimits,
        limits: MaintenanceLimits,
        cx: &mut OperationContext<'_>,
        mut visit: impl FnMut(
            &Store<'_>,
            &Audit<'_>,
            RecordMergeRowRef<'_>,
            &mut OperationContext<'_>,
        ) -> Result<()>,
    ) -> Result<()> {
        let budget = WriterBudget::new(limits, Instant::now())?;
        self.audit_workspace(at, limits, cx, &budget, |store, audit, cx| {
            visit_affected_records_at(store, &audit, merge_limits, cx, |row, cx| {
                visit(store, &audit, row, cx)
            })
        })?;
        budget.finish()?;
        Ok(())
    }
}

pub(super) fn visit_affected_records_at(
    store: &Store<'_>,
    audit: &Audit<'_>,
    merge_limits: RecordMergeLimits,
    cx: &mut OperationContext<'_>,
    mut visit: impl FnMut(RecordMergeRowRef<'_>, &mut OperationContext<'_>) -> Result<()>,
) -> Result<()> {
    ensure_active(audit.inspection.state)?;
    let roots = model_roots(store, audit, cx)?;
    let scope = cx.scope();
    let mut held = 0;
    let result = (|| {
        let affected = affected_rows(store, roots, merge_limits, cx, &mut held)?;
        for (element, deltas) in affected {
            let versions = point_versions(store, roots, element, cx)?;
            check_point_deltas(versions, deltas)?;
            let [base, ours, theirs] = versions;
            with_record_address(store, element, versions, cx, |address, cx| {
                visit(
                    RecordMergeRowRef {
                        address,
                        base,
                        ours,
                        theirs,
                        decision: merge::classify(base, ours, theirs),
                    },
                    cx,
                )
            })?;
            if !cx.same_scope(&scope) {
                return Err(invalid("workflow record callback replaced its context"));
            }
            cx.check()?;
        }
        Ok(())
    })();
    let release = if cx.same_scope(&scope) {
        cx.release_staging(held)
    } else {
        Err(invalid("workflow record callback replaced its context"))
    };
    result?;
    release
}

fn affected_rows(
    store: &Store<'_>,
    roots: [Option<ContentId>; 3],
    limits: RecordMergeLimits,
    cx: &mut OperationContext<'_>,
    held: &mut usize,
) -> Result<BTreeMap<ElementId, EndpointDeltas>> {
    let mut affected = BTreeMap::<_, EndpointDeltas>::new();
    let mut nodes = ModelNodes { store, cx };
    for (side, root) in [roots[1], roots[2]].into_iter().enumerate() {
        tree::visit_changes_preflight(
            &mut nodes,
            roots[0],
            root,
            limits.changes,
            |nodes, event| {
                nodes.store.budget.delta_work(1)?;
                nodes.cx.charge_work(1)?;
                if let tree::ChangeEvent::Changed {
                    element,
                    before,
                    after,
                } = event
                {
                    let height = affected.len().max(1).ilog2() as usize + 1;
                    nodes.cx.charge_work(64 * height)?;
                    if element == codec::manifest_id() {
                        return Err(corrupt("workflow diagnostic declaration changed"));
                    }
                    let count = affected.len();
                    let deltas = match affected.entry(element) {
                        std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
                        std::collections::btree_map::Entry::Vacant(entry) => {
                            let next = held
                                .checked_add(AFFECTED_ROW_BYTES)
                                .ok_or(Error::Limit("workflow diagnostic affected bytes"))?;
                            if count >= limits.max_affected_records || next > limits.max_plan_bytes
                            {
                                return Err(Error::Limit("workflow diagnostic affected records"));
                            }
                            nodes.cx.reserve_staging(AFFECTED_ROW_BYTES)?;
                            *held = next;
                            entry.insert([None, None])
                        }
                    };
                    if deltas[side].replace((before, after)).is_some() {
                        return Err(corrupt("duplicate workflow diagnostic change"));
                    }
                }
                Ok(())
            },
        )?;
    }
    Ok(affected)
}

fn check_point_deltas(versions: [Option<ContentId>; 3], deltas: EndpointDeltas) -> Result<()> {
    let [base, ours, theirs] = versions;
    for (observed, actual) in deltas.into_iter().zip([ours, theirs]) {
        if observed.unwrap_or((base, base)) != (base, actual) {
            return Err(corrupt(
                "workflow diagnostic change differs from point record",
            ));
        }
    }
    Ok(())
}
