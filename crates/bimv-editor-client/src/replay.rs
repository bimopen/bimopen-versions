// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Guarded linear rebase over a retained editor workspace.

use super::{
    DraftReceipt, EditorClient, Error, IntegrationCheckpoint, IntegrationPreviewRow, Request,
    Result, WorkflowConflict, WorkflowConflictPage, WorkflowConflictValues,
    integration::{
        Conflicts, MAX_PREVIEW_ROWS, MAX_WORKSPACE_PAGE_ROWS, Preview, valid_workspace_cursor,
    },
    present_option,
};
use bimv_core::{ContentId, TransactionId, WorkflowOperationId};
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};

pub use super::{
    IntegrationChoice as ReplayChoice, IntegrationPreview as ReplayPreview,
    IntegrationWorkspace as ReplayWorkspace,
};

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct StartedReplay {
    #[serde(flatten)]
    pub workspace: ReplayWorkspace,
    pub workspace_branch: String,
    pub candidate_branch: String,
    pub archive_branch: String,
    pub source_revisions: usize,
}

const REPLAY_PREFIX: &str = "workflow/editor-replay/";

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct SavedReplay {
    #[serde(flatten)]
    pub workspace: ReplayWorkspace,
    pub workspace_branch: String,
    #[serde(rename = "model_branch")]
    pub candidate_branch: String,
    /// Absent when the owner predates source branch reporting.
    pub source_branch: Option<String>,
    pub state: ReplayState,
    kind: String,
}

impl SavedReplay {
    fn matches_branch(&self, branch: &str) -> bool {
        self.kind == "linear-replay"
            && self
                .source_branch
                .as_deref()
                .is_none_or(|source| source == branch)
            && self
                .workspace_branch
                .strip_prefix(REPLAY_PREFIX)
                .and_then(|id| id.parse::<WorkflowOperationId>().ok())
                .is_some_and(|id| self.candidate_branch == format!("workflow/candidate/{id}"))
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct ReplayWorkspacePage {
    pub workspaces: Vec<SavedReplay>,
    #[serde(deserialize_with = "present_option")]
    pub next_after: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ReplayPhase {
    Active,
    Ready,
    Published,
    Cancelled,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct ReplayState {
    pub phase: ReplayPhase,
    pub next_index: usize,
    pub mapped_tip: ContentId,
    pub mapping_digest: ContentId,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ReplayOutcome {
    Applied,
    Skipped,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct AdvancedReplay {
    #[serde(flatten)]
    pub checkpoint: IntegrationCheckpoint,
    pub outcome: ReplayOutcome,
    pub state: ReplayState,
    pub model_receipt: Option<DraftReceipt>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct PublishedReplay {
    #[serde(flatten)]
    pub checkpoint: IntegrationCheckpoint,
    pub event: ContentId,
    pub state: ReplayState,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayPublication {
    pub publication: PublishedReplay,
    pub edit_session_closed: bool,
}

#[derive(Deserialize)]
struct Reply<T> {
    replay: T,
    edit_session_closed: bool,
}

#[derive(Deserialize)]
struct LocalOutcome<T> {
    #[serde(flatten)]
    result: T,
    semantically_validated: bool,
    verified_user_identity: bool,
    shared_admission: bool,
}

impl<T> LocalOutcome<T> {
    fn unvalidated_local(&self) -> bool {
        !self.semantically_validated && !self.verified_user_identity && !self.shared_admission
    }
}

#[derive(Serialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub(super) enum Command<'a> {
    Start {
        operation: WorkflowOperationId,
        boundary: ContentId,
        source_tip: ContentId,
        onto: ContentId,
        onto_branch: Option<&'a str>,
        transaction: TransactionId,
    },
    Status {
        workspace: ReplayWorkspace,
    },
    Conflicts {
        workspace: ReplayWorkspace,
        offset: usize,
        limit: u16,
    },
    ConflictValues {
        workspace: ReplayWorkspace,
        namespace_hex: &'a str,
        key_hex: &'a str,
    },
    Preview {
        workspace: ReplayWorkspace,
        offset: usize,
        limit: u16,
    },
    Resolve {
        workspace: ReplayWorkspace,
        namespace_hex: &'a str,
        key_hex: &'a str,
        take: ReplayChoice<'a>,
        transaction: TransactionId,
    },
    Finish {
        workspace: ReplayWorkspace,
        model_transaction: TransactionId,
        workspace_transaction: TransactionId,
        message: &'a str,
        allow_unvalidated: bool,
    },
    Publish {
        workspace: ReplayWorkspace,
        event_transaction: TransactionId,
        workspace_transaction: TransactionId,
        allow_unvalidated: bool,
    },
    Cancel {
        workspace: ReplayWorkspace,
        transaction: TransactionId,
    },
}

impl<R: Read, W: Write> EditorClient<R, W> {
    /// Select a linear source range. With a branch name, its onto tip is guarded.
    pub fn start_replay(
        &mut self,
        operation: WorkflowOperationId,
        boundary: ContentId,
        source_tip: ContentId,
        onto: ContentId,
        onto_branch: Option<&str>,
        transaction: TransactionId,
    ) -> Result<StartedReplay> {
        let reply: Reply<StartedReplay> = self.replay_request(Command::Start {
            operation,
            boundary,
            source_tip,
            onto,
            onto_branch,
            transaction,
        })?;
        let started = reply.replay;
        if reply.edit_session_closed
            || started.workspace.genesis != started.workspace.checkpoint
            || started.workspace_branch != format!("workflow/editor-replay/{operation}")
            || started.candidate_branch != format!("workflow/candidate/{operation}")
            || started.archive_branch != format!("workflow/archive/{operation}")
            || started.source_revisions == 0
        {
            return self.protocol_error("invalid replay start receipt");
        }
        Ok(started)
    }

    /// Discover retained rebase workspaces for the configured working branch.
    pub fn replay_workspaces(
        &mut self,
        after: Option<&str>,
        limit: u16,
    ) -> Result<ReplayWorkspacePage> {
        if !self.replay_workspace_pages
            || !(1..=MAX_WORKSPACE_PAGE_ROWS).contains(&limit)
            || after.is_some_and(|cursor| !valid_workspace_cursor(cursor, REPLAY_PREFIX))
        {
            return Err(Error::Input(
                "editor replay listing is unavailable or page request is invalid",
            ));
        }
        let page: ReplayWorkspacePage = self.request(Request::ReplayWorkspaces { after, limit })?;
        let mut previous = after;
        for row in &page.workspaces {
            let name = row.workspace_branch.as_str();
            if !row.matches_branch(&self.target.branch) || previous.is_some_and(|prev| name <= prev)
            {
                return self.protocol_error("invalid replay workspace row");
            }
            previous = Some(name);
        }
        if page.workspaces.len() > usize::from(limit)
            || page.next_after.as_deref().is_some_and(|next| {
                !valid_workspace_cursor(next, REPLAY_PREFIX)
                    || after.is_some_and(|after| next <= after)
                    || previous.is_some_and(|last| next < last)
            })
        {
            return self.protocol_error("invalid replay workspace pagination");
        }
        Ok(page)
    }

    pub fn replay_status(&mut self, workspace: ReplayWorkspace) -> Result<ReplayState> {
        let reply: Reply<SavedReplay> = self.replay_request(Command::Status { workspace })?;
        if reply.edit_session_closed
            || reply.replay.workspace != workspace
            || !reply.replay.matches_branch(&self.target.branch)
        {
            return self.protocol_error("invalid replay workspace status");
        }
        Ok(reply.replay.state)
    }

    /// Read the exact displayed conflict alternatives without changing the workspace.
    pub fn replay_conflict_values(
        &mut self,
        workspace: ReplayWorkspace,
        row: &WorkflowConflict,
    ) -> Result<WorkflowConflictValues> {
        if !self.workflow_conflict_values_available() {
            return Err(Error::Input(
                "editor replay conflict values are unavailable",
            ));
        }
        let reply: Reply<WorkflowConflictValues> =
            self.replay_request(Command::ConflictValues {
                workspace,
                namespace_hex: &row.namespace_hex,
                key_hex: &row.key_hex,
            })?;
        if reply.edit_session_closed || !reply.replay.matches(workspace, row) {
            return self.protocol_error("invalid replay conflict values");
        }
        Ok(reply.replay)
    }

    /// Page only the conflicted records of the current replay step.
    pub fn replay_conflicts(
        &mut self,
        workspace: ReplayWorkspace,
        offset: usize,
        limit: u16,
    ) -> Result<WorkflowConflictPage> {
        if limit > MAX_PREVIEW_ROWS {
            return Err(Error::Input("invalid replay conflict page size"));
        }
        let reply: Reply<Conflicts> = self.replay_request(Command::Conflicts {
            workspace,
            offset,
            limit,
        })?;
        if reply.edit_session_closed {
            return self.protocol_error("replay conflict listing closed the edit baseline");
        }
        let Some(page) = reply.replay.checked(
            workspace,
            &self.target.branch,
            "linear-replay",
            offset,
            limit,
        ) else {
            return self.protocol_error("invalid replay conflict page");
        };
        Ok(page)
    }

    pub fn replay_preview(
        &mut self,
        workspace: ReplayWorkspace,
        offset: usize,
        limit: u16,
    ) -> Result<ReplayPreview> {
        if limit > MAX_PREVIEW_ROWS {
            return Err(Error::Input("invalid replay preview page size"));
        }
        let reply: Reply<Preview> = self.replay_request(Command::Preview {
            workspace,
            offset,
            limit,
        })?;
        if reply.edit_session_closed {
            return self.protocol_error("replay preview closed the edit baseline");
        }
        let Some(page) = reply.replay.checked(
            workspace,
            &self.target.branch,
            "linear-replay",
            offset,
            limit,
        ) else {
            return self.protocol_error("invalid replay preview page");
        };
        Ok(page)
    }

    pub fn resolve_replay(
        &mut self,
        workspace: ReplayWorkspace,
        row: &IntegrationPreviewRow,
        take: ReplayChoice<'_>,
        transaction: TransactionId,
    ) -> Result<IntegrationCheckpoint> {
        if row.conflict.is_none() {
            return Err(Error::Input("replay row does not describe a conflict"));
        }
        self.resolve_replay_address(
            workspace,
            &row.namespace_hex,
            &row.key_hex,
            take,
            transaction,
        )
    }

    /// Record a choice directly from a conflict-only page.
    pub fn resolve_replay_conflict(
        &mut self,
        workspace: ReplayWorkspace,
        row: &WorkflowConflict,
        take: ReplayChoice<'_>,
        transaction: TransactionId,
    ) -> Result<IntegrationCheckpoint> {
        self.resolve_replay_address(
            workspace,
            &row.namespace_hex,
            &row.key_hex,
            take,
            transaction,
        )
    }

    fn resolve_replay_address(
        &mut self,
        workspace: ReplayWorkspace,
        namespace_hex: &str,
        key_hex: &str,
        take: ReplayChoice<'_>,
        transaction: TransactionId,
    ) -> Result<IntegrationCheckpoint> {
        if matches!(take, ReplayChoice::Edited { value } if value.len() > 1 << 20) {
            return Err(Error::Input("edited replay value exceeds one MiB"));
        }
        self.replay_checkpoint(
            workspace,
            Command::Resolve {
                workspace,
                namespace_hex,
                key_hex,
                take,
                transaction,
            },
        )
    }

    pub fn cancel_replay(
        &mut self,
        workspace: ReplayWorkspace,
        transaction: TransactionId,
    ) -> Result<IntegrationCheckpoint> {
        self.replay_checkpoint(
            workspace,
            Command::Cancel {
                workspace,
                transaction,
            },
        )
    }

    /// Apply or skip one checked step on the candidate branch.
    pub fn advance_replay(
        &mut self,
        workspace: ReplayWorkspace,
        model_transaction: TransactionId,
        workspace_transaction: TransactionId,
        message: &str,
        allow_unvalidated: bool,
    ) -> Result<AdvancedReplay> {
        self.check_replay_confirmation(allow_unvalidated)?;
        let reply: Reply<LocalOutcome<AdvancedReplay>> = self.replay_request(Command::Finish {
            workspace,
            model_transaction,
            workspace_transaction,
            message,
            allow_unvalidated,
        })?;
        let unvalidated = reply.replay.unvalidated_local();
        let advanced = reply.replay.result;
        if !unvalidated
            || reply.edit_session_closed
            || !check_checkpoint(&advanced.checkpoint, workspace)
            || !matches!(
                advanced.state.phase,
                ReplayPhase::Active | ReplayPhase::Ready
            )
            || advanced.model_receipt.is_some() != (advanced.outcome == ReplayOutcome::Applied)
            || advanced
                .model_receipt
                .as_ref()
                .is_some_and(|receipt| receipt.revision != advanced.state.mapped_tip)
        {
            return self.protocol_error("invalid replay step receipt");
        }
        Ok(advanced)
    }

    /// Publish the selected ready checkpoint and return the new working baseline.
    pub fn publish_replay(
        &mut self,
        workspace: ReplayWorkspace,
        event_transaction: TransactionId,
        workspace_transaction: TransactionId,
        allow_unvalidated: bool,
    ) -> Result<ReplayPublication> {
        self.check_replay_confirmation(allow_unvalidated)?;
        let reply: Reply<LocalOutcome<PublishedReplay>> =
            self.replay_request(Command::Publish {
                workspace,
                event_transaction,
                workspace_transaction,
                allow_unvalidated,
            })?;
        let unvalidated = reply.replay.unvalidated_local();
        let publication = reply.replay.result;
        if !unvalidated
            || !check_checkpoint(&publication.checkpoint, workspace)
            || publication.state.phase != ReplayPhase::Published
            || (reply.edit_session_closed && publication.checkpoint.workspace_receipt.replayed)
        {
            return self.protocol_error("invalid replay publication receipt");
        }
        Ok(ReplayPublication {
            publication,
            edit_session_closed: reply.edit_session_closed,
        })
    }

    fn replay_checkpoint(
        &mut self,
        workspace: ReplayWorkspace,
        command: Command<'_>,
    ) -> Result<IntegrationCheckpoint> {
        let reply: Reply<IntegrationCheckpoint> = self.replay_request(command)?;
        if reply.edit_session_closed || !check_checkpoint(&reply.replay, workspace) {
            return self.protocol_error("invalid replay checkpoint receipt");
        }
        Ok(reply.replay)
    }

    fn check_replay_confirmation(&self, allow_unvalidated: bool) -> Result<()> {
        if !allow_unvalidated {
            return Err(Error::Input(
                "replay requires explicit acceptance without semantic validation",
            ));
        }
        if self.pending.is_some() {
            return Err(Error::Input(
                "discard the prepared edit before applying replay",
            ));
        }
        Ok(())
    }

    fn replay_request<T: serde::de::DeserializeOwned>(
        &mut self,
        command: Command<'_>,
    ) -> Result<Reply<T>> {
        if !self.structured_replay {
            return Err(Error::Input("editor structured replay is unavailable"));
        }
        self.request(Request::Replay { command })
    }
}

fn check_checkpoint(checkpoint: &IntegrationCheckpoint, previous: ReplayWorkspace) -> bool {
    checkpoint.workspace.genesis == previous.genesis
        && checkpoint.workspace.checkpoint == checkpoint.workspace_receipt.revision
}
