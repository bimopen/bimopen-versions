// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Portable request selection and preview data for whole-record compensation.

use crate::{ContentId, ElementId, revision_graph::GraphReport, tree::ChangeReport};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RevertSelection {
    pub revision: ContentId,
    pub expected_head: ContentId,
    /// One-based parent number, required only for a merge revision.
    pub mainline: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RevertStatus {
    Apply,
    AlreadyRestored,
    Conflict,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct RevertRecord {
    pub element: ElementId,
    pub before_revision: Option<ContentId>,
    pub after_revision: Option<ContentId>,
    pub at_expected_head: Option<ContentId>,
    pub status: RevertStatus,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RevertPlan {
    #[serde(flatten)]
    pub selection: RevertSelection,
    pub parent: Option<ContentId>,
    pub records: Vec<RevertRecord>,
    pub graph: GraphReport,
    pub comparison: ChangeReport,
    pub semantically_validated: bool,
}
