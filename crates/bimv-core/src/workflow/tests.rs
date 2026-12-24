// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use crate::adapter::{Cancellation, Clock, OperationLimits};
use std::{cell::Cell, time::Duration};

// Literal fixtures produced independently of the Rust codec.
const INTEGRATION_INPUTS: (&str, &str) = (
    concat!(
        "4742574600010000010101010101010101010101010101010101010101010101",
        "0101010101010101020202020202020202020202020202020202020202020202",
        "0202020202020202030303030303030303030303030303030303030303030303",
        "0303030303030303",
    ),
    "405b86adba4090efdc7f0f6e7b9a333a5d01f9dcfe025219b4a027ba8dc2f491",
);
const REPLAY_INPUTS: (&str, &str) = (
    concat!(
        "4742574600010001040404040404040404040404040404040404040404040404",
        "0404040404040404060606060606060606060606060606060606060606060606",
        "0606060606060606010000000000000001640707070707070707070707070707",
        "0707070707070707070707070707070707070000000205050505050505050505",
        "0505050505050505050505050505050505050505050506060606060606060606",
        "06060606060606060606060606060606060606060606",
    ),
    "6aa9a0c4c111e6d693a4bc82394b3c77fca6f0512a57748fc7b9d7a0ff3229f8",
);
const INTEGRATION_CONTEXT: (&str, &str) = (
    concat!(
        "47425746000101000b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0c0c0c0c0c0c0c0c",
        "0c0c0c0c0c0c0c0c0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d",
        "0d0d0d0d0d0d0d0d405b86adba4090efdc7f0f6e7b9a333a5d01f9dcfe025219",
        "b4a027ba8dc2f49100000000000000016d000000000000000173000000000000",
        "000177",
    ),
    "b8bd324614d290ef066b8895e171efa006a5e5c62a5ec4f0c7e2df02d827646e",
);
const REPLAY_CONTEXT: (&str, &str) = (
    concat!(
        "47425746000101010b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0c0c0c0c0c0c0c0c",
        "0c0c0c0c0c0c0c0c0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d",
        "0d0d0d0d0d0d0d0d6aa9a0c4c111e6d693a4bc82394b3c77fca6f0512a57748f",
        "c7b9d7a0ff3229f8000000000000000173000000000000000163000000000000",
        "000161000000000000000177",
    ),
    "8b52a2d5064aa101511b597d25d4ead449111c884b5278d283a62999ac04cded",
);
const INTEGRATION_CHOICE: (&str, &str) = (
    concat!(
        "4742574600010200b8bd324614d290ef066b8895e171efa006a5e5c62a5ec4f0",
        "c7e2df02d827646e010101010101010101010101010101010101010101010101",
        "0101010101010101020202020202020202020202020202020202020202020202",
        "0202020202020202030303030303030303030303030303030303030303030303",
        "0303030303030303080808080808080808080808080808080808080808080808",
        "08080808080808080000000000000002006e0000000000000001ff0400000000",
        "00000000",
    ),
    "2cfc22ac973921a067004d053c2fb109218ae29c48b7c3dc2c6ea7f72edfe522",
);
const REPLAY_CHOICE: (&str, &str) = (
    concat!(
        "47425746000102018b52a2d5064aa101511b597d25d4ead449111c884b5278d2",
        "83a62999ac04cded000000010505050505050505050505050505050505050505",
        "0505050505050505050505050606060606060606060606060606060606060606",
        "0606060606060606060606060909090909090909090909090909090909090909",
        "0909090909090909090909090808080808080808080808080808080808080808",
        "0808080808080808080808080000000000000002006e0000000000000001ff03",
    ),
    "2ea0821699edd284f6cab454d246e3aa670d5d13edd27026180454f480a46bf8",
);

struct TestClock(Cell<Duration>);

impl Clock for TestClock {
    fn now(&self) -> Duration {
        self.0.get()
    }
}

struct TestCancellation(Cell<bool>);

impl Cancellation for TestCancellation {
    fn is_cancelled(&self) -> bool {
        self.0.get()
    }
}

fn with_context(test: impl FnOnce(&mut OperationContext<'_>)) {
    with_limits(OperationLimits::default(), test);
}

fn with_limits(limits: OperationLimits, test: impl FnOnce(&mut OperationContext<'_>)) {
    let clock = TestClock(Cell::new(Duration::ZERO));
    let cancel = TestCancellation(Cell::new(false));
    test(&mut OperationContext::new(limits, &clock, &cancel).unwrap());
}

const fn id(byte: u8) -> ContentId {
    ContentId::from_bytes([byte; 32])
}

const ENDPOINTS: Endpoints = Endpoints {
    base: id(1),
    ours: id(2),
    theirs: id(3),
};
const SOURCES: [ContentId; 2] = [id(5), id(6)];
const ROLES: Roles<'_> = Roles::LinearReplay {
    source: "s",
    candidate: "c",
    archive: "a",
    workspace: "w",
};
const REPLAY_STEP: Step = Step::LinearReplay {
    source_index: 1,
    original_parent: id(5),
    original_revision: id(6),
    mapped_parent: id(9),
};
const ADDRESS: RecordAddressRef<'_> = RecordAddressRef {
    namespace: &[0, b'n'],
    key: &[255],
};

fn replay() -> ReplayInputs<'static> {
    ReplayInputs {
        boundary: id(4),
        original_tip: id(6),
        onto: Onto::Observed {
            branch: "d",
            revision: id(7),
        },
        sources: SourceRevisions::new(&SOURCES),
    }
}

fn context_for(roles: Roles<'_>, inputs: ContentId) -> Context<'_> {
    Context {
        project: ProjectId::from_bytes([11; 16]),
        operation: WorkflowOperationId::from_bytes([12; 16]),
        declaration: id(13),
        inputs,
        roles,
    }
}

fn choice_for(step: Step, context: ContentId, selection: Selection<'_>) -> RecordChoice<'_> {
    RecordChoice {
        context,
        step,
        introduction_predecessor: id(8),
        address: ADDRESS,
        selection,
    }
}

fn raw(vector: (&str, &str)) -> Vec<u8> {
    hex::decode(vector.0).unwrap()
}

fn expected_digest(vector: (&str, &str)) -> ContentId {
    vector.1.parse().unwrap()
}

#[test]
fn literal_vectors_bind_both_kinds_and_each_record_type() {
    for (inputs, roles, step, selection, vectors) in [
        (
            Inputs::Integration(ENDPOINTS),
            Roles::Integration {
                target: "m",
                source: "s",
                workspace: "w",
            },
            Step::Integration(ENDPOINTS),
            Selection::Edited(&[]),
            [INTEGRATION_INPUTS, INTEGRATION_CONTEXT, INTEGRATION_CHOICE],
        ),
        (
            Inputs::LinearReplay(replay()),
            ROLES,
            REPLAY_STEP,
            Selection::Choose(Choice::Delete),
            [REPLAY_INPUTS, REPLAY_CONTEXT, REPLAY_CHOICE],
        ),
    ] {
        let [input, context, choice] = vectors;
        let expected_context = context_for(roles, expected_digest(input));
        let expected_choice = choice_for(step, expected_digest(context), selection);
        with_context(|cx| {
            for (vector, expected) in vectors.into_iter().zip([
                Record::Inputs(inputs),
                Record::Context(expected_context),
                Record::Choice(expected_choice),
            ]) {
                let bytes = raw(vector);
                assert_eq!(ContentId::hash(&bytes), expected_digest(vector));
                assert_eq!(encode(expected, cx).unwrap(), bytes);
                assert_eq!(decode(&bytes, cx).unwrap(), expected);
            }
            let context_bytes = raw(context);
            let inputs_bytes = raw(input);
            let choice_bytes = raw(choice);
            let plan = Plan::decode(&context_bytes, &inputs_bytes, cx).unwrap();
            assert_eq!(plan.context(), expected_context);
            assert_eq!(plan.inputs(), inputs);
            assert_eq!(plan.context_id(), expected_digest(context));
            let Record::Choice(decoded) = decode(&choice_bytes, cx).unwrap() else {
                panic!("expected a choice");
            };
            plan.check_choice(decoded, step, id(8)).unwrap();
            assert_eq!(cx.work().staging_bytes, 0);
        });
    }
}

#[test]
fn every_truncation_trailing_byte_and_unknown_envelope_tag_is_refused() {
    for vector in [
        INTEGRATION_INPUTS,
        REPLAY_INPUTS,
        INTEGRATION_CONTEXT,
        REPLAY_CONTEXT,
        INTEGRATION_CHOICE,
        REPLAY_CHOICE,
    ] {
        let bytes = raw(vector);
        for end in 0..bytes.len() {
            with_context(|cx| assert!(decode(&bytes[..end], cx).is_err()));
        }
        let mut trailing = bytes.clone();
        trailing.push(0);
        with_context(|cx| assert!(decode(&trailing, cx).is_err()));
        for offset in [0, 4, 5, 6, 7] {
            let mut unknown = bytes.clone();
            unknown[offset] = 255;
            with_context(|cx| assert!(decode(&unknown, cx).is_err()));
        }
    }
}

#[test]
fn rejects_oversize_encoded_fields_before_slicing_and_unknown_body_tags() {
    let mut choice = raw(REPLAY_CHOICE);
    let choice_tag = choice.len() - 1;
    choice[choice_tag] = 5;
    with_context(|cx| assert!(decode(&choice, cx).is_err()));
    choice[172..180].copy_from_slice(&u64::MAX.to_be_bytes());
    with_context(|cx| {
        assert!(matches!(
            decode(&choice, cx),
            Err(Error::Limit("encoded field length"))
        ));
        assert_eq!(cx.work().staging_bytes, 0);
    });

    let mut input = raw(REPLAY_INPUTS);
    input[72] = 2;
    with_context(|cx| assert!(decode(&input, cx).is_err()));
    input[72] = 1;
    input[114..118].copy_from_slice(&u32::MAX.to_be_bytes());
    with_context(|cx| {
        assert!(matches!(
            decode(&input, cx),
            Err(Error::Limit("workflow source revisions"))
        ))
    });
}

#[test]
fn binds_original_replay_inputs_mapped_parent_and_decision_introduction() {
    with_context(|cx| {
        let context = raw(REPLAY_CONTEXT);
        let inputs = raw(REPLAY_INPUTS);
        let plan = Plan::decode(&context, &inputs, cx).unwrap();
        let first = Step::LinearReplay {
            source_index: 0,
            original_parent: id(4),
            original_revision: id(5),
            mapped_parent: id(7),
        };
        assert_eq!(plan.replay_step(0, id(7)).unwrap(), first);
        assert!(plan.replay_step(0, id(9)).is_err());
        assert_eq!(plan.replay_step(1, id(9)).unwrap(), REPLAY_STEP);
        assert!(plan.replay_step(2, id(9)).is_err());
        let choice_bytes = raw(REPLAY_CHOICE);
        let Record::Choice(choice) = decode(&choice_bytes, cx).unwrap() else {
            panic!()
        };
        assert!(plan.check_choice(choice, first, id(8)).is_err());
        assert!(
            plan.check_choice(choice, plan.replay_step(1, id(10)).unwrap(), id(8))
                .is_err()
        );
        assert!(plan.check_choice(choice, REPLAY_STEP, id(10)).is_err());

        let foreign_choice = RecordChoice {
            context: id(20),
            ..choice
        };
        assert!(
            plan.check_choice(foreign_choice, REPLAY_STEP, id(8))
                .is_err()
        );
        let false_step = Step::LinearReplay {
            source_index: 1,
            original_parent: id(4),
            original_revision: id(6),
            mapped_parent: id(9),
        };
        assert!(
            plan.check_choice(
                RecordChoice {
                    step: false_step,
                    ..choice
                },
                false_step,
                id(8)
            )
            .is_err()
        );

        let mut changed = inputs;
        changed[82] ^= 1; // Change the onto revision while preserving framing and range.
        assert!(decode(&changed, cx).is_ok());
        assert!(Plan::decode(&context, &changed, cx).is_err());
        assert!(Plan::decode(&context, &raw(INTEGRATION_INPUTS), cx).is_err());
        assert!(Plan::decode(&raw(INTEGRATION_CONTEXT), &changed, cx).is_err());
    });
}

#[test]
fn refuses_invalid_roles_ranges_and_steps_even_on_encoding() {
    with_context(|cx| {
        for branch in ["", "../m", "a//b", "w", "é"] {
            let roles = Roles::Integration {
                target: branch,
                source: "s",
                workspace: "w",
            };
            assert!(encode(Record::Context(context_for(roles, id(13))), cx).is_err());
        }
        for sources in [
            vec![],
            vec![id(5)],
            vec![id(5), id(5), id(6)],
            vec![id(4), id(6)],
        ] {
            let replay = ReplayInputs {
                sources: SourceRevisions::new(&sources),
                ..replay()
            };
            assert!(encode(Record::Inputs(Inputs::LinearReplay(replay)), cx).is_err());
        }
        let too_many = vec![id(5); MAX_REPLAY_SOURCES + 1];
        let oversized = ReplayInputs {
            sources: SourceRevisions::new(&too_many),
            ..replay()
        };
        assert!(matches!(
            encode(Record::Inputs(Inputs::LinearReplay(oversized)), cx),
            Err(Error::Limit("workflow source revisions"))
        ));
        let duplicate_parents = Endpoints {
            theirs: ENDPOINTS.ours,
            ..ENDPOINTS
        };
        assert!(encode(Record::Inputs(Inputs::Integration(duplicate_parents)), cx).is_err());
        let bad_index = Step::LinearReplay {
            source_index: MAX_REPLAY_SOURCES as u32,
            original_parent: id(5),
            original_revision: id(6),
            mapped_parent: id(9),
        };
        assert!(
            encode(
                Record::Choice(choice_for(bad_index, id(1), Selection::Edited(&[]))),
                cx
            )
            .is_err()
        );

        let onto_workspace = ReplayInputs {
            onto: Onto::Observed {
                branch: "w",
                revision: id(7),
            },
            ..replay()
        };
        let inputs = encode(Record::Inputs(Inputs::LinearReplay(onto_workspace)), cx).unwrap();
        let context = encode(
            Record::Context(context_for(ROLES, ContentId::hash(&inputs))),
            cx,
        )
        .unwrap();
        assert!(Plan::decode(&context, &inputs, cx).is_err());
    });
}

#[test]
fn full_range_preserves_order_and_choices_keep_deletion_and_empty_distinct() {
    with_context(|cx| {
        let ids = (0..MAX_REPLAY_SOURCES)
            .map(|index| ContentId::hash(&index.to_be_bytes()))
            .collect::<Vec<_>>();
        let inputs = Inputs::LinearReplay(ReplayInputs {
            sources: SourceRevisions::new(&ids),
            original_tip: *ids.last().unwrap(),
            onto: Onto::Pinned(id(7)),
            ..replay()
        });
        let bytes = encode(Record::Inputs(inputs), cx).unwrap();
        assert_eq!(decode(&bytes, cx).unwrap(), Record::Inputs(inputs));

        let selections = [
            Selection::Choose(Choice::Base),
            Selection::Choose(Choice::Ours),
            Selection::Choose(Choice::Theirs),
            Selection::Choose(Choice::Delete),
            Selection::Edited(&[]),
            Selection::Edited(&[0, 255]),
        ];
        let mut encodings = std::collections::BTreeSet::new();
        for selection in selections {
            let choice = Record::Choice(choice_for(REPLAY_STEP, id(3), selection));
            let encoded = encode(choice, cx).unwrap();
            assert_eq!(decode(&encoded, cx).unwrap(), choice);
            assert!(encodings.insert(encoded));
        }
    });
}

#[test]
fn refuses_cumulative_limits_before_allocating_and_decoding_borrows_payload() {
    let payload = [55; 256];
    let choice = Record::Choice(choice_for(REPLAY_STEP, id(3), Selection::Edited(&payload)));
    let mut bytes = Vec::new();
    with_context(|cx| bytes = encode(choice, cx).unwrap());
    let size = bytes.len();
    let metadata = size - payload.len();

    with_limits(
        OperationLimits {
            max_input_bytes: size,
            max_output_bytes: size,
            max_metadata_bytes: metadata * 2,
            max_staging_bytes: size,
            max_records: 2,
            ..OperationLimits::default()
        },
        |cx| {
            let Record::Choice(decoded) = decode(&bytes, cx).unwrap() else {
                panic!()
            };
            let Selection::Edited(value) = decoded.selection else {
                panic!()
            };
            assert!(std::ptr::eq(value, &bytes[size - payload.len()..]));
            assert_eq!(encode(choice, cx).unwrap(), bytes);
            assert_eq!(cx.work().peak_staging_bytes, size);
            assert_eq!(cx.work().staging_bytes, 0);
            assert!(matches!(
                decode(&bytes, cx),
                Err(Error::Limit("adapter input bytes"))
            ));
        },
    );
    for limits in [
        OperationLimits {
            max_metadata_bytes: metadata - 1,
            ..OperationLimits::default()
        },
        OperationLimits {
            max_output_bytes: size - 1,
            ..OperationLimits::default()
        },
        OperationLimits {
            max_staging_bytes: size - 1,
            ..OperationLimits::default()
        },
        OperationLimits {
            max_work: size - 1,
            ..OperationLimits::default()
        },
        OperationLimits {
            max_value_bytes: payload.len() - 1,
            ..OperationLimits::default()
        },
    ] {
        with_limits(limits, |cx| {
            assert!(matches!(encode(choice, cx), Err(Error::Limit(_))));
            assert_eq!(cx.work().peak_staging_bytes, 0);
        });
    }
}

#[test]
fn checks_cancellation_and_deadline_before_processing() {
    let clock = TestClock(Cell::new(Duration::ZERO));
    let cancel = TestCancellation(Cell::new(false));
    let mut cx = OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
    cancel.0.set(true);
    assert!(decode(&raw(REPLAY_INPUTS), &mut cx).is_err());
    cancel.0.set(false);
    clock.0.set(cx.limits().max_duration);
    assert!(matches!(
        encode(Record::Inputs(Inputs::LinearReplay(replay())), &mut cx),
        Err(Error::Limit("adapter duration"))
    ));
    assert_eq!(cx.work().staging_bytes, 0);
}

#[path = "lifecycle/tests.rs"]
mod lifecycle_tests;
