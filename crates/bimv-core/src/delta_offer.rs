// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Portable wire type for an incremental model transfer offer.

use crate::{ContentId, ProjectId};
use serde::{Deserialize, Serialize};

pub const MAX_DELTA_BASE_CANDIDATES: usize = 256;

/// A recipient's revision hints. This is neither proof of possession nor
/// authorization to transmit data. The importer still verifies native closure.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeltaBaseOffer {
    pub version: u8,
    pub project: ProjectId,
    pub dag: bool,
    pub candidates: Vec<ContentId>,
}
