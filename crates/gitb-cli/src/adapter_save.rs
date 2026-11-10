// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Bounded staging for a full file replacement over the generic adapter writer.

use gitb_core::{
    Error, Receipt, Repository, Result as CoreResult, TransactionId,
    adapter::{
        OperationContext, RecordAddress, RecordAddressRef, RecordBatch, RecordChange, RecordRef,
        RecordSink, RecordSource, codec,
        native::{NativeRecordSnapshot, commit_record_batch},
    },
};
use std::{collections::BTreeMap, mem::size_of};

fn own(address: RecordAddressRef<'_>, cx: &mut OperationContext<'_>) -> CoreResult<RecordAddress> {
    cx.reserve_staging(address.namespace.len() + address.key.len() + size_of::<RecordAddress>())?;
    Ok(RecordAddress {
        namespace: address.namespace.into(),
        key: address.key.into(),
    })
}

#[derive(Default)]
pub(crate) struct Records(BTreeMap<RecordAddress, Vec<u8>>);
impl RecordSink for Records {
    fn record(&mut self, record: RecordRef<'_>, cx: &mut OperationContext<'_>) -> CoreResult<()> {
        cx.reserve_staging(record.value.len() + size_of::<Vec<u8>>() + 64)?;
        let address = own(record.address, cx)?;
        if self.0.insert(address, record.value.to_vec()).is_some() {
            return Err(Error::Integrity("duplicate staged record address".into()));
        }
        Ok(())
    }
}
impl RecordSource for Records {
    fn visit(&self, out: &mut dyn RecordSink, cx: &mut OperationContext<'_>) -> CoreResult<()> {
        for (address, value) in &self.0 {
            cx.charge_work(1)?;
            cx.charge_input(value.len())?;
            out.record(
                RecordRef {
                    address: address.as_ref(),
                    value,
                },
                cx,
            )?;
        }
        Ok(())
    }

    fn read(
        &self,
        address: RecordAddressRef<'_>,
        out: &mut dyn RecordSink,
        cx: &mut OperationContext<'_>,
    ) -> CoreResult<bool> {
        for (stored, value) in &self.0 {
            cx.charge_work(1)?;
            if stored.as_ref() == address {
                cx.charge_input(value.len())?;
                out.record(RecordRef { address, value }, cx)?;
                return Ok(true);
            }
        }
        Ok(false)
    }
}

struct Changes<'a> {
    incoming: &'a mut Records,
    changes: Vec<RecordChange>,
}
impl RecordSink for Changes<'_> {
    fn record(&mut self, old: RecordRef<'_>, cx: &mut OperationContext<'_>) -> CoreResult<()> {
        let address = own(old.address, cx)?;
        let value = self.incoming.0.remove(&address);
        cx.charge_work(old.value.len())?;
        if value.as_deref() == Some(old.value) {
            return Ok(());
        }
        let envelope = codec::encode_record(old, cx)?;
        cx.charge_work(envelope.len())?;
        self.changes.push(RecordChange {
            address,
            expected_blob: Some(Repository::blob_id(&envelope)),
            value,
        });
        Ok(())
    }
}

pub(crate) fn replace(
    snapshot: &NativeRecordSnapshot<'_>,
    branch: String,
    transaction: TransactionId,
    message: String,
    mut incoming: Records,
    cx: &mut OperationContext<'_>,
) -> CoreResult<Option<Receipt>> {
    let mut changes = Changes {
        incoming: &mut incoming,
        changes: Vec::new(),
    };
    snapshot.visit(&mut changes, cx)?;
    let mut changes = changes.changes;
    changes.extend(incoming.0.into_iter().map(|(address, value)| RecordChange {
        address,
        expected_blob: None,
        value: Some(value),
    }));
    if changes.is_empty() {
        return Ok(None);
    }
    commit_record_batch(
        snapshot,
        &RecordBatch {
            project: snapshot.declaration().project,
            branch,
            base: snapshot.revision(),
            declaration: snapshot.declaration_id(),
            transaction,
            changes,
            message,
        },
        cx,
    )
    .map(Some)
}
