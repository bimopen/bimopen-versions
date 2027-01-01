// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Exact retained reference-event protocol correspondence in one pinned read.
//! No event is executed, no current reference is consulted, and a successful
//! diagnostic result is not native validity, ownership, freshness or authority.
use crate::{
    ContentId, Error, MaintenanceLimits, ProjectId, RebaseAuditReport, Repository, Result,
    TransactionId,
    adapter::{Clock, NeverCancelled, OperationContext, OperationLimits},
    rebase_verification::{RebaseAudit, WorkspaceRequestMode},
    rebase_writer_limits::WriterBudget,
    ref_event::{
        MAX_REF_UPDATE_EVENT_BYTES, MAX_RETAINED_REF_EVENT_ROWS, RefGuard, RefState,
        RefUpdateEvent, RetainedRefEvent,
    },
    ref_namespace,
    repository::{META, TRANSACTIONS},
    schema::{self, Profile, REF_EVENTS},
    verification::VerifiedGenericSnapshot,
};
use redb::{ReadTransaction, ReadableTable, ReadableTableMetadata};
use serde::Serialize;
use std::{
    mem::size_of,
    time::{Duration, Instant},
};

#[derive(Clone, Debug, Default, Serialize)]
pub(crate) struct RefVerificationReport {
    pub(crate) events: u64,
    /// Exact native key16 plus canonical GBRE value bytes.
    pub(crate) bytes: u64,
    pub(crate) work: RebaseAuditReport,
}
fn invalid(message: &'static str) -> Error {
    Error::Integrity(message.into())
}
fn checked_add(a: u64, b: u64) -> Result<u64> {
    a.checked_add(b)
        .ok_or(Error::Limit("reference event bytes"))
}

impl Repository {
    /// Observe compact event metadata in transaction-ID order from a single
    /// read. This checks stored framing and namespacing. Complete closure
    /// verification is a separate repository check.
    pub fn retained_ref_events(
        &self,
        after: Option<TransactionId>,
        limit: u16,
    ) -> Result<(Vec<RetainedRefEvent>, Option<TransactionId>)> {
        use std::ops::Bound::{Excluded, Unbounded};

        if !(1..=MAX_RETAINED_REF_EVENT_ROWS).contains(&limit) {
            return Err(Error::Limit("retained reference-event page size"));
        }
        let tx = self.db.begin_read()?;
        crate::merge_store::project(&tx.open_table(META)?, self)?;
        let profile = schema::read_profile(&tx)?;
        if !profile.has_ref_events() {
            return Err(Error::Invalid(
                "repository does not retain reference events".into(),
            ));
        }
        let table = tx.open_table(REF_EVENTS)?;
        let mut rows = match &after {
            Some(after) => {
                table.range::<&[u8]>((Excluded(after.as_bytes().as_slice()), Unbounded))?
            }
            None => table.iter()?,
        };
        let mut events = Vec::with_capacity(usize::from(limit));
        for row in rows.by_ref().take(usize::from(limit)) {
            let (key, value) = row?;
            let transaction = TransactionId::from_bytes(
                key.value()
                    .try_into()
                    .map_err(|_| invalid("invalid reference-event key"))?,
            );
            let bytes = value.value();
            let event = RefUpdateEvent::decode(bytes)?;
            if event.canonical_bytes()?.as_slice() != bytes {
                return Err(invalid("noncanonical retained reference event"));
            }
            check_event_namespace(&tx, self.project(), profile, transaction, &event)?;
            let id = event.id()?;
            events.push(RetainedRefEvent {
                transaction,
                event: id,
                source: event.request.source,
                expected_source: event.request.expected_source,
                replacement_source: event.request.replacement_source,
            });
        }
        let next = if rows.next().transpose()?.is_some() {
            events.last().map(|event| event.transaction)
        } else {
            None
        };
        Ok((events, next))
    }
}

/// The private generic proof must belong to this exact ReadTransaction and
/// project. All retained base roles are supported; this grants no fresh write.
/// Operational availability is checked by the exact schema and native inventory.
pub(crate) fn verify_ref_events(
    tx: &ReadTransaction,
    project: ProjectId,
    limits: MaintenanceLimits,
    start: Instant,
    generic: &VerifiedGenericSnapshot<'_>,
) -> Result<RefVerificationReport> {
    generic.matches(tx, project)?;
    limits.deadline(start)?;
    let profile = schema::read_verification_profile(tx)?;
    if !profile.has_ref_events() || !profile.has_dag() {
        return Err(invalid(
            "reference-event verification requires its exact native family",
        ));
    }
    let table = tx.open_table(REF_EVENTS)?;
    let count = table.len()?;
    limits.counts(0, 0, count)?;
    let budget = WriterBudget::new(limits, start)?;
    if count == 0 {
        return Ok(RefVerificationReport {
            events: 0,
            bytes: 0,
            work: budget.finish()?,
        });
    }
    let mut audit = RebaseAudit::with_writer_budget(tx, project, limits.max_object_bytes, &budget)?;
    generic.matches(audit.transaction(), project)?;
    let clock = AuditClock(start);
    let typed = budget.typed_limits();
    let as_usize = |n| usize::try_from(n).unwrap_or(usize::MAX);
    let bytes = as_usize(typed.max_immutable_bytes);
    let field_bytes = bytes.min(as_usize(limits.max_object_bytes));
    let mut workflow = OperationContext::new(
        OperationLimits {
            max_name_bytes: field_bytes,
            max_lineage_bytes: field_bytes,
            max_metadata_bytes: bytes,
            max_namespace_bytes: bytes,
            max_key_bytes: bytes,
            max_value_bytes: bytes,
            max_records: as_usize(typed.max_row_work),
            max_record_bytes: bytes,
            max_input_bytes: bytes,
            max_output_bytes: bytes,
            max_edges: as_usize(typed.max_model_edges),
            max_work: bytes.saturating_mul(8),
            max_staging_bytes: as_usize(typed.max_scratch_bytes),
            max_duration: typed.max_duration.saturating_sub(start.elapsed()),
        },
        &clock,
        &NeverCancelled,
    )?;
    let mut report = RefVerificationReport::default();
    for row in table.iter()? {
        limits.deadline(start)?;
        let (key, value) = row?;
        let key = key.value();
        let bytes = value.value();
        if key.len() != 16 {
            return Err(invalid("invalid reference-event transaction key"));
        }
        if bytes.len() > MAX_REF_UPDATE_EVENT_BYTES || bytes.len() as u64 > limits.max_object_bytes
        {
            return Err(Error::Limit("reference event encoded bytes"));
        }
        report.bytes = checked_add(report.bytes, checked_add(16, bytes.len() as u64)?)?;
        if report.bytes > limits.max_bytes {
            return Err(Error::Limit("maintenance reference-event bytes"));
        }
        let transaction = TransactionId::from_bytes(key.try_into().expect("fixed key length"));
        let (event, reservation) = decode_retained_event(
            &mut audit,
            project,
            profile,
            transaction,
            bytes,
            limits.max_object_bytes,
        )?;
        if !crate::workflow::verify_workflow_reference_event(
            tx,
            project,
            limits,
            &budget,
            &event,
            &mut workflow,
        )? {
            verify_legacy_event_at(tx, &mut audit, &event)?;
        }
        drop(event);
        audit.release_scratch(reservation)?;
        report.events = report
            .events
            .checked_add(1)
            .ok_or(Error::Limit("reference event count"))?;
    }
    audit.finish_shared()?;
    report.work = budget.finish()?;
    Ok(report)
}

/// Read and charge one canonical event and its namespace in the caller's pin.
/// The caller retains the scratch reservation for as long as it owns the event.
pub(crate) fn decode_retained_event(
    audit: &mut RebaseAudit<'_>,
    project: ProjectId,
    profile: Profile,
    transaction: TransactionId,
    bytes: &[u8],
    max_object_bytes: u64,
) -> Result<(RefUpdateEvent, u64)> {
    if bytes.len() > MAX_REF_UPDATE_EVENT_BYTES || bytes.len() as u64 > max_object_bytes {
        return Err(Error::Limit("reference event encoded bytes"));
    }
    audit.charge_event(checked_add(16, bytes.len() as u64)?)?;
    // Retained owned names/guards and canonical request/event encoder scratch.
    let reservation = (bytes.len() as u64)
        .checked_add(size_of::<RefUpdateEvent>() as u64)
        .and_then(|n| n.checked_add((32 * size_of::<RefGuard>()) as u64))
        .and_then(|n| n.checked_add((2 * MAX_REF_UPDATE_EVENT_BYTES) as u64))
        .ok_or(Error::Limit("reference event scratch"))?;
    audit.reserve_scratch(reservation)?;
    let event = RefUpdateEvent::decode(bytes)?;
    if event.canonical_bytes()?.as_slice() != bytes {
        return Err(invalid("noncanonical retained reference event"));
    }
    check_event_namespace(audit.transaction(), project, profile, transaction, &event)?;
    Ok((event, reservation))
}

/// Lower-level correspondence uses the same pinned reader and aggregate audit.
/// The caller, not this private routine, owns the completed generic proof.
fn verify_legacy_event_at(
    tx: &ReadTransaction,
    audit: &mut RebaseAudit<'_>,
    event: &RefUpdateEvent,
) -> Result<()> {
    let checked = audit.audit_workspace_at(
        event.request.plan_checkpoint,
        event.request.mapping_checkpoint,
        WorkspaceRequestMode::GuardedPurpose,
    )?;
    let transactions = tx.open_table(TRANSACTIONS)?;
    let row = transactions
        .get(event.request.completion_transaction.as_bytes().as_slice())?
        .ok_or_else(|| invalid("reference event has no retained completion"))?;
    let row = row.value();
    if row.len() != 64 {
        return Err(invalid("invalid reference completion transaction receipt"));
    }
    let completion = ContentId::from_bytes(row[32..].try_into().expect("fixed completion receipt"));
    audit.verify_published_at(event, &checked, completion)?;
    // Required and additional Present predicates name actual immutable
    // project revisions. Complete generic proof covers their descendants;
    // absence/occupied-empty predicates contain no object identities.
    for guard in &event.request.read_guards {
        if let RefState::Present(revision) = guard.state {
            audit.require_revision(revision)?;
        }
    }
    audit.release_workspace(checked)
}

fn check_event_namespace(
    tx: &ReadTransaction,
    project: ProjectId,
    profile: Profile,
    transaction: TransactionId,
    event: &RefUpdateEvent,
) -> Result<()> {
    if event.request.project != project || event.request.transaction != transaction {
        return Err(invalid("reference-event key/project context mismatch"));
    }
    ref_namespace::ensure_event_read(tx, profile, transaction)
        .map_err(ref_namespace::retained_error)?;
    ref_namespace::ensure_model_read(tx, profile, event.request.completion_transaction)
        .map_err(ref_namespace::retained_error)?;
    if event.request.plan_checkpoint != event.request.ownership_checkpoint {
        return Err(invalid(
            "reference event must bind one exact ownership genesis",
        ));
    }
    Ok(())
}

struct AuditClock(Instant);
impl Clock for AuditClock {
    fn now(&self) -> Duration {
        self.0.elapsed()
    }
}

#[cfg(test)]
#[path = "ref_verification_fixture.rs"]
pub(crate) mod test_support;
#[cfg(test)]
#[path = "ref_verification_tests.rs"]
mod tests;
