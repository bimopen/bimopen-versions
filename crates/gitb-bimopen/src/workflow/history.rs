// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Explicit bounded routing of historical integration and replay data.
//!
//! Each reader keeps its original codec, plan meaning and native validation.
//! Observations grant no preparation, authorship or publication evidence.
use super::{IntegrationInspection, IntegrationLimits, dag, edited, incremental};
pub use crate::rebase_driver::history::{
    LegacyRebaseDecision, LegacyRebaseInspection, inspect_rebase_at,
};
use crate::{Error, Result};
use gitb_core::{ContentId, Repository};

/// Reuse the broadest existing legacy limits rather than add another profile.
/// Readers retain their original scopes; profile 1 uses session.adapter and
/// its existing ancestry/workspace bounds. Discovery adds four bounded point
/// reads, at most 64 KiB of returned state bytes, outside typed-history counters.
pub type LegacyReadLimits = edited::EditedIntegrationLimits;

/// Original typed diagnostics, not a common serialized workflow format.
/// In particular profile-1 plan commitments must not be interpreted as delta
/// commitments, and native placement groups must not become generic addresses.
#[derive(Debug)]
pub enum LegacyIntegrationInspection {
    Complete(IntegrationInspection),
    Incremental(incremental::IncrementalIntegrationInspection),
    Dag(dag::DagIntegrationInspection),
    Edited(edited::EditedIntegrationInspection),
}
impl LegacyIntegrationInspection {
    pub fn profile(&self) -> u16 {
        match self {
            Self::Complete(_) => 1,
            Self::Incremental(_) => 2,
            Self::Dag(_) => 3,
            Self::Edited(_) => 4,
        }
    }
    pub fn workspace_head(&self) -> ContentId {
        match self {
            Self::Complete(value) => value.workspace_head,
            Self::Incremental(value) => value.workspace_head,
            Self::Dag(value) => value.workspace_head,
            Self::Edited(value) => value.workspace_head,
        }
    }
}

/// Read exactly the selected immutable workspace revision, even after its live
/// head advances. Native cold sessions still require their target branch name;
/// this does not synthesize absent declarations or recover missing source data.
/// Unknown, ambiguous or misplaced encodings refuse rather than fall back.
pub fn inspect_at(
    repository: &Repository,
    workspace: &str,
    revision: ContentId,
    limits: LegacyReadLimits,
) -> Result<LegacyIntegrationInspection> {
    // Reuse the core name validator; an absent live name does not erase history.
    match repository.head(workspace) {
        Ok(_) | Err(gitb_core::Error::BranchMissing(_)) => {}
        Err(error) => return Err(error.into()),
    }
    inspect_selected(repository, workspace, revision, limits)
}

/// Select the live head once, then inspect only that immutable revision.
/// Later live-head changes neither select another codec nor retarget the read.
pub fn inspect(
    repository: &Repository,
    workspace: &str,
    limits: LegacyReadLimits,
) -> Result<LegacyIntegrationInspection> {
    let revision = repository
        .head(workspace)?
        .ok_or(Error::Invalid("empty integration workspace"))?;
    inspect_selected(repository, workspace, revision, limits)
}
fn inspect_selected(
    repository: &Repository,
    workspace: &str,
    revision: ContentId,
    limits: LegacyReadLimits,
) -> Result<LegacyIntegrationInspection> {
    let capabilities = repository.local_draft_capabilities()?;
    let mut selected = None;
    for (profile, key, header, cap) in [
        (1, super::state_id(), super::HEADER, super::MAX_STATE),
        (
            2,
            incremental::state_id(),
            incremental::HEADER,
            incremental::MAX_STATE,
        ),
        (3, dag::state_id(), dag::HEADER, dag::MAX_STATE),
        (4, edited::state_id(), edited::HEADER, edited::MAX_STATE),
    ] {
        if let Some(bytes) = repository.value_bounded(revision, key, cap)? {
            if !bytes.starts_with(header) {
                return Err(Error::Invalid(
                    "unsupported or misplaced legacy integration state",
                ));
            }
            if selected.replace(profile).is_some() {
                return Err(Error::Invalid("ambiguous legacy integration state"));
            }
        }
    }
    let value = match selected {
        Some(1) => LegacyIntegrationInspection::Complete(super::inspect_at(
            repository,
            workspace,
            revision,
            IntegrationLimits {
                adapter: limits.session.adapter,
                max_ancestry: limits.max_ancestry,
                max_workspace_records: limits.max_workspace_records,
                max_workspace_bytes: limits.max_workspace_bytes,
            },
        )?),
        Some(2) => LegacyIntegrationInspection::Incremental(incremental::inspect_at(
            repository,
            workspace,
            revision,
            incremental::IncrementalIntegrationLimits {
                session: limits.session,
                preview: limits.preview,
                max_ancestry: limits.max_ancestry,
                max_workspace_records: limits.max_workspace_records,
                max_workspace_bytes: limits.max_workspace_bytes,
                max_history_bytes: limits.max_history_bytes,
            },
        )?),
        Some(3) => LegacyIntegrationInspection::Dag(dag::inspect_at(
            repository,
            workspace,
            revision,
            dag::DagIntegrationLimits {
                session: limits.session,
                preview: limits.preview,
                parents: limits.parents,
                max_ancestry: limits.max_ancestry,
                max_workspace_records: limits.max_workspace_records,
                max_workspace_bytes: limits.max_workspace_bytes,
                max_history_bytes: limits.max_history_bytes,
            },
        )?),
        Some(4) => LegacyIntegrationInspection::Edited(edited::inspect_at(
            repository, workspace, revision, limits,
        )?),
        _ => return Err(Error::Invalid("unsupported legacy integration workspace")),
    };
    repository.check_local_draft_capabilities(capabilities)?;
    Ok(value)
}
