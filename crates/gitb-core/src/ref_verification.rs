// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Exact retained reference-event protocol correspondence in one pinned read.
//! No event is executed, no current reference is consulted, and a successful
//! diagnostic result is not native validity, ownership, freshness or authority.
use crate::{
    ContentId, Error, MaintenanceLimits, ProjectId, RebaseAuditReport, Result, TransactionId,
    rebase_audit_limits::Budget,
    rebase_verification::{RebaseAudit, WorkspaceRequestMode},
    ref_event::{MAX_REF_UPDATE_EVENT_BYTES, RefGuard, RefState, RefUpdateEvent},
    ref_namespace,
    repository::TRANSACTIONS,
    schema::{self, Profile, REF_EVENTS},
    verification::VerifiedGenericSnapshot,
};
use redb::{ReadTransaction, ReadableTable, ReadableTableMetadata};
use serde::Serialize;
use std::{mem::size_of, time::Instant};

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
    let profile = schema::read_profile(tx)?;
    if !profile.has_ref_events() || !profile.has_dag() {
        return Err(invalid(
            "reference-event verification requires its exact native family",
        ));
    }
    let table = tx.open_table(REF_EVENTS)?;
    let count = table.len()?;
    limits.counts(0, 0, count)?;
    let mut typed = limits.rebase_audit;
    // Both allowances are absolute from the same original operation start.
    // Do not subtract elapsed time here and charge it again in new_at().
    typed.max_duration = typed.max_duration.min(limits.max_duration);
    if count == 0 {
        return Ok(RefVerificationReport {
            events: 0,
            bytes: 0,
            work: Budget::new_at(typed, start).finish()?,
        });
    }
    let mut audit = RebaseAudit::new(tx, project, typed, limits.max_object_bytes, start)?;
    generic.matches(audit.transaction(), project)?;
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
        audit.charge_event(checked_add(16, bytes.len() as u64)?)?;
        // Retained owned names/guards plus canonical request/event encoder
        // scratch. This reservation is conservative logical retention; native
        // access guards and allocator/cache overhead are separate.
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
        let transaction = TransactionId::from_bytes(key.try_into().expect("fixed key length"));
        verify_event_at(tx, project, profile, &mut audit, transaction, &event)?;
        drop(event);
        audit.release_scratch(reservation)?;
        report.events = report
            .events
            .checked_add(1)
            .ok_or(Error::Limit("reference event count"))?;
    }
    report.work = audit.finish()?;
    Ok(report)
}

/// Lower-level correspondence uses the same pinned reader and aggregate audit.
/// The caller, not this private routine, owns the completed generic proof.
fn verify_event_at(
    tx: &ReadTransaction,
    project: ProjectId,
    profile: Profile,
    audit: &mut RebaseAudit<'_>,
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

#[cfg(test)]
#[path = "ref_verification_fixture.rs"]
pub(crate) mod test_support;
#[cfg(test)]
#[path = "ref_verification_tests.rs"]
mod tests;
