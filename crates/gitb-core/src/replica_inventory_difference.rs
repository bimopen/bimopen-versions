// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Bounded ordered observations between two already verified native pins.
//! This is neither object admission, semantic merge, nor peer authentication.
use super::{
    PinnedReplicaInventory, ReplicaInventoryKey, ReplicaInventoryRow, ReplicaInventorySummary,
};
use crate::{Error, Result};
use std::{
    cell::Cell,
    cmp::Ordering,
    sync::Arc,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug)]
pub struct ReplicaInventoryDifferenceLimits {
    pub max_page_rows: usize,
    pub max_page_bytes: usize,
    pub max_page_scan_rows: u64,
    pub max_page_scan_bytes: u64,
    pub max_work_rows: u64,
    pub max_work_bytes: u64,
    pub max_duration: Duration,
}
impl Default for ReplicaInventoryDifferenceLimits {
    fn default() -> Self {
        Self {
            max_page_rows: 1024,
            max_page_bytes: 256 << 10,
            max_page_scan_rows: 8192,
            max_page_scan_bytes: 128 << 20,
            max_work_rows: 100_000_000,
            max_work_bytes: 64 << 30,
            max_duration: Duration::from_secs(600),
        }
    }
}
/// Full value visits: descriptor fetches and both raw probes for equal object IDs.
/// Initial pin verification/commitment and descriptor output bytes are separate.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReplicaInventoryDifferenceWork {
    pub rows: u64,
    pub value_bytes: u64,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReplicaInventoryDifferenceRow {
    SourceOnly(ReplicaInventoryRow),
    TargetOnly(ReplicaInventoryRow),
    Different {
        source: ReplicaInventoryRow,
        target: ReplicaInventoryRow,
    },
}
impl ReplicaInventoryDifferenceRow {
    pub fn key(&self) -> &ReplicaInventoryKey {
        match self {
            Self::SourceOnly(row) | Self::TargetOnly(row) => &row.key,
            Self::Different { source, .. } => &source.key,
        }
    }
}
struct DifferenceAssociation;
pub struct ReplicaInventoryDifferenceCursor {
    association: Arc<DifferenceAssociation>,
    source_after: Option<ReplicaInventoryKey>,
    target_after: Option<ReplicaInventoryKey>,
    source_pending: Option<ReplicaInventoryRow>,
    target_pending: Option<ReplicaInventoryRow>,
    source_done: bool,
    target_done: bool,
}
pub struct ReplicaInventoryDifferencePage {
    pub rows: Vec<ReplicaInventoryDifferenceRow>,
    pub next: Option<ReplicaInventoryDifferenceCursor>,
    pub work: ReplicaInventoryDifferenceWork,
}
pub struct PinnedReplicaInventoryDifference<'s, 't> {
    source: PinnedReplicaInventory<'s>,
    target: PinnedReplicaInventory<'t>,
    limits: ReplicaInventoryDifferenceLimits,
    association: Arc<DifferenceAssociation>,
    started: Instant,
    work: Cell<ReplicaInventoryDifferenceWork>,
}
fn add(a: u64, b: u64) -> Result<u64> {
    a.checked_add(b)
        .ok_or(Error::Limit("inventory difference arithmetic"))
}
impl<'s, 't> PinnedReplicaInventoryDifference<'s, 't> {
    pub fn new(
        source: PinnedReplicaInventory<'s>,
        target: PinnedReplicaInventory<'t>,
        limits: ReplicaInventoryDifferenceLimits,
    ) -> Result<Self> {
        let started = Instant::now();
        source.check_ready()?;
        target.check_ready()?;
        if source.summary.project != target.summary.project
            || source.summary.capabilities != target.summary.capabilities
        {
            return Err(Error::Invalid(
                "inventory difference requires identical project and format".into(),
            ));
        }
        let difference = Self {
            source,
            target,
            limits,
            association: Arc::new(DifferenceAssociation),
            started,
            work: Cell::new(ReplicaInventoryDifferenceWork::default()),
        };
        difference.check_ready()?;
        Ok(difference)
    }
    pub fn source_summary(&self) -> &ReplicaInventorySummary {
        &self.source.summary
    }
    pub fn target_summary(&self) -> &ReplicaInventorySummary {
        &self.target.summary
    }
    pub fn work(&self) -> ReplicaInventoryDifferenceWork {
        self.work.get()
    }
    fn check_deadline(&self) -> Result<()> {
        if self.started.elapsed() >= self.limits.max_duration {
            return Err(Error::Limit("inventory difference duration"));
        }
        self.source.check_deadline()?;
        self.target.check_deadline()
    }
    fn check_ready(&self) -> Result<()> {
        self.source.check_ready()?;
        self.target.check_ready()?;
        self.check_deadline()
    }
    /// Returns false when this page is exhausted. A work item that cannot fit
    /// even an otherwise empty page fails rather than creating endless cursors.
    fn reserve(
        &self,
        page: &mut ReplicaInventoryDifferenceWork,
        rows: u64,
        bytes: u64,
    ) -> Result<bool> {
        self.check_deadline()?;
        if rows > self.limits.max_page_scan_rows || bytes > self.limits.max_page_scan_bytes {
            return Err(Error::Limit("inventory difference indivisible scan"));
        }
        let next = ReplicaInventoryDifferenceWork {
            rows: add(page.rows, rows)?,
            value_bytes: add(page.value_bytes, bytes)?,
        };
        if next.rows > self.limits.max_page_scan_rows
            || next.value_bytes > self.limits.max_page_scan_bytes
        {
            return Ok(false);
        }
        let old = self.work.get();
        let total = ReplicaInventoryDifferenceWork {
            rows: add(old.rows, rows)?,
            value_bytes: add(old.value_bytes, bytes)?,
        };
        if total.rows > self.limits.max_work_rows || total.value_bytes > self.limits.max_work_bytes
        {
            return Err(Error::Limit("inventory difference cumulative work"));
        }
        self.work.set(total);
        *page = next;
        Ok(true)
    }
    fn fetch(
        &self,
        source: bool,
        after: Option<&ReplicaInventoryKey>,
        page: &mut ReplicaInventoryDifferenceWork,
    ) -> Result<(Option<ReplicaInventoryRow>, bool)> {
        let inventory = if source { &self.source } else { &self.target };
        let mut result = None;
        let mut exhausted = false;
        inventory.visit_with_budget(
            after,
            |bytes| {
                let accepted = self.reserve(page, 1, bytes as u64)?;
                exhausted = !accepted;
                Ok(accepted)
            },
            |key, value| {
                result = Some(inventory.descriptor(key, value)?);
                Ok(false)
            },
        )?;
        Ok((result, exhausted))
    }
    fn same_object(
        &self,
        source: &ReplicaInventoryRow,
        target: &ReplicaInventoryRow,
        page: &mut ReplicaInventoryDifferenceWork,
    ) -> Result<Option<bool>> {
        if !self.reserve(page, 2, add(source.value_bytes, target.value_bytes)?)? {
            return Ok(None);
        }
        // Both raw reads consume their native pin budgets. No byte array copy,
        // hash-only shortcut or mutable repository access participates.
        let equal = self.source.with_value_pinned(&source.key, |a| {
            self.target.with_value_pinned(&target.key, |b| Ok(a == b))
        })?;
        Ok(Some(equal))
    }
    pub fn page(
        &self,
        cursor: Option<&ReplicaInventoryDifferenceCursor>,
        requested_rows: usize,
    ) -> Result<ReplicaInventoryDifferencePage> {
        self.check_ready()?;
        if requested_rows == 0 || requested_rows > self.limits.max_page_rows {
            return Err(Error::Limit("inventory difference page rows"));
        }
        if cursor.is_some_and(|cursor| !Arc::ptr_eq(&cursor.association, &self.association)) {
            return Err(Error::Invalid(
                "inventory difference cursor belongs to another pair".into(),
            ));
        }
        let mut state = ReplicaInventoryDifferenceCursor {
            association: self.association.clone(),
            source_after: cursor.and_then(|c| c.source_after.clone()),
            target_after: cursor.and_then(|c| c.target_after.clone()),
            source_pending: cursor.and_then(|c| c.source_pending.clone()),
            target_pending: cursor.and_then(|c| c.target_pending.clone()),
            source_done: cursor.is_some_and(|c| c.source_done),
            target_done: cursor.is_some_and(|c| c.target_done),
        };
        let mut rows = Vec::new();
        // One bounded allocation; the smallest output is a one-byte kind plus
        // a descriptor with a one-byte reference name (51 logical bytes).
        rows.try_reserve_exact(requested_rows.min(self.limits.max_page_bytes / 51))
            .map_err(|_| Error::Limit("inventory difference output allocation"))?;
        let mut page = ReplicaInventoryDifferenceWork::default();
        let mut output_bytes = 0;
        loop {
            self.check_deadline()?;
            if rows.len() == requested_rows {
                break;
            }
            if state.source_pending.is_none() && !state.source_done {
                let (row, exhausted) = self.fetch(true, state.source_after.as_ref(), &mut page)?;
                if exhausted {
                    break;
                }
                if let Some(row) = row {
                    state.source_after = Some(row.key.clone());
                    state.source_pending = Some(row);
                } else {
                    state.source_done = true;
                }
            }
            if state.target_pending.is_none() && !state.target_done {
                let (row, exhausted) = self.fetch(false, state.target_after.as_ref(), &mut page)?;
                if exhausted {
                    break;
                }
                if let Some(row) = row {
                    state.target_after = Some(row.key.clone());
                    state.target_pending = Some(row);
                } else {
                    state.target_done = true;
                }
            }
            let selection =
                match (&state.source_pending, &state.target_pending) {
                    (None, None) => break,
                    (Some(_), None) => 0,
                    (None, Some(_)) => 1,
                    (Some(source), Some(target)) => match source.key.cmp(&target.key) {
                        Ordering::Less => 0,
                        Ordering::Greater => 1,
                        Ordering::Equal => {
                            if matches!(source.key, ReplicaInventoryKey::Object(_)) {
                                match self.same_object(source, target, &mut page)? {
                                    None => break,
                                    Some(false) => return Err(Error::Integrity(
                                        "equal object identifiers contain different native bytes"
                                            .into(),
                                    )),
                                    Some(true) => {}
                                }
                                state.source_pending = None;
                                state.target_pending = None;
                                continue;
                            }
                            if source.value_bytes == target.value_bytes
                                && source.value_commitment == target.value_commitment
                            {
                                state.source_pending = None;
                                state.target_pending = None;
                                continue;
                            }
                            2
                        }
                    },
                };
            let required = match selection {
                0 => add(
                    1,
                    state
                        .source_pending
                        .as_ref()
                        .expect("source selected")
                        .key
                        .descriptor_bytes(),
                )?,
                1 => add(
                    1,
                    state
                        .target_pending
                        .as_ref()
                        .expect("target selected")
                        .key
                        .descriptor_bytes(),
                )?,
                _ => add(
                    1,
                    add(
                        state
                            .source_pending
                            .as_ref()
                            .expect("source paired")
                            .key
                            .descriptor_bytes(),
                        state
                            .target_pending
                            .as_ref()
                            .expect("target paired")
                            .key
                            .descriptor_bytes(),
                    )?,
                )?,
            };
            let next_bytes = add(output_bytes, required)?;
            if next_bytes > self.limits.max_page_bytes as u64 {
                if rows.is_empty() {
                    return Err(Error::Limit("inventory difference output bytes"));
                }
                break;
            }
            let candidate = match selection {
                0 => ReplicaInventoryDifferenceRow::SourceOnly(
                    state.source_pending.take().expect("source selected"),
                ),
                1 => ReplicaInventoryDifferenceRow::TargetOnly(
                    state.target_pending.take().expect("target selected"),
                ),
                _ => ReplicaInventoryDifferenceRow::Different {
                    source: state.source_pending.take().expect("source paired"),
                    target: state.target_pending.take().expect("target paired"),
                },
            };
            rows.push(candidate);
            output_bytes = next_bytes;
        }
        let complete = state.source_done
            && state.target_done
            && state.source_pending.is_none()
            && state.target_pending.is_none();
        self.check_ready()?;
        Ok(ReplicaInventoryDifferencePage {
            rows,
            next: if complete { None } else { Some(state) },
            work: page,
        })
    }
}

#[cfg(test)]
#[path = "replica_inventory_difference_tests.rs"]
mod tests;
