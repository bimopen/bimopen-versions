// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Checked endpoint-delta ownership for the generic whole-record merge driver.
use super::super::{check_captured_lengths, invalid};
use super::*;
use crate::adapter::{
    IdentityKind, ReconstructionKind, RecordAddress, RecordAddressRef, codec, merge,
};
use crate::{ElementId, tree};
use std::collections::BTreeMap;
mod candidate;
mod finalize;
pub(crate) use candidate::RecordMergeResolutionRef;
pub use candidate::{
    PreparedRecordMergeCandidate, RecordMergeCandidateLimits, RecordMergeContext,
    RecordMergeRequest, RecordMergeResolution, RecordMergeResolutionChoice,
};
pub use finalize::{PreparedRecordMergePair, RecordMergePairReceipt};

#[derive(Clone, Copy, Debug)]
pub struct RecordMergeLimits {
    /// Per-endpoint structural ceilings. OperationContext additionally charges
    /// both passes cumulatively; live pending tasks are bounded per pass.
    pub changes: tree::ChangeLimits,
    pub max_affected_records: usize,
    /// Conservative retained metadata/address allowance, excluding endpoint
    /// ownership, provider caches and process RSS. Payloads are not retained.
    pub max_plan_bytes: usize,
}
impl Default for RecordMergeLimits {
    fn default() -> Self {
        Self {
            changes: tree::ChangeLimits::default(),
            max_affected_records: 10_000,
            max_plan_bytes: 8 << 20,
        }
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RecordMergeSummary {
    pub affected_records: usize,
    /// Selected records differing from ours; excludes unresolved conflicts.
    pub automatic_changes: usize,
    pub conflicts: usize,
    pub retained_bytes: usize,
}
/// Borrowed diagnostics in projected-ID order, not identity, ancestry, semantic
/// validation or publication evidence. Commitments name exact core envelopes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecordMergeRowRef<'a> {
    pub address: RecordAddressRef<'a>,
    pub base: Option<ContentId>,
    pub ours: Option<ContentId>,
    pub theirs: Option<ContentId>,
    pub decision: merge::Decision<ContentId>,
}
struct Row {
    address: RecordAddress,
    versions: [Option<ContentId>; 3],
    seen: u8,
}
impl Row {
    fn as_ref(&self) -> RecordMergeRowRef<'_> {
        let [base, ours, theirs] = self.versions;
        RecordMergeRowRef {
            address: self.address.as_ref(),
            base,
            ours,
            theirs,
            decision: merge::classify(base, ours, theirs),
        }
    }
}
/// Complete union of both checked endpoint deltas, privately owned and leased.
/// Exact endpoints borrow the original session/snapshots; there is no second
/// authoritative cursor. No constructor, Clone, Deserialize or public rows can
/// mint this evidence. It is not yet a candidate or a guarded workflow writer.
pub struct RecordMergePlan<'session, 'repo> {
    session: &'session RecordEditSession<'repo>,
    base: &'session NativeRecordSnapshot<'repo>,
    theirs: &'session NativeRecordSnapshot<'repo>,
    _lease: SessionLease,
    rows: BTreeMap<ElementId, Row>,
    summary: RecordMergeSummary,
    reports: [tree::ChangeReport; 2],
}
impl RecordMergePlan<'_, '_> {
    pub fn base(&self) -> ContentId {
        self.base.revision
    }
    pub fn ours(&self) -> ContentId {
        self.session.revision()
    }
    pub fn theirs(&self) -> ContentId {
        self.theirs.revision
    }
    pub fn declaration_id(&self) -> ContentId {
        self.base.declaration_id
    }
    pub fn summary(&self) -> RecordMergeSummary {
        self.summary
    }
    pub fn comparisons(&self) -> [tree::ChangeReport; 2] {
        self.reports
    }
    /// Diagnostics stay explicitly unvalidated, including reusable-ID lineage.
    pub fn semantically_validated(&self) -> bool {
        false
    }
    pub(crate) fn check_workflow_model(
        &self,
        repository: &Repository,
        branch: &str,
        context: RecordMergeContext,
        cx: &OperationContext<'_>,
    ) -> Result<()> {
        self.session
            .check_merge_endpoints(self.base, self.theirs, cx)?;
        if !std::ptr::eq(self.base.repository, repository)
            || self.session.owner.branch() != branch
            || self.context() != context
        {
            return Err(invalid(
                "workflow merge plan belongs to another branch, handle or endpoint context",
            ));
        }
        Ok(())
    }

    pub(crate) fn check_workflow_choice(
        &self,
        choice: crate::workflow::RecordChoice<'_>,
        cx: &mut OperationContext<'_>,
    ) -> Result<()> {
        let value = match choice.selection {
            crate::workflow::Selection::Choose(_) => 0,
            crate::workflow::Selection::Edited(value) => value.len(),
        };
        check_captured_lengths(self.session.current.limits, choice.address, value)?;
        let id = codec::record_id(choice.address, cx)?;
        cx.charge_work(64 * (usize::BITS - self.rows.len().leading_zeros() + 1) as usize)?;
        let row = self
            .rows
            .get(&id)
            .ok_or_else(|| invalid("workflow choice is outside the merge plan"))?;
        cx.charge_work(add(row.address.namespace.len(), row.address.key.len())?)?;
        if row.address.as_ref() != choice.address
            || !matches!(row.as_ref().decision, merge::Decision::Conflict(_))
        {
            return Err(invalid(
                "workflow choice requires an exact conflict address",
            ));
        }
        if let crate::workflow::Selection::Edited(_) = choice.selection {
            let length = envelope_len(
                choice.address.namespace.len(),
                choice.address.key.len(),
                value,
            )?;
            let limits = self.session.current.core_limits;
            if length > limits.max_value_bytes || length > limits.max_commit_bytes {
                return Err(Error::Limit("workflow edited record bytes"));
            }
        }
        cx.check()
    }

    /// No retained payload copies or model writes occur. Earlier observations
    /// are provisional until success; fresh contexts do not reset the lease.
    pub fn visit<'a>(
        &'a self,
        cx: &mut OperationContext<'_>,
        mut visitor: impl FnMut(RecordMergeRowRef<'a>, &mut OperationContext<'_>) -> Result<()>,
    ) -> Result<()> {
        self.session
            .check_merge_endpoints(self.base, self.theirs, cx)?;
        let scope = cx.scope();
        for row in self.rows.values() {
            cx.charge_work(add(
                1,
                add(row.address.namespace.len(), row.address.key.len())?,
            )?)?;
            visitor(row.as_ref(), cx)?;
            super::super::check_scope(cx, &scope)?;
        }
        super::super::check_scope(cx, &scope)?;
        self.session
            .check_merge_endpoints(self.base, self.theirs, cx)
    }
}
fn copy(bytes: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    out.try_reserve_exact(bytes.len())
        .map_err(|_| Error::Limit("record merge address allocation"))?;
    out.extend_from_slice(bytes);
    Ok(out)
}
impl<'repo> RecordEditSession<'repo> {
    fn check_merge_endpoints(
        &self,
        base: &NativeRecordSnapshot<'_>,
        theirs: &NativeRecordSnapshot<'_>,
        cx: &OperationContext<'_>,
    ) -> Result<()> {
        cx.check()?;
        self.owner.ready()?;
        for endpoint in [&self.current, base, theirs] {
            endpoint.ready(cx)?;
            if !std::ptr::eq(endpoint.repository, self.current.repository)
                || endpoint.declaration_id != self.current.declaration_id
                || endpoint.capabilities != self.owner.capabilities()
            {
                return Err(Error::Invalid(
                    "record merge endpoint or declaration mismatch".into(),
                ));
            }
        }
        let descriptor = &self.current.declaration.descriptor;
        if descriptor.reconstruction != ReconstructionKind::ExactRecords
            || descriptor.identity == IdentityKind::RepresentationOnly
        {
            return Err(Error::Invalid(
                "record merge requires identity-bearing structured records".into(),
            ));
        }
        cx.check()
    }
    /// Bind an explicit base and two exact endpoints; no common-ancestor or
    /// permanent identity proof is inferred. Same-declaration record addresses
    /// are host claims; reusable IDs retain their declared ambiguity. Opaque
    /// and representation-only inputs require a separate whole-artifact path.
    pub fn plan_merge<'session>(
        &'session self,
        base: &'session NativeRecordSnapshot<'repo>,
        theirs: &'session NativeRecordSnapshot<'repo>,
        limits: RecordMergeLimits,
        cx: &mut OperationContext<'_>,
    ) -> Result<RecordMergePlan<'session, 'repo>> {
        self.check_merge_endpoints(base, theirs, cx)?;
        let initial = size_of::<RecordMergePlan<'_, '_>>();
        if initial > limits.max_plan_bytes {
            return Err(Error::Limit("record merge plan bytes"));
        }
        let mut lease = self.owner.reserve(initial)?;
        let mut staged = 0;
        let mut retained = initial;
        let mut rows = BTreeMap::<ElementId, Row>::new();
        let mut summary = RecordMergeSummary::default();
        let result = (|| {
            cx.reserve_staging(initial)?;
            staged = initial;
            let mut reports = [tree::ChangeReport::default(); 2];
            for (pass, endpoint) in [&self.current, theirs].into_iter().enumerate() {
                let side = pass + 1;
                reports[pass] =
                    base.visit_record_changes(endpoint, limits.changes, cx, |delta, cx| {
                        let id = codec::record_id(delta.address, cx)?;
                        // Bound tree lookup/comparison and full address equality
                        // before touching retained keys. This is logical work.
                        let levels = (usize::BITS - rows.len().leading_zeros()) as usize + 1;
                        cx.charge_work(add(
                            64 * levels,
                            add(delta.address.namespace.len(), delta.address.key.len())?,
                        )?)?;
                        if let Some(row) = rows.get_mut(&id) {
                            if row.seen & (1 << side) != 0
                                || row.address.as_ref() != delta.address
                                || row.versions[0] != delta.before_blob
                            {
                                return Err(Error::Invalid(
                                    "record merge duplicate or inconsistent address".into(),
                                ));
                            }
                            row.versions[side] = delta.after_blob;
                            row.seen |= 1 << side;
                        } else {
                            if rows.len() >= limits.max_affected_records {
                                return Err(Error::Limit("record merge affected records"));
                            }
                            let bytes = add(
                                size_of::<(ElementId, Row)>() + 128,
                                add(delta.address.namespace.len(), delta.address.key.len())?,
                            )?;
                            let next = add(retained, bytes)?;
                            if next > limits.max_plan_bytes {
                                return Err(Error::Limit("record merge plan bytes"));
                            }
                            cx.reserve_staging(bytes)?;
                            staged = add(staged, bytes)?;
                            lease.grow(bytes)?;
                            retained = next;
                            let mut row = Row {
                                address: RecordAddress {
                                    namespace: copy(delta.address.namespace)?,
                                    key: copy(delta.address.key)?,
                                },
                                versions: [delta.before_blob; 3],
                                seen: 1 << side,
                            };
                            row.versions[side] = delta.after_blob;
                            rows.insert(id, row);
                        }
                        Ok(())
                    })?;
            }
            for row in rows.values() {
                cx.charge_work(1)?;
                match row.as_ref().decision {
                    merge::Decision::Selected(value) if value != row.versions[1] => {
                        summary.automatic_changes += 1
                    }
                    merge::Decision::Conflict(_) => summary.conflicts += 1,
                    _ => {}
                }
            }
            self.check_merge_endpoints(base, theirs, cx)?;
            summary.affected_records = rows.len();
            summary.retained_bytes = retained;
            Ok(reports)
        })();
        // Internal comparison callbacks cannot replace this context. Release
        // only this inventory's accounting, retaining cumulative work/input.
        let released = cx.release_staging(staged);
        if matches!(
            &result,
            Err(Error::Io(_)
                | Error::Storage(_)
                | Error::StorageQuarantined(_)
                | Error::StorageUncertain(_)
                | Error::Integrity(_)
                | Error::Missing(_))
        ) {
            self.owner.retire();
        }
        let reports = result?;
        released?;
        Ok(RecordMergePlan {
            session: self,
            base,
            theirs,
            _lease: lease,
            rows,
            summary,
            reports,
        })
    }
}

#[cfg(test)]
mod tests;
