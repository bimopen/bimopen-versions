// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Editor scope for guarded W-01 linear replay.

use super::branches::{Kind, kind};
use crate::workflow::{self as commands, ModelCache};
use bimv_core::{
    ContentId, Error, MaintenanceLimits, Repository, Result, TransactionId, WorkflowOperationId,
    adapter::{OperationContext, RecordAddressRef, merge::Choice},
    workflow::{
        Inputs, Onto, ReplayInputs, Roles, Selection, SourceRevisions, State,
        WorkflowWorkspaceDescription, WorkspaceAt,
    },
};
use serde::Deserialize;
use serde_json::{Value, json};

use bimv_core::workflow::EDITOR_REPLAY_PREFIX;

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Request {
    Start {
        operation: WorkflowOperationId,
        boundary: ContentId,
        source_tip: ContentId,
        onto: ContentId,
        onto_branch: Option<String>,
        transaction: TransactionId,
    },
    Status {
        workspace: Workspace,
    },
    Conflicts {
        workspace: Workspace,
        offset: usize,
        limit: u16,
    },
    ConflictValues {
        workspace: Workspace,
        namespace_hex: String,
        key_hex: String,
    },
    Preview {
        workspace: Workspace,
        offset: usize,
        limit: u16,
    },
    Resolve {
        workspace: Workspace,
        namespace_hex: String,
        key_hex: String,
        take: Take,
        transaction: TransactionId,
    },
    Finish {
        workspace: Workspace,
        model_transaction: TransactionId,
        workspace_transaction: TransactionId,
        message: String,
        allow_unvalidated: bool,
    },
    Publish {
        workspace: Workspace,
        event_transaction: TransactionId,
        workspace_transaction: TransactionId,
        allow_unvalidated: bool,
    },
    Cancel {
        workspace: Workspace,
        transaction: TransactionId,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Workspace {
    genesis: ContentId,
    checkpoint: ContentId,
}

#[derive(Deserialize)]
#[serde(tag = "take", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Take {
    Base,
    Ours,
    Theirs,
    Delete,
    Edited { value: Vec<u8> },
}

impl Take {
    fn selection(&self) -> Result<Selection<'_>> {
        Ok(Selection::Choose(match self {
            Self::Base => Choice::Base,
            Self::Ours => Choice::Ours,
            Self::Theirs => Choice::Theirs,
            Self::Delete => Choice::Delete,
            Self::Edited { value } => {
                if value.len() > commands::EDITED_BYTES {
                    return Err(Error::Limit("workflow edited value bytes"));
                }
                return Ok(Selection::Edited(value));
            }
        }))
    }
}

pub(super) struct Replay<'a> {
    pub repo: &'a Repository,
    pub branch: &'a str,
    pub limits: MaintenanceLimits,
    pub has_prepared_edit: bool,
}

pub(super) struct Response {
    pub result: Value,
    pub model_changed: bool,
}

pub(super) fn status(description: WorkflowWorkspaceDescription) -> Value {
    let source_branch = description.destination_branch.clone();
    let mut status = commands::status(description);
    status["source_branch"] = json!(source_branch);
    status
}

impl Replay<'_> {
    fn describe(
        &self,
        workspace: Workspace,
        cx: &mut OperationContext<'_>,
    ) -> Result<WorkflowWorkspaceDescription> {
        let description = self.repo.describe_workflow_workspace(
            WorkspaceAt {
                genesis: workspace.genesis,
                checkpoint: workspace.checkpoint,
            },
            self.limits,
            cx,
        )?;
        let operation = description
            .workspace_branch
            .strip_prefix(EDITOR_REPLAY_PREFIX)
            .and_then(|id| id.parse::<WorkflowOperationId>().ok());
        let scoped = operation.is_some_and(|operation| {
            description.destination_branch == self.branch
                && description.model_branch == format!("workflow/candidate/{operation}")
        });
        if !matches!(description.inspection.state, State::LinearReplay(_)) || !scoped {
            return Err(Error::Invalid(
                "workflow is outside this editor's replay scope".into(),
            ));
        }
        Ok(description)
    }

    pub(super) fn run(
        &self,
        request: Request,
        models: &mut ModelCache<'_>,
        cx: &mut OperationContext<'_>,
    ) -> Result<Response> {
        let mut model_changed = false;
        let result = match request {
            Request::Start {
                operation,
                boundary,
                source_tip,
                onto,
                onto_branch,
                transaction,
            } => {
                if let Some(branch) = onto_branch.as_deref() {
                    if kind(branch) != Kind::Working && kind(branch) != Kind::Received {
                        return Err(Error::Invalid(
                            "replay base must be a working or received branch".into(),
                        ));
                    }
                    if branch == self.branch {
                        return Err(Error::Invalid(
                            "replay base branch must differ from the edit branch".into(),
                        ));
                    }
                }
                let sources = self
                    .repo
                    .workflow_replay_sources(boundary, source_tip, cx)?;
                let candidate = format!("workflow/candidate/{operation}");
                let archive = format!("workflow/archive/{operation}");
                let workspace = format!("{EDITOR_REPLAY_PREFIX}{operation}");
                let onto = match onto_branch.as_deref() {
                    Some(branch) => Onto::Observed {
                        branch,
                        revision: onto,
                    },
                    None => Onto::Pinned(onto),
                };
                let receipt = commands::start_selected(
                    self.repo,
                    operation,
                    Roles::LinearReplay {
                        source: self.branch,
                        candidate: &candidate,
                        archive: &archive,
                        workspace: &workspace,
                    },
                    Inputs::LinearReplay(ReplayInputs {
                        boundary,
                        original_tip: source_tip,
                        onto,
                        sources: SourceRevisions::new(&sources),
                    }),
                    transaction,
                    self.limits,
                    cx,
                )?;
                json!({"genesis":receipt.revision,"checkpoint":receipt.revision,"workspace_receipt":receipt,
                    "workspace_branch":workspace,"candidate_branch":candidate,"archive_branch":archive,"source_revisions":sources.len()})
            }
            Request::Status { workspace } => status(self.describe(workspace, cx)?),
            Request::Conflicts {
                workspace,
                offset,
                limit,
            } => {
                let description = self.describe(workspace, cx)?;
                commands::conflicts(self.repo, description, limit, Some(offset), self.limits, cx)?
            }
            Request::ConflictValues {
                workspace,
                namespace_hex,
                key_hex,
            } => {
                let description = self.describe(workspace, cx)?;
                commands::conflict_values(
                    self.repo,
                    description.inspection.at,
                    &namespace_hex,
                    &key_hex,
                    self.limits,
                    cx,
                )?
            }
            Request::Preview {
                workspace,
                offset,
                limit,
            } => {
                let description = self.describe(workspace, cx)?;
                commands::preview(self.repo, description, offset, limit, self.limits, cx)?
            }
            Request::Resolve {
                workspace,
                namespace_hex,
                key_hex,
                take,
                transaction,
            } => {
                let namespace =
                    commands::from_hex(&namespace_hex, cx.limits().max_namespace_bytes)?;
                let key = commands::from_hex(&key_hex, cx.limits().max_key_bytes)?;
                let description = self.describe(workspace, cx)?;
                let receipt = commands::resolve(
                    self.repo,
                    &description,
                    RecordAddressRef {
                        namespace: &namespace,
                        key: &key,
                    },
                    take.selection()?,
                    transaction,
                    self.limits,
                    cx,
                )?;
                json!({"genesis":description.inspection.at.genesis,"checkpoint":receipt.revision,"workspace_receipt":receipt})
            }
            Request::Finish {
                workspace,
                model_transaction,
                workspace_transaction,
                message,
                allow_unvalidated,
            } => {
                if self.has_prepared_edit {
                    return Err(Error::Invalid(
                        "finish or discard the prepared edit before advancing replay".into(),
                    ));
                }
                if !allow_unvalidated {
                    return Err(Error::Invalid(
                        "replay step requires explicit acceptance without semantic validation"
                            .into(),
                    ));
                }
                let description = self.describe(workspace, cx)?;
                let finished = commands::finish(
                    models,
                    &description,
                    (model_transaction, workspace_transaction),
                    &message,
                    allow_unvalidated,
                    self.limits,
                    cx,
                )?;
                finished.result
            }
            Request::Publish {
                workspace,
                event_transaction,
                workspace_transaction,
                allow_unvalidated,
            } => {
                if self.has_prepared_edit {
                    return Err(Error::Invalid(
                        "finish or discard the prepared edit before publishing replay".into(),
                    ));
                }
                if !allow_unvalidated {
                    return Err(Error::Invalid("replay publication requires explicit acceptance without semantic validation".into()));
                }
                let at = self.describe(workspace, cx)?.inspection.at;
                let receipt = self.repo.publish_workflow_replay(
                    at,
                    event_transaction,
                    workspace_transaction,
                    allow_unvalidated,
                    self.limits,
                    cx,
                )?;
                model_changed = !receipt.workspace.replayed;
                json!({"genesis":at.genesis,"checkpoint":receipt.workspace.revision,"event":receipt.event,"state":commands::replay_state(receipt.state),"workspace_receipt":receipt.workspace})
            }
            Request::Cancel {
                workspace,
                transaction,
            } => {
                let at = self.describe(workspace, cx)?.inspection.at;
                let receipt = self
                    .repo
                    .cancel_workflow(at, transaction, self.limits, cx)?;
                json!({"genesis":at.genesis,"checkpoint":receipt.revision,"workspace_receipt":receipt})
            }
        };
        Ok(Response {
            result: commands::report(result),
            model_changed,
        })
    }
}
