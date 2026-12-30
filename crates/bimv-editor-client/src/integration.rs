// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Plan and inspect an exact integration before applying model changes.

use super::{DraftReceipt, EditorClient, Error, Request, Result, present_option};
use bimv_core::{
    ContentId, ElementId, TransactionId, WorkflowOperationId,
    adapter::{
        Clock, NeverCancelled, OperationContext, OperationLimits, RecordAddressRef, RecordRef,
        codec,
    },
    draft::blob_id,
};
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};

pub(super) const MAX_PREVIEW_ROWS: u16 = 100;
pub(super) const MAX_WORKSPACE_PAGE_ROWS: u16 = 16;
const WORKSPACE_PREFIX: &str = "workflow/editor/";

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct IntegrationWorkspace {
    pub genesis: ContentId,
    pub checkpoint: ContentId,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum IntegrationPhase {
    Active,
    Finalized,
    Cancelled,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
pub struct IntegrationState {
    pub phase: IntegrationPhase,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
pub struct IntegrationEndpoints {
    pub base: ContentId,
    pub ours: ContentId,
    pub theirs: ContentId,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct SavedIntegration {
    #[serde(flatten)]
    pub workspace: IntegrationWorkspace,
    pub workspace_branch: String,
    pub model_branch: String,
    pub state: IntegrationState,
    pub step: IntegrationEndpoints,
    pub retained_choices: usize,
    kind: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct IntegrationWorkspacePage {
    pub workspaces: Vec<SavedIntegration>,
    #[serde(deserialize_with = "present_option")]
    pub next_after: Option<String>,
}

pub(super) fn valid_workspace_cursor(name: &str, prefix: &str) -> bool {
    name.starts_with(prefix)
        && name.len() <= 128
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-/.".contains(&byte))
        && name.split('/').all(|part| !matches!(part, "" | "." | ".."))
}

impl SavedIntegration {
    fn matches_branch(&self, branch: &str) -> bool {
        self.kind == "integration"
            && self.model_branch == branch
            && self
                .workspace_branch
                .strip_prefix(WORKSPACE_PREFIX)
                .is_some_and(|id| id.parse::<WorkflowOperationId>().is_ok())
    }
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

/// A whole-record choice for a conflict displayed in the integration preview.
#[derive(Clone, Copy, Debug, Serialize)]
#[serde(tag = "take", rename_all = "snake_case")]
pub enum IntegrationChoice<'a> {
    Base,
    Ours,
    Theirs,
    Delete,
    Edited { value: &'a [u8] },
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct IntegrationCheckpoint {
    #[serde(flatten)]
    pub workspace: IntegrationWorkspace,
    pub workspace_receipt: DraftReceipt,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FinalizedIntegration {
    pub workspace: IntegrationWorkspace,
    pub model_receipt: DraftReceipt,
    pub workspace_receipt: DraftReceipt,
    pub edit_session_closed: bool,
}

#[derive(Deserialize)]
struct Finalized {
    #[serde(flatten)]
    checkpoint: IntegrationCheckpoint,
    model_receipt: DraftReceipt,
    outcome: String,
    semantically_validated: bool,
    verified_user_identity: bool,
    shared_admission: bool,
}

#[derive(Deserialize)]
pub(super) struct Workflow {
    #[serde(flatten)]
    workspace: IntegrationWorkspace,
    kind: String,
    model_branch: String,
    workspace_branch: String,
}

impl Workflow {
    pub(super) fn matches(
        &self,
        workspace: IntegrationWorkspace,
        model_branch: &str,
        kind: &str,
    ) -> bool {
        if self.workspace != workspace || self.kind != kind {
            return false;
        }
        if kind == "linear-replay" {
            return self
                .workspace_branch
                .strip_prefix("workflow/editor-replay/")
                .and_then(|id| id.parse::<WorkflowOperationId>().ok())
                .is_some_and(|id| self.model_branch == format!("workflow/candidate/{id}"));
        }
        self.model_branch == model_branch
    }
}

#[derive(Deserialize)]
pub(super) struct Preview {
    #[serde(flatten)]
    page: IntegrationPreview,
    workflow: Workflow,
}

impl Preview {
    pub(super) fn checked(
        self,
        workspace: IntegrationWorkspace,
        model_branch: &str,
        kind: &str,
        offset: usize,
        limit: u16,
    ) -> Option<IntegrationPreview> {
        let Self { page, workflow } = self;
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
        if !workflow.matches(workspace, model_branch, kind)
            || offset > page.total_rows
            || page.offset != offset
            || page.rows.len() != expected_rows
            || page.next_offset != next_offset
            || total != Some(page.total_rows)
        {
            return None;
        }
        Some(page)
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct WorkflowConflict {
    pub element: ElementId,
    pub namespace_hex: String,
    pub key_hex: String,
    pub conflict: String,
    pub choice_recorded: bool,
    #[serde(deserialize_with = "present_option")]
    pub base: Option<ContentId>,
    #[serde(deserialize_with = "present_option")]
    pub ours: Option<ContentId>,
    #[serde(deserialize_with = "present_option")]
    pub theirs: Option<ContentId>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct WorkflowConflictPage {
    pub conflicts: Vec<WorkflowConflict>,
    pub total_conflicts: usize,
    pub unresolved_conflicts: usize,
    pub truncated: bool,
    #[serde(deserialize_with = "present_option")]
    pub next_offset: Option<usize>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct WorkflowConflictAlternative {
    pub bytes: usize,
    #[serde(deserialize_with = "present_option")]
    pub value_hex: Option<String>,
    pub value_omitted: bool,
}

// Only bounded local work runs during reply verification, including on WASM.
struct ConflictClock;
impl Clock for ConflictClock {
    fn now(&self) -> std::time::Duration {
        std::time::Duration::ZERO
    }
}

fn decode_conflict_hex(text: &str, max_bytes: usize) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2)
        || text.len() / 2 > max_bytes
        || !text
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        return None;
    }
    text.as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok())
        .collect()
}

impl WorkflowConflictAlternative {
    fn matches_blob(
        &self,
        address: RecordAddressRef<'_>,
        expected: ContentId,
        cx: &mut OperationContext<'_>,
    ) -> bool {
        const INLINE_LIMIT: usize = 64 << 10;
        match &self.value_hex {
            Some(hex) => {
                !self.value_omitted
                    && self.bytes <= INLINE_LIMIT
                    && hex.len() == 2 * self.bytes
                    && decode_conflict_hex(hex, INLINE_LIMIT).is_some_and(|value| {
                        codec::encode_record(
                            RecordRef {
                                address,
                                value: &value,
                            },
                            cx,
                        )
                        .is_ok_and(|record| blob_id(&record) == expected)
                    })
            }
            None => self.value_omitted && self.bytes > INLINE_LIMIT,
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct WorkflowConflictValues {
    #[serde(flatten)]
    pub workspace: IntegrationWorkspace,
    pub namespace_hex: String,
    pub key_hex: String,
    pub conflict: String,
    #[serde(deserialize_with = "present_option")]
    pub base: Option<WorkflowConflictAlternative>,
    #[serde(deserialize_with = "present_option")]
    pub ours: Option<WorkflowConflictAlternative>,
    #[serde(deserialize_with = "present_option")]
    pub theirs: Option<WorkflowConflictAlternative>,
    semantically_validated: bool,
}

impl WorkflowConflictValues {
    pub(super) fn matches(&self, workspace: IntegrationWorkspace, row: &WorkflowConflict) -> bool {
        if self.workspace != workspace
            || self.namespace_hex != row.namespace_hex
            || self.key_hex != row.key_hex
            || self.conflict != row.conflict
            || self.semantically_validated
        {
            return false;
        }
        let limits = OperationLimits::default();
        let (Some(namespace), Some(key)) = (
            decode_conflict_hex(&row.namespace_hex, limits.max_namespace_bytes),
            decode_conflict_hex(&row.key_hex, limits.max_key_bytes),
        ) else {
            return false;
        };
        let address = RecordAddressRef {
            namespace: &namespace,
            key: &key,
        };
        let Ok(mut cx) = OperationContext::new(limits, &ConflictClock, &NeverCancelled) else {
            return false;
        };
        if !codec::record_id(address, &mut cx).is_ok_and(|element| element == row.element) {
            return false;
        }
        [
            (&self.base, row.base),
            (&self.ours, row.ours),
            (&self.theirs, row.theirs),
        ]
        .into_iter()
        .all(|(value, blob)| match (value, blob) {
            (Some(value), Some(blob)) => value.matches_blob(address, blob, &mut cx),
            (None, None) => true,
            _ => false,
        })
    }
}

#[derive(Deserialize)]
pub(super) struct Conflicts {
    workflow: Workflow,
    verification_scope: String,
    #[serde(flatten)]
    page: WorkflowConflictPage,
}

impl Conflicts {
    pub(super) fn checked(
        self,
        workspace: IntegrationWorkspace,
        branch: &str,
        kind: &str,
        offset: usize,
        limit: u16,
    ) -> Option<WorkflowConflictPage> {
        let Self {
            workflow,
            verification_scope,
            page,
        } = self;
        let remaining = page.total_conflicts.checked_sub(offset)?;
        let rows = remaining.min(usize::from(limit));
        let truncated = rows < remaining;
        let unresolved_in_page = page
            .conflicts
            .iter()
            .filter(|row| !row.choice_recorded)
            .count();
        let outside_page = page.total_conflicts - rows;
        if !workflow.matches(workspace, branch, kind)
            || verification_scope != "affected-records"
            || page.conflicts.len() != rows
            || page.unresolved_conflicts < unresolved_in_page
            || page.unresolved_conflicts > unresolved_in_page + outside_page
            || page.truncated != truncated
            || page.next_offset != (limit != 0 && truncated).then_some(offset + rows)
        {
            return None;
        }
        Some(page)
    }
}

#[derive(Deserialize)]
struct Reply<T> {
    integration: T,
    edit_session_closed: bool,
}

#[derive(Serialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub(super) enum Command<'a> {
    Start {
        operation: WorkflowOperationId,
        ours: ContentId,
        theirs: ContentId,
        #[serde(skip_serializing_if = "Option::is_none")]
        base: Option<ContentId>,
        transaction: TransactionId,
    },
    StartLocal {
        source_branch: &'a str,
        operation: WorkflowOperationId,
        ours: ContentId,
        theirs: ContentId,
        #[serde(skip_serializing_if = "Option::is_none")]
        base: Option<ContentId>,
        transaction: TransactionId,
    },
    Status {
        workspace: IntegrationWorkspace,
    },
    Conflicts {
        workspace: IntegrationWorkspace,
        offset: usize,
        limit: u16,
    },
    ConflictValues {
        workspace: IntegrationWorkspace,
        namespace_hex: &'a str,
        key_hex: &'a str,
    },
    Preview {
        workspace: IntegrationWorkspace,
        offset: usize,
        limit: u16,
    },
    Resolve {
        workspace: IntegrationWorkspace,
        namespace_hex: &'a str,
        key_hex: &'a str,
        choice: IntegrationChoice<'a>,
        transaction: TransactionId,
    },
    Finish {
        workspace: IntegrationWorkspace,
        model_transaction: TransactionId,
        workspace_transaction: TransactionId,
        message: &'a str,
        allow_unvalidated: bool,
    },
    Cancel {
        workspace: IntegrationWorkspace,
        transaction: TransactionId,
    },
}

impl<R: Read, W: Write> EditorClient<R, W> {
    /// Discover retained workspaces for this client's working branch.
    /// Continue with the returned cursor even when the page contains no workspaces.
    pub fn integration_workspaces(
        &mut self,
        after: Option<&str>,
        limit: u16,
    ) -> Result<IntegrationWorkspacePage> {
        if !self.integration_workspace_pages
            || !(1..=MAX_WORKSPACE_PAGE_ROWS).contains(&limit)
            || after.is_some_and(|name| !valid_workspace_cursor(name, WORKSPACE_PREFIX))
        {
            return Err(Error::Input(
                "editor workspace listing is unavailable or page request is invalid",
            ));
        }
        let page: IntegrationWorkspacePage =
            self.request(Request::IntegrationWorkspaces { after, limit })?;
        let mut previous = after;
        for row in &page.workspaces {
            let name = row.workspace_branch.as_str();
            if !row.matches_branch(&self.target.branch) || previous.is_some_and(|prev| name <= prev)
            {
                return self.protocol_error("invalid integration workspace row");
            }
            previous = Some(name);
        }
        if page.workspaces.len() > usize::from(limit)
            || page.next_after.as_deref().is_some_and(|next| {
                !valid_workspace_cursor(next, WORKSPACE_PREFIX)
                    || after.is_some_and(|after| next <= after)
                    || previous.is_some_and(|last| next < last)
            })
        {
            return self.protocol_error("invalid integration workspace pagination");
        }
        Ok(page)
    }

    /// Check the exact saved checkpoint, including terminal workspaces.
    pub fn integration_status(
        &mut self,
        workspace: IntegrationWorkspace,
    ) -> Result<SavedIntegration> {
        if !self.structured_integration {
            return Err(Error::Input("editor structured integration is unavailable"));
        }
        let reply: Reply<SavedIntegration> = self.request(Request::Integration {
            command: Command::Status { workspace },
        })?;
        if reply.edit_session_closed
            || reply.integration.workspace != workspace
            || !reply.integration.matches_branch(&self.target.branch)
        {
            return self.protocol_error("invalid integration workspace status");
        }
        Ok(reply.integration)
    }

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
        self.start_integration(
            Command::Start {
                operation,
                ours,
                theirs,
                base: None,
                transaction,
            },
            operation,
            None,
        )
    }

    /// Whether this connection can start an integration from another working branch.
    pub fn local_branch_integration_available(&self) -> bool {
        self.structured_integration && self.local_branch_integration
    }

    /// Start a local integration using the exact observed heads of both branches.
    /// Keep all arguments for an exact retry if the response is lost.
    pub fn start_local_integration(
        &mut self,
        source_branch: &str,
        operation: WorkflowOperationId,
        ours: ContentId,
        theirs: ContentId,
        transaction: TransactionId,
    ) -> Result<StartedIntegration> {
        if !self.local_branch_integration_available() {
            return Err(Error::Input(
                "editor local branch integration is unavailable",
            ));
        }
        self.start_integration(
            Command::StartLocal {
                source_branch,
                operation,
                ours,
                theirs,
                base: None,
                transaction,
            },
            operation,
            None,
        )
    }

    /// Whether the editor accepts an explicit common ancestor.
    pub fn explicit_integration_base_available(&self) -> bool {
        self.structured_integration && self.explicit_integration_base
    }

    /// Retain a received integration with the caller's exact common ancestor.
    pub fn start_received_integration_with_base(
        &mut self,
        operation: WorkflowOperationId,
        endpoints: IntegrationEndpoints,
        transaction: TransactionId,
    ) -> Result<StartedIntegration> {
        self.start_integration(
            Command::Start {
                operation,
                ours: endpoints.ours,
                theirs: endpoints.theirs,
                base: Some(endpoints.base),
                transaction,
            },
            operation,
            Some(endpoints.base),
        )
    }

    /// Start a local integration with the caller's exact common ancestor.
    pub fn start_local_integration_with_base(
        &mut self,
        source_branch: &str,
        operation: WorkflowOperationId,
        endpoints: IntegrationEndpoints,
        transaction: TransactionId,
    ) -> Result<StartedIntegration> {
        if !self.local_branch_integration_available() {
            return Err(Error::Input(
                "editor local branch integration is unavailable",
            ));
        }
        self.start_integration(
            Command::StartLocal {
                source_branch,
                operation,
                ours: endpoints.ours,
                theirs: endpoints.theirs,
                base: Some(endpoints.base),
                transaction,
            },
            operation,
            Some(endpoints.base),
        )
    }

    fn start_integration(
        &mut self,
        command: Command<'_>,
        operation: WorkflowOperationId,
        base: Option<ContentId>,
    ) -> Result<StartedIntegration> {
        if base.is_some() && !self.explicit_integration_base_available() {
            return Err(Error::Input(
                "editor explicit integration base is unavailable",
            ));
        }
        let reply: Reply<StartedIntegration> = self.request(Request::Integration { command })?;
        let started = reply.integration;
        if reply.edit_session_closed
            || started.workspace.genesis != started.workspace.checkpoint
            || started.workspace_branch != format!("workflow/editor/{operation}")
            || base.is_some_and(|expected| started.base != expected)
        {
            return self.protocol_error("invalid integration start receipt");
        }
        Ok(started)
    }

    /// Page only the conflicted records and their recorded-choice indicators.
    pub fn integration_conflicts(
        &mut self,
        workspace: IntegrationWorkspace,
        offset: usize,
        limit: u16,
    ) -> Result<WorkflowConflictPage> {
        if !self.structured_integration || limit > MAX_PREVIEW_ROWS {
            return Err(Error::Input(
                "editor integration conflicts are unavailable or the page size is invalid",
            ));
        }
        let reply: Reply<Conflicts> = self.request(Request::Integration {
            command: Command::Conflicts {
                workspace,
                offset,
                limit,
            },
        })?;
        if reply.edit_session_closed {
            return self.protocol_error("integration conflict listing closed the edit baseline");
        }
        let Some(page) =
            reply
                .integration
                .checked(workspace, &self.target.branch, "integration", offset, limit)
        else {
            return self.protocol_error("invalid integration conflict page");
        };
        Ok(page)
    }

    pub fn workflow_conflict_values_available(&self) -> bool {
        self.workflow_conflict_values
    }

    /// Read the exact displayed conflict alternatives without changing the workspace.
    pub fn integration_conflict_values(
        &mut self,
        workspace: IntegrationWorkspace,
        row: &WorkflowConflict,
    ) -> Result<WorkflowConflictValues> {
        if !self.structured_integration || !self.workflow_conflict_values_available() {
            return Err(Error::Input(
                "editor integration conflict values are unavailable",
            ));
        }
        let reply: Reply<WorkflowConflictValues> = self.request(Request::Integration {
            command: Command::ConflictValues {
                workspace,
                namespace_hex: &row.namespace_hex,
                key_hex: &row.key_hex,
            },
        })?;
        if reply.edit_session_closed || !reply.integration.matches(workspace, row) {
            return self.protocol_error("invalid integration conflict values");
        }
        Ok(reply.integration)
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
        if reply.edit_session_closed {
            return self.protocol_error("integration preview closed the edit baseline");
        }
        let Some(page) =
            reply
                .integration
                .checked(workspace, &self.target.branch, "integration", offset, limit)
        else {
            return self.protocol_error("invalid integration preview page");
        };
        Ok(page)
    }

    /// Record one explicit choice and return the checkpoint to use next.
    pub fn resolve_integration(
        &mut self,
        workspace: IntegrationWorkspace,
        row: &IntegrationPreviewRow,
        choice: IntegrationChoice<'_>,
        transaction: TransactionId,
    ) -> Result<IntegrationCheckpoint> {
        if row.conflict.is_none() {
            return Err(Error::Input("integration row does not describe a conflict"));
        }
        self.resolve_integration_address(
            workspace,
            &row.namespace_hex,
            &row.key_hex,
            choice,
            transaction,
        )
    }

    /// Record a choice directly from a conflict-only page.
    pub fn resolve_integration_conflict(
        &mut self,
        workspace: IntegrationWorkspace,
        row: &WorkflowConflict,
        choice: IntegrationChoice<'_>,
        transaction: TransactionId,
    ) -> Result<IntegrationCheckpoint> {
        self.resolve_integration_address(
            workspace,
            &row.namespace_hex,
            &row.key_hex,
            choice,
            transaction,
        )
    }

    fn resolve_integration_address(
        &mut self,
        workspace: IntegrationWorkspace,
        namespace_hex: &str,
        key_hex: &str,
        choice: IntegrationChoice<'_>,
        transaction: TransactionId,
    ) -> Result<IntegrationCheckpoint> {
        if matches!(choice, IntegrationChoice::Edited { value } if value.len() > 1 << 20) {
            return Err(Error::Input("edited integration value exceeds one MiB"));
        }
        self.integration_checkpoint(
            workspace,
            Command::Resolve {
                workspace,
                namespace_hex,
                key_hex,
                choice,
                transaction,
            },
        )
    }

    /// Retain the closed workspace and its choices without updating the model branch.
    pub fn cancel_integration(
        &mut self,
        workspace: IntegrationWorkspace,
        transaction: TransactionId,
    ) -> Result<IntegrationCheckpoint> {
        self.integration_checkpoint(
            workspace,
            Command::Cancel {
                workspace,
                transaction,
            },
        )
    }

    fn integration_checkpoint(
        &mut self,
        previous: IntegrationWorkspace,
        command: Command<'_>,
    ) -> Result<IntegrationCheckpoint> {
        if !self.structured_integration {
            return Err(Error::Input("editor structured integration is unavailable"));
        }
        let reply: Reply<IntegrationCheckpoint> = self.request(Request::Integration { command })?;
        let checkpoint = reply.integration;
        if reply.edit_session_closed
            || checkpoint.workspace.genesis != previous.genesis
            || checkpoint.workspace.checkpoint != checkpoint.workspace_receipt.revision
        {
            return self.protocol_error("invalid integration checkpoint receipt");
        }
        Ok(checkpoint)
    }

    /// Apply the exact selected checkpoint. Retain the same parameters for retries.
    pub fn finalize_integration(
        &mut self,
        workspace: IntegrationWorkspace,
        model_transaction: TransactionId,
        workspace_transaction: TransactionId,
        message: &str,
        allow_unvalidated: bool,
    ) -> Result<FinalizedIntegration> {
        if !self.structured_integration {
            return Err(Error::Input("editor structured integration is unavailable"));
        }
        if !allow_unvalidated {
            return Err(Error::Input(
                "integration requires explicit acceptance without semantic validation",
            ));
        }
        if self.pending.is_some() {
            return Err(Error::Input(
                "discard the prepared edit before finalizing integration",
            ));
        }
        let reply: Reply<Finalized> = self.request(Request::Integration {
            command: Command::Finish {
                workspace,
                model_transaction,
                workspace_transaction,
                message,
                allow_unvalidated,
            },
        })?;
        let finished = reply.integration;
        let checkpoint = finished.checkpoint;
        if finished.outcome != "finalized"
            || finished.semantically_validated
            || finished.verified_user_identity
            || finished.shared_admission
            || checkpoint.workspace.genesis != workspace.genesis
            || checkpoint.workspace.checkpoint != checkpoint.workspace_receipt.revision
            || (reply.edit_session_closed && finished.model_receipt.replayed)
        {
            return self.protocol_error("invalid integration finalization receipt");
        }
        Ok(FinalizedIntegration {
            workspace: checkpoint.workspace,
            model_receipt: finished.model_receipt,
            workspace_receipt: checkpoint.workspace_receipt,
            edit_session_closed: reply.edit_session_closed,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inline_conflict_payload_must_match_the_listed_record_commitment() {
        let address = RecordAddressRef {
            namespace: b"elements",
            key: b"wall",
        };
        let mut cx =
            OperationContext::new(OperationLimits::default(), &ConflictClock, &NeverCancelled)
                .unwrap();
        let value = RecordRef {
            address,
            value: b"wall",
        };
        let commitment = blob_id(&codec::encode_record(value, &mut cx).unwrap());
        let mut inline = WorkflowConflictAlternative {
            bytes: 4,
            value_hex: Some("77616c6c".into()),
            value_omitted: false,
        };
        assert!(inline.matches_blob(address, commitment, &mut cx));
        inline.value_hex = Some("77616c6d".into());
        assert!(!inline.matches_blob(address, commitment, &mut cx));
    }
}
