// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Independent whole-record alternatives; no dependency or geometry certificate.
use bimv_bimopen::{
    AdapterLimits, NativeSnapshot, RecordKey,
    merge::{MergeKey, apply_record_resolutions, plan_three_way},
    resolution::{RecordResolution, RecordResolutionChoice as Choice},
};

fn element(id: u64, marker: u8) -> Vec<u8> {
    let mut raw = vec![1, 0x84, 0xa2, b'i', b'd', 0xcf];
    raw.extend(id.to_be_bytes());
    raw.extend([
        0xa7, b'e', b'l', b'e', b'm', b'e', b'n', b't', 0xa4, b'W', b'a', b'l', b'l', 0xa1, b'x',
        marker,
    ]);
    raw.extend([0xa1, b'u', 0xc4, 3, 0, 255, 0xc1]);
    raw
}
fn header(marker: u8) -> Vec<u8> {
    vec![0x81, 0xa1, b'x', marker]
}
fn base() -> NativeSnapshot {
    NativeSnapshot {
        records: [
            (RecordKey::Meta("format".into()), b"bimopen".to_vec()),
            (
                RecordKey::Meta("version".into()),
                2u32.to_le_bytes().to_vec(),
            ),
            (RecordKey::Meta("header".into()), header(0)),
            (RecordKey::Element(7), element(7, 0)),
            (RecordKey::Blob(vec![255, 0, 128]), vec![0xc1, 0, 255]),
            (RecordKey::Family(8), Vec::new()),
        ]
        .into(),
    }
}
fn divergent() -> (NativeSnapshot, NativeSnapshot, NativeSnapshot) {
    let b = base();
    let mut o = b.clone();
    let mut t = b.clone();
    o.records.insert(RecordKey::Element(7), element(7, 1));
    t.records.insert(RecordKey::Element(7), element(7, 2));
    (b, o, t)
}
fn resolution(
    b: &NativeSnapshot,
    o: &NativeSnapshot,
    t: &NativeSnapshot,
    key: MergeKey,
    choice: Choice,
) -> RecordResolution {
    let p = plan_three_way(b, o, t, AdapterLimits::default()).unwrap();
    RecordResolution {
        conflict: p.conflicts.iter().find(|c| c.key == key).unwrap().id,
        choice,
    }
}
fn apply(
    b: &NativeSnapshot,
    o: &NativeSnapshot,
    t: &NativeSnapshot,
    choices: &[RecordResolution],
) -> bimv_bimopen::Result<NativeSnapshot> {
    apply_record_resolutions(b, o, t, choices, AdapterLimits::default())
}
#[test]
fn all_original_choices_and_owned_edit_match_independent_complete_snapshots() {
    let (b, o, t) = divergent();
    let before = (b.clone(), o.clone(), t.clone());
    for (choice, value) in [
        (Choice::Base, Some(element(7, 0))),
        (Choice::Ours, Some(element(7, 1))),
        (Choice::Theirs, Some(element(7, 2))),
        (Choice::Delete, None),
        (
            Choice::Edited {
                key: RecordKey::Element(7),
                raw: element(7, 3),
            },
            Some(element(7, 3)),
        ),
    ] {
        let r = resolution(&b, &o, &t, MergeKey::Element(7), choice);
        let mut expected = b.clone();
        match value {
            Some(v) => {
                expected.records.insert(RecordKey::Element(7), v);
            }
            None => {
                expected.records.remove(&RecordKey::Element(7));
            }
        }
        assert_eq!(apply(&b, &o, &t, &[r]).unwrap(), expected);
    }
    assert_eq!((b, o, t), before);
}
#[test]
fn same_high_identity_can_change_placement_but_never_be_renumbered() {
    let high = u64::MAX - 2;
    let mut b = base();
    b.records.remove(&RecordKey::Element(7));
    b.records.insert(RecordKey::Element(high), element(high, 0));
    let mut o = b.clone();
    o.records.remove(&RecordKey::Element(high));
    o.records.insert(RecordKey::Type(high), element(high, 1));
    let mut t = b.clone();
    t.records.remove(&RecordKey::Element(high));
    t.records.insert(RecordKey::View(high), element(high, 2));
    let r = resolution(
        &b,
        &o,
        &t,
        MergeKey::Element(high),
        Choice::Edited {
            key: RecordKey::Element(high),
            raw: element(high, 3),
        },
    );
    let actual = apply(&b, &o, &t, &[r]).unwrap();
    let mut expected = b.clone();
    expected
        .records
        .insert(RecordKey::Element(high), element(high, 3));
    assert_eq!(actual, expected);
    for (key, raw) in [
        (RecordKey::Element(high - 1), element(high - 1, 3)),
        (RecordKey::Type(high), element(high - 1, 3)),
        (RecordKey::Family(high), vec![1]),
    ] {
        let r = resolution(
            &b,
            &o,
            &t,
            MergeKey::Element(high),
            Choice::Edited { key, raw },
        );
        assert!(apply(&b, &o, &t, &[r]).is_err());
    }
}
#[test]
fn concurrent_add_and_edit_delete_accept_distinct_edited_solutions_with_automatic_rows() {
    let b = base();
    let mut o = b.clone();
    let mut t = b.clone();
    o.records.insert(RecordKey::Element(13), element(13, 1));
    t.records.insert(RecordKey::Type(13), element(13, 2));
    o.records.remove(&RecordKey::Element(7));
    t.records.insert(RecordKey::Element(7), element(7, 2));
    t.records
        .insert(RecordKey::Meta("automatic".into()), vec![0, 255]);
    let choices = [
        resolution(
            &b,
            &o,
            &t,
            MergeKey::Element(13),
            Choice::Edited {
                key: RecordKey::View(13),
                raw: element(13, 3),
            },
        ),
        resolution(
            &b,
            &o,
            &t,
            MergeKey::Element(7),
            Choice::Edited {
                key: RecordKey::Type(7),
                raw: element(7, 3),
            },
        ),
    ];
    let actual = apply(&b, &o, &t, &choices).unwrap();
    let mut expected = b.clone();
    expected.records.remove(&RecordKey::Element(7));
    expected.records.insert(RecordKey::Type(7), element(7, 3));
    expected.records.insert(RecordKey::View(13), element(13, 3));
    expected
        .records
        .insert(RecordKey::Meta("automatic".into()), vec![0, 255]);
    assert_eq!(actual, expected);
}
#[test]
fn opaque_empty_replacement_is_present_while_delete_is_absent_and_keys_are_exact() {
    let b = base();
    let mut o = b.clone();
    let mut t = b.clone();
    let key = RecordKey::Blob(vec![255, 0, 128]);
    o.records.insert(key.clone(), vec![1]);
    t.records.insert(key.clone(), vec![2]);
    for (choice, present) in [
        (
            Choice::Edited {
                key: key.clone(),
                raw: Vec::new(),
            },
            true,
        ),
        (Choice::Delete, false),
    ] {
        let r = resolution(&b, &o, &t, MergeKey::Record(key.clone()), choice);
        let actual = apply(&b, &o, &t, &[r]).unwrap();
        assert_eq!(actual.records.get(&key), present.then_some(&Vec::new()));
    }
    let r = resolution(
        &b,
        &o,
        &t,
        MergeKey::Record(key.clone()),
        Choice::Edited {
            key: RecordKey::Blob(vec![255, 0, 129]),
            raw: vec![3],
        },
    );
    assert!(apply(&b, &o, &t, &[r]).is_err());
}
#[test]
fn malformed_header_and_redirected_version_or_journal_do_not_create_a_candidate() {
    let b = base();
    let mut o = b.clone();
    let mut t = b.clone();
    let key = RecordKey::Meta("header".into());
    o.records.insert(key.clone(), header(1));
    t.records.insert(key.clone(), header(2));
    for (key, raw) in [
        (key.clone(), vec![0xc1]),
        (key.clone(), vec![0x91, 0]),
        (
            RecordKey::Meta("version".into()),
            3u32.to_le_bytes().to_vec(),
        ),
        (RecordKey::Journal(7), element(7, 3)),
        (RecordKey::Meta("journal_header".into()), header(3)),
    ] {
        let r = resolution(
            &b,
            &o,
            &t,
            MergeKey::Record(RecordKey::Meta("header".into())),
            Choice::Edited { key, raw },
        );
        assert!(apply(&b, &o, &t, &[r]).is_err());
    }
}
#[test]
fn complete_edited_value_caps_succeed_exactly_and_one_below_is_not_truncated() {
    let (b, o, t) = divergent();
    let mut raw = element(7, 3);
    raw.extend([0]);
    // A second MessagePack value is never a way to smuggle an oversized edit.
    let r = resolution(
        &b,
        &o,
        &t,
        MergeKey::Element(7),
        Choice::Edited {
            key: RecordKey::Element(7),
            raw,
        },
    );
    assert!(apply(&b, &o, &t, &[r]).is_err());
    let key = RecordKey::Blob(vec![255, 0, 128]);
    let mut o = b.clone();
    let mut t = b.clone();
    o.records.insert(key.clone(), vec![1]);
    t.records.insert(key.clone(), vec![2]);
    let payload = vec![255; 4096];
    let r = resolution(
        &b,
        &o,
        &t,
        MergeKey::Record(key.clone()),
        Choice::Edited {
            key: key.clone(),
            raw: payload.clone(),
        },
    );
    let mut expected = b.clone();
    expected.records.insert(key, payload);
    let total:usize=expected.records.iter().map(|(k,v)|match k { RecordKey::Meta(s)=>s.len(), RecordKey::Blob(b)=>b.len(), _=>8 }+v.len()).sum();
    let exact = AdapterLimits {
        max_record_bytes: 4096,
        max_total_bytes: total,
        ..AdapterLimits::default()
    };
    assert_eq!(
        apply_record_resolutions(&b, &o, &t, std::slice::from_ref(&r), exact).unwrap(),
        expected
    );
    for limits in [
        AdapterLimits {
            max_record_bytes: 4095,
            ..exact
        },
        AdapterLimits {
            max_total_bytes: total - 1,
            ..exact
        },
    ] {
        assert!(apply_record_resolutions(&b, &o, &t, std::slice::from_ref(&r), limits).is_err());
    }
}
#[test]
fn duplicate_unknown_and_missing_conflict_choices_are_refused() {
    let (b, o, t) = divergent();
    let r = resolution(
        &b,
        &o,
        &t,
        MergeKey::Element(7),
        Choice::Edited {
            key: RecordKey::Element(7),
            raw: element(7, 3),
        },
    );
    assert!(apply(&b, &o, &t, &[]).is_err());
    assert!(apply(&b, &o, &t, &[r.clone(), r.clone()]).is_err());
    let mut unknown = r;
    unknown.conflict = bimv_core::ContentId::from_bytes([255; 32]);
    assert!(apply(&b, &o, &t, &[unknown]).is_err());
}
#[test]
fn unchanged_working_journals_never_become_a_clean_edited_solution() {
    for key in [
        RecordKey::Journal(7),
        RecordKey::Meta("journal_header".into()),
    ] {
        let (mut b, mut o, mut t) = divergent();
        let raw = if matches!(key, RecordKey::Journal(_)) {
            Vec::new()
        } else {
            header(0)
        };
        for snapshot in [&mut b, &mut o, &mut t] {
            snapshot.records.insert(key.clone(), raw.clone());
        }
        assert!(apply_record_resolutions(&b, &o, &t, &[], AdapterLimits::default()).is_err());
    }
}
