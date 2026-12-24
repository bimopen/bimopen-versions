// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Portable exact-record planning, without editor or semantic-model validation.
use bimv_bimopen::{
    AdapterLimits, Error, NativeSnapshot, RecordKey,
    merge::{
        ConflictKind, MergeKey, MergeResolution, ResolutionChoice, apply_resolutions,
        plan_three_way, snapshot_id,
    },
};
use bimv_core::ContentId;
use std::collections::BTreeMap;

fn envelope(id: u64, property: u8) -> Vec<u8> {
    let mut bytes = vec![1, 0x83, 0xa2, b'i', b'd', 0xcf];
    bytes.extend_from_slice(&id.to_be_bytes());
    bytes.push(0xa7);
    bytes.extend_from_slice(b"element");
    bytes.push(0xa4);
    bytes.extend_from_slice(b"Wall");
    bytes.extend_from_slice(&[0xa1, b'x', property]);
    bytes
}
fn saved(elements: &[(u64, u8)]) -> NativeSnapshot {
    let mut records = BTreeMap::from([
        (RecordKey::Meta("format".into()), b"bimopen".to_vec()),
        (
            RecordKey::Meta("version".into()),
            2u32.to_le_bytes().to_vec(),
        ),
        (RecordKey::Meta("header".into()), vec![0x80]),
    ]);
    records.extend(
        elements
            .iter()
            .map(|&(id, value)| (RecordKey::Element(id), envelope(id, value))),
    );
    NativeSnapshot { records }
}
fn choice(conflict: ContentId, choice: ResolutionChoice) -> MergeResolution {
    MergeResolution { conflict, choice }
}

#[test]
fn independent_canonical_snapshot_plan_and_conflict_vectors() {
    // Independently calculated with SHA-256, explicit namespace tags and u64
    // big-endian length framing; native version metadata remains little-endian.
    let (base, ours, theirs) = (saved(&[(7, 1)]), saved(&[(7, 2)]), saved(&[(7, 3)]));
    let limits = AdapterLimits::default();
    assert_eq!(
        snapshot_id(&base, limits).unwrap().to_string(),
        "f7113b281f2431661aae3218cbe1d6f921fccfa2fc3297edeeef67bdedec4e5d"
    );
    let plan = plan_three_way(&base, &ours, &theirs, limits).unwrap();
    assert_eq!(
        plan.id.to_string(),
        "f8d7ac950173ae944f8455643d106f807c1791937f49f407337adc7439613366"
    );
    assert_eq!(
        plan.conflicts[0].id.to_string(),
        "47052a74690b0d3fe73e2ba6faabcd38a12234864508d5bc004163d04f76cbcf"
    );
    assert_eq!(plan, plan_three_way(&base, &ours, &theirs, limits).unwrap());
    assert!(!plan.semantically_validated);
}
#[test]
fn independent_existing_record_changes_combine_without_modifying_sources() {
    let base = saved(&[(7, 1), (8, 1)]);
    let ours = saved(&[(7, 2), (8, 1)]);
    let theirs = saved(&[(7, 1), (8, 3)]);
    let original = (base.clone(), ours.clone(), theirs.clone());
    let limits = AdapterLimits::default();
    let plan = plan_three_way(&base, &ours, &theirs, limits).unwrap();
    assert!(plan.conflicts.is_empty());
    assert_eq!(plan.automatic_changes, 1);
    assert_eq!(
        apply_resolutions(&base, &ours, &theirs, &[], limits).unwrap(),
        saved(&[(7, 2), (8, 3)])
    );
    assert_eq!((base, ours, theirs), original);
}
#[test]
fn equal_changes_to_established_record_coalesce_but_new_additions_never_do() {
    let limits = AdapterLimits::default();
    let base = saved(&[(7, 1)]);
    let changed = saved(&[(7, 2)]);
    assert!(
        plan_three_way(&base, &changed, &changed, limits)
            .unwrap()
            .conflicts
            .is_empty()
    );
    let base = saved(&[]);
    for other in [saved(&[(7, 2)]), saved(&[(7, 3)])] {
        let plan = plan_three_way(&base, &changed, &other, limits).unwrap();
        assert_eq!(plan.conflicts.len(), 1);
        assert_eq!(plan.conflicts[0].kind, ConflictKind::ConcurrentAdd);
        assert!(matches!(
            apply_resolutions(&base, &changed, &other, &[], limits),
            Err(Error::Invalid(_))
        ));
    }
}
#[test]
fn all_resolution_choices_preserve_the_selected_complete_alternative() {
    let limits = AdapterLimits::default();
    let (base, ours, theirs) = (saved(&[(7, 1)]), saved(&[(7, 2)]), saved(&[(7, 3)]));
    let plan = plan_three_way(&base, &ours, &theirs, limits).unwrap();
    assert_eq!(plan.conflicts[0].kind, ConflictKind::EditEdit);
    for (resolution, expected) in [
        (ResolutionChoice::Base, base.clone()),
        (ResolutionChoice::Ours, ours.clone()),
        (ResolutionChoice::Theirs, theirs.clone()),
        (ResolutionChoice::Delete, saved(&[])),
    ] {
        let candidate = apply_resolutions(
            &base,
            &ours,
            &theirs,
            &[choice(plan.conflicts[0].id, resolution)],
            limits,
        )
        .unwrap();
        assert_eq!(candidate, expected);
    }
}
#[test]
fn delete_edit_and_cross_table_placement_are_explicit_conflicts() {
    let limits = AdapterLimits::default();
    let base = saved(&[(7, 1)]);
    let removed = saved(&[]);
    let edited = saved(&[(7, 2)]);
    assert_eq!(
        plan_three_way(&base, &removed, &edited, limits)
            .unwrap()
            .conflicts[0]
            .kind,
        ConflictKind::EditDelete
    );
    assert_eq!(
        plan_three_way(&base, &edited, &removed, limits)
            .unwrap()
            .conflicts[0]
            .kind,
        ConflictKind::EditDelete
    );
    let mut moved = base.clone();
    let value = moved.records.remove(&RecordKey::Element(7)).unwrap();
    moved.records.insert(RecordKey::View(7), value);
    let plan = plan_three_way(&base, &moved, &edited, limits).unwrap();
    assert_eq!(plan.conflicts[0].key, MergeKey::Element(7));
    assert_eq!(plan.conflicts[0].kind, ConflictKind::Placement);
    assert_eq!(
        plan.conflicts[0].ours.as_ref().unwrap().key,
        RecordKey::View(7)
    );
    let selected = apply_resolutions(
        &base,
        &moved,
        &edited,
        &[choice(plan.conflicts[0].id, ResolutionChoice::Theirs)],
        limits,
    )
    .unwrap();
    assert_eq!(selected, edited);
    let plan = plan_three_way(&base, &moved, &base, limits).unwrap();
    assert!(plan.conflicts.is_empty());
    assert_eq!(
        apply_resolutions(&base, &moved, &base, &[], limits).unwrap(),
        moved
    );
}
#[test]
fn stale_unknown_duplicate_and_incomplete_resolution_sets_fail() {
    let limits = AdapterLimits::default();
    let (base, ours, mut theirs) = (
        saved(&[(7, 1), (8, 1)]),
        saved(&[(7, 2), (8, 2)]),
        saved(&[(7, 3), (8, 3)]),
    );
    let plan = plan_three_way(&base, &ours, &theirs, limits).unwrap();
    let first = choice(plan.conflicts[0].id, ResolutionChoice::Ours);
    assert!(
        apply_resolutions(&base, &ours, &theirs, std::slice::from_ref(&first), limits).is_err()
    );
    assert!(apply_resolutions(&base, &ours, &theirs, &[first.clone(), first], limits).is_err());
    let choices: Vec<_> = plan
        .conflicts
        .iter()
        .map(|conflict| choice(conflict.id, ResolutionChoice::Ours))
        .collect();
    let mut unknown = choices.clone();
    unknown[0].conflict = ContentId::from_bytes([99; 32]);
    assert!(apply_resolutions(&base, &ours, &theirs, &unknown, limits).is_err());
    // Even an unrelated retained field binds the exact input context, so old
    // decisions cannot silently apply to a different source snapshot.
    theirs
        .records
        .insert(RecordKey::Meta("extension".into()), vec![0xff, 0]);
    assert!(apply_resolutions(&base, &ours, &theirs, &choices, limits).is_err());
}
#[test]
fn any_working_journal_or_journal_header_is_rejected() {
    let limits = AdapterLimits::default();
    let base = saved(&[(7, 1)]);
    for dirty in [
        (RecordKey::Journal(7), vec![]),
        (RecordKey::Journal(8), envelope(8, 1)),
        (RecordKey::Meta("journal_header".into()), vec![0x80]),
    ] {
        let mut snapshot = base.clone();
        snapshot.records.insert(dirty.0, dirty.1);
        for inputs in [
            (&snapshot, &base, &base),
            (&base, &snapshot, &base),
            (&base, &base, &snapshot),
        ] {
            assert!(matches!(
                plan_three_way(inputs.0, inputs.1, inputs.2, limits),
                Err(Error::Invalid(_))
            ));
        }
        assert!(snapshot_id(&snapshot, limits).is_err());
    }
}
#[test]
fn candidate_quotas_and_required_header_are_not_bypassed_by_resolutions() {
    let base = saved(&[]);
    let ours = saved(&[(7, 1)]);
    let theirs = saved(&[(8, 1)]);
    let limits = AdapterLimits {
        max_records: 4,
        ..AdapterLimits::default()
    };
    assert!(
        plan_three_way(&base, &ours, &theirs, limits)
            .unwrap()
            .conflicts
            .is_empty()
    );
    assert!(matches!(
        apply_resolutions(&base, &ours, &theirs, &[], limits),
        Err(Error::Limit(_))
    ));
    let limits = AdapterLimits {
        max_total_bytes: 70,
        ..AdapterLimits::default()
    };
    assert!(matches!(
        apply_resolutions(&base, &ours, &theirs, &[], limits),
        Err(Error::Limit(_))
    ));
    let limits = AdapterLimits::default();
    let (mut base, mut ours, mut theirs) = (base, ours, theirs);
    for (snapshot, value) in [(&mut base, 1), (&mut ours, 2), (&mut theirs, 3)] {
        snapshot.records.insert(
            RecordKey::Meta("header".into()),
            vec![0x81, 0xa1, b'x', value],
        );
    }
    let plan = plan_three_way(&base, &ours, &theirs, limits).unwrap();
    assert_eq!(plan.conflicts.len(), 1);
    assert!(matches!(
        apply_resolutions(
            &base,
            &ours,
            &theirs,
            &[choice(plan.conflicts[0].id, ResolutionChoice::Delete)],
            limits
        ),
        Err(Error::Invalid(_))
    ));
}
#[test]
fn opaque_fields_and_large_native_ids_survive_without_payloads_in_summary() {
    let limits = AdapterLimits::default();
    let mut base = saved(&[(u64::MAX, 1)]);
    base.records
        .insert(RecordKey::Blob(vec![0, 255]), vec![0xff, 0, 0xc1]);
    base.records
        .insert(RecordKey::Family(4), vec![0xc1, 0, 255]);
    let mut ours = base.clone();
    let mut theirs = base.clone();
    ours.records
        .insert(RecordKey::Element(u64::MAX), envelope(u64::MAX, 2));
    theirs
        .records
        .insert(RecordKey::Element(u64::MAX), envelope(u64::MAX, 3));
    let plan = plan_three_way(&base, &ours, &theirs, limits).unwrap();
    let json = serde_json::to_string(&plan).unwrap();
    assert!(json.contains("18446744073709551615"));
    assert!(!json.contains("Wall"));
    assert!(json.len() < 2000);
    let candidate = apply_resolutions(
        &base,
        &ours,
        &theirs,
        &[choice(plan.conflicts[0].id, ResolutionChoice::Ours)],
        limits,
    )
    .unwrap();
    assert_eq!(candidate, ours);
    assert_eq!(snapshot_id(&candidate, limits).unwrap(), plan.ours);
}

#[test]
fn full_and_delta_resource_decisions_reconstruct_every_exact_explicit_alternative() {
    use bimv_bimopen::{
        delta_merge::{self, LogicalVersions},
        merge::MergeAlternative,
    };
    let key = RecordKey::Blob(vec![0, 255, 1]);
    let values: [Option<&[u8]>; 4] = [None, Some(b""), Some(b"A"), Some(b"B")];
    let snapshot = |value: Option<&[u8]>| {
        let mut model = saved(&[]);
        if let Some(raw) = value {
            model.records.insert(key.clone(), raw.to_vec());
        }
        model
    };
    let alternative = |value: Option<&[u8]>| {
        value.map(|raw| MergeAlternative {
            key: key.clone(),
            content: ContentId::hash(raw),
        })
    };
    let limits = AdapterLimits::default();
    for b in values {
        for o in values {
            for t in values {
                let (base, ours, theirs) = (snapshot(b), snapshot(o), snapshot(t));
                let original = (base.clone(), ours.clone(), theirs.clone());
                let row = LogicalVersions {
                    key: MergeKey::Record(key.clone()),
                    base: alternative(b),
                    ours: alternative(o),
                    theirs: alternative(t),
                };
                let full = plan_three_way(&base, &ours, &theirs, limits).unwrap();
                // An all-absent logical row is not a valid affected delta row.
                if [b, o, t] == [None, None, None] {
                    assert!(full.conflicts.is_empty());
                    assert!(delta_merge::selected(&row, None).is_err());
                    continue;
                }
                let delta = delta_merge::plan(
                    bimv_core::ProjectId::from_bytes([203; 16]),
                    snapshot_id(&base, limits).unwrap(),
                    snapshot_id(&ours, limits).unwrap(),
                    snapshot_id(&theirs, limits).unwrap(),
                    std::slice::from_ref(&row),
                )
                .unwrap();
                assert_eq!(full.automatic_changes, delta.automatic_changes);
                assert_eq!(full.conflicts.len(), delta.conflicts.len());
                assert!(!full.semantically_validated && !delta.semantically_validated);
                if let Some(conflict) = full.conflicts.first() {
                    let other = &delta.conflicts[0];
                    assert_eq!(conflict.kind, other.kind);
                    assert_eq!(conflict.key, other.key);
                    assert_eq!(conflict.base, other.base);
                    assert_eq!(conflict.ours, other.ours);
                    assert_eq!(conflict.theirs, other.theirs);
                    for (choice, raw) in [
                        (ResolutionChoice::Base, b),
                        (ResolutionChoice::Ours, o),
                        (ResolutionChoice::Theirs, t),
                        (ResolutionChoice::Delete, None),
                    ] {
                        assert_eq!(
                            delta_merge::selected(&row, Some(choice)).unwrap(),
                            alternative(raw).as_ref()
                        );
                        let output = apply_resolutions(
                            &base,
                            &ours,
                            &theirs,
                            &[self::choice(conflict.id, choice)],
                            limits,
                        )
                        .unwrap();
                        assert_eq!(output, snapshot(raw));
                    }
                } else {
                    let selected = delta_merge::selected(&row, None).unwrap();
                    let raw = selected.map(|selected| {
                        values
                            .into_iter()
                            .flatten()
                            .find(|value| ContentId::hash(value) == selected.content)
                            .unwrap()
                    });
                    assert_eq!(
                        apply_resolutions(&base, &ours, &theirs, &[], limits).unwrap(),
                        snapshot(raw)
                    );
                }
                assert_eq!((base, ours, theirs), original);
            }
        }
    }
}

#[test]
fn shared_decisions_preserve_native_placement_and_explicit_edited_candidates() {
    use bimv_bimopen::{
        delta_merge::{self, LogicalVersions},
        merge::{MergeAlternative, apply_record_resolutions},
        resolution::{RecordResolution, RecordResolutionChoice},
    };
    let variants = [
        None,
        Some((RecordKey::Element(7), envelope(7, 1))),
        Some((RecordKey::Element(7), envelope(7, 2))),
        Some((RecordKey::Type(7), envelope(7, 1))),
        Some((RecordKey::View(7), envelope(7, 1))),
    ];
    let snapshot = |value: &Option<(RecordKey, Vec<u8>)>| {
        let mut model = saved(&[]);
        if let Some((key, raw)) = value {
            model.records.insert(key.clone(), raw.clone());
        }
        model
    };
    let alternative = |value: &Option<(RecordKey, Vec<u8>)>| {
        value.as_ref().map(|(key, raw)| MergeAlternative {
            key: key.clone(),
            content: ContentId::hash(raw),
        })
    };
    let limits = AdapterLimits::default();
    for b in &variants {
        for o in &variants {
            for t in &variants {
                if [b, o, t].iter().all(|value| value.is_none()) {
                    continue;
                }
                let (base, ours, theirs) = (snapshot(b), snapshot(o), snapshot(t));
                let row = LogicalVersions {
                    key: MergeKey::Element(7),
                    base: alternative(b),
                    ours: alternative(o),
                    theirs: alternative(t),
                };
                let full = plan_three_way(&base, &ours, &theirs, limits).unwrap();
                assert_eq!(
                    full.conflicts.first().map(|conflict| conflict.kind),
                    delta_merge::conflict_kind(&row)
                );
                if let Some(conflict) = full.conflicts.first() {
                    for (choice, raw) in [
                        (ResolutionChoice::Base, b),
                        (ResolutionChoice::Ours, o),
                        (ResolutionChoice::Theirs, t),
                        (ResolutionChoice::Delete, &None),
                    ] {
                        assert_eq!(
                            apply_resolutions(
                                &base,
                                &ours,
                                &theirs,
                                &[self::choice(conflict.id, choice)],
                                limits,
                            )
                            .unwrap(),
                            snapshot(raw)
                        );
                    }
                    let edited = Some((RecordKey::View(7), envelope(7, 9)));
                    let output = apply_record_resolutions(
                        &base,
                        &ours,
                        &theirs,
                        &[RecordResolution {
                            conflict: conflict.id,
                            choice: RecordResolutionChoice::Edited {
                                key: RecordKey::View(7),
                                raw: envelope(7, 9),
                            },
                        }],
                        limits,
                    )
                    .unwrap();
                    assert_eq!(output, snapshot(&edited));
                }
            }
        }
    }
}
