// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Native-record fixtures and independent complete-snapshot diff oracles.
#[cfg(test)]
use bimv_bimopen::{AdapterLimits, NativeState, diff};
use bimv_bimopen::{NativeSnapshot, RecordKey};

fn text(out: &mut Vec<u8>, value: &str) {
    let bytes = value.as_bytes();
    if bytes.len() < 32 {
        out.push(0xa0 | bytes.len() as u8);
    } else if let Ok(length) = u8::try_from(bytes.len()) {
        out.extend([0xd9, length]);
    } else {
        out.push(0xda);
        out.extend(
            u16::try_from(bytes.len())
                .expect("bounded fixture kind")
                .to_be_bytes(),
        );
    }
    out.extend(bytes);
}
pub fn element(id: u64, marker: u8, kind: &str) -> Vec<u8> {
    assert!(marker < 128);
    let mut out = vec![1, 0x84];
    text(&mut out, "id");
    out.push(0xcf);
    out.extend(id.to_be_bytes());
    text(&mut out, "element");
    text(&mut out, kind);
    text(&mut out, "x");
    out.push(marker);
    text(&mut out, "unknown-extension");
    out.extend([0xc4, 3, 255, 0, 0xc1]);
    out
}
pub fn base() -> NativeSnapshot {
    NativeSnapshot {
        records: [
            (RecordKey::Meta("format".into()), b"bimopen".to_vec()),
            (
                RecordKey::Meta("version".into()),
                2u32.to_le_bytes().to_vec(),
            ),
            (
                RecordKey::Meta("header".into()),
                vec![0x81, 0xa1, b'x', 0xc4, 3, 255, 0, 0xc1],
            ),
            (
                RecordKey::Meta("journal_header".into()),
                vec![0x81, 0xa1, b'j', 1],
            ),
            (RecordKey::Meta("unknown".into()), vec![0xc1, 255, 0]),
            (RecordKey::Element(7), element(7, 0, "Element")),
            (
                RecordKey::Type(u64::MAX - 1),
                element(u64::MAX - 1, 0, "Type"),
            ),
            (RecordKey::View(u64::MAX), element(u64::MAX, 0, "View")),
            (RecordKey::Blob(vec![0, 255, 128]), Vec::new()),
            (RecordKey::Family(8), vec![0xc1, 255, 0]),
            (RecordKey::Journal(9), Vec::new()),
        ]
        .into_iter()
        .collect(),
    }
}
pub fn placement_move() -> (NativeSnapshot, NativeSnapshot) {
    let before = base();
    let mut after = before.clone();
    let bytes = after.records.remove(&RecordKey::Element(7)).unwrap();
    after.records.insert(RecordKey::Type(7), bytes);
    (before, after)
}
pub fn tombstone_removed() -> (NativeSnapshot, NativeSnapshot) {
    let mut before = base();
    before.records.insert(RecordKey::Journal(7), Vec::new());
    let mut after = before.clone();
    after.records.remove(&RecordKey::Journal(7));
    (before, after)
}
pub fn saved_edit_under_overlay() -> (NativeSnapshot, NativeSnapshot) {
    let mut before = base();
    before
        .records
        .insert(RecordKey::Journal(7), element(7, 3, "Overlay"));
    let mut after = before.clone();
    after
        .records
        .insert(RecordKey::Element(7), element(7, 1, "Changed"));
    (before, after)
}
pub fn opaque_changes() -> (NativeSnapshot, NativeSnapshot) {
    let before = base();
    let mut after = before.clone();
    after
        .records
        .insert(RecordKey::Meta("unknown".into()), Vec::new());
    after
        .records
        .insert(RecordKey::Blob(vec![0, 255, 128]), vec![0xc1]);
    after.records.insert(RecordKey::Family(8), Vec::new());
    after.records.insert(
        RecordKey::Meta("journal_header".into()),
        vec![0x81, 0xa1, b'j', 2],
    );
    (before, after)
}
pub fn journal_only_add() -> (NativeSnapshot, NativeSnapshot) {
    let before = base();
    let mut after = before.clone();
    after
        .records
        .insert(RecordKey::Journal(9), element(9, 2, "JournalOnly"));
    (before, after)
}
pub fn unicode_high_id() -> (NativeSnapshot, NativeSnapshot) {
    let before = base();
    let mut after = before.clone();
    after.records.insert(
        RecordKey::View(u64::MAX),
        element(u64::MAX, 1, &"\u{754c}".repeat(100)),
    );
    (before, after)
}
#[cfg(test)]
mod tests {
    use super::*;
    fn counts(pair: &(NativeSnapshot, NativeSnapshot), state: NativeState) -> (usize, usize) {
        let report = diff(&pair.0, &pair.1, state, AdapterLimits::default(), 100).unwrap();
        (report.changed_records, report.changed_elements)
    }
    #[test]
    fn full_diff_oracles_distinguish_placement_saved_and_recovered_journals() {
        for state in [NativeState::Saved, NativeState::Recovered] {
            assert_eq!(counts(&placement_move(), state), (2, 0));
            assert_eq!(counts(&opaque_changes(), state), (4, 0));
        }
        assert_eq!(counts(&tombstone_removed(), NativeState::Saved), (1, 0));
        assert_eq!(counts(&tombstone_removed(), NativeState::Recovered), (1, 1));
        assert_eq!(
            counts(&saved_edit_under_overlay(), NativeState::Saved),
            (1, 1)
        );
        assert_eq!(
            counts(&saved_edit_under_overlay(), NativeState::Recovered),
            (1, 0)
        );
        assert_eq!(counts(&journal_only_add(), NativeState::Saved), (1, 0));
        assert_eq!(counts(&journal_only_add(), NativeState::Recovered), (1, 1));
    }
    #[test]
    fn high_ids_and_utf8_preview_bounds_match_the_full_oracle() {
        let (before, after) = unicode_high_id();
        let report = diff(
            &before,
            &after,
            NativeState::Saved,
            AdapterLimits::default(),
            1,
        )
        .unwrap();
        assert_eq!(report.elements[0].id, u64::MAX.to_string());
        let kind = report.elements[0].after_kind.as_ref().unwrap();
        assert_eq!(kind, &"\u{754c}".repeat(85));
        assert_eq!(kind.len(), 255);
        assert!(report.elements[0].after_kind_truncated);
        let counts_only = diff(
            &before,
            &after,
            NativeState::Saved,
            AdapterLimits::default(),
            0,
        )
        .unwrap();
        assert_eq!(
            (counts_only.changed_records, counts_only.changed_elements),
            (1, 1)
        );
        assert!(counts_only.records.is_empty() && counts_only.elements.is_empty());
        assert!(counts_only.records_truncated && counts_only.elements_truncated);
    }
}
