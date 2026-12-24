// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Conservative three-way integration of clean saved native snapshots.
//!
//! Plans preserve exact alternatives; they establish neither permanent native
//! identity nor model/reference/geometry validity. Summary hashes are not core
//! object addresses, repository revision IDs, signatures or shared admission.
use crate::{AdapterLimits, Error, NativeSnapshot, RecordKey, Result};
use bimv_core::{ContentId, adapter::merge as common};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

pub const MERGE_PROFILE: u16 = 1;

/// An element spans its three native placement tables. Other records retain
/// their exact native namespace, including document-wide metadata.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MergeKey {
    Element(#[serde(with = "crate::decimal_id")] u64),
    Record(RecordKey),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConflictKind {
    ConcurrentAdd,
    EditEdit,
    EditDelete,
    Placement,
}
/// Exact native placement and SHA-256 of the complete raw native value. This
/// content hash is not a repository encoded-blob address. No payload is copied
/// into the public summary or its serialized form.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeAlternative {
    pub key: RecordKey,
    pub content: ContentId,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeConflict {
    pub id: ContentId,
    pub key: MergeKey,
    pub kind: ConflictKind,
    pub base: Option<MergeAlternative>,
    pub ours: Option<MergeAlternative>,
    pub theirs: Option<MergeAlternative>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResolutionChoice {
    Base,
    Ours,
    Theirs,
    Delete,
}
impl ResolutionChoice {
    pub(crate) fn common(self) -> common::Choice {
        match self {
            Self::Base => common::Choice::Base,
            Self::Ours => common::Choice::Ours,
            Self::Theirs => common::Choice::Theirs,
            Self::Delete => common::Choice::Delete,
        }
    }
}
/// Native decoration stays with the adapter. Core alternatives include exact
/// native keys, so equal payload bytes cannot hide an incompatible placement.
pub(crate) fn native_conflict(
    conflict: common::Conflict,
    element: bool,
    ours: Option<&RecordKey>,
    theirs: Option<&RecordKey>,
) -> ConflictKind {
    match conflict {
        common::Conflict::ConcurrentAdd => ConflictKind::ConcurrentAdd,
        common::Conflict::EditDelete => ConflictKind::EditDelete,
        common::Conflict::EditEdit if element && ours != theirs => ConflictKind::Placement,
        common::Conflict::EditEdit => ConflictKind::EditEdit,
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeResolution {
    pub conflict: ContentId,
    pub choice: ResolutionChoice,
}
/// Deterministic untrusted summary. `base`, `ours` and `theirs` commit to raw
/// snapshots, not repository revisions. Persistent hosts must separately retain
/// the immutable source revision IDs and rederive this plan before use.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergePlan {
    pub profile: u16,
    pub id: ContentId,
    pub base: ContentId,
    pub ours: ContentId,
    pub theirs: ContentId,
    pub conflicts: Vec<MergeConflict>,
    /// Automatic logical-record changes relative to ours, excluding conflicts.
    pub automatic_changes: usize,
    pub semantically_validated: bool,
}

fn clean(snapshot: &NativeSnapshot, limits: AdapterLimits) -> Result<()> {
    snapshot.validate(limits)?;
    if snapshot.records.keys().any(|key| {
        matches!(key, RecordKey::Journal(_))
            || matches!(key, RecordKey::Meta(name) if name == "journal_header")
    }) {
        return Err(Error::Invalid(
            "merge requires clean saved snapshots without a working journal",
        ));
    }
    Ok(())
}
fn length(hash: &mut Sha256, value: usize) -> Result<()> {
    let value = u64::try_from(value).map_err(|_| Error::Limit("merge canonical length"))?;
    hash.update(value.to_be_bytes());
    Ok(())
}
fn hash_key(hash: &mut Sha256, key: &RecordKey) -> Result<()> {
    let (tag, bytes): (u8, &[u8]) = match key {
        RecordKey::Meta(value) => (0, value.as_bytes()),
        RecordKey::Element(value) => {
            hash.update([1]);
            hash.update(8u64.to_be_bytes());
            hash.update(value.to_be_bytes());
            return Ok(());
        }
        RecordKey::Type(value) => {
            hash.update([2]);
            hash.update(8u64.to_be_bytes());
            hash.update(value.to_be_bytes());
            return Ok(());
        }
        RecordKey::View(value) => {
            hash.update([3]);
            hash.update(8u64.to_be_bytes());
            hash.update(value.to_be_bytes());
            return Ok(());
        }
        RecordKey::Blob(value) => (4, value.as_slice()),
        RecordKey::Family(value) => {
            hash.update([5]);
            hash.update(8u64.to_be_bytes());
            hash.update(value.to_be_bytes());
            return Ok(());
        }
        RecordKey::Journal(value) => {
            hash.update([6]);
            hash.update(8u64.to_be_bytes());
            hash.update(value.to_be_bytes());
            return Ok(());
        }
    };
    hash.update([tag]);
    length(hash, bytes.len())?;
    hash.update(bytes);
    Ok(())
}
fn snapshot_hash(snapshot: &NativeSnapshot) -> Result<ContentId> {
    let mut hash = Sha256::new();
    hash.update(b"bimv/bimopen-merge-snapshot/v1\0");
    length(&mut hash, snapshot.records.len())?;
    for (key, value) in &snapshot.records {
        hash_key(&mut hash, key)?;
        length(&mut hash, value.len())?;
        hash.update(value);
    }
    Ok(ContentId::from_bytes(hash.finalize().into()))
}
/// Stream a canonical commitment to every raw key/value of a clean saved
/// snapshot. This does not concatenate or copy its payloads before hashing.
pub fn snapshot_id(snapshot: &NativeSnapshot, limits: AdapterLimits) -> Result<ContentId> {
    clean(snapshot, limits)?;
    snapshot_hash(snapshot)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Key<'a> {
    Element(u64),
    Record(&'a RecordKey),
}
impl Key<'_> {
    fn owned(self) -> MergeKey {
        match self {
            Self::Element(id) => MergeKey::Element(id),
            Self::Record(key) => MergeKey::Record(key.clone()),
        }
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
struct Row<'a> {
    key: &'a RecordKey,
    bytes: &'a [u8],
}
impl Row<'_> {
    fn alternative(self) -> MergeAlternative {
        MergeAlternative {
            key: self.key.clone(),
            content: ContentId::hash(self.bytes),
        }
    }
}
type Rows<'a> = BTreeMap<Key<'a>, Row<'a>>;
fn rows(snapshot: &NativeSnapshot) -> Rows<'_> {
    snapshot
        .records
        .iter()
        .map(|(key, bytes)| {
            let logical = match key {
                RecordKey::Element(id) | RecordKey::Type(id) | RecordKey::View(id) => {
                    Key::Element(*id)
                }
                _ => Key::Record(key),
            };
            (logical, Row { key, bytes })
        })
        .collect()
}
struct Inputs<'a> {
    base: Rows<'a>,
    ours: Rows<'a>,
    theirs: Rows<'a>,
    keys: BTreeSet<Key<'a>>,
}
enum Decision<'a> {
    Selected(Option<Row<'a>>),
    Conflict(ConflictKind),
}
impl<'a> Inputs<'a> {
    fn new(base: &'a NativeSnapshot, ours: &'a NativeSnapshot, theirs: &'a NativeSnapshot) -> Self {
        let base = rows(base);
        let ours = rows(ours);
        let theirs = rows(theirs);
        let keys = base
            .keys()
            .chain(ours.keys())
            .chain(theirs.keys())
            .copied()
            .collect();
        Self {
            base,
            ours,
            theirs,
            keys,
        }
    }
    fn versions(&self, key: Key<'a>) -> [Option<Row<'a>>; 3] {
        [
            self.base.get(&key).copied(),
            self.ours.get(&key).copied(),
            self.theirs.get(&key).copied(),
        ]
    }
    fn decision(&self, key: Key<'a>) -> Decision<'a> {
        let [base, ours, theirs] = self.versions(key);
        match common::classify(base, ours, theirs) {
            common::Decision::Selected(value) => Decision::Selected(value),
            common::Decision::Conflict(kind) => Decision::Conflict(native_conflict(
                kind,
                matches!(key, Key::Element(_)),
                ours.map(|row| row.key),
                theirs.map(|row| row.key),
            )),
        }
    }
}
fn conflict_id(plan: ContentId, conflict: &MergeConflict) -> Result<ContentId> {
    let mut hash = Sha256::new();
    hash.update(b"bimv/bimopen-merge-conflict/v1\0");
    hash.update(plan.as_bytes());
    match &conflict.key {
        MergeKey::Element(id) => {
            hash.update([0]);
            hash.update(id.to_be_bytes());
        }
        MergeKey::Record(key) => {
            hash.update([1]);
            hash_key(&mut hash, key)?;
        }
    }
    hash.update([match conflict.kind {
        ConflictKind::ConcurrentAdd => 0,
        ConflictKind::EditEdit => 1,
        ConflictKind::EditDelete => 2,
        ConflictKind::Placement => 3,
    }]);
    for alternative in [&conflict.base, &conflict.ours, &conflict.theirs] {
        hash.update([u8::from(alternative.is_some())]);
        if let Some(alternative) = alternative {
            hash_key(&mut hash, &alternative.key)?;
            hash.update(alternative.content.as_bytes());
        }
    }
    Ok(ContentId::from_bytes(hash.finalize().into()))
}
fn build_plan<'a>(
    base: &'a NativeSnapshot,
    ours: &'a NativeSnapshot,
    theirs: &'a NativeSnapshot,
    limits: AdapterLimits,
) -> Result<(MergePlan, Inputs<'a>)> {
    for snapshot in [base, ours, theirs] {
        clean(snapshot, limits)?;
    }
    let mut hash = Sha256::new();
    hash.update(b"bimv/bimopen-three-way-plan/v1\0");
    hash.update(MERGE_PROFILE.to_be_bytes());
    let (base_id, ours_id, theirs_id) = (
        snapshot_hash(base)?,
        snapshot_hash(ours)?,
        snapshot_hash(theirs)?,
    );
    for id in [base_id, ours_id, theirs_id] {
        hash.update(id.as_bytes());
    }
    let mut plan = MergePlan {
        profile: MERGE_PROFILE,
        id: ContentId::from_bytes(hash.finalize().into()),
        base: base_id,
        ours: ours_id,
        theirs: theirs_id,
        conflicts: Vec::new(),
        automatic_changes: 0,
        semantically_validated: false,
    };
    let inputs = Inputs::new(base, ours, theirs);
    // Each conflict involves at least two input rows. Twice the per-snapshot
    // count is a conservative bound without rejecting large valid usize limits.
    let max_conflicts = limits.max_records.saturating_mul(2);
    for &key in &inputs.keys {
        match inputs.decision(key) {
            Decision::Selected(selected) => {
                if selected != inputs.ours.get(&key).copied() {
                    plan.automatic_changes = plan
                        .automatic_changes
                        .checked_add(1)
                        .ok_or(Error::Limit("merge automatic changes"))?;
                }
            }
            Decision::Conflict(kind) => {
                if plan.conflicts.len() >= max_conflicts {
                    return Err(Error::Limit("merge conflict count"));
                }
                let [base, ours, theirs] = inputs.versions(key);
                let mut conflict = MergeConflict {
                    id: ContentId::from_bytes([0; 32]),
                    key: key.owned(),
                    kind,
                    base: base.map(Row::alternative),
                    ours: ours.map(Row::alternative),
                    theirs: theirs.map(Row::alternative),
                };
                conflict.id = conflict_id(plan.id, &conflict)?;
                plan.conflicts.push(conflict);
            }
        }
    }
    Ok((plan, inputs))
}
/// Plan exact whole-record integration. This bounded initial implementation
/// scans complete snapshots and builds ordered indexes; it is not incremental.
/// An absent-base add/add remains a conflict even for byte-identical records.
pub fn plan_three_way(
    base: &NativeSnapshot,
    ours: &NativeSnapshot,
    theirs: &NativeSnapshot,
    limits: AdapterLimits,
) -> Result<MergePlan> {
    build_plan(base, ours, theirs, limits).map(|(plan, _)| plan)
}
/// Reconstruct a candidate from exact source snapshots and complete resolutions.
/// Every conflict must occur exactly once; unknown, duplicate and stale IDs fail.
/// Original snapshots remain unchanged. The returned clean snapshot passes raw
/// structural validation only; model/reference/geometry validity is unverified.
pub fn apply_resolutions(
    base: &NativeSnapshot,
    ours: &NativeSnapshot,
    theirs: &NativeSnapshot,
    resolutions: &[MergeResolution],
    limits: AdapterLimits,
) -> Result<NativeSnapshot> {
    let (plan, inputs) = build_plan(base, ours, theirs, limits)?;
    if resolutions.len() != plan.conflicts.len() {
        return Err(Error::Invalid(
            "every merge conflict requires one resolution",
        ));
    }
    let mut choices = BTreeMap::new();
    for resolution in resolutions {
        if choices
            .insert(resolution.conflict, resolution.choice)
            .is_some()
        {
            return Err(Error::Invalid("duplicate merge resolution"));
        }
    }
    let mut by_key = BTreeMap::new();
    for conflict in &plan.conflicts {
        let choice = choices
            .remove(&conflict.id)
            .ok_or(Error::Invalid("unknown or missing merge resolution"))?;
        by_key.insert(&conflict.key, choice);
    }
    if !choices.is_empty() {
        return Err(Error::Invalid("unknown merge resolution"));
    }
    let mut candidate = NativeSnapshot::default();
    let mut total = 0usize;
    for &key in &inputs.keys {
        let selected = match inputs.decision(key) {
            Decision::Selected(selected) => selected,
            Decision::Conflict(_) => {
                let [base, ours, theirs] = inputs.versions(key);
                let choice = by_key
                    .get(&key.owned())
                    .copied()
                    .ok_or(Error::Invalid("missing merge resolution"))?;
                common::choose(base, ours, theirs, choice.common())
            }
        };
        if let Some(row) = selected {
            if candidate.records.len() >= limits.max_records {
                return Err(Error::Limit("merge candidate record count"));
            }
            total = total
                .checked_add(row.key.key_len())
                .and_then(|n| n.checked_add(row.bytes.len()))
                .ok_or(Error::Limit("merge candidate total bytes"))?;
            if total > limits.max_total_bytes {
                return Err(Error::Limit("merge candidate total bytes"));
            }
            candidate
                .records
                .insert(row.key.clone(), row.bytes.to_vec());
        }
    }
    candidate.validate(limits)?;
    Ok(candidate)
}

/// Complete-snapshot oracle for explicitly edited whole-record alternatives.
/// The existing logical classifier and conflict IDs remain unchanged. This API
/// borrows caller-owned choices and checks every conflict and complete output;
/// it is not an incremental writer or semantic validation certificate.
pub fn apply_record_resolutions(
    base: &NativeSnapshot,
    ours: &NativeSnapshot,
    theirs: &NativeSnapshot,
    resolutions: &[crate::resolution::RecordResolution],
    limits: AdapterLimits,
) -> Result<NativeSnapshot> {
    use crate::resolution::{RecordResolutionChoice, validate_record_key};
    let (plan, inputs) = build_plan(base, ours, theirs, limits)?;
    if resolutions.len() != plan.conflicts.len() {
        return Err(Error::Invalid(
            "every merge conflict requires one resolution",
        ));
    }
    let mut choices = BTreeMap::new();
    for resolution in resolutions {
        if choices
            .insert(resolution.conflict, &resolution.choice)
            .is_some()
        {
            return Err(Error::Invalid("duplicate merge resolution"));
        }
    }
    let mut by_key = BTreeMap::new();
    for conflict in &plan.conflicts {
        let choice = choices
            .remove(&conflict.id)
            .ok_or(Error::Invalid("unknown or missing merge resolution"))?;
        if let RecordResolutionChoice::Edited { key, .. } = choice {
            validate_record_key(&conflict.key, key)?;
        }
        by_key.insert(&conflict.key, choice);
    }
    if !choices.is_empty() {
        return Err(Error::Invalid("unknown merge resolution"));
    }
    let mut candidate = NativeSnapshot::default();
    let mut total = 0usize;
    for &key in &inputs.keys {
        let selected = match inputs.decision(key) {
            Decision::Selected(selected) => selected,
            Decision::Conflict(_) => {
                let [base, ours, theirs] = inputs.versions(key);
                let choice = by_key
                    .get(&key.owned())
                    .copied()
                    .ok_or(Error::Invalid("missing merge resolution"))?;
                match choice {
                    RecordResolutionChoice::Edited { key, raw } => Some(Row { key, bytes: raw }),
                    _ => common::choose(
                        base,
                        ours,
                        theirs,
                        choice.as_legacy().expect("unedited alternative").common(),
                    ),
                }
            }
        };
        if let Some(row) = selected {
            if candidate.records.len() >= limits.max_records {
                return Err(Error::Limit("merge candidate record count"));
            }
            if row.key.key_len() > limits.max_key_bytes || row.bytes.len() > limits.max_record_bytes
            {
                return Err(Error::Limit("edited resolution record bytes"));
            }
            total = total
                .checked_add(row.key.key_len())
                .and_then(|n| n.checked_add(row.bytes.len()))
                .ok_or(Error::Limit("merge candidate total bytes"))?;
            if total > limits.max_total_bytes {
                return Err(Error::Limit("merge candidate total bytes"));
            }
            if candidate
                .records
                .insert(row.key.clone(), row.bytes.to_vec())
                .is_some()
            {
                return Err(Error::Invalid("duplicate edited candidate key"));
            }
        }
    }
    clean(&candidate, limits)?;
    Ok(candidate)
}
