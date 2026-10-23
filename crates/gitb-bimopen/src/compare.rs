// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use crate::{AdapterLimits, NativeSnapshot, RecordKey, Result, check_element};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

/// Select the saved model or the journal overlay for element comparison only.
/// Export always retains the exact raw snapshot, including its journal.
#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NativeState {
    Saved,
    Recovered,
}
#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    Added,
    Modified,
    Removed,
}
#[derive(Clone, Debug, Serialize)]
pub struct RecordDifference {
    pub key: RecordKey,
    pub change: ChangeKind,
}
#[derive(Clone, Debug, Serialize)]
pub struct ElementDifference {
    /// Decimal string: native IDs may exceed JavaScript's exact integer range.
    pub id: String,
    pub change: ChangeKind,
    pub before_kind: Option<String>,
    pub after_kind: Option<String>,
    pub before_kind_truncated: bool,
    pub after_kind_truncated: bool,
}
#[derive(Clone, Debug, Serialize)]
pub struct DiffReport {
    pub native_codec: &'static str,
    pub state: NativeState,
    pub changed_records: usize,
    pub changed_elements: usize,
    pub records: Vec<RecordDifference>,
    pub elements: Vec<ElementDifference>,
    pub records_truncated: bool,
    pub elements_truncated: bool,
}
fn elements(snapshot: &NativeSnapshot, state: NativeState) -> BTreeMap<u64, &[u8]> {
    let mut values = BTreeMap::new();
    for (key, value) in &snapshot.records {
        if let RecordKey::Element(id) | RecordKey::Type(id) | RecordKey::View(id) = key {
            values.insert(*id, value.as_slice());
        }
    }
    if matches!(state, NativeState::Recovered) {
        for (key, value) in &snapshot.records {
            if let RecordKey::Journal(id) = key {
                if value.is_empty() {
                    values.remove(id);
                } else {
                    values.insert(*id, value.as_slice());
                }
            }
        }
    }
    values
}
fn preview_kind(bytes: Option<&&[u8]>, id: u64) -> Result<(Option<String>, bool)> {
    let kind = bytes
        .map(|bytes| check_element(bytes, id))
        .transpose()?
        .and_then(|v| v.kind);
    Ok(match kind {
        None => (None, false),
        Some(value) => {
            let mut end = value.len().min(256);
            while !value.is_char_boundary(end) {
                end -= 1;
            }
            (Some(value[..end].to_owned()), end < value.len())
        }
    })
}
fn kind(before: bool, after: bool) -> ChangeKind {
    match (before, after) {
        (false, true) => ChangeKind::Added,
        (true, false) => ChangeKind::Removed,
        _ => ChangeKind::Modified,
    }
}
/// Exact record and native-element-envelope comparison. It does not normalize
/// properties/geometry, establish identity across independent documents, or
/// prove that combining two edits preserves model constraints.
pub fn diff(
    before: &NativeSnapshot,
    after: &NativeSnapshot,
    state: NativeState,
    limits: AdapterLimits,
    max_samples: usize,
) -> Result<DiffReport> {
    before.validate(limits)?;
    after.validate(limits)?;
    let mut report = DiffReport {
        native_codec: "bimopen-native-v2/adapter-v1",
        state,
        changed_records: 0,
        changed_elements: 0,
        records: Vec::new(),
        elements: Vec::new(),
        records_truncated: false,
        elements_truncated: false,
    };
    let keys: BTreeSet<_> = before.records.keys().chain(after.records.keys()).collect();
    for key in keys {
        let a = before.records.get(key);
        let b = after.records.get(key);
        if a != b {
            report.changed_records += 1;
            if report.records.len() < max_samples {
                report.records.push(RecordDifference {
                    key: key.clone(),
                    change: kind(a.is_some(), b.is_some()),
                });
            }
        }
    }
    let a = elements(before, state);
    let b = elements(after, state);
    let ids: BTreeSet<_> = a.keys().chain(b.keys()).collect();
    for &id in ids {
        let left = a.get(&id);
        let right = b.get(&id);
        if left != right {
            report.changed_elements += 1;
            if report.elements.len() < max_samples {
                let (before_kind, before_kind_truncated) = preview_kind(left, id)?;
                let (after_kind, after_kind_truncated) = preview_kind(right, id)?;
                report.elements.push(ElementDifference {
                    id: id.to_string(),
                    change: kind(left.is_some(), right.is_some()),
                    before_kind,
                    after_kind,
                    before_kind_truncated,
                    after_kind_truncated,
                });
            }
        }
    }
    report.records_truncated = report.changed_records > report.records.len();
    report.elements_truncated = report.changed_elements > report.elements.len();
    Ok(report)
}
