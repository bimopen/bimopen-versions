// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::{
    ExpectedKind, IntegrityTables, MaintenanceLimits, NODE_SUMMARY_BYTES,
    verify_selected_objects_then,
};
use crate::{
    ContentId, Error, InventorySnapshot, Result, codec,
    project_directory::pack::{
        FRAME_BYTES, HEADER_BYTES, InventoryPackEndpoints, InventoryPackLimits,
        write_inventory_pack_frame, write_inventory_pack_header,
    },
    replica_delta::visit_difference,
    repository::{OBJECTS, TRANSACTIONS},
    revision::StoredRevisionEnvelope,
};
use std::{io::Write, time::Instant};

const SUMMARY_ROW_BYTES: u64 = 32 + NODE_SUMMARY_BYTES as u64;

impl InventorySnapshot {
    /// Export the exact native pack for a single-parent inventory advance.
    /// Both closures are checked against this snapshot before writing. The
    /// caller keeps output private and publishes it only after success.
    /// The two disposable summary tables count against the logical scratch
    /// budget. No payload object list or payload bytes are buffered.
    pub fn export_inventory_pack(
        &self,
        endpoints: InventoryPackEndpoints,
        pack_limits: InventoryPackLimits,
        limits: MaintenanceLimits,
        output: impl Write,
    ) -> Result<u32> {
        self.export_span(endpoints, pack_limits, limits, output, false)
    }
    /// Export a contiguous interval of single-parent inventory revisions.
    pub fn export_inventory_range(
        &self,
        endpoints: InventoryPackEndpoints,
        pack_limits: InventoryPackLimits,
        limits: MaintenanceLimits,
        output: impl Write,
    ) -> Result<u32> {
        self.export_span(endpoints, pack_limits, limits, output, true)
    }
    fn export_span(
        &self,
        endpoints: InventoryPackEndpoints,
        pack_limits: InventoryPackLimits,
        limits: MaintenanceLimits,
        mut output: impl Write,
        range: bool,
    ) -> Result<u32> {
        let start = Instant::now();
        if HEADER_BYTES > pack_limits.max_total_bytes {
            return Err(Error::Limit("inventory pack total bytes"));
        }
        let StoredRevisionEnvelope::Inventory(base) = self.revision(endpoints.base)? else {
            return Err(Error::Invalid(
                "inventory export requires an inventory base".into(),
            ));
        };
        let StoredRevisionEnvelope::Inventory(head) = self.revision(endpoints.head)? else {
            return Err(Error::Invalid(
                "inventory export requires an inventory head".into(),
            ));
        };
        if range {
            let mut cursor = endpoints.head;
            let mut steps = 0u64;
            loop {
                limits.deadline(start)?;
                steps += 1;
                if steps
                    > limits
                        .max_revision_edges
                        .min(limits.max_transactions)
                        .min(pack_limits.max_objects as u64)
                {
                    return Err(Error::Limit("inventory range revisions"));
                }
                let StoredRevisionEnvelope::Inventory(revision) = self.revision(cursor)? else {
                    return Err(Error::Invalid(
                        "inventory range crosses a profile boundary".into(),
                    ));
                };
                let [parent] = revision.parents.as_slice() else {
                    return Err(Error::Invalid(
                        "inventory range requires linear history".into(),
                    ));
                };
                if *parent == endpoints.base {
                    break;
                }
                cursor = *parent;
            }
        } else if head.parents.as_slice() != [endpoints.base] {
            return Err(Error::Invalid(
                "inventory export requires a direct single-parent advance".into(),
            ));
        }
        let tx = self.backup_transaction();
        let profile = crate::schema::read_verification_profile(tx)?;
        let tables = || -> Result<_> {
            Ok(IntegrityTables {
                source_ref_events: None,
                objects: tx.open_table(OBJECTS)?,
                transactions: tx.open_table(TRANSACTIONS)?,
                ref_events: if profile.has_ref_events() {
                    Some(tx.open_table(crate::schema::REF_EVENTS)?)
                } else {
                    None
                },
            })
        };
        let base_limits = summary_limits(limits, 0)?;
        verify_selected_objects_then(
            tables()?,
            base.project,
            profile.has_dag(),
            (
                &[endpoints.base],
                ExpectedKind::Exact(codec::PROJECT_REVISION),
                None,
                None,
            ),
            base_limits,
            start,
            |base_objects, base_report| {
                let head_limits = summary_limits(limits, base_report.objects)?;
                verify_selected_objects_then(
                    tables()?,
                    head.project,
                    profile.has_dag(),
                    (
                        &[endpoints.head],
                        ExpectedKind::Exact(codec::PROJECT_REVISION),
                        None,
                        None,
                    ),
                    head_limits,
                    start,
                    |head_objects, _| {
                        let objects = tx.open_table(OBJECTS)?;
                        let mut total_bytes = HEADER_BYTES;
                        let mut count = 0u32;
                        visit_difference(base_objects, head_objects, limits, start, |key| {
                            count = count
                                .checked_add(1)
                                .filter(|&count| count <= pack_limits.max_objects)
                                .ok_or(Error::Limit("inventory pack object count"))?;
                            let id = read_id(key)?;
                            let row = objects.get(key)?.ok_or(Error::Missing(id))?;
                            let size = row.value().len() as u64;
                            if size > pack_limits.max_object_bytes {
                                return Err(Error::Limit("inventory pack object bytes"));
                            }
                            total_bytes = total_bytes
                                .checked_add(FRAME_BYTES)
                                .and_then(|total| total.checked_add(size))
                                .filter(|&total| total <= pack_limits.max_total_bytes)
                                .ok_or(Error::Limit("inventory pack total bytes"))?;
                            Ok(())
                        })?;
                        limits.deadline(start)?;
                        write_inventory_pack_header(&mut output, endpoints, count)?;
                        visit_difference(base_objects, head_objects, limits, start, |key| {
                            let id = read_id(key)?;
                            let row = objects.get(key)?.ok_or(Error::Missing(id))?;
                            write_inventory_pack_frame(&mut output, id, row.value())
                        })?;
                        limits.deadline(start)?;
                        Ok(count)
                    },
                )
            },
        )
    }
}

fn summary_limits(limits: MaintenanceLimits, existing_rows: u64) -> Result<MaintenanceLimits> {
    let remaining = (limits.max_scratch_bytes / SUMMARY_ROW_BYTES)
        .checked_sub(existing_rows)
        .ok_or(Error::Limit("inventory export summary scratch bytes"))?;
    Ok(MaintenanceLimits {
        max_objects: limits.max_objects.min(remaining),
        ..limits
    })
}

fn read_id(key: &[u8]) -> Result<ContentId> {
    Ok(ContentId::from_bytes(key.try_into().map_err(|_| {
        Error::Integrity("invalid inventory export summary identifier".into())
    })?))
}
