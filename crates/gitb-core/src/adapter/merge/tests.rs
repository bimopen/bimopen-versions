// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use crate::adapter::{RecordAddressRef, RecordRef};

const CHOICES: [Choice; 4] = [Choice::Base, Choice::Ours, Choice::Theirs, Choice::Delete];

#[test]
fn fixed_presence_empty_and_two_value_truth_table_preserves_exact_alternatives() {
    // Each matrix fixes base; rows fix ours, columns theirs. N, empty, A, B are
    // distinct values. O/T select an exact side; A/D/C denote add/delete/edit
    // conflicts. These literal matrices are independent of the implementation.
    let expected = [
        ["OTTT", "OAAA", "OAAA", "OAAA"],
        ["OODD", "TOTT", "DOOC", "DOCO"],
        ["ODOD", "DOOC", "TTOT", "DCOO"],
        ["ODDO", "DOCO", "DCOO", "TTTO"],
    ];
    let values: [Option<&[u8]>; 4] = [None, Some(b""), Some(b"A"), Some(b"B")];
    for (b, base) in values.into_iter().enumerate() {
        for (o, ours) in values.into_iter().enumerate() {
            for (t, theirs) in values.into_iter().enumerate() {
                let decision = match expected[b][o].as_bytes()[t] {
                    b'O' => Decision::Selected(ours),
                    b'T' => Decision::Selected(theirs),
                    b'A' => Decision::Conflict(Conflict::ConcurrentAdd),
                    b'D' => Decision::Conflict(Conflict::EditDelete),
                    b'C' => Decision::Conflict(Conflict::EditEdit),
                    _ => unreachable!(),
                };
                assert_eq!(classify(base, ours, theirs), decision, "{b}/{o}/{t}");
                assert_eq!(
                    classify(base, theirs, ours),
                    decision,
                    "symmetry {b}/{o}/{t}"
                );
                match decision {
                    Decision::Selected(value) => {
                        assert_eq!(select(base, ours, theirs, None), Ok(value));
                        for choice in CHOICES {
                            assert_eq!(
                                select(base, ours, theirs, Some(choice)),
                                Err(SelectionError::ChoiceForAutomaticRecord)
                            );
                        }
                    }
                    Decision::Conflict(_) => {
                        assert_eq!(
                            select(base, ours, theirs, None),
                            Err(SelectionError::UnresolvedConflict)
                        );
                        for (choice, value) in CHOICES.into_iter().zip([base, ours, theirs, None]) {
                            assert_eq!(select(base, ours, theirs, Some(choice)), Ok(value));
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn raw_record_addresses_are_not_replaced_by_payload_equality_or_names() {
    let row = |namespace| RecordRef {
        address: RecordAddressRef {
            namespace,
            key: b"same-key",
        },
        value: b"same-payload",
    };
    let (base, ours, theirs) = (row(b"base"), row(b"left"), row(b"right"));
    assert_eq!(
        classify(Some(base), Some(ours), Some(theirs)),
        Decision::Conflict(Conflict::EditEdit)
    );
    assert_eq!(
        select(Some(base), Some(ours), Some(theirs), Some(Choice::Ours)),
        Ok(Some(ours))
    );
    assert_eq!(
        classify(None, Some(ours), Some(ours)),
        Decision::Conflict(Conflict::ConcurrentAdd)
    );
}

#[test]
fn borrowed_noncopy_inputs_need_neither_payload_clones_nor_equality_for_new_additions() {
    #[derive(Debug)]
    struct NoEquality(Vec<u8>);
    impl PartialEq for NoEquality {
        fn eq(&self, _: &Self) -> bool {
            panic!("independent additions need no content comparison");
        }
    }
    let left = NoEquality(vec![1; 1024]);
    let right = NoEquality(vec![1; 1024]);
    assert!(matches!(
        classify(None, Some(&left), Some(&right)),
        Decision::Conflict(Conflict::ConcurrentAdd)
    ));
    let selected = select(None, Some(&left), Some(&right), Some(Choice::Theirs))
        .unwrap()
        .unwrap();
    assert!(std::ptr::eq(selected, &right));
    assert_eq!(selected.0.as_ptr(), right.0.as_ptr());
}
