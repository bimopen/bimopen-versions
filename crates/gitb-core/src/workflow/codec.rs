// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use crate::codec::{Reader, put_bytes};

pub const SCHEMA_VERSION: u16 = 1;
const MAGIC: &[u8; 4] = b"GBWF";
const HEADER_BYTES: usize = 8;
const MAX_BRANCH_BYTES: usize = 128;
const INPUTS: u8 = 0;
const CONTEXT: u8 = 1;
const CHOICE: u8 = 2;

pub fn encode(record: Record<'_>, cx: &mut OperationContext<'_>) -> Result<Vec<u8>> {
    validate(record, cx)?;
    let size = encoded_len(record)?;
    charge_metadata(record, size, cx)?;
    cx.charge_output(size)?;
    cx.charge_work(size)?;
    cx.reserve_staging(size)?;
    let result = encode_reserved(record, size);
    cx.release_staging(size)?;
    cx.check()?;
    result
}

pub fn decode<'a>(bytes: &'a [u8], cx: &mut OperationContext<'_>) -> Result<Record<'a>> {
    cx.charge_input(bytes.len())?;
    cx.charge_work(bytes.len())?;
    let mut reader = Reader::with_prefix(bytes, MAGIC)?;
    if u16::from_be_bytes(reader.array()?) != SCHEMA_VERSION {
        return Err(invalid("unsupported workflow schema version"));
    }
    let record_tag = byte(&mut reader)?;
    let kind = match byte(&mut reader)? {
        0 => Kind::Integration,
        1 => Kind::LinearReplay,
        _ => return Err(invalid("unknown workflow operation kind")),
    };
    let record = match record_tag {
        INPUTS => Record::Inputs(read_inputs(kind, &mut reader, cx)?),
        CONTEXT => Record::Context(read_context(kind, &mut reader, cx)?),
        CHOICE => Record::Choice(read_choice(kind, &mut reader, cx)?),
        _ => return Err(invalid("unknown workflow record type")),
    };
    reader.finish()?;
    charge_metadata(record, bytes.len(), cx)?;
    validate(record, cx)?;
    cx.check()?;
    Ok(record)
}

fn validate(record: Record<'_>, cx: &mut OperationContext<'_>) -> Result<()> {
    match record {
        Record::Inputs(Inputs::Integration(endpoints)) => check_integration(endpoints),
        Record::Inputs(Inputs::LinearReplay(replay)) => {
            let count = replay.sources.len();
            if count > MAX_REPLAY_SOURCES {
                return Err(Error::Limit("workflow source revisions"));
            }
            if count == 0 {
                return Err(invalid("empty workflow source range"));
            }
            if replay.sources.get(count - 1) != Some(replay.original_tip) {
                return Err(invalid(
                    "workflow source range does not end at the original tip",
                ));
            }
            if let Onto::Observed { branch, .. } = replay.onto {
                check_roles(&[branch], cx)?;
            }
            // The shared checker sorts a fixed index scratch array. Meter its
            // bounded per-item validation separately from the framing bytes.
            cx.charge_work(32 * count)?;
            validate_sources(replay.boundary, count, |index| {
                replay.sources.get(index).expect("validated source index")
            })
        }
        Record::Context(context) => match context.roles {
            Roles::Integration {
                target,
                source,
                workspace,
            } => check_roles(&[target, source, workspace], cx),
            Roles::LinearReplay {
                source,
                candidate,
                archive,
                workspace,
            } => check_roles(&[source, candidate, archive, workspace], cx),
        },
        Record::Choice(choice) => {
            match choice.step {
                Step::Integration(endpoints) => check_integration(endpoints)?,
                Step::LinearReplay {
                    source_index,
                    original_parent,
                    original_revision,
                    ..
                } => {
                    if source_index >= MAX_REPLAY_SOURCES as u32 {
                        return Err(Error::Limit("workflow source index"));
                    }
                    if original_revision == original_parent {
                        return Err(invalid(
                            "workflow replay revision equals its original parent",
                        ));
                    }
                }
            }
            cx.charge_record(
                choice.address.namespace.len(),
                choice.address.key.len(),
                edited_len(choice.selection),
            )
        }
    }
}

fn check_integration(endpoints: Endpoints) -> Result<()> {
    if endpoints.ours == endpoints.theirs {
        return Err(invalid("workflow integration parents must be distinct"));
    }
    Ok(())
}

fn branch_limit(cx: &OperationContext<'_>) -> usize {
    cx.limits().max_name_bytes.min(MAX_BRANCH_BYTES)
}

fn check_roles(roles: &[&str], cx: &OperationContext<'_>) -> Result<()> {
    if roles.iter().any(|role| role.len() > branch_limit(cx)) {
        return Err(Error::Limit("workflow branch name bytes"));
    }
    distinct_roles(roles)
}

fn edited_len(selection: Selection<'_>) -> usize {
    match selection {
        Selection::Choose(_) => 0,
        Selection::Edited(value) => value.len(),
    }
}

fn charge_metadata(record: Record<'_>, size: usize, cx: &mut OperationContext<'_>) -> Result<()> {
    let payload = match record {
        Record::Choice(choice) => edited_len(choice.selection),
        _ => 0,
    };
    cx.charge_metadata(size - payload)
}

fn encoded_len(record: Record<'_>) -> Result<usize> {
    let body = match record {
        Record::Inputs(Inputs::Integration(_)) => 3 * 32,
        Record::Inputs(Inputs::LinearReplay(replay)) => {
            let observed_name = match replay.onto {
                Onto::Pinned(_) => 0,
                Onto::Observed { branch, .. } => 8 + branch.len(),
            };
            3 * 32 + 1 + observed_name + 4 + 32 * replay.sources.len()
        }
        Record::Context(context) => {
            let roles = match context.roles {
                Roles::Integration {
                    target,
                    source,
                    workspace,
                } => 3 * 8 + target.len() + source.len() + workspace.len(),
                Roles::LinearReplay {
                    source,
                    candidate,
                    archive,
                    workspace,
                } => 4 * 8 + source.len() + candidate.len() + archive.len() + workspace.len(),
            };
            2 * 16 + 2 * 32 + roles
        }
        Record::Choice(choice) => {
            let index = match choice.step {
                Step::Integration(_) => 0,
                Step::LinearReplay { .. } => 4,
            };
            let length_field = match choice.selection {
                Selection::Choose(_) => 0,
                Selection::Edited(_) => 8,
            };
            return [
                HEADER_BYTES + 5 * 32 + index + 2 * 8 + 1 + length_field,
                choice.address.namespace.len(),
                choice.address.key.len(),
                edited_len(choice.selection),
            ]
            .into_iter()
            .try_fold(0usize, |size, field| {
                size.checked_add(field)
                    .ok_or(Error::Limit("workflow encoded bytes"))
            });
        }
    };
    Ok(HEADER_BYTES + body)
}

fn encode_reserved(record: Record<'_>, size: usize) -> Result<Vec<u8>> {
    let (record_tag, kind) = match record {
        Record::Inputs(inputs) => (INPUTS, inputs.kind()),
        Record::Context(context) => (CONTEXT, context.roles.kind()),
        Record::Choice(choice) => (CHOICE, choice.step.kind()),
    };
    let mut out = Vec::new();
    out.try_reserve_exact(size)
        .map_err(|_| Error::Limit("workflow encoded allocation"))?;
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&SCHEMA_VERSION.to_be_bytes());
    out.push(record_tag);
    out.push(match kind {
        Kind::Integration => 0,
        Kind::LinearReplay => 1,
    });
    match record {
        Record::Inputs(Inputs::Integration(endpoints)) => put_endpoints(&mut out, endpoints),
        Record::Inputs(Inputs::LinearReplay(replay)) => put_replay_inputs(&mut out, replay),
        Record::Context(context) => put_context(&mut out, context),
        Record::Choice(choice) => put_choice(&mut out, choice),
    }
    debug_assert_eq!(out.len(), size);
    Ok(out)
}

fn put_endpoints(out: &mut Vec<u8>, endpoints: Endpoints) {
    for id in [endpoints.base, endpoints.ours, endpoints.theirs] {
        out.extend_from_slice(id.as_bytes());
    }
}

fn put_replay_inputs(out: &mut Vec<u8>, replay: ReplayInputs<'_>) {
    out.extend_from_slice(replay.boundary.as_bytes());
    out.extend_from_slice(replay.original_tip.as_bytes());
    match replay.onto {
        Onto::Pinned(_) => out.push(0),
        Onto::Observed { branch, .. } => {
            out.push(1);
            put_bytes(out, branch.as_bytes());
        }
    }
    out.extend_from_slice(replay.onto.revision().as_bytes());
    out.extend_from_slice(&(replay.sources.len() as u32).to_be_bytes());
    for id in replay.sources.iter() {
        out.extend_from_slice(id.as_bytes());
    }
}

fn put_context(out: &mut Vec<u8>, context: Context<'_>) {
    out.extend_from_slice(context.project.as_bytes());
    out.extend_from_slice(context.operation.as_bytes());
    out.extend_from_slice(context.declaration.as_bytes());
    out.extend_from_slice(context.inputs.as_bytes());
    match context.roles {
        Roles::Integration {
            target,
            source,
            workspace,
        } => {
            for role in [target, source, workspace] {
                put_bytes(out, role.as_bytes());
            }
        }
        Roles::LinearReplay {
            source,
            candidate,
            archive,
            workspace,
        } => {
            for role in [source, candidate, archive, workspace] {
                put_bytes(out, role.as_bytes());
            }
        }
    }
}

fn put_choice(out: &mut Vec<u8>, choice: RecordChoice<'_>) {
    out.extend_from_slice(choice.context.as_bytes());
    match choice.step {
        Step::Integration(endpoints) => put_endpoints(out, endpoints),
        Step::LinearReplay {
            source_index,
            original_parent,
            original_revision,
            mapped_parent,
        } => {
            out.extend_from_slice(&source_index.to_be_bytes());
            for id in [original_parent, original_revision, mapped_parent] {
                out.extend_from_slice(id.as_bytes());
            }
        }
    }
    out.extend_from_slice(choice.introduction_predecessor.as_bytes());
    put_bytes(out, choice.address.namespace);
    put_bytes(out, choice.address.key);
    out.push(match choice.selection {
        Selection::Choose(Choice::Base) => 0,
        Selection::Choose(Choice::Ours) => 1,
        Selection::Choose(Choice::Theirs) => 2,
        Selection::Choose(Choice::Delete) => 3,
        Selection::Edited(_) => 4,
    });
    if let Selection::Edited(bytes) = choice.selection {
        put_bytes(out, bytes);
    }
}

fn byte(reader: &mut Reader<'_>) -> Result<u8> {
    Ok(reader.array::<1>()?[0])
}

fn cid(reader: &mut Reader<'_>) -> Result<ContentId> {
    Ok(ContentId::from_bytes(reader.array()?))
}

fn branch<'a>(reader: &mut Reader<'a>, cx: &OperationContext<'_>) -> Result<&'a str> {
    std::str::from_utf8(reader.bytes(branch_limit(cx))?)
        .map_err(|_| invalid("workflow branch name is not UTF-8"))
}

fn read_endpoints(reader: &mut Reader<'_>) -> Result<Endpoints> {
    Ok(Endpoints {
        base: cid(reader)?,
        ours: cid(reader)?,
        theirs: cid(reader)?,
    })
}

fn read_inputs<'a>(
    kind: Kind,
    reader: &mut Reader<'a>,
    cx: &OperationContext<'_>,
) -> Result<Inputs<'a>> {
    match kind {
        Kind::Integration => Ok(Inputs::Integration(read_endpoints(reader)?)),
        Kind::LinearReplay => {
            let boundary = cid(reader)?;
            let original_tip = cid(reader)?;
            let onto = match byte(reader)? {
                0 => Onto::Pinned(cid(reader)?),
                1 => Onto::Observed {
                    branch: branch(reader, cx)?,
                    revision: cid(reader)?,
                },
                _ => return Err(invalid("unknown workflow onto tag")),
            };
            let count = u32::from_be_bytes(reader.array()?);
            if count > MAX_REPLAY_SOURCES as u32 {
                return Err(Error::Limit("workflow source revisions"));
            }
            let (ids, remainder) = reader.take(count as usize * 32)?.as_chunks();
            debug_assert!(remainder.is_empty());
            Ok(Inputs::LinearReplay(ReplayInputs {
                boundary,
                original_tip,
                onto,
                sources: SourceRevisions(SourceSlice::Encoded(ids)),
            }))
        }
    }
}

fn read_context<'a>(
    kind: Kind,
    reader: &mut Reader<'a>,
    cx: &OperationContext<'_>,
) -> Result<Context<'a>> {
    let project = ProjectId::from_bytes(reader.array()?);
    let operation = WorkflowOperationId::from_bytes(reader.array()?);
    let declaration = cid(reader)?;
    let inputs = cid(reader)?;
    let roles = match kind {
        Kind::Integration => Roles::Integration {
            target: branch(reader, cx)?,
            source: branch(reader, cx)?,
            workspace: branch(reader, cx)?,
        },
        Kind::LinearReplay => Roles::LinearReplay {
            source: branch(reader, cx)?,
            candidate: branch(reader, cx)?,
            archive: branch(reader, cx)?,
            workspace: branch(reader, cx)?,
        },
    };
    Ok(Context {
        project,
        operation,
        declaration,
        inputs,
        roles,
    })
}

fn read_choice<'a>(
    kind: Kind,
    reader: &mut Reader<'a>,
    cx: &OperationContext<'_>,
) -> Result<RecordChoice<'a>> {
    let context = cid(reader)?;
    let step = match kind {
        Kind::Integration => Step::Integration(read_endpoints(reader)?),
        Kind::LinearReplay => Step::LinearReplay {
            source_index: u32::from_be_bytes(reader.array()?),
            original_parent: cid(reader)?,
            original_revision: cid(reader)?,
            mapped_parent: cid(reader)?,
        },
    };
    let introduction_predecessor = cid(reader)?;
    let limits = cx.limits();
    let address = RecordAddressRef {
        namespace: reader.bytes(limits.max_namespace_bytes)?,
        key: reader.bytes(limits.max_key_bytes)?,
    };
    let selection = match byte(reader)? {
        0 => Selection::Choose(Choice::Base),
        1 => Selection::Choose(Choice::Ours),
        2 => Selection::Choose(Choice::Theirs),
        3 => Selection::Choose(Choice::Delete),
        4 => Selection::Edited(reader.bytes(limits.max_value_bytes)?),
        _ => return Err(invalid("unknown workflow choice tag")),
    };
    Ok(RecordChoice {
        context,
        step,
        introduction_predecessor,
        address,
        selection,
    })
}
