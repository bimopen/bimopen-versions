// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Read-only comparison at native table addresses.

use super::{ArchiveAdapter, INVENTORY, NUMERIC, TEXT, bit, core, decode_inventory, tables};
use crate::{Error, Result};
use gitb_core::{
    ContentId, Repository,
    adapter::{ModelAdapter, OperationContext, RecordDeltaRef, native::NativeRecordSnapshot},
    tree::{ChangeLimits, ChangeReport},
};
use serde::Serialize;
use std::{collections::BTreeMap, fmt::Write as _};

pub struct ArchiveDiffOptions<'a> {
    pub table: Option<&'a str>,
    pub max_samples: usize,
    pub comparison: ChangeLimits,
}

#[derive(Debug, Default, Serialize)]
pub struct Counts {
    pub added: usize,
    pub removed: usize,
    pub modified: usize,
}
impl Counts {
    fn add(&mut self, change: Kind) {
        match change {
            Kind::Added => self.added += 1,
            Kind::Removed => self.removed += 1,
            Kind::Modified => self.modified += 1,
        }
    }
    fn total(&self) -> usize {
        self.added + self.removed + self.modified
    }
}
#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Added,
    Removed,
    Modified,
}

#[derive(Debug, Serialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum Key {
    Text(String),
    Numeric(String),
    BytesHex(String),
}
#[derive(Debug, Serialize)]
pub struct Row {
    pub table: &'static str,
    pub key: Key,
    pub change: Kind,
    pub before_bytes: Option<usize>,
    pub after_bytes: Option<usize>,
    pub before_blob: Option<ContentId>,
    pub after_blob: Option<ContentId>,
}
#[derive(Debug, Serialize)]
pub struct TableChange {
    pub added: Vec<&'static str>,
    pub removed: Vec<&'static str>,
}
#[derive(Debug, Serialize)]
pub struct ArchiveDiffReport {
    pub totals: Counts,
    pub by_table: BTreeMap<&'static str, Counts>,
    pub selected_rows: usize,
    pub rows: Vec<Row>,
    pub truncated: bool,
    pub table_inventory: Option<TableChange>,
    pub comparison: ChangeReport,
    pub opening_work: usize,
}
enum NativeKey<'a> {
    Text(&'a str),
    Numeric(u64),
    Bytes(&'a [u8]),
}
impl<'a> NativeKey<'a> {
    fn parse(table: &str, key: &'a [u8]) -> Result<Self> {
        if TEXT.contains(&table) {
            Ok(Self::Text(
                std::str::from_utf8(key).map_err(|_| Error::Invalid("native archive text key"))?,
            ))
        } else if NUMERIC.contains(&table) {
            Ok(Self::Numeric(u64::from_be_bytes(key.try_into().map_err(
                |_| Error::Invalid("native archive numeric key"),
            )?)))
        } else {
            Ok(Self::Bytes(key))
        }
    }
    fn display(&self, cx: &mut OperationContext<'_>) -> Result<Key> {
        let size = match self {
            Self::Text(text) => text.len(),
            Self::Numeric(_) => 20,
            Self::Bytes(bytes) => bytes
                .len()
                .checked_mul(2)
                .ok_or(Error::Limit("archive display key bytes"))?,
        };
        cx.reserve_staging(
            size.checked_add(std::mem::size_of::<Row>())
                .ok_or(Error::Limit("archive diff sample bytes"))?,
        )?;
        cx.charge_work(size)?;
        Ok(match self {
            Self::Text(text) => Key::Text((*text).into()),
            Self::Numeric(id) => Key::Numeric(id.to_string()),
            Self::Bytes(bytes) => {
                let mut hex = String::with_capacity(size);
                for byte in *bytes {
                    write!(hex, "{byte:02x}").expect("string writes cannot fail");
                }
                Key::BytesHex(hex)
            }
        })
    }
}

struct Collector<'a> {
    options: ArchiveDiffOptions<'a>,
    totals: Counts,
    by_table: BTreeMap<&'static str, Counts>,
    selected_rows: usize,
    rows: Vec<Row>,
    table_inventory: Option<TableChange>,
}
impl Collector<'_> {
    fn observe(&mut self, delta: RecordDeltaRef<'_>, cx: &mut OperationContext<'_>) -> Result<()> {
        if delta.address.namespace == INVENTORY {
            let mask = |bytes: Option<&[u8]>| {
                decode_inventory(
                    delta.address.key,
                    bytes.ok_or(Error::Invalid("native archive inventory is absent"))?,
                )
            };
            let before = mask(delta.before)?;
            let after = mask(delta.after)?;
            let names = |mask| {
                tables()
                    .filter(|name| mask & bit(name).expect("known native table") != 0)
                    .collect()
            };
            self.table_inventory = Some(TableChange {
                added: names(after & !before),
                removed: names(before & !after),
            });
            return Ok(());
        }

        let table = tables()
            .find(|name| name.as_bytes() == delta.address.namespace)
            .ok_or(Error::Invalid("unknown native archive table"))?;
        let key = NativeKey::parse(table, delta.address.key)?;
        let change = match (delta.before, delta.after) {
            (None, Some(_)) => Kind::Added,
            (Some(_), None) => Kind::Removed,
            (Some(_), Some(_)) => Kind::Modified,
            (None, None) => return Err(Error::Invalid("empty native archive delta")),
        };
        self.totals.add(change);
        self.by_table.entry(table).or_default().add(change);
        if self.options.table.is_none_or(|selected| selected == table) {
            self.selected_rows += 1;
            if self.rows.len() < self.options.max_samples {
                self.rows.push(Row {
                    table,
                    key: key.display(cx)?,
                    change,
                    before_bytes: delta.before.map(<[u8]>::len),
                    after_bytes: delta.after.map(<[u8]>::len),
                    before_blob: delta.before_blob,
                    after_blob: delta.after_blob,
                });
            }
        }
        Ok(())
    }
}

/// Compare two archives with the same exact declaration. Record values are
/// inspected as opaque bytes and only bounded addresses and commitments leave
/// the comparison. External references and BIM model semantics remain opaque.
pub fn diff(
    repository: &Repository,
    before: ContentId,
    after: ContentId,
    options: ArchiveDiffOptions<'_>,
    cx: &mut OperationContext<'_>,
) -> Result<ArchiveDiffReport> {
    if options.table.is_some_and(|name| bit(name).is_none()) {
        return Err(Error::Invalid("unknown native archive table filter"));
    }
    if options.max_samples > 1_000 {
        return Err(Error::Limit("archive diff samples"));
    }
    let initial_work = cx.work().work;
    let [before, after] = NativeRecordSnapshot::open_pair(repository, before, after, cx)?;
    let opening_work = cx.work().work - initial_work;
    if &before.declaration().descriptor != ArchiveAdapter::default().descriptor() {
        return Err(Error::Invalid("revisions are not native 2027 archives"));
    }
    let limits = options.comparison;
    let mut collector = Collector {
        options,
        totals: Counts::default(),
        by_table: BTreeMap::new(),
        selected_rows: 0,
        rows: Vec::new(),
        table_inventory: None,
    };
    let comparison = before.visit_record_changes(&after, limits, cx, |delta, cx| {
        collector.observe(delta, cx).map_err(core)
    })?;
    if comparison.changes
        != collector.totals.total() + usize::from(collector.table_inventory.is_some())
    {
        return Err(Error::Invalid("native archive diff count mismatch"));
    }
    Ok(ArchiveDiffReport {
        totals: collector.totals,
        by_table: collector.by_table,
        selected_rows: collector.selected_rows,
        truncated: collector.rows.len() < collector.selected_rows,
        rows: collector.rows,
        table_inventory: collector.table_inventory,
        comparison,
        opening_work,
    })
}
