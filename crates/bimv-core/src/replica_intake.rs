// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Atomic, unattributed union of verified local-draft replicas.
use crate::{
    CommitRequest, ContentId, Error, MaintenanceLimits, Receipt, Repository, Result,
    VerificationReport, draft,
    repository::{META, OBJECTS, REFS, TRANSACTIONS, branch_name, read_head},
    schema::{self, Profile, REF_EVENTS},
    verification::verify_snapshot,
};
use redb::{Durability, ReadableTable};
use serde::Serialize;
use std::{collections::BTreeSet, time::Instant};

/// An explicitly selected incoming reference. The caller validates its logical
/// advertisement and catalog mapping; this type alone authenticates neither.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct IncomingRef {
    pub alias: String,
    pub head: Option<ContentId>,
}

/// Counts from one atomic union, not a persistent receipt for a physical transfer.
#[derive(Clone, Debug, Serialize)]
pub struct IntakeReport {
    pub source: VerificationReport,
    pub target_before: VerificationReport,
    pub objects_inserted: u64,
    pub objects_deduplicated: u64,
    pub object_bytes_inserted: u64,
    pub transactions_inserted: u64,
    pub transactions_deduplicated: u64,
    pub ref_events_inserted: u64,
    pub ref_events_deduplicated: u64,
    /// Inserted event keys and canonical values, excluding transfer framing.
    pub ref_event_bytes_inserted: u64,
    pub refs_inserted: u64,
    pub refs_deduplicated: u64,
    pub catalog: Option<Receipt>,
}

#[derive(Clone, Copy)]
struct Counts {
    objects: u64,
    transactions: u64,
    branches: u64,
    bytes: u64,
}
impl Counts {
    fn add(self, other: Self) -> Result<Self> {
        Ok(Self {
            objects: checked_add(self.objects, other.objects)?,
            transactions: checked_add(self.transactions, other.transactions)?,
            branches: checked_add(self.branches, other.branches)?,
            bytes: checked_add(self.bytes, other.bytes)?,
        })
    }
    fn check(self, limits: MaintenanceLimits) -> Result<()> {
        limits.counts(self.objects, self.branches, self.transactions)?;
        if self.bytes > limits.max_bytes {
            return Err(Error::Limit("intake combined bytes"));
        }
        Ok(())
    }
}
fn checked_add(a: u64, b: u64) -> Result<u64> {
    a.checked_add(b).ok_or(Error::Limit("intake combined work"))
}
fn add_bytes(total: &mut u64, key: usize, value: usize, limits: MaintenanceLimits) -> Result<()> {
    *total = checked_add(*total, checked_add(key as u64, value as u64)?)?;
    if *total > limits.max_bytes {
        return Err(Error::Limit("intake combined bytes"));
    }
    Ok(())
}
fn measure(
    objects: &impl ReadableTable<&'static [u8], &'static [u8]>,
    transactions: &impl ReadableTable<&'static [u8], &'static [u8]>,
    refs: &impl ReadableTable<&'static str, &'static [u8]>,
    limits: MaintenanceLimits,
    start: Instant,
) -> Result<Counts> {
    let mut counts = Counts {
        objects: objects.len()?,
        transactions: transactions.len()?,
        branches: refs.len()?,
        bytes: 0,
    };
    counts.check(limits)?;
    measure_binary(objects, &mut counts.bytes, limits, start)?;
    measure_binary(transactions, &mut counts.bytes, limits, start)?;
    for row in refs.iter()? {
        limits.deadline(start)?;
        let (key, value) = row?;
        add_bytes(
            &mut counts.bytes,
            key.value().len(),
            value.value().len(),
            limits,
        )?;
    }
    Ok(counts)
}

// Event rows are operation records, charged once alongside model transactions.
fn measure_events(
    mut counts: Counts,
    events: &impl ReadableTable<&'static [u8], &'static [u8]>,
    limits: MaintenanceLimits,
    start: Instant,
) -> Result<Counts> {
    counts.transactions = checked_add(counts.transactions, events.len()?)?;
    counts.check(limits)?;
    measure_binary(events, &mut counts.bytes, limits, start)?;
    Ok(counts)
}
fn check_event_model_collisions(
    events: &impl ReadableTable<&'static [u8], &'static [u8]>,
    models: &impl ReadableTable<&'static [u8], &'static [u8]>,
    limits: MaintenanceLimits,
    start: Instant,
) -> Result<()> {
    for row in events.iter()? {
        limits.deadline(start)?;
        let (key, _) = row?;
        if models.get(key.value())?.is_some() {
            return Err(Error::TransactionReused);
        }
    }
    Ok(())
}
fn check_catalog_event_collision(
    events: &impl ReadableTable<&'static [u8], &'static [u8]>,
    transaction: crate::TransactionId,
) -> Result<()> {
    if events.get(transaction.as_bytes().as_slice())?.is_some() {
        return Err(Error::TransactionReused);
    }
    Ok(())
}
fn remaining_audit(
    limits: crate::RebaseAuditLimits,
    used: crate::RebaseAuditReport,
) -> Result<crate::RebaseAuditLimits> {
    let subtract = |maximum: u64, work: u64| {
        maximum
            .checked_sub(work)
            .ok_or(Error::Limit("intake reference event audit work"))
    };
    Ok(crate::RebaseAuditLimits {
        max_immutable_fetches: subtract(limits.max_immutable_fetches, used.immutable_fetches)?,
        max_immutable_bytes: subtract(limits.max_immutable_bytes, used.immutable_bytes)?,
        max_workspace_revisions: subtract(
            limits.max_workspace_revisions,
            used.workspace_revisions,
        )?,
        max_row_work: subtract(limits.max_row_work, used.row_work)?,
        max_delta_work: subtract(limits.max_delta_work, used.delta_work)?,
        max_model_edges: subtract(limits.max_model_edges, used.model_edges)?,
        // The two audits are serial: concurrent-retention limits are reused,
        // while all cumulative work is deducted and the original clock remains.
        ..limits
    })
}

fn measure_binary(
    table: &impl ReadableTable<&'static [u8], &'static [u8]>,
    total: &mut u64,
    limits: MaintenanceLimits,
    start: Instant,
) -> Result<()> {
    for row in table.iter()? {
        limits.deadline(start)?;
        let (key, value) = row?;
        add_bytes(total, key.value().len(), value.value().len(), limits)?;
    }
    Ok(())
}

impl Repository {
    /// Union complete immutable local-draft history and selected incoming refs.
    ///
    /// The source must be an independently staged repository. One pinned source
    /// snapshot is verified and copied. The target is verified after acquiring
    /// its writer, so no target writer can race verification and publication.
    /// Objects and transaction rows with matching IDs must have identical bytes.
    /// Incoming refs never move an existing head; an exact head is a no-op.
    ///
    /// Optional catalog changes use an already existing target branch and are
    /// committed with the union. They must not target an incoming alias or gain
    /// a replay receipt solely from a transaction copied in this intake. The
    /// caller owns catalog semantics, publication identity and typed closure.
    /// No transport receipt, author, trust, or incoming-ref protection is added.
    ///
    /// Budgets cover both verified input inventories, including duplicate work,
    /// raw object/transaction/reference keys and values, added aliases, and any
    /// positive catalog delta. The union is checked again before its one commit.
    /// Temporary verification uses the configured temporary-file environment;
    /// these cooperative budgets are not a total RSS or disk-reservation bound.
    pub fn intake_local_draft(
        &mut self,
        source: &Repository,
        incoming: &[IncomingRef],
        catalog: Option<&CommitRequest>,
        limits: MaintenanceLimits,
    ) -> Result<IntakeReport> {
        self.intake_local_draft_checked(source, incoming, catalog, limits, None)
    }

    /// Retain the same verified union only if the target has not changed
    /// since the caller checked its application-level reference mappings.
    /// The epoch is process-local and guarded before any union mutation.
    pub fn intake_local_draft_at_epoch(
        &mut self,
        source: &Repository,
        incoming: &[IncomingRef],
        catalog: Option<&CommitRequest>,
        limits: MaintenanceLimits,
        expected_epoch: &crate::RepositoryCacheEpoch,
    ) -> Result<IntakeReport> {
        self.intake_local_draft_checked(source, incoming, catalog, limits, Some(expected_epoch))
    }

    fn intake_local_draft_checked(
        &mut self,
        source: &Repository,
        incoming: &[IncomingRef],
        catalog: Option<&CommitRequest>,
        limits: MaintenanceLimits,
        expected_epoch: Option<&crate::RepositoryCacheEpoch>,
    ) -> Result<IntakeReport> {
        let start = Instant::now();
        limits.deadline(start)?;
        if self.project != source.project {
            return Err(Error::Invalid("intake requires the same project".into()));
        }
        if incoming.len() as u64 > limits.max_branches || incoming.len() > limits.max_pending_work {
            return Err(Error::Limit("intake incoming references"));
        }
        let mut names = BTreeSet::new();
        for item in incoming {
            limits.deadline(start)?;
            branch_name(&item.alias)?;
            if !names.insert(item.alias.as_str()) {
                return Err(Error::Invalid("duplicate incoming alias".into()));
            }
        }
        let catalog_fingerprint = catalog
            .map(|request| {
                if names.contains(request.branch.as_str()) {
                    return Err(Error::Invalid("catalog branch is an incoming alias".into()));
                }
                if request.changes.len() > limits.max_pending_work {
                    return Err(Error::Limit("intake catalog changes"));
                }
                let mut encoded_bound = checked_add(256, request.branch.len() as u64)?;
                encoded_bound = checked_add(encoded_bound, request.message.len() as u64)?;
                for change in &request.changes {
                    limits.deadline(start)?;
                    encoded_bound = checked_add(encoded_bound, 64)?;
                    if let Some(value) = &change.value {
                        if checked_add(value.len() as u64, 4)? > limits.max_object_bytes {
                            return Err(Error::Limit("intake catalog object bytes"));
                        }
                        encoded_bound = checked_add(encoded_bound, value.len() as u64)?;
                    }
                    if encoded_bound > limits.max_bytes {
                        return Err(Error::Limit("intake catalog request bytes"));
                    }
                }
                Ok(ContentId::hash(&draft::request_bytes(
                    self.project,
                    request,
                    self.limits,
                )?))
            })
            .transpose()?;
        let mut tx = self.db.begin_write()?;
        if expected_epoch.is_some_and(|epoch| self.cache_epoch().as_ref() != Some(epoch)) {
            return Err(Error::HeadChanged);
        }
        tx.set_durability(Durability::Immediate)?;
        tx.set_two_phase_commit(true);
        if schema::write_profile(&tx)?.base() != Profile::Draft {
            return Err(Error::Invalid(
                "intake requires local draft profiles".into(),
            ));
        }
        // Acquired after the writer lock, before any mutation. This snapshot
        // remains the exact target preimage throughout verification and copying.
        let target_read = self.db.begin_read()?;
        let source_read = source.db.begin_read()?;
        let target_profile = schema::read_profile(&target_read)?;
        let source_profile = schema::read_profile(&source_read)?;
        if target_profile.base() != Profile::Draft || source_profile.base() != Profile::Draft {
            return Err(Error::Invalid(
                "intake requires local draft profiles".into(),
            ));
        }
        if source_profile.has_ref_events() && !target_profile.has_ref_events() {
            return Err(Error::Invalid(
                "reference event intake requires explicit target capability upgrade".into(),
            ));
        }
        if source_profile.has_dag() && !target_profile.has_dag() {
            return Err(Error::Invalid(
                "DAG intake requires explicit target capability upgrade".into(),
            ));
        }
        for read in [&target_read, &source_read] {
            if read
                .open_table(META)?
                .get("project")?
                .is_none_or(|v| v.value() != self.project.as_bytes())
            {
                return Err(Error::Integrity("intake project identity changed".into()));
            }
        }
        let mut target_counts = measure(
            &target_read.open_table(OBJECTS)?,
            &target_read.open_table(TRANSACTIONS)?,
            &target_read.open_table(REFS)?,
            limits,
            start,
        )?;
        if target_profile.has_ref_events() {
            target_counts = measure_events(
                target_counts,
                &target_read.open_table(REF_EVENTS)?,
                limits,
                start,
            )?;
        }
        let mut source_counts = measure(
            &source_read.open_table(OBJECTS)?,
            &source_read.open_table(TRANSACTIONS)?,
            &source_read.open_table(REFS)?,
            limits,
            start,
        )?;
        if source_profile.has_ref_events() {
            source_counts = measure_events(
                source_counts,
                &source_read.open_table(REF_EVENTS)?,
                limits,
                start,
            )?;
        }
        let input_counts = target_counts.add(source_counts)?;
        input_counts.check(limits)?;
        let target_before = verify_snapshot(&target_read, self.project, limits, start)?;
        let remaining = MaintenanceLimits {
            max_objects: limits.max_objects - target_counts.objects,
            max_transactions: limits.max_transactions - target_counts.transactions,
            max_branches: limits.max_branches - target_counts.branches,
            max_bytes: limits.max_bytes - target_counts.bytes,
            rebase_audit: remaining_audit(limits.rebase_audit, target_before.ref_event_audit)?,
            max_revision_edges: limits
                .max_revision_edges
                .checked_sub(target_before.revision_parent_edges)
                .ok_or(Error::Limit("intake revision parent edges"))?,
            ..limits
        };
        let source_report = verify_snapshot(&source_read, self.project, remaining, start)?;
        // Both inputs may be valid alone while their union collides across
        // the event/model operation namespaces. Check both directions before
        // copying any content or creating received aliases/catalog outcomes.
        let source_events = if source_profile.has_ref_events() {
            Some(source_read.open_table(REF_EVENTS)?)
        } else {
            None
        };
        let target_events = if target_profile.has_ref_events() {
            Some(target_read.open_table(REF_EVENTS)?)
        } else {
            None
        };
        let source_transactions = source_read.open_table(TRANSACTIONS)?;
        let target_transactions = target_read.open_table(TRANSACTIONS)?;
        if let Some(events) = &source_events {
            check_event_model_collisions(events, &target_transactions, limits, start)?;
        }
        if let Some(events) = &target_events {
            check_event_model_collisions(events, &source_transactions, limits, start)?;
        }
        if let Some(request) = catalog {
            for events in [source_events.as_ref(), target_events.as_ref()]
                .into_iter()
                .flatten()
            {
                check_catalog_event_collision(events, request.transaction)?;
            }
            if target_read
                .open_table(REFS)?
                .get(request.branch.as_str())?
                .is_none()
            {
                return Err(Error::BranchMissing(request.branch.clone()));
            }
            if target_read
                .open_table(TRANSACTIONS)?
                .get(request.transaction.as_bytes().as_slice())?
                .is_none()
                && source_read
                    .open_table(TRANSACTIONS)?
                    .get(request.transaction.as_bytes().as_slice())?
                    .is_some()
            {
                return Err(Error::TransactionReused);
            }
        }
        let source_objects = source_read.open_table(OBJECTS)?;
        // Every advertised head must be a revision in this verified source,
        // rather than an arbitrary target object or a content-addressed blob.
        for item in incoming {
            limits.deadline(start)?;
            if let Some(head) = item.head {
                let bytes = source_objects
                    .get(head.as_bytes().as_slice())?
                    .ok_or(Error::Missing(head))?;
                let revision = crate::RevisionEnvelope::decode(bytes.value())?;
                if revision.project() != self.project {
                    return Err(Error::Integrity("foreign incoming revision".into()));
                }
            }
        }
        let mut report = IntakeReport {
            source: source_report,
            target_before,
            objects_inserted: 0,
            objects_deduplicated: 0,
            object_bytes_inserted: 0,
            transactions_inserted: 0,
            transactions_deduplicated: 0,
            ref_events_inserted: 0,
            ref_events_deduplicated: 0,
            ref_event_bytes_inserted: 0,
            refs_inserted: 0,
            refs_deduplicated: 0,
            catalog: None,
        };
        {
            let mut target = tx.open_table(OBJECTS)?;
            for row in source_objects.iter()? {
                limits.deadline(start)?;
                let (key, value) = row?;
                let exists = target.get(key.value())?;
                if let Some(existing) = &exists {
                    if existing.value() != value.value() {
                        return Err(Error::Integrity(
                            "intake content identifier collision".into(),
                        ));
                    }
                    report.objects_deduplicated += 1;
                } else {
                    report.objects_inserted += 1;
                    report.object_bytes_inserted =
                        checked_add(report.object_bytes_inserted, value.value().len() as u64)?;
                }
                let insert = exists.is_none();
                drop(exists);
                if insert {
                    target.insert(key.value(), value.value())?;
                }
            }
        }
        {
            let mut target = tx.open_table(TRANSACTIONS)?;
            for row in source_read.open_table(TRANSACTIONS)?.iter()? {
                limits.deadline(start)?;
                let (key, value) = row?;
                let exists = target.get(key.value())?;
                if let Some(existing) = &exists {
                    if existing.value() != value.value() {
                        return Err(Error::TransactionReused);
                    }
                    report.transactions_deduplicated += 1;
                } else {
                    report.transactions_inserted += 1;
                }
                let insert = exists.is_none();
                drop(exists);
                if insert {
                    target.insert(key.value(), value.value())?;
                }
            }
        }
        if let Some(source_events) = &source_events {
            let mut target = tx.open_table(REF_EVENTS)?;
            for row in source_events.iter()? {
                limits.deadline(start)?;
                let (key, value) = row?;
                let transaction =
                    crate::TransactionId::from_bytes(key.value().try_into().map_err(|_| {
                        Error::Integrity("invalid incoming reference event transaction".into())
                    })?);
                // Repeat the shared namespace predicate in the actual writer,
                // after model union and before event insertion or exact replay.
                crate::ref_namespace::ensure_event_write(&tx, target_profile, transaction)?;
                let exists = target.get(key.value())?;
                if let Some(existing) = &exists {
                    if existing.value() != value.value() {
                        return Err(Error::TransactionReused);
                    }
                    report.ref_events_deduplicated += 1;
                } else {
                    report.ref_events_inserted += 1;
                    report.ref_event_bytes_inserted = checked_add(
                        report.ref_event_bytes_inserted,
                        checked_add(key.value().len() as u64, value.value().len() as u64)?,
                    )?;
                }
                let insert = exists.is_none();
                drop(exists);
                if insert {
                    target.insert(key.value(), value.value())?;
                }
            }
        }
        let mut added_alias_bytes = 0;
        {
            let mut refs = tx.open_table(REFS)?;
            for item in incoming {
                limits.deadline(start)?;
                if let Some(value) = refs.get(item.alias.as_str())? {
                    if read_head(value.value())? != item.head {
                        return Err(Error::HeadChanged);
                    }
                    report.refs_deduplicated += 1;
                } else {
                    let bytes: &[u8] = item.head.as_ref().map_or(&[], |id| id.as_bytes());
                    add_bytes(
                        &mut added_alias_bytes,
                        item.alias.len(),
                        bytes.len(),
                        limits,
                    )?;
                    refs.insert(item.alias.as_str(), bytes)?;
                    report.refs_inserted += 1;
                }
            }
        }
        let mut before_catalog = measure(
            &tx.open_table(OBJECTS)?,
            &tx.open_table(TRANSACTIONS)?,
            &tx.open_table(REFS)?,
            limits,
            start,
        )?;
        if target_profile.has_ref_events() {
            before_catalog =
                measure_events(before_catalog, &tx.open_table(REF_EVENTS)?, limits, start)?;
        }
        if let (Some(request), Some(fingerprint)) = (catalog, catalog_fingerprint) {
            let mut shape_budget = crate::tree::EditBudget::default();
            report.catalog =
                Some(self.draft_in_transaction(&tx, request, fingerprint, &mut shape_budget)?);
        }
        let mut after = measure(
            &tx.open_table(OBJECTS)?,
            &tx.open_table(TRANSACTIONS)?,
            &tx.open_table(REFS)?,
            limits,
            start,
        )?;
        if target_profile.has_ref_events() {
            after = measure_events(after, &tx.open_table(REF_EVENTS)?, limits, start)?;
        }
        let work = input_counts.add(Counts {
            objects: after.objects.saturating_sub(before_catalog.objects),
            transactions: after
                .transactions
                .saturating_sub(before_catalog.transactions),
            branches: report.refs_inserted,
            bytes: checked_add(
                added_alias_bytes,
                after.bytes.saturating_sub(before_catalog.bytes),
            )?,
        })?;
        work.check(limits)?;
        limits.deadline(start)?;
        #[cfg(test)]
        crash_before_commit();
        let changed = report.objects_inserted != 0
            || report.transactions_inserted != 0
            || report.ref_events_inserted != 0
            || report.refs_inserted != 0
            || report.catalog.as_ref().is_some_and(|v| !v.replayed);
        if changed {
            tx.commit()?;
        }
        Ok(report)
    }
}

#[cfg(test)]
thread_local! { static CRASH: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }
#[cfg(test)]
fn crash_before_commit() {
    CRASH.with(|v| {
        if v.get() {
            std::process::exit(86);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Change, ElementId, ProjectId, TransactionId};
    use redb::ReadableTableMetadata;
    use std::path::Path;

    fn create(path: impl AsRef<Path>) -> Repository {
        Repository::create(path, ProjectId::from_bytes([1; 16])).unwrap()
    }
    fn request(
        branch: &str,
        transaction: u8,
        expected_head: Option<ContentId>,
        value: &[u8],
    ) -> CommitRequest {
        CommitRequest {
            branch: branch.into(),
            transaction: TransactionId::from_bytes([transaction; 16]),
            expected_head,
            message: "replica fixture".into(),
            changes: vec![Change {
                element: ElementId::from_bytes([transaction; 16]),
                expected: None,
                value: Some(value.to_vec()),
            }],
        }
    }
    fn alias(head: Option<ContentId>) -> IncomingRef {
        IncomingRef {
            alias: "received/publication".into(),
            head,
        }
    }
    fn inventory(repo: &Repository) -> (u64, u64, u64, u64) {
        let tx = repo.db.begin_read().unwrap();
        let n = measure(
            &tx.open_table(OBJECTS).unwrap(),
            &tx.open_table(TRANSACTIONS).unwrap(),
            &tx.open_table(REFS).unwrap(),
            MaintenanceLimits::default(),
            Instant::now(),
        )
        .unwrap();
        (n.objects, n.transactions, n.branches, n.bytes)
    }
    fn inputs(target: &Repository, source: &Repository) -> Counts {
        let a = inventory(target);
        let b = inventory(source);
        Counts {
            objects: a.0 + b.0,
            transactions: a.1 + b.1,
            branches: a.2 + b.2,
            bytes: a.3 + b.3,
        }
    }

    #[test]
    fn guarded_intake_refuses_a_changed_target_before_creating_aliases() {
        let dir = tempfile::tempdir().unwrap();
        let source = create(dir.path().join("source"));
        let first = source.commit(&request("main", 1, None, b"source")).unwrap();
        let mut target = create(dir.path().join("target"));
        let stale_epoch = target.cache_epoch().unwrap();
        target.create_branch("local-edit", None).unwrap();
        let before = inventory(&target);
        let incoming = [alias(Some(first.revision))];
        let limits = MaintenanceLimits::default();
        assert!(matches!(
            target.intake_local_draft_at_epoch(&source, &incoming, None, limits, &stale_epoch),
            Err(Error::HeadChanged)
        ));
        assert_eq!(inventory(&target), before);
        assert!(matches!(
            target.head(&incoming[0].alias),
            Err(Error::BranchMissing(_))
        ));

        let current_epoch = target.cache_epoch().unwrap();
        let report = target
            .intake_local_draft_at_epoch(&source, &incoming, None, limits, &current_epoch)
            .unwrap();
        assert_eq!(report.refs_inserted, 1);
        assert_eq!(
            target.head(&incoming[0].alias).unwrap(),
            Some(first.revision)
        );
    }

    #[test]
    fn complete_history_union_preserves_owned_heads_and_exact_retry_is_a_noop() {
        let dir = tempfile::tempdir().unwrap();
        let source = create(dir.path().join("source"));
        let first = source.commit(&request("main", 1, None, b"first")).unwrap();
        let second = source
            .commit(&request("main", 2, Some(first.revision), b"second"))
            .unwrap();
        source
            .create_branch("private-retained", Some(first.revision))
            .unwrap();
        let hidden = source
            .commit(&request(
                "private-retained",
                3,
                Some(first.revision),
                b"unreachable",
            ))
            .unwrap();
        let tx = source.db.begin_write().unwrap();
        tx.open_table(REFS)
            .unwrap()
            .remove("private-retained")
            .unwrap();
        tx.commit().unwrap();
        let mut target = create(dir.path().join("target"));
        let owned = target.commit(&request("main", 9, None, b"owned")).unwrap();
        let report = target
            .intake_local_draft(
                &source,
                &[alias(Some(second.revision))],
                None,
                MaintenanceLimits::default(),
            )
            .unwrap();
        assert_eq!(report.transactions_inserted, 3);
        assert_eq!(report.refs_inserted, 1);
        assert_eq!(target.head("main").unwrap(), Some(owned.revision));
        assert_eq!(
            target.head("received/publication").unwrap(),
            Some(second.revision)
        );
        assert!(matches!(
            target.head("private-retained"),
            Err(Error::BranchMissing(_))
        ));
        assert_eq!(
            target.revision(hidden.revision).unwrap().transaction,
            TransactionId::from_bytes([3; 16])
        );
        assert!(
            target
                .retained_draft_receipt(&request(
                    "private-retained",
                    3,
                    Some(first.revision),
                    b"unreachable"
                ))
                .unwrap()
                .is_some()
        );
        let state = inventory(&target);
        let retry = target
            .intake_local_draft(
                &source,
                &[alias(Some(second.revision))],
                None,
                MaintenanceLimits::default(),
            )
            .unwrap();
        assert_eq!(
            (
                retry.objects_inserted,
                retry.transactions_inserted,
                retry.refs_inserted
            ),
            (0, 0, 0)
        );
        assert_eq!(retry.objects_deduplicated, report.source.objects);
        assert_eq!(inventory(&target), state);
        target.verify(MaintenanceLimits::default()).unwrap();
    }

    #[test]
    fn valid_transaction_collision_aborts_objects_refs_and_catalog() {
        let dir = tempfile::tempdir().unwrap();
        let source = create(dir.path().join("source"));
        let incoming = source.commit(&request("main", 1, None, b"source")).unwrap();
        let mut target = create(dir.path().join("target"));
        let owned = target
            .commit(&request("main", 1, None, b"different request"))
            .unwrap();
        target.create_branch("catalog", None).unwrap();
        let before = inventory(&target);
        let catalog = request("catalog", 8, None, b"catalog");
        assert!(matches!(
            target.intake_local_draft(
                &source,
                &[alias(Some(incoming.revision))],
                Some(&catalog),
                MaintenanceLimits::default()
            ),
            Err(Error::TransactionReused)
        ));
        assert_eq!(inventory(&target), before);
        assert_eq!(target.head("main").unwrap(), Some(owned.revision));
        assert_eq!(target.head("catalog").unwrap(), None);
        assert!(target.head("received/publication").is_err());
        assert!(target.revision(incoming.revision).is_err());
    }

    #[test]
    fn reference_collision_and_stale_catalog_never_partially_publish() {
        for stale_catalog in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let source = create(dir.path().join("source"));
            let head = source
                .commit(&request("main", 1, None, b"source"))
                .unwrap()
                .revision;
            let mut target = create(dir.path().join("target"));
            target.create_branch("catalog", None).unwrap();
            if !stale_catalog {
                target.create_branch("received/publication", None).unwrap();
            }
            let before = inventory(&target);
            let catalog = request("catalog", 7, Some(head), b"catalog");
            let cat = stale_catalog.then_some(&catalog);
            assert!(matches!(
                target.intake_local_draft(
                    &source,
                    &[alias(Some(head))],
                    cat,
                    MaintenanceLimits::default()
                ),
                Err(Error::HeadChanged)
            ));
            assert_eq!(inventory(&target), before);
            assert!(target.revision(head).is_err());
        }
    }

    #[test]
    fn catalog_and_union_publish_together_and_retry_preserves_original_revision() {
        let dir = tempfile::tempdir().unwrap();
        let source = create(dir.path().join("source"));
        let head = source
            .commit(&request("main", 1, None, b"source"))
            .unwrap()
            .revision;
        let mut target = create(dir.path().join("target"));
        target.create_branch("catalog", None).unwrap();
        let catalog = request("catalog", 8, None, b"logical membership");
        let result = target
            .intake_local_draft(
                &source,
                &[alias(Some(head))],
                Some(&catalog),
                MaintenanceLimits::default(),
            )
            .unwrap();
        let receipt = result.catalog.unwrap();
        assert!(!receipt.replayed);
        assert_eq!(target.head("main").unwrap(), None);
        assert_eq!(target.head("catalog").unwrap(), Some(receipt.revision));
        let state = inventory(&target);
        let replay = target
            .intake_local_draft(
                &source,
                &[alias(Some(head))],
                Some(&catalog),
                MaintenanceLimits::default(),
            )
            .unwrap()
            .catalog
            .unwrap();
        assert!(replay.replayed);
        assert_eq!(replay.revision, receipt.revision);
        assert_eq!(inventory(&target), state);
    }

    #[test]
    fn catalog_requires_owned_branch_no_alias_overlap_or_source_only_replay() {
        let dir = tempfile::tempdir().unwrap();
        let source = create(dir.path().join("source"));
        let source_request = request("main", 1, None, b"source");
        let head = source.commit(&source_request).unwrap().revision;
        let mut target = create(dir.path().join("target"));
        let before = inventory(&target);
        assert!(matches!(
            target.intake_local_draft(
                &source,
                &[],
                Some(&source_request),
                MaintenanceLimits::default()
            ),
            Err(Error::TransactionReused)
        ));
        let missing = request("absent", 8, None, b"catalog");
        assert!(matches!(
            target.intake_local_draft(&source, &[], Some(&missing), MaintenanceLimits::default()),
            Err(Error::BranchMissing(_))
        ));
        let overlap = request("received/publication", 8, None, b"catalog");
        assert!(
            target
                .intake_local_draft(
                    &source,
                    &[alias(Some(head))],
                    Some(&overlap),
                    MaintenanceLimits::default()
                )
                .is_err()
        );
        assert_eq!(inventory(&target), before);
    }

    #[test]
    fn profile_project_and_changed_cached_identity_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let source = create(dir.path().join("source"));
        let mut target = create(dir.path().join("target"));
        let foreign =
            Repository::create(dir.path().join("foreign"), ProjectId::from_bytes([2; 16])).unwrap();
        assert!(
            target
                .intake_local_draft(&foreign, &[], None, MaintenanceLimits::default())
                .is_err()
        );
        source.enable_authority_journal().unwrap();
        assert!(
            target
                .intake_local_draft(&source, &[], None, MaintenanceLimits::default())
                .is_err()
        );
        let draft = create(dir.path().join("draft"));
        target.enable_authority_journal().unwrap();
        assert!(
            target
                .intake_local_draft(&draft, &[], None, MaintenanceLimits::default())
                .is_err()
        );
        let mut altered = create(dir.path().join("altered"));
        let tx = altered.db.raw_write_for_test().unwrap();
        tx.open_table(META)
            .unwrap()
            .insert("project", [3_u8; 16].as_slice())
            .unwrap();
        tx.commit().unwrap();
        assert!(matches!(
            altered.intake_local_draft(&draft, &[], None, MaintenanceLimits::default()),
            Err(Error::StorageQuarantined(_))
        ));
    }

    #[test]
    fn corrupted_object_or_missing_dependency_is_rejected_before_intake() {
        for missing in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let source = create(dir.path().join("source"));
            let head = source
                .commit(&request("main", 1, None, b"source"))
                .unwrap()
                .revision;
            let tx = source.db.begin_write().unwrap();
            if missing {
                tx.open_table(OBJECTS)
                    .unwrap()
                    .remove(head.as_bytes().as_slice())
                    .unwrap();
            } else {
                tx.open_table(OBJECTS)
                    .unwrap()
                    .insert(head.as_bytes().as_slice(), b"forged".as_slice())
                    .unwrap();
            }
            tx.commit().unwrap();
            let mut target = create(dir.path().join("target"));
            let before = inventory(&target);
            assert!(
                target
                    .intake_local_draft(
                        &source,
                        &[alias(Some(head))],
                        None,
                        MaintenanceLimits::default()
                    )
                    .is_err()
            );
            assert_eq!(inventory(&target), before);
        }
    }

    #[test]
    fn malformed_or_duplicate_alias_and_non_revision_head_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let source = create(dir.path().join("source"));
        source.commit(&request("main", 1, None, b"source")).unwrap();
        let mut target = create(dir.path().join("target"));
        let before = inventory(&target);
        let blob = Repository::blob_id(b"source");
        assert!(
            target
                .intake_local_draft(
                    &source,
                    &[alias(Some(blob))],
                    None,
                    MaintenanceLimits::default()
                )
                .is_err()
        );
        assert!(
            target
                .intake_local_draft(
                    &source,
                    &[alias(None), alias(None)],
                    None,
                    MaintenanceLimits::default()
                )
                .is_err()
        );
        assert!(
            target
                .intake_local_draft(
                    &source,
                    &[IncomingRef {
                        alias: "bad/../name".into(),
                        head: None
                    }],
                    None,
                    MaintenanceLimits::default()
                )
                .is_err()
        );
        assert_eq!(inventory(&target), before);
    }

    #[test]
    fn combined_counts_bytes_deadline_and_catalog_delta_are_atomic() {
        for kind in [0, 1, 2, 3, 4, 5] {
            let dir = tempfile::tempdir().unwrap();
            let source = create(dir.path().join("source"));
            let head = source
                .commit(&request("main", 1, None, b"source"))
                .unwrap()
                .revision;
            let mut target = create(dir.path().join("target"));
            target.commit(&request("main", 9, None, b"target")).unwrap();
            target.create_branch("catalog", None).unwrap();
            let n = inputs(&target, &source);
            let mut limits = MaintenanceLimits::default();
            match kind {
                0 => limits.max_objects = n.objects - 1,
                1 => limits.max_transactions = n.transactions - 1,
                2 => limits.max_branches = n.branches,
                3 => limits.max_bytes = n.bytes,
                4 => limits.max_duration = std::time::Duration::ZERO,
                _ => limits.max_bytes = n.bytes + "received/publication".len() as u64 + 32,
            }
            let catalog = request("catalog", 8, None, b"additional catalog bytes");
            let before = inventory(&target);
            assert!(matches!(
                target.intake_local_draft(
                    &source,
                    &[alias(Some(head))],
                    (kind == 5).then_some(&catalog),
                    limits
                ),
                Err(Error::Limit(_))
            ));
            assert_eq!(inventory(&target), before);
        }
    }

    #[test]
    fn exact_combined_input_and_alias_budgets_are_accepted() {
        let dir = tempfile::tempdir().unwrap();
        let source = create(dir.path().join("source"));
        let head = source
            .commit(&request("main", 1, None, b"source"))
            .unwrap()
            .revision;
        let mut target = create(dir.path().join("target"));
        let n = inputs(&target, &source);
        let limits = MaintenanceLimits {
            max_objects: n.objects,
            max_transactions: n.transactions,
            max_branches: n.branches + 1,
            max_bytes: n.bytes + "received/publication".len() as u64 + 32,
            ..MaintenanceLimits::default()
        };
        target
            .intake_local_draft(&source, &[alias(Some(head))], None, limits)
            .unwrap();
        assert_eq!(target.head("received/publication").unwrap(), Some(head));
    }

    #[derive(Debug)]
    struct FailingBackend {
        inner: redb::backends::InMemoryBackend,
        mode: std::sync::Arc<std::sync::atomic::AtomicU8>,
        failures: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }
    impl FailingBackend {
        fn check(&self, mode: u8) -> std::io::Result<()> {
            use std::sync::atomic::Ordering;
            if self.mode.load(Ordering::SeqCst) == mode {
                self.failures.fetch_add(1, Ordering::SeqCst);
                return Err(std::io::Error::other("injected intake persistence failure"));
            }
            Ok(())
        }
    }
    impl redb::StorageBackend for FailingBackend {
        fn len(&self) -> std::io::Result<u64> {
            self.inner.len()
        }
        fn read(&self, offset: u64, out: &mut [u8]) -> std::io::Result<()> {
            self.inner.read(offset, out)
        }
        fn set_len(&self, len: u64) -> std::io::Result<()> {
            self.check(1)?;
            self.inner.set_len(len)
        }
        fn write(&self, offset: u64, bytes: &[u8]) -> std::io::Result<()> {
            self.check(1)?;
            self.inner.write(offset, bytes)
        }
        fn sync_data(&self) -> std::io::Result<()> {
            self.check(2)?;
            self.inner.sync_data()
        }
    }

    #[test]
    fn injected_capacity_and_sync_failures_return_no_durable_receipt() {
        use std::sync::{
            Arc,
            atomic::{AtomicU8, AtomicUsize, Ordering},
        };
        for mode in [1, 2] {
            let dir = tempfile::tempdir().unwrap();
            let source = create(dir.path().join("source"));
            let head = source
                .commit(&request("main", 1, None, b"source"))
                .unwrap()
                .revision;
            let control = Arc::new(AtomicU8::new(0));
            let failures = Arc::new(AtomicUsize::new(0));
            let db = redb::Database::builder()
                .create_with_backend(FailingBackend {
                    inner: redb::backends::InMemoryBackend::new(),
                    mode: control.clone(),
                    failures: failures.clone(),
                })
                .unwrap();
            let tx = db.begin_write().unwrap();
            tx.open_table(META)
                .unwrap()
                .insert("format", crate::repository::FORMAT)
                .unwrap();
            tx.open_table(META)
                .unwrap()
                .insert("project", source.project.as_bytes().as_slice())
                .unwrap();
            tx.open_table(OBJECTS).unwrap();
            tx.open_table(TRANSACTIONS).unwrap();
            tx.open_table(REFS)
                .unwrap()
                .insert("main", b"".as_slice())
                .unwrap();
            tx.open_table(REFS)
                .unwrap()
                .insert("catalog", b"".as_slice())
                .unwrap();
            tx.commit().unwrap();
            let mut target = Repository {
                db: crate::native_write::NativeDatabase::from_database(db),
                project: source.project,
                limits: crate::Limits::default(),
                cpu_execution: crate::CpuExecution::serial(),
                authority_cache: Default::default(),
            };
            control.store(mode, Ordering::SeqCst);
            let result = target.intake_local_draft(
                &source,
                &[alias(Some(head))],
                Some(&request("catalog", 8, None, b"catalog")),
                MaintenanceLimits::default(),
            );
            control.store(0, Ordering::SeqCst);
            assert!(result.is_err());
            assert!(failures.load(Ordering::SeqCst) > 0);
            source.verify(MaintenanceLimits::default()).unwrap();
        }
    }

    #[test]
    fn repeated_bidirectional_exchange_reaches_a_fixed_point_without_receipt_revisions() {
        let dir = tempfile::tempdir().unwrap();
        let mut a = create(dir.path().join("a"));
        let mut b = create(dir.path().join("b"));
        let ah = a.commit(&request("main", 1, None, b"a")).unwrap().revision;
        let bh = b.commit(&request("main", 2, None, b"b")).unwrap().revision;
        let from_a = IncomingRef {
            alias: "received/a-main".into(),
            head: Some(ah),
        };
        let from_b = IncomingRef {
            alias: "received/b-main".into(),
            head: Some(bh),
        };
        b.intake_local_draft(
            &a,
            std::slice::from_ref(&from_a),
            None,
            MaintenanceLimits::default(),
        )
        .unwrap();
        a.intake_local_draft(
            &b,
            std::slice::from_ref(&from_b),
            None,
            MaintenanceLimits::default(),
        )
        .unwrap();
        let ai = inventory(&a);
        let bi = inventory(&b);
        for _ in 0..3 {
            b.intake_local_draft(
                &a,
                std::slice::from_ref(&from_a),
                None,
                MaintenanceLimits::default(),
            )
            .unwrap();
            a.intake_local_draft(
                &b,
                std::slice::from_ref(&from_b),
                None,
                MaintenanceLimits::default(),
            )
            .unwrap();
            assert_eq!(inventory(&a), ai);
            assert_eq!(inventory(&b), bi);
        }
        assert_eq!((ai.1, bi.1), (2, 2));
        assert!(a.head("received/a-main").is_err());
        assert!(b.head("received/b-main").is_err());
    }

    #[test]
    fn process_termination_before_commit_and_after_ack_preserves_atomic_union() {
        for phase in ["before", "after"] {
            let dir = tempfile::tempdir().unwrap();
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "replica_intake::tests::intake_crash_worker",
                    "--ignored",
                    "--nocapture",
                ])
                .env("BIMV_INTAKE_CRASH_DIRECTORY", dir.path())
                .env("BIMV_INTAKE_CRASH_PHASE", phase)
                .status()
                .unwrap();
            assert_eq!(status.code(), Some(86));
            let (source, _) = Repository::recover_completed_storage(
                dir.path().join("source"),
                dir.path().join("recovered-source"),
                crate::RecoveryLimits::default(),
            )
            .unwrap();
            let (mut target, _) = Repository::recover_completed_storage(
                dir.path().join("target"),
                dir.path().join("recovered-target"),
                crate::RecoveryLimits::default(),
            )
            .unwrap();
            let head = source.head("main").unwrap();
            let catalog = request("catalog", 8, None, b"catalog");
            if phase == "before" {
                assert!(target.head("received/publication").is_err());
                assert_eq!(target.head("catalog").unwrap(), None);
                assert_eq!(inventory(&target).0, 0);
            } else {
                assert_eq!(target.head("received/publication").unwrap(), head);
                assert!(target.head("catalog").unwrap().is_some());
            }
            let result = target
                .intake_local_draft(
                    &source,
                    &[alias(head)],
                    Some(&catalog),
                    MaintenanceLimits::default(),
                )
                .unwrap();
            assert_eq!(result.catalog.unwrap().replayed, phase == "after");
            target.verify(MaintenanceLimits::default()).unwrap();
        }
    }

    #[test]
    #[ignore = "subprocess worker invoked by the intake atomicity test"]
    fn intake_crash_worker() {
        let dir = std::env::var_os("BIMV_INTAKE_CRASH_DIRECTORY").unwrap();
        let phase = std::env::var("BIMV_INTAKE_CRASH_PHASE").unwrap();
        let source = create(Path::new(&dir).join("source"));
        let head = source
            .commit(&request("main", 1, None, b"source"))
            .unwrap()
            .revision;
        let mut target = create(Path::new(&dir).join("target"));
        target.create_branch("catalog", None).unwrap();
        if phase == "before" {
            CRASH.with(|v| v.set(true));
        }
        target
            .intake_local_draft(
                &source,
                &[alias(Some(head))],
                Some(&request("catalog", 8, None, b"catalog")),
                MaintenanceLimits::default(),
            )
            .unwrap();
        std::process::exit(86);
    }
    #[test]
    fn event_namespace_helpers_check_both_inputs_and_catalog_without_mutating_rows() {
        use redb::TableDefinition;
        const EVENTS: TableDefinition<&[u8], &[u8]> = TableDefinition::new("events");
        const MODELS: TableDefinition<&[u8], &[u8]> = TableDefinition::new("models");
        let directory = tempfile::tempdir().unwrap();
        let database = redb::Database::create(directory.path().join("namespace.redb")).unwrap();
        let write = database.begin_write().unwrap();
        let mut events = write.open_table(EVENTS).unwrap();
        let mut models = write.open_table(MODELS).unwrap();
        let a = TransactionId::from_bytes([181; 16]);
        let b = TransactionId::from_bytes([182; 16]);
        events
            .insert(a.as_bytes().as_slice(), b"event".as_slice())
            .unwrap();
        models
            .insert(b.as_bytes().as_slice(), b"model".as_slice())
            .unwrap();
        let limits = MaintenanceLimits::default();
        check_event_model_collisions(&events, &models, limits, Instant::now()).unwrap();
        check_catalog_event_collision(&events, b).unwrap();
        assert!(matches!(
            check_catalog_event_collision(&events, a),
            Err(Error::TransactionReused)
        ));
        models
            .insert(a.as_bytes().as_slice(), b"other model".as_slice())
            .unwrap();
        assert!(matches!(
            check_event_model_collisions(&events, &models, limits, Instant::now()),
            Err(Error::TransactionReused)
        ));
        models.remove(a.as_bytes().as_slice()).unwrap();
        events
            .insert(b.as_bytes().as_slice(), b"other event".as_slice())
            .unwrap();
        assert!(matches!(
            check_event_model_collisions(&events, &models, limits, Instant::now()),
            Err(Error::TransactionReused)
        ));
        assert_eq!(events.len().unwrap(), 2);
        assert_eq!(models.len().unwrap(), 1);
        assert_eq!(
            events
                .get(a.as_bytes().as_slice())
                .unwrap()
                .unwrap()
                .value(),
            b"event"
        );
        assert_eq!(
            models
                .get(b.as_bytes().as_slice())
                .unwrap()
                .unwrap()
                .value(),
            b"model"
        );
    }

    #[test]
    fn event_measurement_uses_shared_transaction_and_byte_caps_exactly_once() {
        use redb::TableDefinition;
        const EVENTS: TableDefinition<&[u8], &[u8]> = TableDefinition::new("events");
        let directory = tempfile::tempdir().unwrap();
        let database = redb::Database::create(directory.path().join("event-counts.redb")).unwrap();
        let write = database.begin_write().unwrap();
        let mut events = write.open_table(EVENTS).unwrap();
        events
            .insert([1u8; 16].as_slice(), b"abc".as_slice())
            .unwrap();
        let initial = Counts {
            objects: 1,
            transactions: 2,
            branches: 1,
            bytes: 100,
        };
        let limits = MaintenanceLimits {
            max_transactions: 3,
            max_bytes: 119,
            ..MaintenanceLimits::default()
        };
        let counted = measure_events(initial, &events, limits, Instant::now()).unwrap();
        assert_eq!(counted.transactions, 3);
        assert_eq!(counted.bytes, 119);
        assert!(
            measure_events(
                initial,
                &events,
                MaintenanceLimits {
                    max_transactions: 2,
                    ..limits
                },
                Instant::now()
            )
            .is_err()
        );
        assert!(
            measure_events(
                initial,
                &events,
                MaintenanceLimits {
                    max_bytes: 118,
                    ..limits
                },
                Instant::now()
            )
            .is_err()
        );
        assert_eq!(events.len().unwrap(), 1);
    }

    #[test]
    fn source_audit_deducts_cumulative_work_but_reuses_serial_peak_caps_and_clock() {
        let limits = crate::RebaseAuditLimits::default();
        let used = crate::RebaseAuditReport {
            immutable_fetches: 1,
            immutable_bytes: 2,
            workspace_revisions: 3,
            row_work: 4,
            delta_work: 5,
            model_edges: 6,
            peak_scratch_bytes: 7,
            peak_decision_bytes: 8,
        };
        let remaining = remaining_audit(limits, used).unwrap();
        assert_eq!(
            remaining.max_immutable_fetches,
            limits.max_immutable_fetches - 1
        );
        assert_eq!(
            remaining.max_immutable_bytes,
            limits.max_immutable_bytes - 2
        );
        assert_eq!(
            remaining.max_workspace_revisions,
            limits.max_workspace_revisions - 3
        );
        assert_eq!(remaining.max_row_work, limits.max_row_work - 4);
        assert_eq!(remaining.max_delta_work, limits.max_delta_work - 5);
        assert_eq!(remaining.max_model_edges, limits.max_model_edges - 6);
        assert_eq!(remaining.max_scratch_bytes, limits.max_scratch_bytes);
        assert_eq!(remaining.max_decision_bytes, limits.max_decision_bytes);
        assert_eq!(remaining.max_duration, limits.max_duration);
        assert!(
            remaining_audit(
                crate::RebaseAuditLimits {
                    max_row_work: 3,
                    ..limits
                },
                used
            )
            .is_err()
        );
    }
}
