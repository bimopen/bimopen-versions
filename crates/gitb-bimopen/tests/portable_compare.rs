// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Native table placement and document-local envelope identity are distinct.
use gitb_bimopen::{AdapterLimits, NativeSnapshot, NativeState, RecordKey, diff};
use std::collections::BTreeMap;

fn envelope(property: u8) -> Vec<u8> {
    // Schema 1: a named map with native ID, element kind and an opaque property.
    let mut bytes = vec![1, 0x83, 0xa2, b'i', b'd', 7, 0xa7];
    bytes.extend_from_slice(b"element");
    bytes.push(0xa4);
    bytes.extend_from_slice(b"Wall");
    bytes.extend_from_slice(&[0xa1, b'x', property]);
    bytes
}

#[test]
fn moving_between_element_tables_preserves_envelope_identity_but_edits_do_not() {
    let limits = AdapterLimits::default();
    let original = NativeSnapshot {
        records: BTreeMap::from([
            (RecordKey::Meta("format".into()), b"bimopen".to_vec()),
            (
                RecordKey::Meta("version".into()),
                2u32.to_le_bytes().to_vec(),
            ),
            (RecordKey::Meta("header".into()), vec![0x80]),
            (RecordKey::Element(7), envelope(1)),
        ]),
    };
    original.validate(limits).unwrap();
    let mut moved = original.clone();
    let value = moved.records.remove(&RecordKey::Element(7)).unwrap();
    moved.records.insert(RecordKey::View(7), value);
    moved.validate(limits).unwrap();
    let relocation = diff(&original, &moved, NativeState::Saved, limits, 10).unwrap();
    assert_eq!(relocation.changed_records, 2);
    assert_eq!(relocation.changed_elements, 0);
    assert!(relocation.elements.is_empty());
    assert_eq!(relocation.records.len(), 2);
    assert!(
        relocation
            .records
            .iter()
            .any(|row| row.key == RecordKey::Element(7))
    );
    assert!(
        relocation
            .records
            .iter()
            .any(|row| row.key == RecordKey::View(7))
    );

    let mut edited = moved.clone();
    edited.records.insert(RecordKey::View(7), envelope(2));
    let edit = diff(&moved, &edited, NativeState::Saved, limits, 10).unwrap();
    assert_eq!(edit.changed_records, 1);
    assert_eq!(edit.changed_elements, 1);
    assert_eq!(edit.elements[0].id, "7");
    assert_eq!(edit.elements[0].before_kind.as_deref(), Some("Wall"));
    assert_eq!(edit.elements[0].after_kind.as_deref(), Some("Wall"));
}
