// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use crate::codec::Reader;
use crate::workflow::codec::{byte, cid, read_step};

const MODEL_BYTES: usize = 16 + 32 + 32;

pub(in crate::workflow) fn state_len(state: State) -> usize {
    let payload = match state {
        State::Integration(state) => match state.phase {
            IntegrationPhase::Active => 0,
            IntegrationPhase::Finalized(_) => 2 * 32 + MODEL_BYTES,
            IntegrationPhase::Cancelled { .. } => 32,
        },
        State::LinearReplay(state) => {
            4 + 2 * 32
                + match state.phase {
                    ReplayPhase::Active | ReplayPhase::Ready => 0,
                    ReplayPhase::Published(_) => 32 + 16 + 32,
                    ReplayPhase::Cancelled { .. } => 32,
                }
        }
    };
    32 + 1 + payload
}

pub(in crate::workflow) fn mapping_len(mapping: ReplayMapping) -> usize {
    let effect = match mapping.outcome {
        ReplayOutcome::Applied(_) => MODEL_BYTES,
        ReplayOutcome::Skipped => 0,
    };
    6 * 32 + 4 + 1 + effect
}

pub(in crate::workflow) fn put_state(out: &mut Vec<u8>, state: State) {
    match state {
        State::Integration(state) => {
            out.extend_from_slice(state.context.as_bytes());
            match state.phase {
                IntegrationPhase::Active => out.push(0),
                IntegrationPhase::Finalized(completion) => {
                    out.push(1);
                    out.extend_from_slice(completion.workspace_predecessor.as_bytes());
                    out.extend_from_slice(completion.choices.as_bytes());
                    put_model(out, completion.model);
                }
                IntegrationPhase::Cancelled {
                    workspace_predecessor,
                } => {
                    out.push(2);
                    out.extend_from_slice(workspace_predecessor.as_bytes());
                }
            }
        }
        State::LinearReplay(state) => {
            out.extend_from_slice(state.context.as_bytes());
            out.extend_from_slice(&state.next_index.to_be_bytes());
            out.extend_from_slice(state.mapped_tip.as_bytes());
            out.extend_from_slice(state.mapping_digest.as_bytes());
            match state.phase {
                ReplayPhase::Active => out.push(0),
                ReplayPhase::Ready => out.push(1),
                ReplayPhase::Published(publication) => {
                    out.push(2);
                    out.extend_from_slice(publication.workspace_predecessor.as_bytes());
                    out.extend_from_slice(publication.transaction.as_bytes());
                    out.extend_from_slice(publication.event.as_bytes());
                }
                ReplayPhase::Cancelled {
                    workspace_predecessor,
                } => {
                    out.push(3);
                    out.extend_from_slice(workspace_predecessor.as_bytes());
                }
            }
        }
    }
}

pub(in crate::workflow) fn read_state(kind: Kind, reader: &mut Reader<'_>) -> Result<State> {
    let context = cid(reader)?;
    match kind {
        Kind::Integration => {
            let phase = match byte(reader)? {
                0 => IntegrationPhase::Active,
                1 => IntegrationPhase::Finalized(IntegrationCompletion {
                    workspace_predecessor: cid(reader)?,
                    choices: cid(reader)?,
                    model: read_model(reader)?,
                }),
                2 => IntegrationPhase::Cancelled {
                    workspace_predecessor: cid(reader)?,
                },
                _ => return Err(invalid("unknown workflow integration phase")),
            };
            Ok(State::Integration(IntegrationState { context, phase }))
        }
        Kind::LinearReplay => {
            let next_index = u32::from_be_bytes(reader.array()?);
            let mapped_tip = cid(reader)?;
            let mapping_digest = cid(reader)?;
            let phase = match byte(reader)? {
                0 => ReplayPhase::Active,
                1 => ReplayPhase::Ready,
                2 => ReplayPhase::Published(ReplayPublication {
                    workspace_predecessor: cid(reader)?,
                    transaction: TransactionId::from_bytes(reader.array()?),
                    event: cid(reader)?,
                }),
                3 => ReplayPhase::Cancelled {
                    workspace_predecessor: cid(reader)?,
                },
                _ => return Err(invalid("unknown workflow replay phase")),
            };
            Ok(State::LinearReplay(ReplayState {
                context,
                next_index,
                mapped_tip,
                mapping_digest,
                phase,
            }))
        }
    }
}

pub(in crate::workflow) fn put_mapping(out: &mut Vec<u8>, mapping: ReplayMapping) {
    out.extend_from_slice(mapping.context.as_bytes());
    mapping.step().write(|bytes| out.extend_from_slice(bytes));
    out.extend_from_slice(mapping.workspace_predecessor.as_bytes());
    out.extend_from_slice(mapping.choices.as_bytes());
    match mapping.outcome {
        ReplayOutcome::Applied(model) => {
            out.push(0);
            put_model(out, model);
        }
        ReplayOutcome::Skipped => out.push(1),
    }
}

pub(in crate::workflow) fn read_mapping(reader: &mut Reader<'_>) -> Result<ReplayMapping> {
    let context = cid(reader)?;
    let Step::LinearReplay {
        source_index,
        original_parent,
        original_revision,
        mapped_parent,
    } = read_step(Kind::LinearReplay, reader)?
    else {
        unreachable!("the selected step kind is linear replay");
    };
    let workspace_predecessor = cid(reader)?;
    let choices = cid(reader)?;
    let outcome = match byte(reader)? {
        0 => ReplayOutcome::Applied(read_model(reader)?),
        1 => ReplayOutcome::Skipped,
        _ => return Err(invalid("unknown workflow replay outcome")),
    };
    Ok(ReplayMapping {
        context,
        source_index,
        original_parent,
        original_revision,
        mapped_parent,
        workspace_predecessor,
        choices,
        outcome,
    })
}

fn put_model(out: &mut Vec<u8>, model: ModelCommit) {
    out.extend_from_slice(model.transaction.as_bytes());
    out.extend_from_slice(model.request.as_bytes());
    out.extend_from_slice(model.revision.as_bytes());
}

fn read_model(reader: &mut Reader<'_>) -> Result<ModelCommit> {
    Ok(ModelCommit {
        transaction: TransactionId::from_bytes(reader.array()?),
        request: cid(reader)?,
        revision: cid(reader)?,
    })
}
