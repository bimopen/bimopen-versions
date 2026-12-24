// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::{EditorClient, Error, GreetingLimits, Request, Result};
use bimv_core::{
    ContentId, ElementId,
    record_history_data::{
        MAX_RECORD_HISTORY_ROWS, MAX_RECORD_HISTORY_SCAN, RecordHistoryChange, RecordHistoryPage,
    },
    revision::MAX_MERGE_PARENTS,
};
use serde::Deserialize;
use std::{
    collections::BTreeSet,
    io::{Read, Write},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecordHistoryLimits {
    pub rows: u16,
    pub scan_revisions: u16,
}

impl RecordHistoryLimits {
    pub(super) fn from_greeting(limits: &GreetingLimits) -> Result<Option<Self>> {
        match (
            limits.record_history_page_rows,
            limits.record_history_scan_revisions,
        ) {
            (None, None) => Ok(None),
            (Some(rows), Some(scan_revisions))
                if (1..=MAX_RECORD_HISTORY_ROWS).contains(&rows)
                    && (1..=MAX_RECORD_HISTORY_SCAN).contains(&scan_revisions) =>
            {
                Ok(Some(Self {
                    rows,
                    scan_revisions,
                }))
            }
            _ => Err(Error::Protocol("invalid editor record history limits")),
        }
    }
}

impl<R: Read, W: Write> EditorClient<R, W> {
    pub fn record_history_limits(&self) -> Option<RecordHistoryLimits> {
        self.record_history_limits
    }

    /// Trace changes to one exact record along the parents of a pinned tip.
    /// Continue with the returned offset even when the page has no changed rows.
    pub fn record_history(
        &mut self,
        tip: ContentId,
        element: ElementId,
        offset: usize,
        scan_limit: u16,
        limit: u16,
    ) -> Result<RecordHistoryPage> {
        let limits = self
            .record_history_limits
            .ok_or(Error::Input("editor record history is unavailable"))?;
        if !(1..=limits.rows).contains(&limit) || !(1..=limits.scan_revisions).contains(&scan_limit)
        {
            return Err(Error::Input("invalid editor record history page limits"));
        }
        #[derive(Deserialize)]
        struct Reply {
            record_history: RecordHistoryPage,
        }
        let Reply {
            record_history: page,
        } = self.request(Request::RecordHistory {
            tip,
            element,
            offset,
            scan_limit,
            limit,
        })?;
        let Some(end) = offset.checked_add(page.scan.scanned) else {
            return self.protocol_error("invalid editor record history cursor");
        };
        let maximum_end = offset
            .saturating_add(usize::from(scan_limit))
            .min(page.total_revisions);
        let rows = page.scan.rows.len();
        if page.tip != tip
            || page.element != element
            || page.offset != offset
            || page.total_revisions == 0
            || end > maximum_end
            || rows > page.scan.scanned
            || rows > usize::from(limit)
            || (rows < usize::from(limit) && end != maximum_end)
            || page.next_offset != (end < page.total_revisions).then_some(end)
        {
            return self.protocol_error("invalid editor record history page scope or cursor");
        }

        let mut revisions = BTreeSet::new();
        for row in &page.scan.rows {
            let mut parents = BTreeSet::new();
            if !revisions.insert(row.revision)
                || row.edges.is_empty()
                || row.edges.len() > MAX_MERGE_PARENTS
                || row
                    .edges
                    .iter()
                    .all(|edge| edge.change == RecordHistoryChange::Unchanged)
                || row.edges.iter().any(|edge| {
                    !parents.insert(edge.parent)
                        || edge
                            .parent
                            .is_some_and(|parent| revisions.contains(&parent))
                        || (edge.parent.is_none()
                            && (row.edges.len() != 1 || edge.before.is_some()))
                        || edge.change != RecordHistoryChange::between(edge.before, row.value)
                })
            {
                return self.protocol_error("invalid editor record history row");
            }
        }
        Ok(page)
    }
}
