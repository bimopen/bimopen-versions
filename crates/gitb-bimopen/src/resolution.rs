// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Owned whole-record conflict choices for explicitly versioned edited workflows.
//!
//! These values are user input. Identity matching does not validate an envelope,
//! a combined model, references, geometry or the origin of a prepared plan.
use crate::{
    Error, RecordKey, Result,
    merge::{MergeKey, MergeResolution, ResolutionChoice},
};
use gitb_core::ContentId;
use serde::{Deserialize, Serialize};

/// Legacy alternatives retain their meaning. Edited bytes are the complete raw
/// native value, including the saved element envelope where applicable. An
/// empty resource is distinct from deletion.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum RecordResolutionChoice {
    Base,
    Ours,
    Theirs,
    Delete,
    Edited { key: RecordKey, raw: Vec<u8> },
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordResolution {
    pub conflict: ContentId,
    pub choice: RecordResolutionChoice,
}
impl RecordResolutionChoice {
    /// Borrow a legacy alternative without copying an edited payload.
    pub fn as_legacy(&self) -> Option<ResolutionChoice> {
        match self {
            Self::Base => Some(ResolutionChoice::Base),
            Self::Ours => Some(ResolutionChoice::Ours),
            Self::Theirs => Some(ResolutionChoice::Theirs),
            Self::Delete => Some(ResolutionChoice::Delete),
            Self::Edited { .. } => None,
        }
    }
    /// Logical owned payload bytes, excluding the enum/allocator overhead.
    /// Writers must additionally charge every retained copy and encoded buffer.
    pub fn owned_bytes(&self) -> Result<usize> {
        match self {
            Self::Edited { key, raw } => raw
                .len()
                .checked_add(match key {
                    RecordKey::Meta(s) => s.len(),
                    RecordKey::Blob(s) => s.len(),
                    _ => 0,
                })
                .ok_or(Error::Limit("edited resolution bytes")),
            _ => Ok(0),
        }
    }
}
impl From<MergeResolution> for RecordResolution {
    fn from(value: MergeResolution) -> Self {
        let choice = match value.choice {
            ResolutionChoice::Base => RecordResolutionChoice::Base,
            ResolutionChoice::Ours => RecordResolutionChoice::Ours,
            ResolutionChoice::Theirs => RecordResolutionChoice::Theirs,
            ResolutionChoice::Delete => RecordResolutionChoice::Delete,
        };
        Self {
            conflict: value.conflict,
            choice,
        }
    }
}
/// Check only the logical conflict's destination key. An element may move among
/// Element/Type/View tables while retaining its exact local numeric ID; every
/// other conflict must retain its exact namespace/key. Complete raw validation
/// and combined candidate checks remain mandatory at the private writer boundary.
pub fn validate_record_key(logical: &MergeKey, key: &RecordKey) -> Result<()> {
    let matches = match (logical, key) {
        (
            MergeKey::Element(expected),
            RecordKey::Element(id) | RecordKey::Type(id) | RecordKey::View(id),
        ) => expected == id,
        (MergeKey::Record(expected), actual) => expected == actual,
        _ => false,
    };
    if matches {
        Ok(())
    } else {
        Err(Error::Invalid("edited resolution changes logical identity"))
    }
}
