// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Portable workflow transitions over a byte-bound plan.
//!
//! Repository callers must separately verify retained predecessors, complete
//! conflict sets, exact request and model evidence, and publication authority.

pub(super) mod codec;

use super::*;
use crate::TransactionId;
use sha2::{Digest, Sha256};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModelCommit {
    pub transaction: TransactionId,
    /// SHA-256 of the canonical core model request for this operation kind.
    pub request: ContentId,
    pub revision: ContentId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IntegrationCompletion {
    pub workspace_predecessor: ContentId,
    pub choices: ContentId,
    pub model: ModelCommit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IntegrationPhase {
    Active,
    Finalized(IntegrationCompletion),
    Cancelled { workspace_predecessor: ContentId },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IntegrationState {
    pub context: ContentId,
    pub phase: IntegrationPhase,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReplayPublication {
    pub workspace_predecessor: ContentId,
    pub transaction: TransactionId,
    /// CID of the retained reference event for the publication.
    pub event: ContentId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayPhase {
    Active,
    Ready,
    Published(ReplayPublication),
    Cancelled { workspace_predecessor: ContentId },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReplayState {
    pub context: ContentId,
    pub next_index: u32,
    pub mapped_tip: ContentId,
    pub mapping_digest: ContentId,
    pub phase: ReplayPhase,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Integration(IntegrationState),
    LinearReplay(ReplayState),
}

impl State {
    pub(super) fn kind(self) -> Kind {
        match self {
            Self::Integration(_) => Kind::Integration,
            Self::LinearReplay(_) => Kind::LinearReplay,
        }
    }

    pub(super) fn validate_shape(self) -> Result<()> {
        if let Self::LinearReplay(state) = self {
            match state.phase {
                ReplayPhase::Active if state.next_index >= MAX_REPLAY_SOURCES as u32 => {
                    return Err(Error::Limit("active workflow replay index"));
                }
                ReplayPhase::Ready | ReplayPhase::Published(_) if state.next_index == 0 => {
                    return Err(invalid("completed workflow replay requires mappings"));
                }
                _ if state.next_index > MAX_REPLAY_SOURCES as u32 => {
                    return Err(Error::Limit("workflow replay index"));
                }
                _ => {}
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayOutcome {
    Applied(ModelCommit),
    /// The independently checked resolved delta is empty. The mapped
    /// revision is the existing mapped parent.
    Skipped,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReplayMapping {
    pub context: ContentId,
    pub source_index: u32,
    pub original_parent: ContentId,
    pub original_revision: ContentId,
    pub mapped_parent: ContentId,
    /// The current checkpoint before applying or skipping this step. Each
    /// choice independently records its own introduction predecessor.
    pub workspace_predecessor: ContentId,
    pub choices: ContentId,
    pub outcome: ReplayOutcome,
}

impl ReplayMapping {
    pub fn step(self) -> Step {
        Step::LinearReplay {
            source_index: self.source_index,
            original_parent: self.original_parent,
            original_revision: self.original_revision,
            mapped_parent: self.mapped_parent,
        }
    }

    pub fn mapped_revision(self) -> ContentId {
        match self.outcome {
            ReplayOutcome::Applied(model) => model.revision,
            ReplayOutcome::Skipped => self.mapped_parent,
        }
    }

    pub(super) fn validate_shape(self) -> Result<()> {
        self.step().validate_shape()?;
        if let ReplayOutcome::Applied(model) = self.outcome
            && [self.original_revision, self.mapped_parent].contains(&model.revision)
        {
            return Err(invalid(
                "applied workflow replay requires a new model revision",
            ));
        }
        Ok(())
    }
}

impl Plan<'_> {
    pub fn initial_state(self) -> State {
        let context = self.context_id;
        match self.inputs {
            Inputs::Integration(_) => State::Integration(IntegrationState {
                context,
                phase: IntegrationPhase::Active,
            }),
            Inputs::LinearReplay(replay) => State::LinearReplay(ReplayState {
                context,
                next_index: 0,
                mapped_tip: replay.onto.revision(),
                mapping_digest: start_mapping_digest(context),
                phase: ReplayPhase::Active,
            }),
        }
    }

    /// Check a checkpoint against the selected operation and range. A
    /// repository verifies the retained prefix behind a noninitial checkpoint.
    pub fn check_state(self, state: State) -> Result<()> {
        state.validate_shape()?;
        match (self.inputs, state) {
            (Inputs::Integration(endpoints), State::Integration(state))
                if state.context == self.context_id =>
            {
                if let IntegrationPhase::Finalized(completion) = state.phase
                    && [endpoints.ours, endpoints.theirs].contains(&completion.model.revision)
                {
                    return Err(invalid(
                        "finalized workflow integration requires a new model revision",
                    ));
                }
            }
            (Inputs::LinearReplay(replay), State::LinearReplay(state))
                if state.context == self.context_id =>
            {
                let index = state.next_index as usize;
                let count = replay.sources.len();
                if index > count
                    || (state.phase == ReplayPhase::Active && index == count)
                    || (matches!(state.phase, ReplayPhase::Ready | ReplayPhase::Published(_))
                        && index != count)
                {
                    return Err(invalid(
                        "workflow replay phase disagrees with selected range",
                    ));
                }
                if index == 0
                    && (state.mapped_tip != replay.onto.revision()
                        || state.mapping_digest != start_mapping_digest(state.context))
                {
                    return Err(invalid(
                        "initial workflow replay cursor disagrees with plan",
                    ));
                }
            }
            _ => return Err(invalid("workflow state context mismatch")),
        }
        Ok(())
    }

    pub fn finalize_integration(
        self,
        current: IntegrationState,
        completion: IntegrationCompletion,
    ) -> Result<IntegrationState> {
        self.check_state(State::Integration(current))?;
        if current.phase != IntegrationPhase::Active {
            return Err(invalid("workflow integration is already terminal"));
        }
        let state = IntegrationState {
            phase: IntegrationPhase::Finalized(completion),
            ..current
        };
        self.check_state(State::Integration(state))?;
        Ok(state)
    }

    /// Check the exact mapping record against the current cursor and advance
    /// its digest. The supplied predecessor comes from the workspace history.
    pub fn advance_replay(
        self,
        current: ReplayState,
        mapping_bytes: &[u8],
        workspace_predecessor: ContentId,
        cx: &mut OperationContext<'_>,
    ) -> Result<ReplayState> {
        self.check_state(State::LinearReplay(current))?;
        if current.phase != ReplayPhase::Active {
            return Err(invalid("workflow replay cannot accept another mapping"));
        }
        let Record::ReplayMapping(mapping) = decode(mapping_bytes, cx)? else {
            return Err(invalid("expected workflow replay mapping"));
        };
        if mapping.context != self.context_id
            || mapping.workspace_predecessor != workspace_predecessor
            || mapping.step() != self.replay_step(current.next_index, current.mapped_tip)?
        {
            return Err(invalid(
                "workflow replay mapping does not advance this checkpoint",
            ));
        }
        let Inputs::LinearReplay(replay) = self.inputs else {
            return Err(invalid("expected workflow replay inputs"));
        };
        let next_index = current.next_index + 1;
        cx.charge_work(mapping_bytes.len())?;
        let mapping_id = ContentId::hash(mapping_bytes);
        let mapping_digest = hash_parts(
            b"gitb/workflow-mapping-link/v1\0",
            &[current.mapping_digest.as_bytes(), mapping_id.as_bytes()],
        );
        cx.check()?;
        Ok(ReplayState {
            next_index,
            mapped_tip: mapping.mapped_revision(),
            mapping_digest,
            phase: if next_index as usize == replay.sources.len() {
                ReplayPhase::Ready
            } else {
                ReplayPhase::Active
            },
            ..current
        })
    }

    pub fn publish_replay(
        self,
        current: ReplayState,
        publication: ReplayPublication,
    ) -> Result<ReplayState> {
        self.check_state(State::LinearReplay(current))?;
        if current.phase != ReplayPhase::Ready {
            return Err(invalid("workflow replay publication requires ready state"));
        }
        Ok(ReplayState {
            phase: ReplayPhase::Published(publication),
            ..current
        })
    }

    pub fn cancel(self, current: State, workspace_predecessor: ContentId) -> Result<State> {
        self.check_state(current)?;
        match current {
            State::Integration(state) if state.phase == IntegrationPhase::Active => {
                Ok(State::Integration(IntegrationState {
                    phase: IntegrationPhase::Cancelled {
                        workspace_predecessor,
                    },
                    ..state
                }))
            }
            State::LinearReplay(state)
                if matches!(state.phase, ReplayPhase::Active | ReplayPhase::Ready) =>
            {
                Ok(State::LinearReplay(ReplayState {
                    phase: ReplayPhase::Cancelled {
                        workspace_predecessor,
                    },
                    ..state
                }))
            }
            _ => Err(invalid("workflow state is already terminal")),
        }
    }

    /// Commit to exact canonical choices in ascending namespace/key order.
    /// The caller verifies each retained introduction and the complete set of
    /// required conflicts against the checked model inputs.
    pub fn choice_set_digest<'a>(
        self,
        step: Step,
        choices: impl IntoIterator<Item = &'a [u8]>,
        cx: &mut OperationContext<'_>,
    ) -> Result<ContentId> {
        let mut digest = ChoiceSetHasher::new(self, step, cx)?;
        for bytes in choices {
            let Record::Choice(choice) = decode(bytes, cx)? else {
                return Err(invalid("expected workflow choice"));
            };
            digest.push(choice, bytes, cx)?;
        }
        digest.finish(cx)
    }
}

pub(super) struct ChoiceSetHasher<'a> {
    context: ContentId,
    step: Step,
    previous: Option<RecordAddressRef<'a>>,
    hash: Sha256,
}

impl<'a> ChoiceSetHasher<'a> {
    pub(super) fn new(plan: Plan<'_>, step: Step, cx: &OperationContext<'_>) -> Result<Self> {
        cx.check()?;
        plan.check_step(step)?;
        let mut hash = Sha256::new();
        hash.update(b"gitb/workflow-choice-set/v1\0");
        hash.update(plan.context_id.as_bytes());
        hash.update([step.kind().tag()]);
        step.write(|bytes| hash.update(bytes));
        Ok(Self {
            context: plan.context_id,
            step,
            previous: None,
            hash,
        })
    }

    /// The caller obtains the choice by decoding these exact canonical bytes.
    pub(super) fn push(
        &mut self,
        choice: RecordChoice<'a>,
        bytes: &[u8],
        cx: &mut OperationContext<'_>,
    ) -> Result<()> {
        if choice.context != self.context || choice.step != self.step {
            return Err(invalid("workflow choice set context mismatch"));
        }
        if let Some(address) = self.previous {
            cx.charge_work(address.namespace.len().min(choice.address.namespace.len()))?;
            cx.charge_work(address.key.len().min(choice.address.key.len()))?;
            if address >= choice.address {
                return Err(invalid(
                    "workflow choice addresses must be strictly ordered",
                ));
            }
        }
        cx.charge_work(bytes.len())?;
        self.hash.update(ContentId::hash(bytes).as_bytes());
        self.previous = Some(choice.address);
        Ok(())
    }

    pub(super) fn finish(self, cx: &OperationContext<'_>) -> Result<ContentId> {
        cx.check()?;
        Ok(ContentId::from_bytes(self.hash.finalize().into()))
    }
}

fn start_mapping_digest(context: ContentId) -> ContentId {
    hash_parts(b"gitb/workflow-mapping-start/v1\0", &[context.as_bytes()])
}

fn hash_parts(domain: &[u8], parts: &[&[u8]]) -> ContentId {
    let mut hash = Sha256::new();
    hash.update(domain);
    for part in parts {
        hash.update(part);
    }
    ContentId::from_bytes(hash.finalize().into())
}
