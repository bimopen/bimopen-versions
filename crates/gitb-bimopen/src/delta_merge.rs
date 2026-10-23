// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Revision-bound whole-record integration summaries over complete affected rows.
//!
//! These portable values are untrusted descriptions, not native validation
//! evidence, permanent identity, semantic validity or authorization. Native
//! producers must privately establish that the rows exhaust both endpoint deltas.
use crate::{
    Error, RecordKey, Result,
    merge::{
        ConflictKind, MergeAlternative, MergeConflict, MergeKey, MergeResolution, ResolutionChoice,
    },
};
use gitb_core::{ContentId, ProjectId};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

pub const DELTA_MERGE_PROFILE: u16 = 2;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LogicalVersions {
    pub key: MergeKey,
    pub base: Option<MergeAlternative>,
    pub ours: Option<MergeAlternative>,
    pub theirs: Option<MergeAlternative>,
}

/// Recomputable diagnostics. Deserializing this type establishes no proof.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeltaMergePlan {
    pub profile: u16,
    pub id: ContentId,
    pub project: ProjectId,
    pub base: ContentId,
    pub ours: ContentId,
    pub theirs: ContentId,
    pub conflicts: Vec<MergeConflict>,
    pub automatic_changes: usize,
    pub affected_keys: usize,
    pub semantically_validated: bool,
}

fn logical_matches(logical: &MergeKey, key: &RecordKey) -> bool {
    match (logical, key) {
        (MergeKey::Element(a), RecordKey::Element(b) | RecordKey::Type(b) | RecordKey::View(b)) => {
            a == b
        }
        (MergeKey::Record(a), b) => {
            a == b
                && !matches!(
                    b,
                    RecordKey::Element(_) | RecordKey::Type(_) | RecordKey::View(_)
                )
        }
        _ => false,
    }
}
fn clean_key(key: &RecordKey) -> bool {
    !matches!(key, RecordKey::Journal(_))
        && !matches!(key, RecordKey::Meta(name) if name == "journal_header")
}
fn validate_row(row: &LogicalVersions) -> Result<()> {
    if let MergeKey::Record(key) = &row.key
        && (!clean_key(key)
            || matches!(
                key,
                RecordKey::Element(_) | RecordKey::Type(_) | RecordKey::View(_)
            ))
    {
        return Err(Error::Invalid("noncanonical clean integration logical key"));
    }
    let mut present = false;
    for alternative in [&row.base, &row.ours, &row.theirs].into_iter().flatten() {
        present = true;
        if !logical_matches(&row.key, &alternative.key) || !clean_key(&alternative.key) {
            return Err(Error::Invalid(
                "integration alternative logical key mismatch",
            ));
        }
    }
    if !present {
        return Err(Error::Invalid("empty integration logical row"));
    }
    Ok(())
}

/// Classification assumes well-formed logical alternatives. `plan` and
/// `selected` independently check that condition before accepting a row.
pub fn conflict_kind(row: &LogicalVersions) -> Option<ConflictKind> {
    if row.base.is_none() && row.ours.is_some() && row.theirs.is_some() {
        return Some(ConflictKind::ConcurrentAdd);
    }
    if row.ours == row.theirs || row.ours == row.base || row.theirs == row.base {
        return None;
    }
    Some(match (&row.ours, &row.theirs) {
        (None, _) | (_, None) => ConflictKind::EditDelete,
        (Some(ours), Some(theirs))
            if matches!(row.key, MergeKey::Element(_)) && ours.key != theirs.key =>
        {
            ConflictKind::Placement
        }
        _ => ConflictKind::EditEdit,
    })
}

/// Select exact whole-record content. Incomplete conflicts fail; automatic
/// rows cannot acquire an unrelated resolution. Returned payload commitments
/// still require exact raw-byte binding by the native consumer.
pub fn selected(
    row: &LogicalVersions,
    choice: Option<ResolutionChoice>,
) -> Result<Option<&MergeAlternative>> {
    validate_row(row)?;
    if conflict_kind(row).is_some() {
        return Ok(
            match choice.ok_or(Error::Invalid("unresolved integration conflict"))? {
                ResolutionChoice::Base => row.base.as_ref(),
                ResolutionChoice::Ours => row.ours.as_ref(),
                ResolutionChoice::Theirs => row.theirs.as_ref(),
                ResolutionChoice::Delete => None,
            },
        );
    }
    if choice.is_some() {
        return Err(Error::Invalid(
            "resolution supplied for automatic integration row",
        ));
    }
    Ok(if row.ours == row.theirs || row.theirs == row.base {
        row.ours.as_ref()
    } else {
        row.theirs.as_ref()
    })
}

fn length(hash: &mut Sha256, n: usize) -> Result<()> {
    hash.update(
        u64::try_from(n)
            .map_err(|_| Error::Limit("integration canonical length"))?
            .to_be_bytes(),
    );
    Ok(())
}
fn key_hash(hash: &mut Sha256, key: &RecordKey) -> Result<()> {
    match key {
        RecordKey::Meta(name) => {
            hash.update([0]);
            length(hash, name.len())?;
            hash.update(name.as_bytes());
        }
        RecordKey::Element(id) => {
            hash.update([1]);
            hash.update(id.to_be_bytes());
        }
        RecordKey::Type(id) => {
            hash.update([2]);
            hash.update(id.to_be_bytes());
        }
        RecordKey::View(id) => {
            hash.update([3]);
            hash.update(id.to_be_bytes());
        }
        RecordKey::Blob(bytes) => {
            hash.update([4]);
            length(hash, bytes.len())?;
            hash.update(bytes);
        }
        RecordKey::Family(id) => {
            hash.update([5]);
            hash.update(id.to_be_bytes());
        }
        RecordKey::Journal(id) => {
            hash.update([6]);
            hash.update(id.to_be_bytes());
        }
    }
    Ok(())
}
fn logical_hash(hash: &mut Sha256, key: &MergeKey) -> Result<()> {
    match key {
        MergeKey::Element(id) => {
            hash.update([0]);
            hash.update(id.to_be_bytes());
        }
        MergeKey::Record(key) => {
            hash.update([1]);
            key_hash(hash, key)?;
        }
    }
    Ok(())
}
fn row_hash(hash: &mut Sha256, row: &LogicalVersions) -> Result<()> {
    logical_hash(hash, &row.key)?;
    for value in [&row.base, &row.ours, &row.theirs] {
        hash.update([u8::from(value.is_some())]);
        if let Some(value) = value {
            key_hash(hash, &value.key)?;
            hash.update(value.content.as_bytes());
        }
    }
    Ok(())
}

/// Rows must be unique and strictly ordered by logical key. This function does
/// not inspect snapshots, prove ancestry, or establish delta completeness.
pub fn plan(
    project: ProjectId,
    base: ContentId,
    ours: ContentId,
    theirs: ContentId,
    rows: &[LogicalVersions],
) -> Result<DeltaMergePlan> {
    let mut hash = Sha256::new();
    hash.update(b"gitb/bimopen-delta-integration-plan/v2\0");
    hash.update(DELTA_MERGE_PROFILE.to_be_bytes());
    hash.update(2u32.to_be_bytes()); // Native codec.
    hash.update(1u32.to_be_bytes()); // Logical record projection.
    hash.update(project.as_bytes());
    for revision in [base, ours, theirs] {
        hash.update(revision.as_bytes());
    }
    length(&mut hash, rows.len())?;
    let mut previous = None;
    for row in rows {
        validate_row(row)?;
        if previous.is_some_and(|key| key >= &row.key) {
            return Err(Error::Invalid(
                "integration logical rows are not strictly ordered",
            ));
        }
        previous = Some(&row.key);
        row_hash(&mut hash, row)?;
    }
    let id = ContentId::from_bytes(hash.finalize().into());
    let mut result = DeltaMergePlan {
        profile: DELTA_MERGE_PROFILE,
        id,
        project,
        base,
        ours,
        theirs,
        conflicts: Vec::new(),
        automatic_changes: 0,
        affected_keys: rows.len(),
        semantically_validated: false,
    };
    for row in rows {
        if let Some(kind) = conflict_kind(row) {
            let mut hash = Sha256::new();
            hash.update(b"gitb/bimopen-delta-integration-conflict/v2\0");
            hash.update(id.as_bytes());
            hash.update([match kind {
                ConflictKind::ConcurrentAdd => 0,
                ConflictKind::EditEdit => 1,
                ConflictKind::EditDelete => 2,
                ConflictKind::Placement => 3,
            }]);
            row_hash(&mut hash, row)?;
            result.conflicts.push(MergeConflict {
                id: ContentId::from_bytes(hash.finalize().into()),
                key: row.key.clone(),
                kind,
                base: row.base.clone(),
                ours: row.ours.clone(),
                theirs: row.theirs.clone(),
            });
        } else if selected(row, None)? != row.ours.as_ref() {
            result.automatic_changes = result
                .automatic_changes
                .checked_add(1)
                .ok_or(Error::Limit("integration automatic changes"))?;
        }
    }
    Ok(result)
}

/// Validate only the supplied subset, permitting a persistent draft to remain
/// unresolved. Completeness is separately required by candidate construction.
pub fn validate_resolutions(plan: &DeltaMergePlan, choices: &[MergeResolution]) -> Result<()> {
    if plan.profile != DELTA_MERGE_PROFILE || plan.semantically_validated {
        return Err(Error::Invalid("unsupported integration plan profile"));
    }
    let ids: BTreeSet<_> = plan.conflicts.iter().map(|c| c.id).collect();
    if ids.len() != plan.conflicts.len() {
        return Err(Error::Invalid("duplicate integration conflict identity"));
    }
    let mut seen = BTreeSet::new();
    for choice in choices {
        if !ids.contains(&choice.conflict) || !seen.insert(choice.conflict) {
            return Err(Error::Invalid(
                "unknown or duplicate integration resolution",
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn alt(key: RecordKey, byte: u8) -> MergeAlternative {
        MergeAlternative {
            key,
            content: ContentId::from_bytes([byte; 32]),
        }
    }
    fn row(
        base: Option<MergeAlternative>,
        ours: Option<MergeAlternative>,
        theirs: Option<MergeAlternative>,
    ) -> LogicalVersions {
        LogicalVersions {
            key: MergeKey::Element(7),
            base,
            ours,
            theirs,
        }
    }
    fn planned(rows: &[LogicalVersions]) -> Result<DeltaMergePlan> {
        plan(
            ProjectId::from_bytes([1; 16]),
            ContentId::from_bytes([2; 32]),
            ContentId::from_bytes([3; 32]),
            ContentId::from_bytes([4; 32]),
            rows,
        )
    }
    #[test]
    fn complete_whole_record_classification_and_choices() {
        let a = alt(RecordKey::Element(7), 1);
        let b = alt(RecordKey::Element(7), 2);
        let c = alt(RecordKey::Type(7), 3);
        let cases = [
            (
                row(None, Some(a.clone()), Some(a.clone())),
                Some(ConflictKind::ConcurrentAdd),
            ),
            (
                row(Some(a.clone()), Some(b.clone()), None),
                Some(ConflictKind::EditDelete),
            ),
            (
                row(Some(a.clone()), Some(b.clone()), Some(c.clone())),
                Some(ConflictKind::Placement),
            ),
            (
                row(
                    Some(a.clone()),
                    Some(b.clone()),
                    Some(alt(RecordKey::Element(7), 3)),
                ),
                Some(ConflictKind::EditEdit),
            ),
            (row(Some(a.clone()), Some(a.clone()), Some(b.clone())), None),
            (row(Some(a.clone()), Some(b.clone()), Some(a.clone())), None),
            (row(Some(a.clone()), Some(b.clone()), Some(b.clone())), None),
            (row(Some(a.clone()), None, None), None),
        ];
        for (r, expected) in cases {
            assert_eq!(conflict_kind(&r), expected);
            let p = planned(std::slice::from_ref(&r)).unwrap();
            assert_eq!(p.conflicts.len(), usize::from(expected.is_some()));
            if expected.is_some() {
                assert!(selected(&r, None).is_err());
                assert_eq!(
                    selected(&r, Some(ResolutionChoice::Base)).unwrap(),
                    r.base.as_ref()
                );
                assert_eq!(
                    selected(&r, Some(ResolutionChoice::Ours)).unwrap(),
                    r.ours.as_ref()
                );
                assert_eq!(
                    selected(&r, Some(ResolutionChoice::Theirs)).unwrap(),
                    r.theirs.as_ref()
                );
                assert_eq!(selected(&r, Some(ResolutionChoice::Delete)).unwrap(), None);
            } else {
                assert!(selected(&r, None).is_ok());
                assert!(selected(&r, Some(ResolutionChoice::Delete)).is_err());
            }
        }
    }
    #[test]
    fn commitments_bind_context_rows_and_placement() {
        let r = row(
            Some(alt(RecordKey::Element(7), 1)),
            Some(alt(RecordKey::Element(7), 2)),
            Some(alt(RecordKey::Element(7), 3)),
        );
        let p = planned(std::slice::from_ref(&r)).unwrap();
        let mut ids = BTreeSet::new();
        ids.insert(p.id);
        for i in 0..4 {
            let project = ProjectId::from_bytes([if i == 0 { 9 } else { 1 }; 16]);
            let base = ContentId::from_bytes([if i == 1 { 9 } else { 2 }; 32]);
            let ours = ContentId::from_bytes([if i == 2 { 9 } else { 3 }; 32]);
            let theirs = ContentId::from_bytes([if i == 3 { 9 } else { 4 }; 32]);
            let other = plan(project, base, ours, theirs, std::slice::from_ref(&r)).unwrap();
            assert_ne!(p.conflicts[0].id, other.conflicts[0].id);
            assert!(ids.insert(other.id));
        }
        let mut moved = r.clone();
        moved.theirs.as_mut().unwrap().key = RecordKey::View(7);
        let q = planned(&[moved]).unwrap();
        assert_ne!(q.id, p.id);
        assert_eq!(q.conflicts[0].kind, ConflictKind::Placement);
        let empty = planned(&[]).unwrap();
        assert_eq!(empty.affected_keys, 0);
        assert_ne!(empty.id, p.id);
    }
    #[test]
    fn malformed_and_noncanonical_rows_are_refused() {
        let r = row(None, Some(alt(RecordKey::Element(7), 1)), None);
        assert!(planned(&[r.clone(), r.clone()]).is_err());
        let mut invalid = r.clone();
        invalid.ours.as_mut().unwrap().key = RecordKey::Element(8);
        assert!(planned(&[invalid]).is_err());
        assert!(planned(&[row(None, None, None)]).is_err());
        for key in [
            RecordKey::Element(7),
            RecordKey::Journal(7),
            RecordKey::Meta("journal_header".into()),
        ] {
            let r = LogicalVersions {
                key: MergeKey::Record(key.clone()),
                base: None,
                ours: Some(alt(key, 1)),
                theirs: None,
            };
            assert!(planned(&[r]).is_err());
        }
        let mut later = r.clone();
        later.key = MergeKey::Element(8);
        later.ours.as_mut().unwrap().key = RecordKey::Element(8);
        assert!(planned(&[later, r]).is_err());
    }
    #[test]
    fn resolution_subset_rejects_duplicates_and_foreign_context() {
        let r = row(
            None,
            Some(alt(RecordKey::Element(7), 1)),
            Some(alt(RecordKey::Element(7), 1)),
        );
        let p = planned(&[r]).unwrap();
        let a = MergeResolution {
            conflict: p.conflicts[0].id,
            choice: ResolutionChoice::Ours,
        };
        validate_resolutions(&p, &[]).unwrap();
        validate_resolutions(&p, std::slice::from_ref(&a)).unwrap();
        assert!(validate_resolutions(&p, &[a.clone(), a]).is_err());
        assert!(
            validate_resolutions(
                &p,
                &[MergeResolution {
                    conflict: ContentId::from_bytes([0; 32]),
                    choice: ResolutionChoice::Delete
                }]
            )
            .is_err()
        );
    }
    #[test]
    fn independent_canonical_plan_and_conflict_vectors() {
        // Independently encoded with big-endian fixed fields and raw SHA-256.
        let r = row(
            Some(alt(RecordKey::Element(7), 1)),
            Some(alt(RecordKey::Element(7), 2)),
            Some(alt(RecordKey::Element(7), 3)),
        );
        let p = planned(&[r]).unwrap();
        assert_eq!(
            p.id.to_string(),
            "eadb79f45b5d579b7585595c3216ef9434c494e763abe2247fbcdef4fc54d6dc"
        );
        assert_eq!(
            p.conflicts[0].id.to_string(),
            "d4107cf733cb97faa03681ad6ea2f01c0e9f6618a46b28c570bb5c78abb2f5dd"
        );
    }
    #[test]
    fn exhaustive_portable_results_match_complete_snapshot_oracle() {
        use crate::{AdapterLimits, NativeSnapshot, merge};
        use std::collections::BTreeMap;
        fn snapshot(state: usize) -> NativeSnapshot {
            let mut records = BTreeMap::from([
                (RecordKey::Meta("format".into()), b"bimopen".to_vec()),
                (
                    RecordKey::Meta("version".into()),
                    2u32.to_le_bytes().to_vec(),
                ),
                (RecordKey::Meta("header".into()), vec![0x80]),
            ]);
            if state > 0 {
                let key = match (state - 1) / 2 {
                    0 => RecordKey::Element(7),
                    1 => RecordKey::Type(7),
                    _ => RecordKey::View(7),
                };
                // Schema byte, map(id, element, x), with two exact raw values.
                let mut value = vec![1, 0x83, 0xa2, b'i', b'd', 7, 0xa7];
                value.extend_from_slice(b"element");
                value.push(0xa4);
                value.extend_from_slice(b"Wall");
                value.extend_from_slice(&[0xa1, b'x', 1 + ((state - 1) % 2) as u8]);
                records.insert(key, value);
            }
            NativeSnapshot { records }
        }
        fn alternative(snapshot: &NativeSnapshot) -> Option<MergeAlternative> {
            snapshot
                .records
                .iter()
                .find(|(k, _)| {
                    matches!(
                        k,
                        RecordKey::Element(_) | RecordKey::Type(_) | RecordKey::View(_)
                    )
                })
                .map(|(key, bytes)| MergeAlternative {
                    key: key.clone(),
                    content: ContentId::hash(bytes),
                })
        }
        let limits = AdapterLimits::default();
        let mut cases = 0;
        for b in 0..7 {
            for o in 0..7 {
                for t in 0..7 {
                    if (b, o, t) == (0, 0, 0) {
                        continue;
                    }
                    let (base, ours, theirs) = (snapshot(b), snapshot(o), snapshot(t));
                    let r = row(alternative(&base), alternative(&ours), alternative(&theirs));
                    let p = planned(std::slice::from_ref(&r)).unwrap();
                    let full = merge::plan_three_way(&base, &ours, &theirs, limits).unwrap();
                    assert_eq!(
                        p.automatic_changes, full.automatic_changes,
                        "states {b}/{o}/{t}"
                    );
                    assert_eq!(p.conflicts.len(), full.conflicts.len());
                    for (a, z) in p.conflicts.iter().zip(&full.conflicts) {
                        assert_eq!(
                            (&a.key, a.kind, &a.base, &a.ours, &a.theirs),
                            (&z.key, z.kind, &z.base, &z.ours, &z.theirs)
                        );
                    }
                    let choices = if p.conflicts.is_empty() {
                        vec![None]
                    } else {
                        vec![
                            Some(ResolutionChoice::Base),
                            Some(ResolutionChoice::Ours),
                            Some(ResolutionChoice::Theirs),
                            Some(ResolutionChoice::Delete),
                        ]
                    };
                    for choice in choices {
                        let expected = selected(&r, choice).unwrap().cloned();
                        let decisions = choice
                            .map(|choice| {
                                vec![MergeResolution {
                                    conflict: full.conflicts[0].id,
                                    choice,
                                }]
                            })
                            .unwrap_or_default();
                        let actual =
                            merge::apply_resolutions(&base, &ours, &theirs, &decisions, limits)
                                .unwrap();
                        assert_eq!(expected, alternative(&actual), "states {b}/{o}/{t}");
                    }
                    cases += 1;
                }
            }
        }
        assert_eq!(cases, 342);
    }
}
