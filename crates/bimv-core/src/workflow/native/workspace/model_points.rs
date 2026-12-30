// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Verified point records under the workspace's pinned model declarations.

use super::*;
use crate::{
    adapter::{codec, merge, native::envelope_len},
    workflow::Selection,
};

pub(super) fn check_choice(
    store: &Store<'_>,
    audit: &Audit<'_>,
    choice: RecordChoice<'_>,
    cx: &mut OperationContext<'_>,
) -> Result<()> {
    let element = codec::record_id(choice.address, cx)?;
    let roots = model_roots(store, audit, cx)?;
    let [base, ours, theirs] = point_versions(store, roots, element, cx)?;
    if !matches!(
        merge::classify(base, ours, theirs),
        merge::Decision::Conflict(_)
    ) {
        return Err(invalid(
            "workflow choice requires an exact conflict address",
        ));
    }
    with_record_address(store, element, [base, ours, theirs], cx, |address, cx| {
        if address != choice.address {
            return Err(invalid(
                "workflow choice requires an exact conflict address",
            ));
        }
        if let Selection::Edited(value) = choice.selection {
            cx.check_record_lengths(address.namespace.len(), address.key.len(), value.len())?;
            let length = envelope_len(address.namespace.len(), address.key.len(), value.len())?;
            if length > store.draft_limits.max_value_bytes
                || length > store.draft_limits.max_commit_bytes
            {
                return Err(Error::Limit("workflow edited record bytes"));
            }
        }
        cx.check()
    })
}

pub(super) fn model_roots(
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

pub(super) fn point_versions(
    store: &Store<'_>,
    roots: [Option<ContentId>; 3],
    element: ElementId,
    cx: &mut OperationContext<'_>,
) -> Result<[Option<ContentId>; 3]> {
    let mut nodes = ModelNodes { store, cx };
    let [base, ours, theirs] = roots;
    Ok([
        nodes.value(base, element)?,
        nodes.value(ours, element)?,
        nodes.value(theirs, element)?,
    ])
}

pub(super) fn with_record_address(
    store: &Store<'_>,
    element: ElementId,
    versions: [Option<ContentId>; 3],
    cx: &mut OperationContext<'_>,
    visit: impl FnOnce(RecordAddressRef<'_>, &mut OperationContext<'_>) -> Result<()>,
) -> Result<()> {
    with_records(store, element, versions, cx, |address, _, cx| {
        visit(address, cx)
    })
}

pub(super) fn with_records<T>(
    store: &Store<'_>,
    element: ElementId,
    versions: [Option<ContentId>; 3],
    cx: &mut OperationContext<'_>,
    visit: impl FnOnce(
        RecordAddressRef<'_>,
        [Option<RecordRef<'_>>; 3],
        &mut OperationContext<'_>,
    ) -> Result<T>,
) -> Result<T> {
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
    let mut decoded_records = [None, None, None];
    for (record, slot) in records.iter().zip(&mut decoded_records) {
        if let Some(value) = record {
            let decoded = codec::decode_record(element, &value.value()[4..], cx)?;
            if address.is_some_and(|previous| previous != decoded.address) {
                return Err(corrupt("workflow model projected address collision"));
            }
            address = Some(decoded.address);
            *slot = Some(decoded);
        }
    }
    visit(
        address.ok_or_else(|| corrupt("empty workflow model record"))?,
        decoded_records,
        cx,
    )
}

pub(super) struct ModelNodes<'store, 'read, 'ctx, 'clock> {
    pub(super) store: &'store Store<'read>,
    pub(super) cx: &'ctx mut OperationContext<'clock>,
}

impl ModelNodes<'_, '_, '_, '_> {
    fn value(&mut self, root: Option<ContentId>, key: ElementId) -> Result<Option<ContentId>> {
        use std::cmp::Ordering;
        let (mut lower, mut upper, mut parent) = (None, None, None);
        tree::get_with(root, key, |id| {
            let bytes = tree::Objects::get(self, id)?;
            self.cx.charge_work(128)?;
            let node = tree::Node::decode(&bytes)?;
            if lower.is_some_and(|bound| node.key <= bound)
                || upper.is_some_and(|bound| node.key >= bound)
                || parent.is_some_and(|parent| !tree::above(parent, node.key))
            {
                return Err(corrupt("workflow model point has an invalid tree path"));
            }
            parent = Some(node.key);
            match key.cmp(&node.key) {
                Ordering::Less => upper = Some(node.key),
                Ordering::Greater => lower = Some(node.key),
                Ordering::Equal => {}
            }
            Ok(node)
        })
    }
}

impl tree::Objects for ModelNodes<'_, '_, '_, '_> {
    fn get(&mut self, id: ContentId) -> Result<Vec<u8>> {
        self.cx.charge_work(tree::MAX_NODE_BYTES + 1)?;
        let row = self.store.object(id, tree::MAX_NODE_BYTES)?;
        let bytes = row.value();
        self.cx.charge_input(bytes.len())?;
        Ok(bytes.to_vec())
    }

    fn put(&mut self, _: &[u8]) -> Result<ContentId> {
        Err(invalid("workflow model point storage is read-only"))
    }
}
