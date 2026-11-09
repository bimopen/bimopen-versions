// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;

// Literal GBWF vectors derived independently of the Rust framing and hashing.

const I_ACTIVE: &str = concat!(
    "4742574600010300b8bd324614d290ef066b8895e171efa006a5e5c62a5ec4f0",
    "c7e2df02d827646e00",
);
const I_FINALIZED: &str = concat!(
    "4742574600010300b8bd324614d290ef066b8895e171efa006a5e5c62a5ec4f0",
    "c7e2df02d827646e011212121212121212121212121212121212121212121212",
    "12121212121212121258ae2d1c580c638f3ea2b6f6bd2d189a309240a499b7f2",
    "fd23c3e100e411b27e0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0e0e0e0e0e0e0e",
    "0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e09090909090909",
    "09090909090909090909090909090909090909090909090909",
);
const I_CANCELLED: &str = concat!(
    "4742574600010300b8bd324614d290ef066b8895e171efa006a5e5c62a5ec4f0",
    "c7e2df02d827646e021212121212121212121212121212121212121212121212",
    "121212121212121212",
);
const R_ACTIVE: &str = concat!(
    "47425746000103018b52a2d5064aa101511b597d25d4ead449111c884b5278d2",
    "83a62999ac04cded000000000707070707070707070707070707070707070707",
    "0707070707070707070707075a8af8e2b75ef513963f50d5ce81570dbd8e08c2",
    "578221a63120d8c9376e56c700",
);
const R_INTERMEDIATE: &str = concat!(
    "47425746000103018b52a2d5064aa101511b597d25d4ead449111c884b5278d2",
    "83a62999ac04cded000000010909090909090909090909090909090909090909",
    "09090909090909090909090935859eb0568dcd367da0bbaf5c8afc007198e1c9",
    "098c2dd7c7755c9c7621fdbe00",
);
const R_READY: &str = concat!(
    "47425746000103018b52a2d5064aa101511b597d25d4ead449111c884b5278d2",
    "83a62999ac04cded000000020909090909090909090909090909090909090909",
    "090909090909090909090909e916e5a94fb807111690b0b081f60618db6165ff",
    "3871cb0d54d7f169f291edde01",
);
const R_PUBLISHED: &str = concat!(
    "47425746000103018b52a2d5064aa101511b597d25d4ead449111c884b5278d2",
    "83a62999ac04cded000000020909090909090909090909090909090909090909",
    "090909090909090909090909e916e5a94fb807111690b0b081f60618db6165ff",
    "3871cb0d54d7f169f291edde0215151515151515151515151515151515151515",
    "151515151515151515151515150b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b161616",
    "1616161616161616161616161616161616161616161616161616161616",
);
const R_CANCELLED: &str = concat!(
    "47425746000103018b52a2d5064aa101511b597d25d4ead449111c884b5278d2",
    "83a62999ac04cded000000020909090909090909090909090909090909090909",
    "090909090909090909090909e916e5a94fb807111690b0b081f60618db6165ff",
    "3871cb0d54d7f169f291edde0315151515151515151515151515151515151515",
    "15151515151515151515151515",
);
const R_APPLIED: &str = concat!(
    "47425746000104018b52a2d5064aa101511b597d25d4ead449111c884b5278d2",
    "83a62999ac04cded000000000404040404040404040404040404040404040404",
    "0404040404040404040404040505050505050505050505050505050505050505",
    "0505050505050505050505050707070707070707070707070707070707070707",
    "0707070707070707070707071313131313131313131313131313131313131313",
    "131313131313131313131313251351cdfa246adb2665ab6d5356b4523b78e982",
    "312ff03f31f62bfa0c730c7d000a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0e0e0e",
    "0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e090909",
    "0909090909090909090909090909090909090909090909090909090909",
);
const R_SKIPPED: &str = concat!(
    "47425746000104018b52a2d5064aa101511b597d25d4ead449111c884b5278d2",
    "83a62999ac04cded000000010505050505050505050505050505050505050505",
    "0505050505050505050505050606060606060606060606060606060606060606",
    "0606060606060606060606060909090909090909090909090909090909090909",
    "0909090909090909090909091414141414141414141414141414141414141414",
    "14141414141414141414141474562890f811624750e0e1f95464f41eb34111fd",
    "7277a2fd7175845d40c99a0901",
);

fn expect(record: Record<'_>, vector: &str, cx: &mut OperationContext<'_>) -> Vec<u8> {
    let bytes = hex::decode(vector).unwrap();
    assert_eq!(decode(&bytes, cx).unwrap(), record);
    assert_eq!(encode(record, cx).unwrap(), bytes);
    bytes
}

fn load_replay(state: &str, cx: &mut OperationContext<'_>) -> ReplayState {
    let bytes = hex::decode(state).unwrap();
    let Record::State(State::LinearReplay(state)) = decode(&bytes, cx).unwrap() else {
        panic!("expected linear replay state");
    };
    state
}

fn model(revision: ContentId) -> ModelCommit {
    ModelCommit {
        transaction: crate::TransactionId::from_bytes([10; 16]),
        request: id(14),
        revision,
    }
}

#[test]
fn integration_lifecycle_matches_literal_records_and_refuses_terminal_reuse() {
    with_context(|cx| {
        let context = raw(INTEGRATION_CONTEXT);
        let inputs = raw(INTEGRATION_INPUTS);
        let choice = raw(INTEGRATION_CHOICE);
        let plan = Plan::decode(&context, &inputs, cx).unwrap();
        let initial = plan.initial_state();
        expect(Record::State(initial), I_ACTIVE, cx);
        let State::Integration(active) = initial else {
            panic!()
        };
        let choices = plan
            .choice_set_digest(Step::Integration(ENDPOINTS), [choice.as_slice()], cx)
            .unwrap();
        let completion = IntegrationCompletion {
            workspace_predecessor: id(18),
            choices,
            model: model(id(9)),
        };
        let finalized = plan.finalize_integration(active, completion).unwrap();
        expect(
            Record::State(State::Integration(finalized)),
            I_FINALIZED,
            cx,
        );
        assert!(plan.finalize_integration(finalized, completion).is_err());
        assert!(plan.cancel(State::Integration(finalized), id(18)).is_err());
        for reused in [ENDPOINTS.ours, ENDPOINTS.theirs] {
            assert!(
                plan.finalize_integration(
                    active,
                    IntegrationCompletion {
                        model: model(reused),
                        ..completion
                    }
                )
                .is_err()
            );
        }
        let cancelled = plan.cancel(initial, id(18)).unwrap();
        expect(Record::State(cancelled), I_CANCELLED, cx);
        assert!(plan.cancel(cancelled, id(18)).is_err());
        let State::Integration(cancelled) = cancelled else {
            panic!()
        };
        assert!(plan.finalize_integration(cancelled, completion).is_err());
    });
}

#[test]
fn replay_apply_skip_publish_and_cancel_match_literal_records() {
    with_context(|cx| {
        let context = raw(REPLAY_CONTEXT);
        let inputs = raw(REPLAY_INPUTS);
        let choice = raw(REPLAY_CHOICE);
        let plan = Plan::decode(&context, &inputs, cx).unwrap();
        let initial = plan.initial_state();
        expect(Record::State(initial), R_ACTIVE, cx);
        let State::LinearReplay(active) = initial else {
            panic!()
        };
        let first = plan.replay_step(0, id(7)).unwrap();
        let choices = plan.choice_set_digest(first, [], cx).unwrap();
        let applied = ReplayMapping {
            context: plan.context_id(),
            source_index: 0,
            original_parent: id(4),
            original_revision: id(5),
            mapped_parent: id(7),
            workspace_predecessor: id(19),
            choices,
            outcome: ReplayOutcome::Applied(model(id(9))),
        };
        let encoded = expect(Record::ReplayMapping(applied), R_APPLIED, cx);
        let intermediate = plan.advance_replay(active, &encoded, id(19), cx).unwrap();
        expect(
            Record::State(State::LinearReplay(intermediate)),
            R_INTERMEDIATE,
            cx,
        );

        let second = plan.replay_step(1, id(9)).unwrap();
        let choices = plan
            .choice_set_digest(second, [choice.as_slice()], cx)
            .unwrap();
        let skipped = ReplayMapping {
            source_index: 1,
            original_parent: id(5),
            original_revision: id(6),
            mapped_parent: id(9),
            workspace_predecessor: id(20),
            choices,
            outcome: ReplayOutcome::Skipped,
            ..applied
        };
        let encoded = expect(Record::ReplayMapping(skipped), R_SKIPPED, cx);
        let ready = plan
            .advance_replay(intermediate, &encoded, id(20), cx)
            .unwrap();
        assert_eq!(intermediate.mapped_tip, ready.mapped_tip);
        assert_eq!(ready.next_index, 2);
        assert_ne!(intermediate.mapping_digest, ready.mapping_digest);
        expect(Record::State(State::LinearReplay(ready)), R_READY, cx);

        let publication = ReplayPublication {
            workspace_predecessor: id(21),
            transaction: crate::TransactionId::from_bytes([11; 16]),
            event: id(22),
        };
        assert!(plan.publish_replay(active, publication).is_err());
        let published = plan.publish_replay(ready, publication).unwrap();
        expect(
            Record::State(State::LinearReplay(published)),
            R_PUBLISHED,
            cx,
        );
        assert!(plan.publish_replay(published, publication).is_err());
        assert!(plan.advance_replay(ready, &encoded, id(20), cx).is_err());
        assert!(plan.cancel(State::LinearReplay(published), id(21)).is_err());
        let cancelled = plan.cancel(State::LinearReplay(ready), id(21)).unwrap();
        expect(Record::State(cancelled), R_CANCELLED, cx);
        let State::LinearReplay(cancelled) = cancelled else {
            panic!()
        };
        assert!(plan.publish_replay(cancelled, publication).is_err());
        assert!(
            plan.advance_replay(cancelled, &encoded, id(20), cx)
                .is_err()
        );

        let cancelled_early = plan.cancel(initial, id(19)).unwrap();
        plan.check_state(cancelled_early).unwrap();
        let State::LinearReplay(cancelled_early) = cancelled_early else {
            panic!()
        };
        assert_eq!(cancelled_early.next_index, 0);
        assert_eq!(cancelled_early.mapped_tip, active.mapped_tip);
        assert_eq!(cancelled_early.mapping_digest, active.mapping_digest);
    });
}

#[test]
fn refuses_wrong_predecessors_reordered_mappings_and_forged_replay_cursors() {
    with_context(|cx| {
        let context = raw(REPLAY_CONTEXT);
        let inputs = raw(REPLAY_INPUTS);
        let plan = Plan::decode(&context, &inputs, cx).unwrap();
        let active = load_replay(R_ACTIVE, cx);
        let intermediate = load_replay(R_INTERMEDIATE, cx);
        let first = hex::decode(R_APPLIED).unwrap();
        let second = hex::decode(R_SKIPPED).unwrap();
        assert!(plan.advance_replay(active, &first, id(8), cx).is_err());
        assert!(plan.advance_replay(active, &second, id(20), cx).is_err());
        assert!(
            plan.advance_replay(intermediate, &first, id(19), cx)
                .is_err()
        );

        for offset in [8, 44, 76, 108] {
            let mut foreign = first.clone();
            foreign[offset] ^= 1;
            assert!(decode(&foreign, cx).is_ok());
            assert!(plan.advance_replay(active, &foreign, id(19), cx).is_err());
        }
        for forged in [
            ReplayState {
                context: id(2),
                ..active
            },
            ReplayState {
                mapped_tip: id(2),
                ..active
            },
            ReplayState {
                mapping_digest: id(2),
                ..active
            },
            ReplayState {
                next_index: 2,
                ..active
            },
            ReplayState {
                next_index: 1,
                phase: ReplayPhase::Ready,
                ..active
            },
        ] {
            assert!(plan.check_state(State::LinearReplay(forged)).is_err());
        }
        let integration = {
            let bytes = hex::decode(I_ACTIVE).unwrap();
            let Record::State(state) = decode(&bytes, cx).unwrap() else {
                panic!()
            };
            state
        };
        assert!(plan.check_state(integration).is_err());

        let Record::ReplayMapping(mapping) = decode(&first, cx).unwrap() else {
            panic!()
        };
        for reused in [mapping.original_revision, mapping.mapped_parent] {
            assert!(
                encode(
                    Record::ReplayMapping(ReplayMapping {
                        outcome: ReplayOutcome::Applied(model(reused)),
                        ..mapping
                    }),
                    cx
                )
                .is_err()
            );
        }
    });
}

#[test]
fn lifecycle_decoder_rejects_truncation_trailing_bytes_and_mixed_tags() {
    for vector in [
        I_ACTIVE,
        I_FINALIZED,
        I_CANCELLED,
        R_ACTIVE,
        R_INTERMEDIATE,
        R_READY,
        R_PUBLISHED,
        R_CANCELLED,
        R_APPLIED,
        R_SKIPPED,
    ] {
        let bytes = hex::decode(vector).unwrap();
        for len in 0..bytes.len() {
            with_context(|cx| assert!(decode(&bytes[..len], cx).is_err()));
        }
        let mut extended = bytes.clone();
        extended.push(0);
        with_context(|cx| assert!(decode(&extended, cx).is_err()));
        for offset in [5, 6, 7] {
            let mut unknown = bytes.clone();
            unknown[offset] = 255;
            with_context(|cx| assert!(decode(&unknown, cx).is_err()));
        }
        let phase_tag = match (bytes[6], bytes[7]) {
            (3, 0) => 40,
            (3, 1) => 108,
            (4, 1) => 204,
            _ => panic!(),
        };
        let mut unknown = bytes.clone();
        unknown[phase_tag] = 255;
        with_context(|cx| assert!(decode(&unknown, cx).is_err()));
        let mut wrong_kind = bytes;
        wrong_kind[7] ^= 1;
        with_context(|cx| assert!(decode(&wrong_kind, cx).is_err()));
    }

    with_context(|cx| {
        let mut invalid = hex::decode(R_READY).unwrap();
        invalid[40..44].copy_from_slice(&0u32.to_be_bytes());
        assert!(decode(&invalid, cx).is_err());
        invalid[40..44].copy_from_slice(&u32::MAX.to_be_bytes());
        assert!(matches!(
            decode(&invalid, cx),
            Err(Error::Limit("workflow replay index"))
        ));
    });
}

#[test]
fn choice_set_binds_scope_order_and_exact_bytes_under_cumulative_limits() {
    let context = raw(REPLAY_CONTEXT);
    let inputs = raw(REPLAY_INPUTS);
    let first = raw(REPLAY_CHOICE);
    let mut second = Vec::new();
    with_context(|cx| {
        let plan = Plan::decode(&context, &inputs, cx).unwrap();
        let Record::Choice(choice) = decode(&first, cx).unwrap() else {
            panic!()
        };
        second = encode(
            Record::Choice(RecordChoice {
                address: RecordAddressRef {
                    namespace: b"z",
                    key: b"",
                },
                introduction_predecessor: id(12),
                ..choice
            }),
            cx,
        )
        .unwrap();
        let set = plan
            .choice_set_digest(REPLAY_STEP, [first.as_slice(), second.as_slice()], cx)
            .unwrap();
        assert_ne!(
            set,
            plan.choice_set_digest(REPLAY_STEP, [first.as_slice()], cx)
                .unwrap()
        );
        assert!(
            plan.choice_set_digest(REPLAY_STEP, [second.as_slice(), first.as_slice()], cx)
                .is_err()
        );
        assert!(
            plan.choice_set_digest(REPLAY_STEP, [first.as_slice(), first.as_slice()], cx)
                .is_err()
        );
        let other_step = plan.replay_step(0, id(7)).unwrap();
        assert!(
            plan.choice_set_digest(other_step, [first.as_slice()], cx)
                .is_err()
        );
        assert_ne!(
            plan.choice_set_digest(REPLAY_STEP, [], cx).unwrap(),
            plan.choice_set_digest(other_step, [], cx).unwrap()
        );

        let mut changed = first.clone();
        changed[140] ^= 1; // Choice introduction predecessor, independent of checkpoint.
        assert_ne!(
            set,
            plan.choice_set_digest(REPLAY_STEP, [changed.as_slice(), second.as_slice()], cx)
                .unwrap()
        );
        assert!(
            plan.choice_set_digest(REPLAY_STEP, [raw(INTEGRATION_CHOICE).as_slice()], cx)
                .is_err()
        );
    });
    with_limits(
        OperationLimits {
            max_records: 1,
            ..OperationLimits::default()
        },
        |cx| {
            let plan = Plan::decode(&context, &inputs, cx).unwrap();
            assert!(matches!(
                plan.choice_set_digest(REPLAY_STEP, [first.as_slice(), second.as_slice()], cx),
                Err(Error::Limit("adapter records"))
            ));
            assert_eq!(cx.work().staging_bytes, 0);
        },
    );
}
