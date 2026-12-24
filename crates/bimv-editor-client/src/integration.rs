// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Plan and inspect an exact integration before applying model changes.

use super::{EditorClient, Error, Request, Result, present_option};
use bimv_core::{ContentId, ElementId, TransactionId, WorkflowOperationId};
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};

const MAX_PREVIEW_ROWS: u16 = 100;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct IntegrationWorkspace {
    pub genesis: ContentId,
    pub checkpoint: ContentId,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct StartedIntegration {
    #[serde(flatten)]
    pub workspace: IntegrationWorkspace,
    pub workspace_branch: String,
    pub base: ContentId,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct IntegrationPreviewRow {
    pub element: ElementId,
    pub namespace_hex: String,
    pub key_hex: String,
    pub base: Option<ContentId>,
    pub ours: Option<ContentId>,
    pub theirs: Option<ContentId>,
    pub after: Option<ContentId>,
    pub selection: String,
    pub choice: Option<String>,
    pub change: String,
    pub conflict: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct IntegrationPreviewCounts {
    pub added: usize,
    pub modified: usize,
    pub removed: usize,
    pub unchanged: usize,
    pub unresolved: usize,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct IntegrationPreview {
    pub offset: usize,
    pub total_rows: usize,
    pub counts: IntegrationPreviewCounts,
    pub rows: Vec<IntegrationPreviewRow>,
    #[serde(deserialize_with = "present_option")]
    pub next_offset: Option<usize>,
}

#[derive(Deserialize)]
struct Workflow {
    #[serde(flatten)]
    workspace: IntegrationWorkspace,
    kind: String,
    model_branch: String,
}

#[derive(Deserialize)]
struct Preview {
    #[serde(flatten)]
    page: IntegrationPreview,
    workflow: Workflow,
}

#[derive(Deserialize)]
struct Reply<T> {
    integration: T,
    edit_session_closed: bool,
}

#[derive(Serialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub(super) enum Command {
    Start {
        operation: WorkflowOperationId,
        ours: ContentId,
        theirs: ContentId,
        transaction: TransactionId,
    },
    Preview {
        workspace: IntegrationWorkspace,
        offset: usize,
        limit: u16,
    },
}

impl<R: Read, W: Write> EditorClient<R, W> {
    /// Retain a plan for integrating the exact received revision into the working branch.
    pub fn start_received_integration(
        &mut self,
        operation: WorkflowOperationId,
        ours: ContentId,
        theirs: ContentId,
        transaction: TransactionId,
    ) -> Result<StartedIntegration> {
        if !self.structured_integration {
            return Err(Error::Input("editor structured integration is unavailable"));
        }
        let reply: Reply<StartedIntegration> = self.request(Request::Integration {
            command: Command::Start {
                operation,
                ours,
                theirs,
                transaction,
            },
        })?;
        let started = reply.integration;
        if reply.edit_session_closed
            || started.workspace.genesis != started.workspace.checkpoint
            || started.workspace_branch != format!("workflow/editor/{operation}")
        {
            return self.protocol_error("invalid integration start receipt");
        }
        Ok(started)
    }

    /// Inspect record changes and unresolved conflicts at an exact workspace checkpoint.
    pub fn integration_preview(
        &mut self,
        workspace: IntegrationWorkspace,
        offset: usize,
        limit: u16,
    ) -> Result<IntegrationPreview> {
        if !self.integration_preview || limit > MAX_PREVIEW_ROWS {
            return Err(Error::Input(
                "editor integration preview is unavailable or page size is invalid",
            ));
        }
        let reply: Reply<Preview> = self.request(Request::Integration {
            command: Command::Preview {
                workspace,
                offset,
                limit,
            },
        })?;
        let Preview { page, workflow } = reply.integration;
        let expected_rows = page
            .total_rows
            .saturating_sub(offset)
            .min(usize::from(limit));
        let next_offset = offset
            .checked_add(expected_rows)
            .filter(|&end| limit != 0 && end < page.total_rows);
        let counts = &page.counts;
        let total = [
            counts.added,
            counts.modified,
            counts.removed,
            counts.unchanged,
            counts.unresolved,
        ]
        .into_iter()
        .try_fold(0_usize, usize::checked_add);
        if reply.edit_session_closed
            || workflow.kind != "integration"
            || workflow.workspace != workspace
            || workflow.model_branch != self.target.branch
            || offset > page.total_rows
            || page.offset != offset
            || page.rows.len() != expected_rows
            || page.next_offset != next_offset
            || total != Some(page.total_rows)
        {
            return self.protocol_error("invalid integration preview page");
        }
        Ok(page)
    }
}
