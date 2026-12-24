// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Read-only comparison at native table addresses.

use super::{
    ArchiveAdapter, BLOBS, INVENTORY, NUMERIC, TEXT, bit, core, decode_inventory, slot_name,
};
use crate::{Error, Result};
use bimv_core::{
    ContentId, Repository, Result as CoreResult,
    adapter::{
        ModelAdapter, OperationContext, RecordAddressRef, RecordDeltaRef, RecordRef, RecordSink,
        RecordSource,
        native::{NativeRecordSnapshot, read_revision_declaration},
    },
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
    pub table: String,
    pub key: Key,
    pub change: Kind,
    pub before_bytes: Option<usize>,
    pub after_bytes: Option<usize>,
    pub before_blob: Option<ContentId>,
    pub after_blob: Option<ContentId>,
}
#[derive(Debug, Serialize)]
pub struct TableChange {
    pub added: Vec<String>,
    pub removed: Vec<String>,
}
#[derive(Debug, Serialize)]
pub struct ArchiveDiffReport {
    pub totals: Counts,
    pub by_table: BTreeMap<String, Counts>,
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
        } else if NUMERIC.contains(&table) || (table != BLOBS && slot_name(table)) {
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

fn inventory_difference(
    left: &super::Inventory,
    right: &super::Inventory,
    cx: &mut OperationContext<'_>,
) -> Result<Vec<String>> {
    let mut names = Vec::new();
    for name in left.names() {
        cx.charge_work(1 + name.len())?;
        if !right.contains(name) {
            cx.reserve_staging(std::mem::size_of::<String>() + name.len())?;
            names.push(name.to_owned());
        }
    }
    Ok(names)
}

struct Collector<'a> {
    options: ArchiveDiffOptions<'a>,
    totals: Counts,
    by_table: BTreeMap<String, Counts>,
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
            self.table_inventory = Some(TableChange {
                added: inventory_difference(&after, &before, cx)?,
                removed: inventory_difference(&before, &after, cx)?,
            });
            return Ok(());
        }

        let table = std::str::from_utf8(delta.address.namespace)
            .map_err(|_| Error::Invalid("native archive table name"))?;
        if bit(table).is_none() && (!slot_name(table) || delta.address.key != 0u64.to_be_bytes()) {
            return Err(Error::Invalid("native archive slot row"));
        }
        let key = NativeKey::parse(table, delta.address.key)?;
        let change = match (delta.before, delta.after) {
            (None, Some(_)) => Kind::Added,
            (Some(_), None) => Kind::Removed,
            (Some(_), Some(_)) => Kind::Modified,
            (None, None) => return Err(Error::Invalid("empty native archive delta")),
        };
        self.totals.add(change);
        if let Some(counts) = self.by_table.get_mut(table) {
            counts.add(change);
        } else {
            cx.reserve_staging(table.len() + std::mem::size_of::<(String, Counts)>())?;
            self.by_table
                .entry(table.to_owned())
                .or_default()
                .add(change);
        }
        if self.options.table.is_none_or(|selected| selected == table) {
            self.selected_rows += 1;
            if self.rows.len() < self.options.max_samples {
                self.rows.push(Row {
                    table: {
                        cx.reserve_staging(table.len())?;
                        table.to_owned()
                    },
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
    let staging_before = cx.work().staging_bytes;
    let result = collect_diff(repository, before, after, options, cx);
    if result.is_err() {
        // The partial report is dropped on failure. Preserve reservations
        // belonging to the caller and leave cumulative work charged.
        cx.release_staging(cx.work().staging_bytes - staging_before)?;
    }
    result
}

fn collect_diff(
    repository: &Repository,
    before: ContentId,
    after: ContentId,
    options: ArchiveDiffOptions<'_>,
    cx: &mut OperationContext<'_>,
) -> Result<ArchiveDiffReport> {
    if options.max_samples > 1_000 {
        return Err(Error::Limit("archive diff samples"));
    }
    let initial_work = cx.work().work;
    let adapter = ArchiveAdapter::default();
    let mut check_declaration = |revision| -> Result<_> {
        let (id, declaration) = read_revision_declaration(repository, revision, cx)?
            .ok_or(Error::Invalid("revision has no archive declaration"))?;
        if &declaration.descriptor != adapter.descriptor() {
            return Err(Error::Invalid("revisions are not native 2027 archives"));
        }
        Ok(id)
    };
    let declaration = check_declaration(before)?;
    if before != after && check_declaration(after)? != declaration {
        return Err(Error::Invalid("comparison archive declarations differ"));
    }
    let [before, after] = NativeRecordSnapshot::open_pair(repository, before, after, cx)?;
    if before.declaration_id() != declaration {
        return Err(Error::Invalid("comparison archive declaration changed"));
    }
    let opening_work = cx.work().work - initial_work;
    if let Some(name) = options.table.filter(|name| bit(name).is_none()) {
        struct FindSlot<'a> {
            name: &'a str,
            found: bool,
        }
        impl RecordSink for FindSlot<'_> {
            fn record(
                &mut self,
                row: RecordRef<'_>,
                _: &mut OperationContext<'_>,
            ) -> CoreResult<()> {
                self.found |= decode_inventory(row.address.key, row.value)
                    .map_err(core)?
                    .slots
                    .contains(self.name);
                Ok(())
            }
        }
        let mut slot = FindSlot { name, found: false };
        let address = RecordAddressRef {
            namespace: INVENTORY,
            key: b"",
        };
        before.read(address, &mut slot, cx)?;
        if !slot.found {
            after.read(address, &mut slot, cx)?;
        }
        if !slot.found {
            return Err(Error::Invalid("unknown native archive table filter"));
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::archive2027::Inventory;
    use bimv_core::adapter::{Clock, NeverCancelled, OperationLimits};
    use std::{collections::BTreeSet, time::Duration};

    struct ZeroClock;
    impl Clock for ZeroClock {
        fn now(&self) -> Duration {
            Duration::ZERO
        }
    }

    #[test]
    fn inventory_summary_charges_staging_for_fixed_and_document_tables() {
        let before = Inventory {
            mask: bit("meta").unwrap(),
            slots: BTreeSet::from(["document/unchanged".into()]),
        };
        let after = Inventory {
            mask: before.mask | bit("geometry_cache").unwrap(),
            slots: BTreeSet::from(["document/added".into(), "document/unchanged".into()]),
        };
        let limit =
            2 * std::mem::size_of::<String>() + "geometry_cache".len() + "document/added".len();
        let context = |max_staging_bytes| {
            OperationContext::new(
                OperationLimits {
                    max_staging_bytes,
                    ..OperationLimits::default()
                },
                &ZeroClock,
                &NeverCancelled,
            )
            .unwrap()
        };
        let mut exact = context(limit);
        assert_eq!(
            inventory_difference(&after, &before, &mut exact).unwrap(),
            ["geometry_cache", "document/added"]
        );
        assert_eq!(exact.work().staging_bytes, limit);
        assert!(matches!(
            inventory_difference(&after, &before, &mut context(limit - 1)),
            Err(Error::Core(bimv_core::Error::Limit(_)))
        ));
    }
}
