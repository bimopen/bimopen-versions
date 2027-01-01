// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::{ProjectInventoryRevision, RevisionContent, RevisionEnvelope};
use crate::{ContentId, ProjectId, Result, TransactionId, codec};

/// A native revision reader that distinguishes record trees from inventories.
/// Repository profile and authorization checks are owned by the caller.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum StoredRevisionEnvelope {
    Model(RevisionEnvelope),
    Inventory(ProjectInventoryRevision),
}

impl StoredRevisionEnvelope {
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.get(3) == Some(&codec::PROJECT_REVISION) {
            ProjectInventoryRevision::decode_stored(bytes).map(Self::Inventory)
        } else {
            RevisionEnvelope::decode(bytes).map(Self::Model)
        }
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        match self {
            Self::Model(revision) => revision.encode(),
            Self::Inventory(revision) => revision.encode_stored(),
        }
    }

    pub fn project(&self) -> ProjectId {
        match self {
            Self::Model(revision) => revision.project(),
            Self::Inventory(revision) => revision.project,
        }
    }

    pub fn transaction(&self) -> TransactionId {
        match self {
            Self::Model(revision) => revision.transaction(),
            Self::Inventory(revision) => revision.transaction,
        }
    }

    pub fn request(&self) -> ContentId {
        match self {
            Self::Model(revision) => revision.request(),
            Self::Inventory(revision) => revision.request,
        }
    }

    pub fn parents(&self) -> &[ContentId] {
        match self {
            Self::Model(revision) => revision.parents(),
            Self::Inventory(revision) => &revision.parents,
        }
    }

    pub fn content(&self) -> RevisionContent {
        match self {
            Self::Model(revision) => revision.content(),
            Self::Inventory(revision) => revision.content(),
        }
    }
}
