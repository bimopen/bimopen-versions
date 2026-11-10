// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Exact archival export and explicit selected-state export for the v2 codec.

use super::{BLOBS, ELEMENTS, FAMILIES, JOURNAL, META, TYPES, VIEWS, storage, write_staged};
use crate::{AdapterLimits, Error, RecordKey, Result, repository::visit_snapshot};
use gitb_core::{ContentId, Repository};
use redb::{ReadableTable, ReadableTableMetadata, Table, WriteTransaction};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::Path};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SavedTable {
    Element,
    Type,
    View,
}

/// Placement supplied by the host for one nonempty journal row.
#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RecoveryPlacement {
    #[serde(with = "crate::decimal_id")]
    pub id: u64,
    pub table: SavedTable,
}

/// A versioned declaration for the exact retained source revision.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RecoveryPlacementPlan {
    pub version: u32,
    pub revision: ContentId,
    pub placements: Vec<RecoveryPlacement>,
}

#[derive(Clone, Copy, Debug)]
pub enum ExportMode<'a> {
    Archive,
    Saved,
    /// A plan is required only when at least one journal row is nonempty.
    Recovered(Option<&'a RecoveryPlacementPlan>),
}

#[derive(Debug, Serialize)]
pub struct NativeRecordCounts {
    pub total: u64,
    pub metadata: u64,
    pub elements: u64,
    pub types: u64,
    pub views: u64,
    pub blobs: u64,
    pub families: u64,
    pub journal: u64,
}

#[derive(Debug, Serialize)]
pub struct ExportReport {
    pub records: NativeRecordCounts,
    pub source_journal_rows: u64,
    pub source_journal_header: bool,
}

pub(super) struct OutputTables<'a> {
    meta: Table<'a, &'static str, &'static [u8]>,
    blobs: Table<'a, &'static [u8], &'static [u8]>,
    elements: Table<'a, u64, &'static [u8]>,
    types: Table<'a, u64, &'static [u8]>,
    views: Table<'a, u64, &'static [u8]>,
    families: Table<'a, u64, &'static [u8]>,
    journal: Table<'a, u64, &'static [u8]>,
}

impl<'a> OutputTables<'a> {
    pub(super) fn open(tx: &'a WriteTransaction) -> Result<Self> {
        Ok(Self {
            meta: tx.open_table(META).map_err(storage)?,
            blobs: tx.open_table(BLOBS).map_err(storage)?,
            elements: tx.open_table(ELEMENTS).map_err(storage)?,
            types: tx.open_table(TYPES).map_err(storage)?,
            views: tx.open_table(VIEWS).map_err(storage)?,
            families: tx.open_table(FAMILIES).map_err(storage)?,
            journal: tx.open_table(JOURNAL).map_err(storage)?,
        })
    }

    pub(super) fn insert(&mut self, key: &RecordKey, value: &[u8]) -> Result<()> {
        match key {
            RecordKey::Meta(key) => {
                self.meta.insert(key.as_str(), value).map_err(storage)?;
            }
            RecordKey::Blob(key) => {
                self.blobs.insert(key.as_slice(), value).map_err(storage)?;
            }
            RecordKey::Element(key) => {
                self.elements.insert(*key, value).map_err(storage)?;
            }
            RecordKey::Type(key) => {
                self.types.insert(*key, value).map_err(storage)?;
            }
            RecordKey::View(key) => {
                self.views.insert(*key, value).map_err(storage)?;
            }
            RecordKey::Family(key) => {
                self.families.insert(*key, value).map_err(storage)?;
            }
            RecordKey::Journal(key) => {
                self.journal.insert(*key, value).map_err(storage)?;
            }
        }
        Ok(())
    }

    fn recover(&mut self, mut placements: BTreeMap<u64, SavedTable>) -> Result<()> {
        let header = self
            .meta
            .remove("journal_header")
            .map_err(storage)?
            .map(|row| row.value().to_vec());
        if let Some(header) = header {
            self.meta
                .insert("header", header.as_slice())
                .map_err(storage)?;
        }
        for row in self.journal.iter().map_err(storage)? {
            let (id, value) = row.map_err(storage)?;
            let id = id.value();
            let value = value.value();
            let destination = if value.is_empty() {
                None
            } else {
                Some(
                    placements
                        .remove(&id)
                        .ok_or(Error::Invalid("missing placement for journal upsert"))?,
                )
            };
            for (slot, table) in [
                (SavedTable::Element, &mut self.elements),
                (SavedTable::Type, &mut self.types),
                (SavedTable::View, &mut self.views),
            ] {
                if Some(slot) == destination {
                    table.insert(id, value).map_err(storage)?;
                } else {
                    table.remove(id).map_err(storage)?;
                }
            }
        }
        if !placements.is_empty() {
            return Err(Error::Invalid("placement does not name a journal upsert"));
        }
        self.journal.retain(|_, _| false).map_err(storage)?;
        Ok(())
    }

    fn counts(&self) -> Result<NativeRecordCounts> {
        let metadata = self.meta.len().map_err(storage)?;
        let elements = self.elements.len().map_err(storage)?;
        let types = self.types.len().map_err(storage)?;
        let views = self.views.len().map_err(storage)?;
        let blobs = self.blobs.len().map_err(storage)?;
        let families = self.families.len().map_err(storage)?;
        let journal = self.journal.len().map_err(storage)?;
        Ok(NativeRecordCounts {
            total: metadata + elements + types + views + blobs + families + journal,
            metadata,
            elements,
            types,
            views,
            blobs,
            families,
            journal,
        })
    }
}

fn placement_map(
    plan: Option<&RecoveryPlacementPlan>,
    revision: ContentId,
    limits: AdapterLimits,
) -> Result<BTreeMap<u64, SavedTable>> {
    let mut placements = BTreeMap::new();
    if let Some(plan) = plan {
        if plan.version != 1 || plan.revision != revision {
            return Err(Error::Invalid(
                "placement plan version or source revision mismatch",
            ));
        }
        if plan.placements.len() > limits.max_records {
            return Err(Error::Limit("recovery placement count"));
        }
        for entry in &plan.placements {
            if placements.insert(entry.id, entry.table).is_some() {
                return Err(Error::Invalid("duplicate journal placement"));
            }
        }
    }
    Ok(placements)
}

/// Export one completely validated revision through a bounded row traversal.
/// The native v2 codec and placement declaration belong to this adapter.
/// The export stages all writes and never updates the source repository.
pub fn export_revision(
    repository: &Repository,
    revision: ContentId,
    path: impl AsRef<Path>,
    mode: ExportMode<'_>,
    limits: AdapterLimits,
) -> Result<ExportReport> {
    let recovery = match mode {
        ExportMode::Recovered(plan) => Some(placement_map(plan, revision, limits)?),
        ExportMode::Archive | ExportMode::Saved => None,
    };
    write_staged(path.as_ref(), limits, |tx| {
        let mut output = OutputTables::open(tx)?;
        let mut source_journal_rows = 0;
        let mut source_journal_header = false;
        visit_snapshot(repository, revision, limits, |key, value| {
            let journal = match &key {
                RecordKey::Journal(_) => {
                    source_journal_rows += 1;
                    true
                }
                RecordKey::Meta(key) if key == "journal_header" => {
                    source_journal_header = true;
                    true
                }
                _ => false,
            };
            if journal && matches!(mode, ExportMode::Saved) {
                return Ok(());
            }
            output.insert(&key, value)
        })?;
        if let Some(placements) = recovery {
            output.recover(placements)?;
        }
        Ok(ExportReport {
            records: output.counts()?,
            source_journal_rows,
            source_journal_header,
        })
    })
}
