// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Portable, bounded record history page data.

use crate::{ContentId, ElementId};
use serde::{Deserialize, Serialize};

pub const MAX_RECORD_HISTORY_SCAN: u16 = 1024;
pub const MAX_RECORD_HISTORY_ROWS: u16 = 128;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordHistoryChange {
    Added,
    Modified,
    Removed,
    Unchanged,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct RecordHistoryEdge {
    pub parent: Option<ContentId>,
    pub before: Option<ContentId>,
    pub change: RecordHistoryChange,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct RecordHistoryRow {
    pub revision: ContentId,
    pub value: Option<ContentId>,
    pub edges: Vec<RecordHistoryEdge>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct RecordHistoryScan {
    pub rows: Vec<RecordHistoryRow>,
    pub scanned: usize,
    pub revision_reads: usize,
    pub node_reads: usize,
    pub tree_steps: usize,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct RecordHistoryPage {
    pub tip: ContentId,
    pub element: ElementId,
    pub offset: usize,
    pub next_offset: Option<usize>,
    pub total_revisions: usize,
    #[serde(flatten)]
    pub scan: RecordHistoryScan,
}

impl RecordHistoryChange {
    pub fn between(before: Option<ContentId>, after: Option<ContentId>) -> Self {
        match (before, after) {
            (None, Some(_)) => Self::Added,
            (Some(_), None) => Self::Removed,
            (Some(left), Some(right)) if left != right => Self::Modified,
            _ => Self::Unchanged,
        }
    }
}
