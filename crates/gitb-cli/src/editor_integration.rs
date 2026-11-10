// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Editor scope for the existing persistent structured integration workflow.
use crate::workflow as commands;
use gitb_core::{
    ContentId, Error, MaintenanceLimits, Repository, Result, TransactionId, WorkflowOperationId,
    adapter::{OperationContext, RecordAddressRef, codec, merge::Choice},
    workflow::{
        self, Context, Endpoints, Inputs, Record, Roles, Selection, State,
        WorkflowWorkspaceDescription, WorkspaceAt,
    },
};
use serde::Deserialize;
use serde_json::{Value, json};

const PREFIX: &str = "workflow/editor/";

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Request {
    Start {
        operation: WorkflowOperationId,
        ours: ContentId,
        theirs: ContentId,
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
    Resolve {
        workspace: Workspace,
        namespace_hex: String,
        key_hex: String,
        choice: WireChoice,
        transaction: TransactionId,
    },
    Finish {
        workspace: Workspace,
        model_transaction: TransactionId,
        workspace_transaction: TransactionId,
        message: String,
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
pub(super) enum WireChoice {
    Base,
    Ours,
    Theirs,
    Delete,
    Edited { value: Vec<u8> },
}
impl WireChoice {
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

pub(super) struct Integration<'a> {
    pub repo: &'a Repository,
    pub branch: &'a str,
    pub limits: MaintenanceLimits,
    pub has_prepared_edit: bool,
}

pub(super) struct Response {
    pub result: Value,
    pub model_changed: bool,
}

impl Integration<'_> {
    fn describe(
        &self,
        workspace: Workspace,
        cx: &mut OperationContext<'_>,
    ) -> Result<WorkflowWorkspaceDescription> {
        let at = WorkspaceAt {
            genesis: workspace.genesis,
            checkpoint: workspace.checkpoint,
        };
        let description = self.repo.describe_workflow_workspace(at, self.limits, cx)?;
        if description.model_branch != self.branch
            || !matches!(description.inspection.state, State::Integration(_))
            || !description
                .workspace_branch
                .strip_prefix(PREFIX)
                .is_some_and(|id| id.parse::<WorkflowOperationId>().is_ok())
        {
            return Err(Error::Invalid(
                "workflow is outside this editor's integration scope".into(),
            ));
        }
        Ok(description)
    }

    fn start(
        &self,
        operation: WorkflowOperationId,
        ours: ContentId,
        theirs: ContentId,
        transaction: TransactionId,
        cx: &mut OperationContext<'_>,
    ) -> Result<Value> {
        if ours == theirs {
            return Err(Error::Invalid(
                "integration requires distinct revisions".into(),
            ));
        }
        let bases = self
            .repo
            .merge_bases(ours, theirs, commands::graph_limits(self.limits))?;
        let [base] = bases.value.as_slice() else {
            return Err(Error::Invalid(
                "integration requires one common merge base".into(),
            ));
        };
        let manifest = self
            .repo
            .value_bounded(ours, codec::manifest_id(), cx.remaining_metadata_bytes())?
            .ok_or_else(|| {
                Error::Invalid("integration target has no adapter declaration".into())
            })?;
        cx.charge_input(manifest.len())?;
        cx.charge_work(manifest.len())?;
        let declaration = ContentId::hash(&manifest);
        let source = format!("received/closure/{theirs}");
        let workspace = format!("{PREFIX}{operation}");
        let inputs = workflow::encode(
            Record::Inputs(Inputs::Integration(Endpoints {
                base: *base,
                ours,
                theirs,
            })),
            cx,
        )?;
        let context = workflow::encode(
            Record::Context(Context {
                project: self.repo.project(),
                operation,
                declaration,
                inputs: ContentId::hash(&inputs),
                roles: Roles::Integration {
                    target: self.branch,
                    source: &source,
                    workspace: &workspace,
                },
            }),
            cx,
        )?;
        let receipt = commands::start(self.repo, &context, &inputs, transaction, self.limits, cx)?;
        Ok(
            json!({"genesis":receipt.revision,"checkpoint":receipt.revision,
                  "workspace_branch":workspace,"base":base,"workspace_receipt":receipt}),
        )
    }

    pub(super) fn run(
        &self,
        request: Request,
        models: &mut commands::ModelCache<'_>,
        cx: &mut OperationContext<'_>,
    ) -> Result<Response> {
        let mut model_changed = false;
        let result = match request {
            Request::Start {
                operation,
                ours,
                theirs,
                transaction,
            } => self.start(operation, ours, theirs, transaction, cx)?,
            Request::Status { workspace } => commands::status(self.describe(workspace, cx)?),
            Request::Conflicts {
                workspace,
                offset,
                limit,
            } => {
                let description = self.describe(workspace, cx)?;
                commands::conflicts(models, description, limit, Some(offset), self.limits, cx)?
            }
            Request::Resolve {
                workspace,
                namespace_hex,
                key_hex,
                choice,
                transaction,
            } => {
                let namespace =
                    commands::from_hex(&namespace_hex, cx.limits().max_namespace_bytes)?;
                let key = commands::from_hex(&key_hex, cx.limits().max_key_bytes)?;
                let description = self.describe(workspace, cx)?;
                let receipt = commands::resolve(
                    models,
                    &description,
                    RecordAddressRef {
                        namespace: &namespace,
                        key: &key,
                    },
                    choice.selection()?,
                    transaction,
                    self.limits,
                    cx,
                )?;
                json!({"genesis":description.inspection.at.genesis,"checkpoint":receipt.revision,
                       "workspace_receipt":receipt})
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
                        "finish or discard the prepared edit before finalizing integration".into(),
                    ));
                }
                if !allow_unvalidated {
                    return Err(Error::Invalid(
                        "integration finalization requires explicit acceptance without semantic validation".into(),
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
                model_changed = finished.model_changed;
                finished.result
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
