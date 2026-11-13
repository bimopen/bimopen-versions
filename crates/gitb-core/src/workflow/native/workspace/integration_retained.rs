// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Verify an acknowledged integration from its exact affected records.

use super::{super::affected_records::visit_affected_records_at, *};
use crate::{
    adapter::{
        RecordRef, codec, merge,
        native::{RecordMergeCandidateLimits, envelope_len},
    },
    workflow::Selection,
};

enum SelectedRecord<'a> {
    Existing(Option<ContentId>),
    Edited(&'a [u8]),
}

impl Repository {
    /// Verify an exact retained integration and its choice digest without
    /// reopening complete model snapshots. No write or fresh preparation
    /// is possible. An absent pair leaves fresh completion to the caller.
    pub fn retained_workflow_integration(
        &self,
        at: WorkspaceAt,
        (model_transaction, workspace_transaction): (TransactionId, TransactionId),
        message: &str,
        limits: WorkflowCandidateLimits,
        cx: &mut OperationContext<'_>,
    ) -> Result<Option<(WorkflowIntegrationReceipt, ContentId)>> {
        if model_transaction == workspace_transaction {
            return Err(Error::TransactionReused);
        }
        cx.check()?;
        self.db.require_write_access()?;
        let budget = WriterBudget::new(limits.history, Instant::now())?;
        let read = self.db.begin_read()?;
        let profile = schema::read_profile(&read)?;
        let Some(pair) = retained_pair_at(
            self.project(),
            &read,
            profile,
            model_transaction,
            workspace_transaction,
            &budget,
        )?
        else {
            budget.finish()?;
            return Ok(None);
        };
        let store = Store {
            read: &read,
            objects: read.open_table(OBJECTS)?,
            budget: &budget,
            limits: limits.history,
            project: self.project(),
            draft_limits: self.draft_limits(),
        };
        let receipt = audit_workspace_at(&store, at, false, cx, |store, audit, cx| {
            ensure_active(audit.inspection.state)?;
            let Step::Integration(endpoints) = audit.inspection.step else {
                return Err(invalid(
                    "retained integration requires an integration checkpoint",
                ));
            };
            let initial = cx.work().staging_bytes;
            let result = (|| {
                let request = request_from_affected(
                    store,
                    &audit,
                    model_transaction,
                    message,
                    limits.model,
                    cx,
                )?;
                let choices = audited_choices_digest(store, &audit, cx)?;
                let additional = [endpoints.theirs];
                let model = ModelRequest::from(&request);
                let fingerprint =
                    model_fingerprint(self, model, &additional, limits.history, &budget, cx)?;
                let mut completion = Completion::prepare(
                    store,
                    &audit,
                    workspace_transaction,
                    ModelCommit {
                        transaction: model_transaction,
                        request: fingerprint,
                        revision: pair.model.1,
                    },
                    choices,
                    cx,
                )?;
                followup::check_pair_parts(
                    model.branch,
                    model.transaction,
                    model.changes,
                    &completion.request,
                    self.draft_limits(),
                )?;
                let receipt = verify_pair(
                    self,
                    store.read,
                    &mut completion,
                    PairModel {
                        request: model,
                        fingerprint,
                        additional: &additional,
                    },
                    audit.root,
                    pair,
                    (limits.history, &budget),
                )?;
                completion.release(&budget)?;
                Ok(Some((receipt, choices)))
            })();
            cx.release_staging(cx.work().staging_bytes - initial)?;
            result
        })?;
        budget.finish()?;
        Ok(receipt)
    }
}

fn request_from_affected(
    store: &Store<'_>,
    audit: &Audit<'_>,
    transaction: TransactionId,
    message: &str,
    limits: RecordMergeCandidateLimits,
    cx: &mut OperationContext<'_>,
) -> Result<CommitRequest> {
    let (branch, [_, ours, _]) = model_endpoints(audit.plan, audit.inspection.step)?;
    if message.len() > store.draft_limits.max_message_bytes {
        return Err(Error::Limit("workflow model message bytes"));
    }
    let mut retained = size_of::<CommitRequest>() + branch.len() + message.len();
    if retained > limits.max_retained_bytes {
        return Err(Error::Limit("workflow retained request bytes"));
    }
    cx.charge_input(message.len())?;
    cx.charge_work(branch.len() + message.len())?;
    cx.reserve_staging(retained)?;
    let mut changes = Vec::new();
    let mut payload = 0;
    let mut conflicts = 0;
    visit_affected_records_at(store, audit, RecordMergeLimits::default(), cx, |row, cx| {
        let cap = store
            .draft_limits
            .max_value_bytes
            .min(store.draft_limits.max_commit_bytes - payload);
        let mut stage = |value: Option<&[u8]>, cx: &mut OperationContext<'_>| {
            if changes.len() >= limits.max_changes.min(store.draft_limits.max_changes) {
                return Err(Error::Limit("workflow retained request changes"));
            }
            let size = value.map_or(0, <[u8]>::len);
            let charge = size + 2 * size_of::<Change>();
            retained = retained
                .checked_add(charge)
                .ok_or(Error::Limit("workflow retained request bytes"))?;
            if retained > limits.max_retained_bytes {
                return Err(Error::Limit("workflow retained request bytes"));
            }
            cx.reserve_staging(charge)?;
            cx.charge_work(size)?;
            let value = value
                .map(|bytes| {
                    let mut owned = Vec::new();
                    owned
                        .try_reserve_exact(bytes.len())
                        .map_err(|_| Error::Limit("workflow retained request payload"))?;
                    owned.extend_from_slice(bytes);
                    Ok::<_, Error>(owned)
                })
                .transpose()?;
            payload += size;
            changes
                .try_reserve(1)
                .map_err(|_| Error::Limit("workflow retained request changes"))?;
            changes.push(Change {
                element: codec::record_id(row.address, cx)?,
                expected: row.ours,
                value,
            });
            Ok(())
        };
        let mut select =
            |selection: SelectedRecord<'_>, cx: &mut OperationContext<'_>| match selection {
                SelectedRecord::Existing(after) => {
                    if after == row.ours {
                        return Ok(());
                    }
                    let cap = cap.min(cx.remaining_input_bytes());
                    let blob = after.map(|id| store.blob(id, cap)).transpose()?;
                    let bytes = blob.as_ref().map(|blob| &blob.value()[4..]);
                    cx.charge_input(bytes.map_or(0, <[u8]>::len))?;
                    stage(bytes, cx)
                }
                SelectedRecord::Edited(value) => {
                    let length = envelope_len(
                        row.address.namespace.len(),
                        row.address.key.len(),
                        value.len(),
                    )?;
                    if length > store.draft_limits.max_value_bytes
                        || length > store.draft_limits.max_commit_bytes
                        || length > limits.max_retained_bytes
                    {
                        return Err(Error::Limit("workflow edited record bytes"));
                    }
                    let encoded = codec::encode_record(
                        RecordRef {
                            address: row.address,
                            value,
                        },
                        cx,
                    )?;
                    cx.charge_work(encoded.len() + 4)?;
                    if Some(crate::draft::blob_id(&encoded)) == row.ours {
                        return Ok(());
                    }
                    if encoded.len() > cap {
                        return Err(Error::Limit("workflow retained request payload"));
                    }
                    cx.reserve_staging(encoded.len())?;
                    let result = stage(Some(&encoded), cx);
                    cx.release_staging(encoded.len())?;
                    result
                }
            };
        match row.decision {
            merge::Decision::Selected(value) => select(SelectedRecord::Existing(value), cx),
            merge::Decision::Conflict(_) => {
                conflicts += 1;
                with_retained_choice(store, audit, row.address, cx, |choice, cx| {
                    let choice = choice
                        .ok_or_else(|| invalid("workflow checkpoint has an unresolved conflict"))?;
                    let selected = match choice.selection {
                        Selection::Choose(choice) => SelectedRecord::Existing(merge::choose(
                            row.base, row.ours, row.theirs, choice,
                        )),
                        Selection::Edited(value) => SelectedRecord::Edited(value),
                    };
                    select(selected, cx)
                })
            }
        }
    })?;
    if conflicts != audit.inspection.choices {
        return Err(invalid(
            "workflow checkpoint does not contain one choice for every conflict",
        ));
    }
    cx.charge_output(branch.len() + message.len())?;
    Ok(CommitRequest {
        branch: branch.into(),
        transaction,
        expected_head: Some(ours),
        changes,
        message: message.into(),
    })
}
