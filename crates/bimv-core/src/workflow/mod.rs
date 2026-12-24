// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Portable data for declaration-bound integration and linear replay.
//!
//! Shape and exact byte binding do not establish repository history, branch
//! ownership, record conflicts, model validity or publication authority.

mod codec;
mod lifecycle;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
mod native;
pub use codec::{SCHEMA_VERSION, decode, encode};
pub use lifecycle::{
    IntegrationCompletion, IntegrationPhase, IntegrationState, ModelCommit, ReplayMapping,
    ReplayOutcome, ReplayPhase, ReplayPublication, ReplayState, State,
};
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
pub use native::{
    EDITOR_REPLAY_PREFIX, EDITOR_WORKSPACE_PREFIX, EditorWorkspacePage,
    MAX_EDITOR_WORKSPACE_PAGE_REFS, MAX_WORKFLOW_PAGE_REFS, PreparedWorkflowCandidate,
    PreparedWorkflowStart, WORKFLOW_REFERENCE_PREFIX, WorkflowCandidateLimits,
    WorkflowGenesisFormat, WorkflowIntegrationLimits, WorkflowIntegrationReceipt,
    WorkflowPreviewSelection, WorkflowReplayPublicationReceipt, WorkflowReplayReceipt,
    WorkflowReplayRunFailure, WorkflowReplayRunOutcome, WorkflowReplayRunProgress,
    WorkflowStepCompletion, WorkflowStepReceipt, WorkflowWorkspaceDescription,
    WorkflowWorkspaceInspection, WorkflowWorkspacePage, WorkspaceAt,
};

#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
pub(crate) use native::verify_workflow_reference_event;

use crate::{
    ContentId, Error, ProjectId, Result, WorkflowOperationId,
    adapter::{OperationContext, RecordAddressRef, merge::Choice},
    rebase_data::{MAX_SOURCE_REVISIONS, validate_sources},
};

pub const MAX_REPLAY_SOURCES: usize = MAX_SOURCE_REVISIONS;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Integration,
    LinearReplay,
}

impl Kind {
    fn tag(self) -> u8 {
        match self {
            Self::Integration => 0,
            Self::LinearReplay => 1,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Endpoints {
    pub base: ContentId,
    pub ours: ContentId,
    pub theirs: ContentId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Onto<'a> {
    Pinned(ContentId),
    Observed {
        branch: &'a str,
        revision: ContentId,
    },
}

impl Onto<'_> {
    pub fn revision(self) -> ContentId {
        match self {
            Self::Pinned(revision) | Self::Observed { revision, .. } => revision,
        }
    }
}

/// Ordered source revisions after the boundary, oldest first. Decoding
/// borrows the encoded IDs, and encoding can also borrow caller-owned IDs.
#[derive(Clone, Copy, Debug)]
pub struct SourceRevisions<'a>(SourceSlice<'a>);

#[derive(Clone, Copy, Debug)]
enum SourceSlice<'a> {
    Ids(&'a [ContentId]),
    Encoded(&'a [[u8; 32]]),
}

impl<'a> SourceRevisions<'a> {
    pub fn new(ids: &'a [ContentId]) -> Self {
        Self(SourceSlice::Ids(ids))
    }

    pub fn len(self) -> usize {
        match self.0 {
            SourceSlice::Ids(ids) => ids.len(),
            SourceSlice::Encoded(ids) => ids.len(),
        }
    }

    pub fn is_empty(self) -> bool {
        self.len() == 0
    }

    pub fn get(self, index: usize) -> Option<ContentId> {
        match self.0 {
            SourceSlice::Ids(ids) => ids.get(index).copied(),
            SourceSlice::Encoded(ids) => ids.get(index).copied().map(ContentId::from_bytes),
        }
    }

    pub fn iter(self) -> impl ExactSizeIterator<Item = ContentId> + 'a {
        (0..self.len()).map(move |index| self.get(index).expect("in range"))
    }
}

impl PartialEq for SourceRevisions<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.iter().eq(other.iter())
    }
}

impl Eq for SourceRevisions<'_> {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReplayInputs<'a> {
    pub boundary: ContentId,
    pub original_tip: ContentId,
    pub onto: Onto<'a>,
    pub sources: SourceRevisions<'a>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Inputs<'a> {
    Integration(Endpoints),
    LinearReplay(ReplayInputs<'a>),
}

impl Inputs<'_> {
    pub fn kind(self) -> Kind {
        match self {
            Self::Integration(_) => Kind::Integration,
            Self::LinearReplay(_) => Kind::LinearReplay,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Roles<'a> {
    Integration {
        target: &'a str,
        source: &'a str,
        workspace: &'a str,
    },
    LinearReplay {
        source: &'a str,
        candidate: &'a str,
        archive: &'a str,
        workspace: &'a str,
    },
}

impl Roles<'_> {
    pub fn kind(self) -> Kind {
        match self {
            Self::Integration { .. } => Kind::Integration,
            Self::LinearReplay { .. } => Kind::LinearReplay,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Context<'a> {
    pub project: ProjectId,
    pub operation: WorkflowOperationId,
    /// SHA-256 of the canonical root-committed adapter declaration bytes.
    pub declaration: ContentId,
    /// SHA-256 of the complete tagged Inputs record, including its envelope.
    pub inputs: ContentId,
    pub roles: Roles<'a>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Integration(Endpoints),
    LinearReplay {
        source_index: u32,
        original_parent: ContentId,
        original_revision: ContentId,
        mapped_parent: ContentId,
    },
}

impl Step {
    pub fn kind(self) -> Kind {
        match self {
            Self::Integration(_) => Kind::Integration,
            Self::LinearReplay { .. } => Kind::LinearReplay,
        }
    }
    fn validate_shape(self) -> Result<()> {
        match self {
            Self::Integration(endpoints) if endpoints.ours == endpoints.theirs => {
                Err(invalid("workflow integration parents must be distinct"))
            }
            Self::LinearReplay { source_index, .. }
                if source_index >= MAX_REPLAY_SOURCES as u32 =>
            {
                Err(Error::Limit("workflow source index"))
            }
            Self::LinearReplay {
                original_parent,
                original_revision,
                ..
            } if original_parent == original_revision => Err(invalid(
                "workflow replay revision equals its original parent",
            )),
            _ => Ok(()),
        }
    }

    fn write(self, mut put: impl FnMut(&[u8])) {
        let ids = match self {
            Self::Integration(endpoints) => [endpoints.base, endpoints.ours, endpoints.theirs],
            Self::LinearReplay {
                source_index,
                original_parent,
                original_revision,
                mapped_parent,
            } => {
                put(&source_index.to_be_bytes());
                [original_parent, original_revision, mapped_parent]
            }
        };
        for id in ids {
            put(id.as_bytes());
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Selection<'a> {
    Choose(Choice),
    /// An explicit replacement. An empty value is a present record.
    Edited(&'a [u8]),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecordChoice<'a> {
    /// SHA-256 of the complete tagged Context record, including its envelope.
    pub context: ContentId,
    pub step: Step,
    /// The workspace predecessor of the revision introducing this decision. Its
    /// retained history and relationship to later checkpoints need separate proof.
    pub introduction_predecessor: ContentId,
    pub address: RecordAddressRef<'a>,
    pub selection: Selection<'a>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Record<'a> {
    Inputs(Inputs<'a>),
    Context(Context<'a>),
    Choice(RecordChoice<'a>),
    State(State),
    ReplayMapping(ReplayMapping),
}

/// A byte-bound view of a plan. This does not check whether the model
/// revisions or named branches exist, or whether the declaration is present.
#[derive(Clone, Copy, Debug)]
pub struct Plan<'a> {
    context_id: ContentId,
    context: Context<'a>,
    inputs: Inputs<'a>,
}

impl<'a> Plan<'a> {
    pub fn decode(
        context_bytes: &'a [u8],
        inputs_bytes: &'a [u8],
        cx: &mut OperationContext<'_>,
    ) -> Result<Self> {
        let Record::Context(context) = decode(context_bytes, cx)? else {
            return Err(invalid("expected workflow context"));
        };
        let Record::Inputs(inputs) = decode(inputs_bytes, cx)? else {
            return Err(invalid("expected workflow inputs"));
        };
        if context.roles.kind() != inputs.kind() {
            return Err(invalid("workflow context and inputs have different kinds"));
        }
        if let (
            Roles::LinearReplay {
                source,
                candidate,
                archive,
                workspace,
            },
            Inputs::LinearReplay(ReplayInputs {
                onto: Onto::Observed { branch, .. },
                ..
            }),
        ) = (context.roles, inputs)
        {
            distinct_roles(&[source, candidate, archive, workspace, branch])?;
        }
        cx.charge_work(inputs_bytes.len())?;
        if ContentId::hash(inputs_bytes) != context.inputs {
            return Err(invalid("workflow inputs commitment mismatch"));
        }
        cx.charge_work(context_bytes.len())?;
        let context_id = ContentId::hash(context_bytes);
        cx.check()?;
        Ok(Self {
            context_id,
            context,
            inputs,
        })
    }

    pub fn context_id(self) -> ContentId {
        self.context_id
    }

    pub fn context(self) -> Context<'a> {
        self.context
    }

    pub fn inputs(self) -> Inputs<'a> {
        self.inputs
    }

    /// Construct a step from the selected source range. The mapped parent
    /// comes from the caller's workspace checkpoint and needs separate proof.
    pub fn replay_step(self, source_index: u32, mapped_parent: ContentId) -> Result<Step> {
        let Inputs::LinearReplay(replay) = self.inputs else {
            return Err(invalid("workflow plan does not describe linear replay"));
        };
        let index =
            usize::try_from(source_index).map_err(|_| Error::Limit("workflow source index"))?;
        if index == 0 && mapped_parent != replay.onto.revision() {
            return Err(invalid("initial workflow replay parent must match onto"));
        }
        let original_revision = replay
            .sources
            .get(index)
            .ok_or_else(|| invalid("workflow source index is outside the selected range"))?;
        let original_parent = match index.checked_sub(1) {
            Some(parent) => replay
                .sources
                .get(parent)
                .expect("previous source in range"),
            None => replay.boundary,
        };
        Ok(Step::LinearReplay {
            source_index,
            original_parent,
            original_revision,
            mapped_parent,
        })
    }

    /// Bind a choice to this plan and the expected step and introduction.
    /// The caller checks the actual retained introduction and conflict row.
    pub fn check_choice(
        self,
        choice: RecordChoice<'_>,
        expected_step: Step,
        introduction_predecessor: ContentId,
    ) -> Result<()> {
        if choice.context != self.context_id
            || choice.step != expected_step
            || choice.introduction_predecessor != introduction_predecessor
        {
            return Err(invalid("workflow choice context mismatch"));
        }
        self.check_step(expected_step)
    }

    fn check_step(self, step: Step) -> Result<()> {
        let plan_step = match (self.inputs, step) {
            (Inputs::Integration(endpoints), Step::Integration(_)) => Step::Integration(endpoints),
            (
                Inputs::LinearReplay(_),
                Step::LinearReplay {
                    source_index,
                    mapped_parent,
                    ..
                },
            ) => self.replay_step(source_index, mapped_parent)?,
            _ => {
                return Err(invalid("workflow step has a different kind than the plan"));
            }
        };
        if step != plan_step {
            return Err(invalid("workflow step does not match selected inputs"));
        }
        Ok(())
    }
}

fn invalid(message: &'static str) -> Error {
    Error::Invalid(message.into())
}

fn distinct_roles(roles: &[&str]) -> Result<()> {
    for (index, role) in roles.iter().enumerate() {
        crate::draft::branch_name(role)?;
        if roles[..index].contains(role) {
            return Err(invalid("workflow branch roles must be distinct"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
