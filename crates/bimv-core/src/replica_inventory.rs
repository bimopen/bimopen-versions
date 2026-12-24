// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Pinned complete LocalDraft inventories. Commitments establish integrity, not identity or admission.
use crate::{
    ContentId, Error, LocalDraftCapabilities, MaintenanceLimits, NodeId, ProjectId, Repository,
    Result, TransactionId, VerificationReport,
    repository::{OBJECTS, REFS, TRANSACTIONS, branch_name, read_head},
    schema::{self, Profile, REF_EVENTS},
    verification::verify_snapshot,
};
use redb::{ReadTransaction, ReadableTable, ReadableTableMetadata};
use sha2::{Digest, Sha256};
use std::{
    cell::Cell,
    ops::Bound::{Excluded, Unbounded},
    sync::Arc,
    time::{Duration, Instant},
};
#[path = "replica_inventory_checkpoint.rs"]
mod checkpoint;
pub use checkpoint::ReplicaInventoryCheckpoint;
#[path = "replica_inventory_difference.rs"]
mod difference;
pub use difference::{
    PinnedReplicaInventoryDifference, ReplicaInventoryDifferenceCursor,
    ReplicaInventoryDifferenceLimits, ReplicaInventoryDifferencePage,
    ReplicaInventoryDifferenceRow, ReplicaInventoryDifferenceWork,
};

#[derive(Clone, Copy, Debug)]
pub struct ReplicaInventoryLimits {
    pub maintenance: MaintenanceLimits,
    pub max_rows: u64,
    pub max_descriptor_bytes: u64,
    pub max_page_rows: usize,
    pub max_page_bytes: usize,
    pub max_read_bytes: usize,
    pub max_work_rows: u64,
    pub max_work_bytes: u64,
    pub max_snapshot_age: Duration,
}
impl Default for ReplicaInventoryLimits {
    fn default() -> Self {
        Self {
            maintenance: MaintenanceLimits::default(),
            max_rows: 12_500_000,
            max_descriptor_bytes: 1 << 30,
            max_page_rows: 1024,
            max_page_bytes: 256 << 10,
            max_read_bytes: 1 << 20,
            max_work_rows: 50_000_000,
            max_work_bytes: 32 << 30,
            max_snapshot_age: Duration::from_secs(600),
        }
    }
}
#[derive(Clone, Debug)]
pub struct ReplicaInventorySummary {
    pub project: ProjectId,
    pub replica: Option<NodeId>,
    pub capabilities: LocalDraftCapabilities,
    pub supports_merge_dag: bool,
    pub supports_ref_events: bool,
    pub commitment: ContentId,
    pub objects: u64,
    pub branches: u64,
    pub transactions: u64,
    pub ref_events: u64,
    pub rows: u64,
    pub descriptor_bytes: u64,
    pub verification: VerificationReport,
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ReplicaInventoryKey {
    Object(ContentId),
    Reference(String),
    Transaction(TransactionId),
    RefEvent(TransactionId),
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplicaInventoryRow {
    pub key: ReplicaInventoryKey,
    pub value_bytes: u64,
    pub value_commitment: ContentId,
}
pub(super) struct Association;
pub struct ReplicaInventoryCursor {
    pub(super) association: Arc<Association>,
    pub(super) after: Option<ReplicaInventoryKey>,
}
pub struct ReplicaInventoryPage {
    pub rows: Vec<ReplicaInventoryRow>,
    pub next: Option<ReplicaInventoryCursor>,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReplicaInventoryWork {
    pub rows: u64,
    pub value_bytes: u64,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplicaInventoryRead {
    pub key: ReplicaInventoryKey,
    pub value_bytes: u64,
    pub value_commitment: ContentId,
    pub offset: u64,
    pub bytes: Vec<u8>,
}
pub struct PinnedReplicaInventory<'repo> {
    pub(super) repository: &'repo Repository,
    pub(super) transaction: ReadTransaction,
    pub(super) summary: ReplicaInventorySummary,
    pub(super) limits: ReplicaInventoryLimits,
    pub(super) association: Arc<Association>,
    pub(super) started: Instant,
    pub(super) work: Cell<ReplicaInventoryWork>,
}
fn invalid(message: &str) -> Error {
    Error::Integrity(message.into())
}
fn add(a: u64, b: u64) -> Result<u64> {
    a.checked_add(b)
        .ok_or(Error::Limit("replica inventory arithmetic"))
}
impl ReplicaInventoryKey {
    pub(super) fn tag(&self) -> u8 {
        match self {
            Self::Object(_) => 0,
            Self::Reference(_) => 1,
            Self::Transaction(_) => 2,
            Self::RefEvent(_) => 3,
        }
    }
    pub(super) fn bytes(&self) -> &[u8] {
        match self {
            Self::Object(id) => id.as_bytes(),
            Self::Reference(name) => name.as_bytes(),
            Self::Transaction(id) | Self::RefEvent(id) => id.as_bytes(),
        }
    }
    fn descriptor_bytes(&self) -> u64 {
        49 + self.bytes().len() as u64
    }
}
impl Repository {
    /// Hold one healthy native read transaction until the inventory is dropped.
    /// Initial complete verification and commitment scans are explicitly charged separately.
    pub fn replica_inventory(
        &self,
        limits: ReplicaInventoryLimits,
    ) -> Result<PinnedReplicaInventory<'_>> {
        let started = Instant::now();
        let transaction = self.db.begin_read()?;
        let profile = schema::read_profile(&transaction)?;
        if profile.base() != Profile::Draft {
            return Err(Error::Invalid(
                "replica inventory requires LocalDraft".into(),
            ));
        }
        let objects = transaction.open_table(OBJECTS)?.len()?;
        let branches = transaction.open_table(REFS)?.len()?;
        let transactions = transaction.open_table(TRANSACTIONS)?.len()?;
        let ref_events = if profile.has_ref_events() {
            transaction.open_table(REF_EVENTS)?.len()?
        } else {
            0
        };
        let rows = add(add(objects, branches)?, add(transactions, ref_events)?)?;
        if rows > limits.max_rows
            || rows > limits.max_work_rows
            || add(
                add(
                    objects
                        .checked_mul(81)
                        .ok_or(Error::Limit("replica inventory descriptors"))?,
                    branches
                        .checked_mul(50)
                        .ok_or(Error::Limit("replica inventory descriptors"))?,
                )?,
                add(transactions, ref_events)?
                    .checked_mul(65)
                    .ok_or(Error::Limit("replica inventory descriptors"))?,
            )? > limits.max_descriptor_bytes
        {
            return Err(Error::Limit("replica inventory descriptors"));
        }
        limits
            .maintenance
            .counts(objects, branches, add(transactions, ref_events)?)?;
        // This allocation-free reference-name preflight is a separate initial
        // phase, bounded by maintenance branch count and operation deadlines.
        // Work counters below cover commitment, page, and point operations;
        // they exclude this preflight and full native verification.
        let mut exact_descriptor_bytes = add(
            objects
                .checked_mul(81)
                .ok_or(Error::Limit("replica inventory descriptors"))?,
            add(transactions, ref_events)?
                .checked_mul(65)
                .ok_or(Error::Limit("replica inventory descriptors"))?,
        )?;
        let mut branch_visits = 0u64;
        for entry in transaction.open_table(REFS)?.iter()? {
            limits.maintenance.deadline(started)?;
            if started.elapsed() >= limits.max_snapshot_age {
                return Err(Error::Limit("replica inventory snapshot age"));
            }
            branch_visits = add(branch_visits, 1)?;
            if branch_visits > branches || branch_visits > limits.maintenance.max_branches {
                return Err(Error::Limit("replica inventory reference preflight"));
            }
            let (name, _) = entry?;
            branch_name(name.value())?;
            exact_descriptor_bytes =
                add(exact_descriptor_bytes, add(49, name.value().len() as u64)?)?;
            if exact_descriptor_bytes > limits.max_descriptor_bytes {
                return Err(Error::Limit("replica inventory descriptor bytes"));
            }
        }
        if branch_visits != branches {
            return Err(invalid("replica inventory reference count changed"));
        }
        if started.elapsed() >= limits.max_snapshot_age {
            return Err(Error::Limit("replica inventory snapshot age"));
        }
        let maintenance = MaintenanceLimits {
            max_duration: limits.maintenance.max_duration.min(limits.max_snapshot_age),
            rebase_audit: crate::RebaseAuditLimits {
                max_duration: limits
                    .maintenance
                    .rebase_audit
                    .max_duration
                    .min(limits.max_snapshot_age),
                ..limits.maintenance.rebase_audit
            },
            ..limits.maintenance
        };
        let verification = verify_snapshot(&transaction, self.project, maintenance, started)?;
        let replica = {
            let meta = transaction.open_table(crate::repository::META)?;
            if meta.get("storage")?.is_some() {
                Some(crate::native_write::read_marker(&transaction)?.replica)
            } else {
                None
            }
        };
        let summary = ReplicaInventorySummary {
            project: self.project,
            replica,
            capabilities: LocalDraftCapabilities {
                project: self.project,
                profile,
            },
            supports_merge_dag: profile.has_dag(),
            supports_ref_events: profile.has_ref_events(),
            commitment: ContentId::hash(&[]),
            objects,
            branches,
            transactions,
            ref_events,
            rows,
            descriptor_bytes: 0,
            verification,
        };
        let mut inventory = PinnedReplicaInventory {
            repository: self,
            transaction,
            summary,
            limits,
            association: Arc::new(Association),
            started,
            work: Cell::new(ReplicaInventoryWork::default()),
        };
        let mut hash = Sha256::new();
        hash.update(b"bimv/replica-inventory/v1\0");
        hash.update(self.project.as_bytes());
        hash.update((profile.marker().len() as u64).to_be_bytes());
        hash.update(profile.marker());
        for count in [objects, branches, transactions, ref_events] {
            hash.update(count.to_be_bytes());
        }
        let mut descriptor_bytes = 0;
        inventory.visit(None, |key, value| {
            let row = inventory.descriptor(key, value)?;
            descriptor_bytes = add(descriptor_bytes, key.descriptor_bytes())?;
            if descriptor_bytes > limits.max_descriptor_bytes {
                return Err(Error::Limit("replica inventory descriptor bytes"));
            }
            hash.update([key.tag()]);
            hash.update((key.bytes().len() as u64).to_be_bytes());
            hash.update(key.bytes());
            hash.update(row.value_bytes.to_be_bytes());
            hash.update(row.value_commitment.as_bytes());
            Ok(true)
        })?;
        inventory.summary.descriptor_bytes = descriptor_bytes;
        inventory.summary.commitment = ContentId::from_bytes(hash.finalize().into());
        inventory.check_ready()?;
        Ok(inventory)
    }
}
impl PinnedReplicaInventory<'_> {
    pub fn summary(&self) -> &ReplicaInventorySummary {
        &self.summary
    }
    pub fn work(&self) -> ReplicaInventoryWork {
        self.work.get()
    }
    pub(super) fn check_ready(&self) -> Result<()> {
        self.repository.db.check_health()?;
        self.check_deadline()
    }
    fn check_deadline(&self) -> Result<()> {
        if self.started.elapsed() >= self.limits.max_snapshot_age {
            return Err(Error::Limit("replica inventory snapshot age"));
        }
        self.limits.maintenance.deadline(self.started)
    }
    fn charge(&self, bytes: usize) -> Result<()> {
        self.charge_parts(1, bytes)
    }
    fn charge_parts(&self, rows: u64, bytes: usize) -> Result<()> {
        self.check_deadline()?;
        let previous = self.work.get();
        let next = ReplicaInventoryWork {
            rows: add(previous.rows, rows)?,
            value_bytes: add(previous.value_bytes, bytes as u64)?,
        };
        if next.rows > self.limits.max_work_rows || next.value_bytes > self.limits.max_work_bytes {
            return Err(Error::Limit("replica inventory cumulative work"));
        }
        self.work.set(next);
        Ok(())
    }
    fn descriptor(&self, key: &ReplicaInventoryKey, value: &[u8]) -> Result<ReplicaInventoryRow> {
        match key {
            ReplicaInventoryKey::Object(_) => {
                if value.len() as u64 > self.limits.maintenance.max_object_bytes {
                    return Err(Error::Limit("replica inventory object bytes"));
                }
            }
            ReplicaInventoryKey::Reference(name) => {
                branch_name(name)?;
                read_head(value)?;
            }
            ReplicaInventoryKey::Transaction(_) => {
                if value.len() != 64 {
                    return Err(invalid("replica inventory receipt length"));
                }
            }
            ReplicaInventoryKey::RefEvent(id) => {
                if !self.summary.supports_ref_events
                    || value.len() as u64 > self.limits.maintenance.max_object_bytes
                    || value.len() > crate::ref_event::MAX_REF_UPDATE_EVENT_BYTES
                {
                    return Err(Error::Limit("replica inventory event bytes"));
                }
                let event = crate::ref_event::RefUpdateEvent::decode(value)?;
                if event.request.transaction != *id || event.request.project != self.summary.project
                {
                    return Err(invalid("replica inventory event context"));
                }
            }
        }
        let value_commitment = ContentId::hash(value);
        if let ReplicaInventoryKey::Object(id) = key
            && *id != value_commitment
        {
            return Err(invalid("replica inventory object commitment"));
        }
        Ok(ReplicaInventoryRow {
            key: key.clone(),
            value_bytes: value.len() as u64,
            value_commitment,
        })
    }
    pub(super) fn new_cursor(&self, after: Option<ReplicaInventoryKey>) -> ReplicaInventoryCursor {
        ReplicaInventoryCursor {
            association: self.association.clone(),
            after,
        }
    }
    pub(super) fn validate_key_membership(&self, key: &ReplicaInventoryKey) -> Result<()> {
        self.with_value(key, |value| {
            self.descriptor(key, value)?;
            Ok(())
        })
    }
    pub fn page(
        &self,
        cursor: Option<&ReplicaInventoryCursor>,
        requested_rows: usize,
    ) -> Result<ReplicaInventoryPage> {
        self.check_ready()?;
        if requested_rows == 0 || requested_rows > self.limits.max_page_rows {
            return Err(Error::Limit("replica inventory page rows"));
        }
        if cursor.is_some_and(|cursor| !Arc::ptr_eq(&cursor.association, &self.association)) {
            return Err(Error::Invalid(
                "replica inventory cursor belongs to another pin".into(),
            ));
        }
        let mut rows = Vec::new();
        // Every logical descriptor is at least 50 bytes (a one-byte reference
        // name). Admit one bounded allocation instead of relocating on each row.
        rows.try_reserve_exact(requested_rows.min(self.limits.max_page_bytes / 50))
            .map_err(|_| Error::Limit("replica inventory page allocation"))?;
        let mut bytes = 0u64;
        let mut has_more = false;
        self.visit(
            cursor.and_then(|cursor| cursor.after.as_ref()),
            |key, value| {
                if rows.len() == requested_rows {
                    has_more = true;
                    return Ok(false);
                }
                let next = add(bytes, key.descriptor_bytes())?;
                if next > self.limits.max_page_bytes as u64 {
                    if rows.is_empty() {
                        return Err(Error::Limit("replica inventory page bytes"));
                    }
                    has_more = true;
                    return Ok(false);
                }
                let row = self.descriptor(key, value)?;
                rows.push(row);
                bytes = next;
                Ok(true)
            },
        )?;
        let next = if has_more {
            Some(self.new_cursor(rows.last().map(|row| row.key.clone())))
        } else {
            None
        };
        self.check_ready()?;
        Ok(ReplicaInventoryPage { rows, next })
    }
    pub fn read(
        &self,
        key: &ReplicaInventoryKey,
        offset: u64,
        length: usize,
    ) -> Result<ReplicaInventoryRead> {
        self.check_ready()?;
        if length > self.limits.max_read_bytes {
            return Err(Error::Limit("replica inventory range bytes"));
        }
        let end = add(offset, length as u64)?;
        self.with_value(key, |value| {
            if end > value.len() as u64 {
                return Err(Error::Invalid(
                    "replica inventory range exceeds value".into(),
                ));
            }
            let row = self.descriptor(key, value)?;
            let start = usize::try_from(offset)
                .map_err(|_| Error::Limit("replica inventory range address space"))?;
            let mut bytes = Vec::new();
            bytes
                .try_reserve_exact(length)
                .map_err(|_| Error::Limit("replica inventory range allocation"))?;
            bytes.extend_from_slice(&value[start..start + length]);
            self.check_ready()?;
            Ok(ReplicaInventoryRead {
                key: row.key,
                value_bytes: row.value_bytes,
                value_commitment: row.value_commitment,
                offset,
                bytes,
            })
        })
    }
    fn with_value<T>(
        &self,
        key: &ReplicaInventoryKey,
        action: impl FnOnce(&[u8]) -> Result<T>,
    ) -> Result<T> {
        self.check_ready()?;
        self.with_value_pinned(key, action)
    }
    // Private paired operations already check both owners at their boundaries.
    fn with_value_pinned<T>(
        &self,
        key: &ReplicaInventoryKey,
        action: impl FnOnce(&[u8]) -> Result<T>,
    ) -> Result<T> {
        self.check_deadline()?;
        // Charge every point probe, including an absent key, before native lookup.
        self.charge_parts(1, 0)?;
        let charged = |value: &[u8]| {
            self.charge_parts(0, value.len())?;
            action(value)
        };
        match key {
            ReplicaInventoryKey::Object(id) => {
                let table = self.transaction.open_table(OBJECTS)?;
                let value = table
                    .get(id.as_bytes().as_slice())?
                    .ok_or_else(|| invalid("inventory object absent"))?;
                charged(value.value())
            }
            ReplicaInventoryKey::Reference(name) => {
                branch_name(name)?;
                let table = self.transaction.open_table(REFS)?;
                let value = table
                    .get(name.as_str())?
                    .ok_or_else(|| invalid("inventory reference absent"))?;
                charged(value.value())
            }
            ReplicaInventoryKey::Transaction(id) => {
                let table = self.transaction.open_table(TRANSACTIONS)?;
                let value = table
                    .get(id.as_bytes().as_slice())?
                    .ok_or_else(|| invalid("inventory transaction absent"))?;
                charged(value.value())
            }
            ReplicaInventoryKey::RefEvent(id) => {
                if !self.summary.supports_ref_events {
                    return Err(invalid("inventory event profile"));
                }
                let table = self.transaction.open_table(REF_EVENTS)?;
                let value = table
                    .get(id.as_bytes().as_slice())?
                    .ok_or_else(|| invalid("inventory event absent"))?;
                charged(value.value())
            }
        }
    }
    fn visit(
        &self,
        after: Option<&ReplicaInventoryKey>,
        action: impl FnMut(&ReplicaInventoryKey, &[u8]) -> Result<bool>,
    ) -> Result<()> {
        self.check_ready()?;
        self.visit_with_budget(after, |_| Ok(true), action)
    }
    // Paired scans reserve their own work before native accounting, hashing,
    // or copying even a bounded reference name. No writer capability escapes.
    fn visit_with_budget(
        &self,
        after: Option<&ReplicaInventoryKey>,
        mut before: impl FnMut(usize) -> Result<bool>,
        mut action: impl FnMut(&ReplicaInventoryKey, &[u8]) -> Result<bool>,
    ) -> Result<()> {
        self.check_deadline()?;
        macro_rules! binary {
            ($definition:expr,$variant:ident,$tag:expr,$size:expr,$id:ident) => {
                if after.is_none_or(|key| key.tag() <= $tag) {
                    let table = self.transaction.open_table($definition)?;
                    let lower = after.filter(|key| key.tag() == $tag).map(|key| key.bytes());
                    let range = match lower {
                        Some(bytes) => table.range::<&[u8]>((Excluded(bytes), Unbounded))?,
                        None => table.range::<&[u8]>(..)?,
                    };
                    for row in range {
                        self.check_deadline()?;
                        let (key, value) = row?;
                        if !before(value.value().len())? {
                            return Ok(());
                        }
                        self.charge(value.value().len())?;
                        let raw: [u8; $size] = key
                            .value()
                            .try_into()
                            .map_err(|_| invalid("replica inventory key width"))?;
                        let key = ReplicaInventoryKey::$variant($id::from_bytes(raw));
                        if !action(&key, value.value())? {
                            return Ok(());
                        }
                    }
                }
            };
        }
        // Macros keep range seeking identical across the three binary tables.
        binary!(OBJECTS, Object, 0, 32, ContentId);
        if after.is_none_or(|key| key.tag() <= 1) {
            let table = self.transaction.open_table(REFS)?;
            let lower = match after {
                Some(ReplicaInventoryKey::Reference(name)) => Some(name.as_str()),
                _ => None,
            };
            let range = match lower {
                Some(name) => table.range::<&str>((Excluded(name), Unbounded))?,
                None => table.range::<&str>(..)?,
            };
            for row in range {
                self.check_deadline()?;
                let (key, value) = row?;
                if !before(value.value().len())? {
                    return Ok(());
                }
                self.charge(value.value().len())?;
                branch_name(key.value())?;
                // This temporary validated name is at most 128 bytes; retained
                // page descriptors are budgeted separately before insertion.
                let key = ReplicaInventoryKey::Reference(key.value().to_owned());
                if !action(&key, value.value())? {
                    return Ok(());
                }
            }
        }
        binary!(TRANSACTIONS, Transaction, 2, 16, TransactionId);
        if self.summary.supports_ref_events {
            binary!(REF_EVENTS, RefEvent, 3, 16, TransactionId);
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "replica_inventory_tests.rs"]
mod tests;
