// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Pinned comparison and affected record checks for a diagnostic preview.

use super::*;
use crate::adapter::native::RecordMergeLimits;
use std::{collections::BTreeMap, mem::size_of};

type Delta = (Option<ContentId>, Option<ContentId>);
type EndpointDeltas = [Option<Delta>; 2];
// Conservative logical allocation for the ordered map entry and its overhead.
const AFFECTED_ROW_BYTES: usize = size_of::<(ElementId, EndpointDeltas)>() + 128;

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
        let budget = WriterBudget::new(limits, Instant::now())?;
        self.audit_workspace(at, limits, cx, &budget, |store, audit, cx| {
            ensure_active(audit.inspection.state)?;
            let roots = model_roots(store, &audit, cx)?;
            let scope = cx.scope();
            let mut held = 0;
            let result = (|| {
                let affected = affected_rows(store, roots, merge_limits, cx, &mut held)?;
                for (element, deltas) in affected {
                    let versions = point_versions(store, roots, element, deltas, cx)?;
                    let [base, ours, theirs] = versions;
                    with_record_address(store, element, versions, cx, |address, cx| {
                        let row = RecordMergeRowRef {
                            address,
                            base,
                            ours,
                            theirs,
                            decision: merge::classify(base, ours, theirs),
                        };
                        let selected = preview_selection(store, &audit, row, cx, |_, _| Ok(()))?;
                        visit(row, selected, cx)
                    })?;
                    if !cx.same_scope(&scope) {
                        return Err(invalid("workflow preview callback replaced its context"));
                    }
                    cx.check()?;
                }
                Ok(())
            })();
            let release = if cx.same_scope(&scope) {
                cx.release_staging(held)
            } else {
                Err(invalid("workflow preview callback replaced its context"))
            };
            result?;
            release
        })?;
        budget.finish()?;
        Ok(())
    }
}

fn model_roots(
    store: &Store<'_>,
    audit: &Audit<'_>,
    cx: &mut OperationContext<'_>,
) -> Result<[Option<ContentId>; 3]> {
    let (_, revisions) = model_endpoints(audit.plan, audit.inspection.step)?;
    let mut models = SelectedModels {
        table: store.read.open_table(OBJECTS)?,
        capabilities: audit.capabilities,
        cx,
        started: Instant::now(),
        expected_declaration: audit.plan.context().declaration,
        verified_manifest: None,
        audit: Some((store.budget, store.limits.max_object_bytes)),
    };
    let mut roots = [None; 3];
    for (root, revision) in roots.iter_mut().zip(revisions) {
        *root = models.revision(revision)?.root;
        models.verify_manifest(*root)?;
    }
    Ok(roots)
}

fn affected_rows(
    store: &Store<'_>,
    roots: [Option<ContentId>; 3],
    limits: RecordMergeLimits,
    cx: &mut OperationContext<'_>,
    held: &mut usize,
) -> Result<BTreeMap<ElementId, EndpointDeltas>> {
    let mut affected = BTreeMap::<_, EndpointDeltas>::new();
    let mut nodes = PreviewNodes { store, cx };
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
                        return Err(corrupt("workflow preview declaration changed"));
                    }
                    let count = affected.len();
                    let deltas = match affected.entry(element) {
                        std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
                        std::collections::btree_map::Entry::Vacant(entry) => {
                            let next = held
                                .checked_add(AFFECTED_ROW_BYTES)
                                .ok_or(Error::Limit("workflow preview affected bytes"))?;
                            if count >= limits.max_affected_records || next > limits.max_plan_bytes
                            {
                                return Err(Error::Limit("workflow preview affected records"));
                            }
                            nodes.cx.reserve_staging(AFFECTED_ROW_BYTES)?;
                            *held = next;
                            entry.insert([None, None])
                        }
                    };
                    if deltas[side].replace((before, after)).is_some() {
                        return Err(corrupt("duplicate workflow preview change"));
                    }
                }
                Ok(())
            },
        )?;
    }
    Ok(affected)
}

fn point_versions(
    store: &Store<'_>,
    roots: [Option<ContentId>; 3],
    element: ElementId,
    deltas: EndpointDeltas,
    cx: &mut OperationContext<'_>,
) -> Result<[Option<ContentId>; 3]> {
    let mut nodes = PreviewNodes { store, cx };
    let [base, ours, theirs] = [
        tree::get(&mut nodes, roots[0], element)?,
        tree::get(&mut nodes, roots[1], element)?,
        tree::get(&mut nodes, roots[2], element)?,
    ];
    for (observed, actual) in deltas.into_iter().zip([ours, theirs]) {
        if observed.unwrap_or((base, base)) != (base, actual) {
            return Err(corrupt("workflow preview change differs from point record"));
        }
    }
    Ok([base, ours, theirs])
}

fn with_record_address(
    store: &Store<'_>,
    element: ElementId,
    versions: [Option<ContentId>; 3],
    cx: &mut OperationContext<'_>,
    visit: impl FnOnce(RecordAddressRef<'_>, &mut OperationContext<'_>) -> Result<()>,
) -> Result<()> {
    let mut records = [None, None, None];
    let mut remaining = cx.remaining_input_bytes();
    for (slot, blob) in records.iter_mut().zip(versions) {
        if let Some(blob) = blob {
            let cap = remaining.min(store.draft_limits.max_value_bytes);
            let value = store.blob(blob, cap)?;
            cx.charge_work(value.value().len())?;
            remaining -= value.value().len() - 4;
            *slot = Some(value);
        }
    }
    let mut address = None;
    for value in records.iter().flatten() {
        let decoded = codec::decode_record(element, &value.value()[4..], cx)?;
        if address.is_some_and(|previous| previous != decoded.address) {
            return Err(corrupt("workflow preview projected address collision"));
        }
        address = Some(decoded.address);
    }
    visit(
        address.ok_or_else(|| corrupt("empty workflow preview record"))?,
        cx,
    )
}

struct PreviewNodes<'store, 'read, 'ctx, 'clock> {
    store: &'store Store<'read>,
    cx: &'ctx mut OperationContext<'clock>,
}

impl tree::Objects for PreviewNodes<'_, '_, '_, '_> {
    fn get(&mut self, id: ContentId) -> Result<Vec<u8>> {
        self.cx.charge_work(tree::MAX_NODE_BYTES + 1)?;
        let row = self.store.object(id, tree::MAX_NODE_BYTES)?;
        let bytes = row.value();
        self.cx.charge_input(bytes.len())?;
        Ok(bytes.to_vec())
    }

    fn put(&mut self, _: &[u8]) -> Result<ContentId> {
        Err(invalid("workflow preview storage is read-only"))
    }
}
