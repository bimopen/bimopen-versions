// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Conservative local compensation against immutable record identities.

use crate::{
    Change, CommitRequest, ContentId, ElementId, Error, LocalDraftCapabilities, Receipt,
    Repository, Result, TransactionId, codec,
    merge_store::{self, NativeGraph},
    record_read::BoundedReadObjects,
    repository::{META, OBJECTS},
    revision_graph::{self, GraphLimits, GraphReport},
    schema::{self, Profile},
    tree::{self, ChangeLimits, ChangeReport},
};
use serde::{Deserialize, Serialize};
use std::time::Instant;

#[derive(Clone, Copy, Debug, Default)]
pub struct RevertLimits {
    pub graph: GraphLimits,
    pub comparison: ChangeLimits,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RevertSelection {
    pub revision: ContentId,
    pub expected_head: ContentId,
    /// One-based parent number, required only for a merge revision.
    pub mainline: Option<usize>,
}

#[derive(Clone, Debug)]
pub struct RevertRequest {
    pub selection: RevertSelection,
    pub branch: String,
    pub transaction: TransactionId,
    pub message: String,
    pub allow_unvalidated: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RevertStatus {
    Apply,
    AlreadyRestored,
    Conflict,
}

#[derive(Clone, Copy, Debug, Serialize)]
pub struct RevertRecord {
    pub element: ElementId,
    pub before_revision: Option<ContentId>,
    pub after_revision: Option<ContentId>,
    pub at_expected_head: Option<ContentId>,
    pub status: RevertStatus,
}

#[derive(Clone, Debug, Serialize)]
pub struct RevertPlan {
    #[serde(flatten)]
    pub selection: RevertSelection,
    pub parent: Option<ContentId>,
    pub records: Vec<RevertRecord>,
    pub graph: GraphReport,
    pub comparison: ChangeReport,
    pub semantically_validated: bool,
}

/// A checked compensation plan retained by the same native repository owner.
/// The exposed preview cannot be edited into new publication evidence.
pub struct PreparedLocalRevert<'repo> {
    repository: &'repo Repository,
    capabilities: LocalDraftCapabilities,
    plan: RevertPlan,
}

impl PreparedLocalRevert<'_> {
    pub fn plan(&self) -> &RevertPlan {
        &self.plan
    }
}

fn check_request(request: &RevertRequest) -> Result<()> {
    if !request.allow_unvalidated {
        return Err(Error::Invalid(
            "revert requires explicit acceptance of an unvalidated result".into(),
        ));
    }
    crate::draft::branch_name(&request.branch)
}

impl Repository {
    /// Preview whole-record compensation at an exact historical head.
    /// This compares touched records and verifies ancestry, without a complete
    /// model-closure scan or adapter validation. It does not read a branch ref.
    pub fn plan_local_revert(
        &self,
        selection: RevertSelection,
        mut limits: RevertLimits,
    ) -> Result<RevertPlan> {
        let start = Instant::now();
        let tx = self.db.begin_read()?;
        let profile = schema::read_profile(&tx)?;
        if profile.base() != Profile::Draft {
            return Err(Error::Invalid(
                "revert requires the LocalDraft profile".into(),
            ));
        }
        merge_store::project(&tx.open_table(META)?, self)?;
        let dag = profile.has_dag();
        let objects = tx.open_table(OBJECTS)?;
        let revision = merge_store::envelope(&objects, selection.revision, dag)?;
        let parent = match (revision.is_merge(), selection.mainline) {
            (false, None) => revision.first_parent(),
            (true, Some(index)) => Some(
                index
                    .checked_sub(1)
                    .and_then(|index| revision.parents().get(index))
                    .copied()
                    .ok_or_else(|| {
                        Error::Invalid("revert mainline is outside the merge parent list".into())
                    })?,
            ),
            (true, None) => {
                return Err(Error::Invalid(
                    "reverting a merge requires an explicit mainline".into(),
                ));
            }
            (false, Some(_)) => {
                return Err(Error::Invalid(
                    "revert mainline applies only to merge revisions".into(),
                ));
            }
        };
        let graph = revision_graph::is_ancestor(
            &mut NativeGraph {
                table: tx.open_table(OBJECTS)?,
                dag,
                started: start,
            },
            self.project(),
            selection.revision,
            selection.expected_head,
            limits.graph,
        )?;
        if !graph.value {
            return Err(Error::Invalid(
                "reverted revision is not an ancestor of the expected head".into(),
            ));
        }
        // The graph pass checked these exact revision IDs in the same snapshot.
        let before = parent
            .map(|id| merge_store::envelope(&objects, id, dag))
            .transpose()?;
        let current = merge_store::envelope(&objects, selection.expected_head, dag)?.root();
        let mut tree = BoundedReadObjects {
            table: objects,
            max_value_bytes: 0,
        };
        let mut records = Vec::new();
        limits.comparison.max_changes = limits.comparison.max_changes.min(self.limits.max_changes);
        let comparison = tree::visit_changes_preflight(
            &mut tree,
            before.as_ref().and_then(|parent| parent.root()),
            revision.root(),
            limits.comparison,
            |store, event| {
                if start.elapsed() >= limits.graph.max_duration {
                    return Err(Error::Limit("revert planning duration"));
                }
                let tree::ChangeEvent::Changed {
                    element,
                    before,
                    after,
                } = event
                else {
                    return Ok(());
                };
                let at_expected_head = if current == revision.root() {
                    after
                } else {
                    tree::get(store, current, element)?
                };
                let status = if at_expected_head == after {
                    RevertStatus::Apply
                } else if at_expected_head == before {
                    RevertStatus::AlreadyRestored
                } else {
                    RevertStatus::Conflict
                };
                records.push(RevertRecord {
                    element,
                    before_revision: before,
                    after_revision: after,
                    at_expected_head,
                    status,
                });
                Ok(())
            },
        )?;
        Ok(RevertPlan {
            selection,
            parent,
            records,
            graph: graph.report,
            comparison,
            semantically_validated: false,
        })
    }

    /// Commit the inverse at the exact expected head. A conflict aborts the
    /// whole operation. An exact retry returns the original draft receipt.
    pub fn revert_local_draft(
        &self,
        request: &RevertRequest,
        limits: RevertLimits,
    ) -> Result<Receipt> {
        check_request(request)?;
        let prepared = self.prepare_local_revert(request.selection, limits)?;
        self.write_prepared_revert(request, &prepared)
    }

    /// Retain one exact checked plan for preview and subsequent local apply.
    pub fn prepare_local_revert(
        &self,
        selection: RevertSelection,
        limits: RevertLimits,
    ) -> Result<PreparedLocalRevert<'_>> {
        let capabilities = self.local_draft_capabilities()?;
        let plan = self.plan_local_revert(selection, limits)?;
        self.check_local_draft_capabilities(capabilities)?;
        Ok(PreparedLocalRevert {
            repository: self,
            capabilities,
            plan,
        })
    }

    /// Reuse the exact preview while checking the live format, branch and
    /// record preimages under the native writer. Replayed success keeps later heads.
    pub fn apply_prepared_local_revert(
        &self,
        request: &RevertRequest,
        prepared: &PreparedLocalRevert<'_>,
    ) -> Result<Receipt> {
        check_request(request)?;
        if !std::ptr::eq(self, prepared.repository) || request.selection != prepared.plan.selection
        {
            return Err(Error::Invalid(
                "prepared revert belongs to another repository or selection".into(),
            ));
        }
        self.write_prepared_revert(request, prepared)
    }

    fn write_prepared_revert(
        &self,
        request: &RevertRequest,
        prepared: &PreparedLocalRevert<'_>,
    ) -> Result<Receipt> {
        let plan = prepared.plan();
        if let Some(conflict) = plan
            .records
            .iter()
            .find(|record| record.status == RevertStatus::Conflict)
        {
            return Err(Error::Precondition(format!(
                "revert conflict at {}; inspect the revert preview",
                conflict.element
            )));
        }
        let mut message = format!("Revert {}", request.selection.revision);
        if let Some(mainline) = request.selection.mainline {
            message.push_str(&format!(
                "\n\nMainline {mainline}: {}",
                plan.parent.expect("checked merge mainline")
            ));
        }
        if !request.message.is_empty() {
            if request
                .message
                .len()
                .saturating_add(message.len())
                .saturating_add(2)
                > self.limits.max_message_bytes
            {
                return Err(Error::Limit("message bytes"));
            }
            message.push_str("\n\n");
            message.push_str(&request.message);
        }
        let mut changes = Vec::new();
        let mut remaining = self.limits.max_commit_bytes;
        {
            let tx = self.db.begin_read()?;
            prepared
                .capabilities
                .check(self.project(), schema::read_profile(&tx)?)?;
            merge_store::project(&tx.open_table(META)?, self)?;
            let objects = tx.open_table(OBJECTS)?;
            for record in plan
                .records
                .iter()
                .filter(|record| record.status == RevertStatus::Apply)
            {
                let value = record
                    .before_revision
                    .map(|id| {
                        let row = objects
                            .get(id.as_bytes().as_slice())?
                            .ok_or(Error::Missing(id))?;
                        let bytes = row.value();
                        codec::Reader::new(bytes, codec::BLOB)?;
                        let value = &bytes[4..];
                        if value.len() > self.limits.max_value_bytes {
                            return Err(Error::Limit("revert element value bytes"));
                        }
                        remaining = remaining
                            .checked_sub(value.len())
                            .ok_or(Error::Limit("revert changeset bytes"))?;
                        if ContentId::hash(bytes) != id {
                            return Err(Error::Integrity("revert preimage hash mismatch".into()));
                        }
                        Ok(value.to_vec())
                    })
                    .transpose()?;
                changes.push(Change {
                    element: record.element,
                    expected: record.after_revision,
                    value,
                });
            }
        }
        if changes.is_empty() {
            return Err(Error::Invalid(
                "revision has no remaining changes to revert".into(),
            ));
        }
        self.commit_in_local_draft_capabilities(
            &CommitRequest {
                branch: request.branch.clone(),
                transaction: request.transaction,
                expected_head: Some(request.selection.expected_head),
                changes,
                message,
            },
            prepared.capabilities,
        )
    }
}
