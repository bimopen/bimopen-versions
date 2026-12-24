// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Cumulative, preflighted comparison of already checked generic snapshots.
use super::*;
use crate::{
    adapter::RecordDeltaRef, draft_replay::read_bounded_blob, record_read::RecordChangeEvent,
    repository::OBJECTS, tree,
};

impl NativeRecordSnapshot<'_> {
    /// Compare exact immutable record states without rereading equal interiors.
    /// Both snapshots must already be completely checked in this same handle
    /// with an identical declaration. Declaration/version/lineage changes need
    /// a separately designed migration; numeric or name-based mapping is never
    /// invented here. This is raw comparison, including for opaque adapters,
    /// not an identity, merge, dependency or semantic-validation certificate.
    ///
    /// The structural walk and payload reads share one pinned snapshot.
    /// One caller context charges both structural hash/task work and repeated
    /// payload reads/decoding across successive calls. The structural walk's
    /// pending tasks remain separately bounded by ChangeLimits; operation
    /// staging covers this layer's payload buffers and caller staging, not
    /// provider caches or total RSS. Earlier callbacks are provisional until Ok.
    pub fn visit_record_changes(
        &self,
        after: &NativeRecordSnapshot<'_>,
        limits: tree::ChangeLimits,
        cx: &mut OperationContext<'_>,
        mut visitor: impl FnMut(RecordDeltaRef<'_>, &mut OperationContext<'_>) -> Result<()>,
    ) -> Result<tree::ChangeReport> {
        self.ready(cx)?;
        after.ready(cx)?;
        if !std::ptr::eq(self.repository, after.repository)
            || self.declaration_id != after.declaration_id
            || self.capabilities != after.capabilities
        {
            return Err(invalid(
                "generic comparison endpoint or declaration mismatch",
            ));
        }
        let scope = cx.scope();
        let snapshot = self.repository.db.begin_read()?;
        let blobs = snapshot.open_table(OBJECTS)?;
        let read_blob = |snapshot: &NativeRecordSnapshot<'_>,
                         id: Option<ContentId>,
                         cx: &mut OperationContext<'_>| {
            let Some(id) = id else {
                return Ok(None);
            };
            cx.charge_work(1)?;
            read_value_payload(record_envelope_cap(snapshot.limits)?, cx, |cap| {
                read_bounded_blob(&blobs, id, cap).map(Some)
            })
        };
        let report = self.repository.visit_changes_preflight_at(
            &snapshot,
            self.revision,
            after.revision,
            limits,
            |event| match event {
                RecordChangeEvent::BeforeStructureHash { max_encoded_bytes } => {
                    cx.charge_work(add(max_encoded_bytes, 1)?)
                }
                RecordChangeEvent::BeforeTask => cx.charge_work(1),
                RecordChangeEvent::Changed {
                    element,
                    before,
                    after: next,
                } => {
                    if element == codec::manifest_id() {
                        return Err(invalid("generic comparison declaration changed"));
                    }
                    let mut owned = 0;
                    let result = (|| {
                        let old = read_blob(self, before, cx)?;
                        owned = old.as_ref().map_or(0, Vec::len);
                        let new = read_blob(after, next, cx)?;
                        owned = add(owned, new.as_ref().map_or(0, Vec::len))?;
                        let old = decode(self, element, old.as_deref(), cx)?;
                        let new = decode(after, element, new.as_deref(), cx)?;
                        if let (Some(old), Some(new)) = (old, new)
                            && old.address != new.address
                        {
                            return Err(invalid("generic comparison projected address collision"));
                        }
                        let address = old
                            .or(new)
                            .ok_or_else(|| invalid("empty generic change"))?
                            .address;
                        visitor(
                            RecordDeltaRef {
                                address,
                                before: old.map(|row| row.value),
                                after: new.map(|row| row.value),
                                before_blob: before,
                                after_blob: next,
                            },
                            cx,
                        )?;
                        check_scope(cx, &scope)
                    })();
                    // Release only this callback's two payload buffers. Extra
                    // caller staging survives both successful and failed visits.
                    let released = if cx.same_scope(&scope) {
                        cx.release_staging(owned)
                    } else {
                        Err(invalid("generic comparison callback replaced its context"))
                    };
                    result?;
                    released
                }
            },
        )?;
        check_scope(cx, &scope)?;
        self.ready(cx)?;
        after.ready(cx)?;
        Ok(report)
    }
}
fn decode<'a>(
    snapshot: &NativeRecordSnapshot<'_>,
    id: ElementId,
    bytes: Option<&'a [u8]>,
    cx: &mut OperationContext<'_>,
) -> Result<Option<RecordRef<'a>>> {
    if let Some(bytes) = bytes {
        let record = codec::decode_record(id, bytes, cx)?;
        check_captured_lengths(snapshot.limits, record.address, record.value.len())?;
        Ok(Some(record))
    } else {
        Ok(None)
    }
}

#[cfg(test)]
mod tests;
