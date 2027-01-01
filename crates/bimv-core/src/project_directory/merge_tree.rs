// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later

#[cfg(test)]
mod move_tests;
mod moves;

use super::{
    DirectoryChange, DirectoryEdit, DirectoryEditLimits, DirectoryEncodingLimits, DirectoryEntry,
    DirectoryMerge, DirectoryPathUpdate, DirectoryTarget, ProjectDirectory,
};
use crate::{ContentId, Error, Result};
use std::collections::BTreeMap;

/// Limits shared across a complete recursive inventory merge.
#[derive(Clone, Copy, Debug)]
pub struct DirectoryTreeMergeLimits {
    pub encoding: DirectoryEncodingLimits,
    pub max_depth: usize,
    pub max_reads: usize,
    pub max_input_bytes: usize,
    pub max_staged_bytes: usize,
    pub max_conflicts: usize,
    pub max_conflict_name_bytes: usize,
}

/// One unresolved inventory key. The path consists of canonical directory keys.
#[derive(Debug, Eq, PartialEq)]
pub struct DirectoryTreeConflict {
    pub path: Vec<String>,
    pub ours_path: Option<Vec<String>>,
    pub theirs_path: Option<Vec<String>>,
    pub base: Option<DirectoryEntry>,
    pub ours: Option<DirectoryEntry>,
    pub theirs: Option<DirectoryEntry>,
}

/// Explicit resolution at the exact canonical path reported by a conflict.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DirectoryChoice {
    Base,
    Ours,
    Theirs,
}

#[derive(Debug)]
pub enum DirectoryTreeMerge {
    Candidate(DirectoryPathUpdate),
    Conflicts(Vec<DirectoryTreeConflict>),
}

type IdentityDecoder<'a> = &'a dyn Fn(&[u8]) -> Result<ContentId>;

#[derive(Clone, Copy)]
pub(super) enum Encoding<'a> {
    Experimental,
    Native(Option<IdentityDecoder<'a>>),
}

struct Planner<'a, F> {
    choices: &'a BTreeMap<Vec<String>, DirectoryChoice>,
    used_choices: usize,
    moves: BTreeMap<Vec<String>, Option<DirectoryEntry>>,
    encoding: Encoding<'a>,
    identities: BTreeMap<ContentId, ContentId>,
    load: F,
    limits: DirectoryTreeMergeLimits,
    remaining_reads: usize,
    remaining_input: usize,
    remaining_staged: usize,
    remaining_conflict_name_bytes: usize,
    objects: Vec<(ContentId, Vec<u8>)>,
    conflicts: Vec<DirectoryTreeConflict>,
}

impl ProjectDirectory {
    /// Compare three exact inventory roots. Reused roots need no object reads.
    /// The caller verifies the complete candidate closure before publication.
    /// The loader must apply its byte ceiling before copying an object.
    pub fn merge_experimental_trees(
        base: ContentId,
        ours: ContentId,
        theirs: ContentId,
        limits: DirectoryTreeMergeLimits,
        load: impl FnMut(ContentId, usize) -> Result<Vec<u8>>,
    ) -> Result<DirectoryTreeMerge> {
        merge_trees(
            base,
            ours,
            theirs,
            limits,
            Encoding::Experimental,
            &BTreeMap::new(),
            load,
        )
    }

    /// Compare three exact native inventory directory roots. Competing
    /// same-directory moves of the same descriptor require an explicit choice.
    /// The caller verifies the complete candidate closure before publication.
    pub fn merge_native_trees(
        base: ContentId,
        ours: ContentId,
        theirs: ContentId,
        limits: DirectoryTreeMergeLimits,
        load: impl FnMut(ContentId, usize) -> Result<Vec<u8>>,
    ) -> Result<DirectoryTreeMerge> {
        Self::resolve_native_trees(base, ours, theirs, limits, &BTreeMap::new(), load)
    }

    /// Apply exact choices to native inventory conflicts. Unknown or unused
    /// choices are rejected. Unresolved conflicts produce no candidate.
    pub fn resolve_native_trees(
        base: ContentId,
        ours: ContentId,
        theirs: ContentId,
        limits: DirectoryTreeMergeLimits,
        choices: &BTreeMap<Vec<String>, DirectoryChoice>,
        load: impl FnMut(ContentId, usize) -> Result<Vec<u8>>,
    ) -> Result<DirectoryTreeMerge> {
        merge_trees(
            base,
            ours,
            theirs,
            limits,
            Encoding::Native(None),
            choices,
            load,
        )
    }
}

pub(super) fn merge_trees(
    base: ContentId,
    ours: ContentId,
    theirs: ContentId,
    limits: DirectoryTreeMergeLimits,
    encoding: Encoding<'_>,
    choices: &BTreeMap<Vec<String>, DirectoryChoice>,
    load: impl FnMut(ContentId, usize) -> Result<Vec<u8>>,
) -> Result<DirectoryTreeMerge> {
    if choices.len() > limits.max_conflicts {
        return Err(Error::Limit("project directory merge choices"));
    }
    let mut planner = Planner {
        choices,
        used_choices: 0,
        moves: BTreeMap::new(),
        encoding,
        identities: BTreeMap::new(),
        load,
        limits,
        remaining_reads: limits.max_reads,
        remaining_input: limits.max_input_bytes,
        remaining_staged: limits.max_staged_bytes,
        remaining_conflict_name_bytes: limits.max_conflict_name_bytes,
        objects: Vec::new(),
        conflicts: Vec::new(),
    };
    let root = planner.merge([Some(base), Some(ours), Some(theirs)], &mut Vec::new())?;
    if !planner.moves.is_empty() {
        return Err(Error::Invalid("unreachable cross-directory move".into()));
    }
    if planner.used_choices != choices.len() {
        return Err(Error::Invalid(
            "unknown or unused project directory merge choice".into(),
        ));
    }
    if planner.conflicts.is_empty() {
        Ok(DirectoryTreeMerge::Candidate(DirectoryPathUpdate {
            root: root.expect("a conflict-free merge has a root"),
            objects: planner.objects,
        }))
    } else {
        Ok(DirectoryTreeMerge::Conflicts(planner.conflicts))
    }
}

impl<F: FnMut(ContentId, usize) -> Result<Vec<u8>>> Planner<'_, F> {
    fn read_bytes(&mut self, id: ContentId, maximum: usize) -> Result<Vec<u8>> {
        self.remaining_reads = self
            .remaining_reads
            .checked_sub(1)
            .ok_or(Error::Limit("project directory merge reads"))?;
        let cap = self.remaining_input.min(maximum);
        let bytes = (self.load)(id, cap)?;
        if bytes.len() > cap {
            return Err(Error::Limit("project directory merge input bytes"));
        }
        self.remaining_input -= bytes.len();
        if ContentId::hash(&bytes) != id {
            return Err(Error::Integrity(
                "project directory merge object ID mismatch".into(),
            ));
        }
        Ok(bytes)
    }

    fn identity(&mut self, id: ContentId) -> Result<ContentId> {
        let Encoding::Native(Some(decode)) = self.encoding else {
            return Ok(id);
        };
        if let Some(identity) = self.identities.get(&id) {
            return Ok(*identity);
        }
        let bytes = self.read_bytes(
            id,
            crate::adapter::OperationLimits::default().max_metadata_bytes,
        )?;
        let identity = decode(&bytes)?;
        self.identities.insert(id, identity);
        Ok(identity)
    }

    fn read(&mut self, id: ContentId) -> Result<ProjectDirectory> {
        let bytes = self.read_bytes(id, self.limits.encoding.max_encoded_bytes)?;
        match self.encoding {
            Encoding::Experimental => {
                ProjectDirectory::decode_experimental(&bytes, self.limits.encoding)
            }
            Encoding::Native(_) => {
                ProjectDirectory::decode_native_object(&bytes, self.limits.encoding)
            }
        }
    }

    fn read_optional(&mut self, id: Option<ContentId>) -> Result<ProjectDirectory> {
        match id {
            Some(id) => self.read(id),
            None => Ok(ProjectDirectory {
                entries: Vec::new(),
            }),
        }
    }

    fn has_moves(&self, path: &[String]) -> bool {
        use std::ops::Bound::{Included, Unbounded};
        self.moves
            .range::<[String], _>((Included(path), Unbounded))
            .next()
            .is_some_and(|(key, _)| key.starts_with(path))
    }

    fn merge(
        &mut self,
        ids: [Option<ContentId>; 3],
        path: &mut Vec<String>,
    ) -> Result<Option<ContentId>> {
        // Cap recursion independently of caller-configured budgets.
        if path.len() > self.limits.max_depth.min(64) {
            return Err(Error::Limit("project directory merge depth"));
        }
        let resolving_move = self.has_moves(path);
        let [base_id, ours_id, theirs_id] = ids;
        if !resolving_move {
            if ours_id == theirs_id || theirs_id == base_id {
                return Ok(ours_id);
            }
            if ours_id == base_id {
                return Ok(theirs_id);
            }
        }
        // Missing directories are virtual empty trees, never stored objects.
        // Keep the IDs optional so reusing a tree cannot invent an empty ID.
        let base = self.read_optional(base_id)?;
        let ours = self.read_optional(ours_id)?;
        let theirs = self.read_optional(theirs_id)?;
        let conflict_count = self.conflicts.len();
        let mut changes = BTreeMap::new();
        if matches!(self.encoding, Encoding::Native(_)) {
            if path.is_empty()
                && [&base, &ours, &theirs].iter().any(|tree| {
                    tree.entries()
                        .iter()
                        .any(|entry| matches!(entry.target(), DirectoryTarget::Directory(_)))
                })
            {
                self.plan_moves([&base, &ours, &theirs])?;
            }
            self.resolve_renames(&base, &ours, &theirs, path, &mut changes)?;
        }
        for (key, decision) in base.merge_changes(&ours, &theirs) {
            if changes.contains_key(key) {
                continue;
            }
            if !self.moves.is_empty() {
                path.push(key.to_owned());
                if let Some(after) = self.moves.remove(path.as_slice()) {
                    path.pop();
                    changes.insert(key, after);
                    continue;
                }
                if self.has_moves(path) {
                    let Some((template, children)) =
                        directories([base.get(key), ours.get(key), theirs.get(key)])
                    else {
                        return Err(Error::Invalid(
                            "cross-directory move overlaps a file or incompatible directory names"
                                .into(),
                        ));
                    };
                    let result = self.merge(children, path)?;
                    path.pop();
                    changes.insert(
                        key,
                        result.map(|id| {
                            let mut entry = template.clone();
                            entry.target = DirectoryTarget::Directory(id);
                            entry
                        }),
                    );
                    continue;
                }
                path.pop();
            }
            let after = match decision {
                DirectoryMerge::Selected(entry) => entry.cloned(),
                DirectoryMerge::Diverged { base, ours, theirs } => {
                    path.push(key.to_owned());
                    let result = if ours.is_some()
                        && theirs.is_some()
                        && (base.is_some() || matches!(self.encoding, Encoding::Native(_)))
                        && let Some((template, children)) = directories([base, ours, theirs])
                    {
                        self.merge(children, path).map(|id| {
                            id.map(|id| {
                                let mut entry = template.clone();
                                entry.target = DirectoryTarget::Directory(id);
                                entry
                            })
                        })
                    } else {
                        self.choose(path, base, ours, theirs)
                    };
                    path.pop();
                    result?
                }
            };
            if base.get(key) != after.as_ref() {
                changes.insert(key, after);
            }
        }
        if self.conflicts.len() != conflict_count {
            return Ok(None);
        }
        let edits: Vec<_> = changes
            .iter()
            .filter_map(|(&key, after)| {
                let before = base.get(key);
                (before != after.as_ref()).then_some(DirectoryEdit {
                    key,
                    before,
                    after: after.as_ref(),
                })
            })
            .collect();
        let merged = base.apply_edits(
            &edits,
            DirectoryEditLimits {
                max_edits: self.limits.encoding.max_entries.saturating_mul(2),
                max_entries: self.limits.encoding.max_entries,
                max_name_bytes: self.limits.encoding.max_name_bytes,
            },
        )?;
        // A losing move must not leave new empty ancestors or resurrect
        // a deleted folder. Existing empty directories remain representable.
        if resolving_move && merged.entries().is_empty() && ids.contains(&None) {
            return Ok(None);
        }
        for (tree, id) in [base, ours, theirs].into_iter().zip(ids) {
            if merged == tree && id.is_some() {
                return Ok(id);
            }
        }
        let encoding = DirectoryEncodingLimits {
            max_encoded_bytes: self
                .remaining_staged
                .min(self.limits.encoding.max_encoded_bytes),
            ..self.limits.encoding
        };
        let bytes = match self.encoding {
            Encoding::Experimental => merged.encode_experimental(encoding)?,
            Encoding::Native(_) => merged.encode_native_object(encoding)?,
        };
        let id = ContentId::hash(&bytes);
        self.objects
            .try_reserve(1)
            .map_err(|_| Error::Limit("project directory merge staging allocation"))?;
        self.remaining_staged -= bytes.len();
        self.objects.push((id, bytes));
        Ok(Some(id))
    }

    fn resolve_renames<'a>(
        &mut self,
        base: &'a ProjectDirectory,
        ours: &'a ProjectDirectory,
        theirs: &'a ProjectDirectory,
        path: &mut Vec<String>,
        changes: &mut BTreeMap<&'a str, Option<DirectoryEntry>>,
    ) -> Result<()> {
        // Only removed keys can be move sources. Avoid descriptor reads for
        // ordinary updates and for the unchanged part of a large directory.
        let mut sources = BTreeMap::new();
        for entry in base.entries() {
            if let DirectoryTarget::Artifact(id) = entry.target()
                && (ours.get(entry.key()).is_none() || theirs.get(entry.key()).is_none())
            {
                *sources.entry(self.identity(id)?).or_insert(0usize) += 1;
            }
        }
        if sources.is_empty() {
            return Ok(());
        }
        // Preserve the ambiguity check for a descriptor linked more than
        // once, including a link that did not move on either side.
        for entry in base.entries() {
            if let DirectoryTarget::Artifact(id) = entry.target()
                && ours.get(entry.key()).is_some()
                && theirs.get(entry.key()).is_some()
            {
                let identity = match self.encoding {
                    Encoding::Native(Some(_)) => self.identities.get(&id),
                    _ => Some(&id),
                };
                if let Some(count) = identity.and_then(|id| sources.get_mut(id)) {
                    *count += 1;
                }
            }
        }
        let left = added_artifacts(base, ours, |id| self.identity(id))?;
        let right = added_artifacts(base, theirs, |id| self.identity(id))?;
        for entry in base.entries() {
            let DirectoryTarget::Artifact(descriptor) = entry.target() else {
                continue;
            };
            let key = entry.key();
            let ours_at_key = ours.get(key);
            let theirs_at_key = theirs.get(key);
            if ours_at_key.is_some() && theirs_at_key.is_some() {
                continue;
            }
            if !self.moves.is_empty() {
                path.push(key.into());
                let handled = self.moves.contains_key(path.as_slice());
                path.pop();
                if handled {
                    continue;
                }
            }
            let id = self.identity(descriptor)?;
            let left_move = if ours_at_key.is_none() {
                exact_move(left.get(&id).map(Vec::as_slice), sources[&id])?
            } else {
                None
            };
            let right_move = if theirs_at_key.is_none() {
                exact_move(right.get(&id).map(Vec::as_slice), sources[&id])?
            } else {
                None
            };
            if left_move.is_none() && right_move.is_none() {
                continue;
            }

            // Do not suppress an independent addition to a move destination.
            if left_move.is_some_and(|target| {
                theirs.get(target.key()).is_some()
                    && right_move.map(DirectoryEntry::key) != Some(target.key())
            }) || right_move.is_some_and(|target| {
                ours.get(target.key()).is_some()
                    && left_move.map(DirectoryEntry::key) != Some(target.key())
            }) {
                return Err(Error::Invalid(
                    "project directory rename destination collision".into(),
                ));
            }

            let left_entry = left_move.or(ours_at_key);
            let right_entry = right_move.or(theirs_at_key);
            if left_entry == right_entry || left_entry == Some(entry) || right_entry == Some(entry)
            {
                continue;
            }
            path.push(key.to_owned());
            let chosen = self.choose(path, Some(entry), left_entry, right_entry);
            path.pop();
            let chosen = chosen?;
            let left_key = left_move.map(DirectoryEntry::key);
            let right_key = right_move
                .map(DirectoryEntry::key)
                .filter(|right| Some(*right) != left_key);
            for key in [Some(key), left_key, right_key].into_iter().flatten() {
                if changes.contains_key(key) {
                    return Err(Error::Invalid(
                        "overlapping project directory rename sources".into(),
                    ));
                }
                changes.insert(
                    key,
                    chosen
                        .as_ref()
                        .filter(|selected| selected.key() == key)
                        .cloned(),
                );
            }
        }
        Ok(())
    }

    fn choose(
        &mut self,
        path: &[String],
        base: Option<&DirectoryEntry>,
        ours: Option<&DirectoryEntry>,
        theirs: Option<&DirectoryEntry>,
    ) -> Result<Option<DirectoryEntry>> {
        let Some(choice) = self.choices.get(path) else {
            self.conflict(path, base, ours, theirs)?;
            return Ok(None);
        };
        self.used_choices += 1;
        Ok(match choice {
            DirectoryChoice::Base => base,
            DirectoryChoice::Ours => ours,
            DirectoryChoice::Theirs => theirs,
        }
        .cloned())
    }

    fn conflict(
        &mut self,
        path: &[String],
        base: Option<&DirectoryEntry>,
        ours: Option<&DirectoryEntry>,
        theirs: Option<&DirectoryEntry>,
    ) -> Result<()> {
        if self.conflicts.len() >= self.limits.max_conflicts {
            return Err(Error::Limit("project directory merge conflicts"));
        }
        let names = [base, ours, theirs]
            .into_iter()
            .flatten()
            .flat_map(|entry| [entry.name(), entry.key()]);
        for name in path.iter().map(String::as_str).chain(names) {
            self.remaining_conflict_name_bytes = self
                .remaining_conflict_name_bytes
                .checked_sub(name.len())
                .ok_or(Error::Limit("project directory conflict name bytes"))?;
        }
        self.conflicts
            .try_reserve(1)
            .map_err(|_| Error::Limit("project directory merge conflicts allocation"))?;
        self.conflicts.push(DirectoryTreeConflict {
            path: path.to_vec(),
            ours_path: None,
            theirs_path: None,
            base: base.cloned(),
            ours: ours.cloned(),
            theirs: theirs.cloned(),
        });
        Ok(())
    }
}

fn added_artifacts<'a>(
    base: &'a ProjectDirectory,
    branch: &'a ProjectDirectory,
    mut identity: impl FnMut(ContentId) -> Result<ContentId>,
) -> Result<BTreeMap<ContentId, Vec<&'a DirectoryEntry>>> {
    let mut additions: BTreeMap<_, Vec<_>> = BTreeMap::new();
    for change in base.changes(branch) {
        if let DirectoryChange::Added(entry) = change
            && let DirectoryTarget::Artifact(id) = entry.target()
        {
            additions.entry(identity(id)?).or_default().push(entry);
        }
    }
    Ok(additions)
}

fn exact_move<'a>(
    destinations: Option<&[&'a DirectoryEntry]>,
    source_count: usize,
) -> Result<Option<&'a DirectoryEntry>> {
    match destinations {
        None => Ok(None),
        Some([entry]) if source_count == 1 => Ok(Some(*entry)),
        _ => Err(Error::Invalid(
            "ambiguous project directory rename source or destination".into(),
        )),
    }
}

fn directories(
    entries: [Option<&DirectoryEntry>; 3],
) -> Option<(&DirectoryEntry, [Option<ContentId>; 3])> {
    let template = entries.iter().flatten().copied().next()?;
    let mut ids = [None; 3];
    for (slot, entry) in ids.iter_mut().zip(entries) {
        let Some(entry) = entry else { continue };
        if entry.name() != template.name() {
            return None;
        }
        let DirectoryTarget::Directory(id) = entry.target() else {
            return None;
        };
        *slot = Some(id);
    }
    Some((template, ids))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    const LIMITS: DirectoryTreeMergeLimits = DirectoryTreeMergeLimits {
        encoding: DirectoryEncodingLimits {
            max_entries: 4,
            max_name_bytes: 64,
            max_encoded_bytes: 512,
        },
        max_depth: 2,
        max_reads: 12,
        max_input_bytes: 4_096,
        max_staged_bytes: 1_024,
        max_conflicts: 4,
        max_conflict_name_bytes: 64,
    };

    fn artifact(value: &[u8]) -> DirectoryTarget {
        DirectoryTarget::Artifact(ContentId::hash(value))
    }

    fn put(
        objects: &mut BTreeMap<ContentId, Vec<u8>>,
        entries: &[(&str, DirectoryTarget)],
    ) -> ContentId {
        let entries = entries
            .iter()
            .map(|&(key, target)| DirectoryEntry::new(key.into(), key.into(), target).unwrap())
            .collect();
        let bytes = ProjectDirectory::new(entries, 4, 64)
            .unwrap()
            .encode_experimental(LIMITS.encoding)
            .unwrap();
        let id = ContentId::hash(&bytes);
        objects.insert(id, bytes);
        id
    }

    #[test]
    fn cross_directory_moves_never_create_silent_aliases() {
        let mut objects = BTreeMap::new();
        let same = artifact(b"same descriptor");
        let mut native = |entries: &[(&str, DirectoryTarget)]| {
            let entries = entries
                .iter()
                .map(|&(key, target)| DirectoryEntry::new(key.into(), key.into(), target).unwrap())
                .collect();
            let bytes = ProjectDirectory::new(entries, 4, 64)
                .unwrap()
                .encode_native_object(LIMITS.encoding)
                .unwrap();
            let id = ContentId::hash(&bytes);
            objects.insert(id, bytes);
            id
        };
        let empty = native(&[]);
        let dir = DirectoryTarget::Directory;
        let full = native(&[("report", same)]);
        let base = native(&[("a", dir(full)), ("b", dir(empty)), ("c", dir(empty))]);
        let ours = native(&[("a", dir(empty)), ("b", dir(full)), ("c", dir(empty))]);
        let theirs = native(&[("a", dir(empty)), ("b", dir(empty)), ("c", dir(full))]);
        let edited = native(&[("report", artifact(b"edited"))]);
        let edited_move = native(&[("a", dir(empty)), ("b", dir(edited)), ("c", dir(empty))]);
        let modified = native(&[("a", dir(edited)), ("b", dir(empty)), ("c", dir(empty))]);
        let deleted = native(&[("a", dir(empty)), ("b", dir(empty)), ("c", dir(empty))]);
        let other = native(&[
            ("a", dir(full)),
            ("b", dir(empty)),
            ("c", dir(empty)),
            ("notes", artifact(b"notes")),
        ]);
        for bytes in [b"same descriptor".as_slice(), b"edited"] {
            objects.insert(ContentId::hash(bytes), bytes.to_vec());
        }
        let load = |id, _| Ok(objects[&id].clone());
        let limits = DirectoryTreeMergeLimits {
            max_reads: 40,
            max_input_bytes: 16384,
            ..LIMITS
        };
        assert!(matches!(
            ProjectDirectory::merge_native_trees(
                base,
                ours,
                other,
                DirectoryTreeMergeLimits {
                    max_reads: 3,
                    ..limits
                },
                load
            ),
            Err(Error::Limit(_))
        ));
        let shared = |_: &[u8]| Ok(ContentId::hash(b"same birth"));
        let distinct = |bytes: &[u8]| Ok(ContentId::hash(bytes));
        let plan = |decode: IdentityDecoder<'_>| {
            merge_trees(
                base,
                edited_move,
                deleted,
                limits,
                Encoding::Native(Some(decode)),
                &BTreeMap::new(),
                load,
            )
        };
        assert!(
            matches!(plan(&shared),Ok(DirectoryTreeMerge::Conflicts(rows)) if rows.len()==1 && rows[0].path==["a","report"])
        );
        assert!(matches!(
            plan(&distinct).unwrap(),
            DirectoryTreeMerge::Candidate(_)
        ));
        for branch in [theirs, deleted, modified] {
            assert!(
                matches!(ProjectDirectory::merge_native_trees(base,ours,branch,limits,load),Ok(DirectoryTreeMerge::Conflicts(rows)) if rows.len()==1 && rows[0].path==["a","report"])
            );
        }
        assert!(matches!(
            ProjectDirectory::merge_native_trees(base, ours, other, limits, load).unwrap(),
            DirectoryTreeMerge::Candidate(_)
        ));
    }

    #[test]
    fn native_merge_uses_native_encoding_and_conflicts_on_divergent_renames() {
        let mut objects = BTreeMap::new();
        let same = artifact(b"same descriptor");
        let mut native = |entries: &[(&str, DirectoryTarget)]| {
            let entries = entries
                .iter()
                .map(|&(key, target)| DirectoryEntry::new(key.into(), key.into(), target).unwrap())
                .collect();
            let bytes = ProjectDirectory::new(entries, 4, 64)
                .unwrap()
                .encode_native_object(LIMITS.encoding)
                .unwrap();
            let id = ContentId::hash(&bytes);
            objects.insert(id, bytes);
            id
        };
        let empty = native(&[]);
        let base = native(&[("original", same)]);
        let ours = native(&[("first", same)]);
        let theirs = native(&[("second", same)]);
        let unrelated = native(&[("second", artifact(b"another descriptor"))]);
        let load = |id, cap| {
            let bytes = objects.get(&id).ok_or(Error::Missing(id))?;
            assert!(bytes.len() <= cap);
            Ok(bytes.clone())
        };
        let conflict =
            ProjectDirectory::merge_native_trees(base, ours, theirs, LIMITS, load).unwrap();
        let DirectoryTreeMerge::Conflicts(conflict) = conflict else {
            panic!("divergent renames must not produce two aliases");
        };
        assert_eq!(conflict.len(), 1);
        assert_eq!(conflict[0].path, ["original"]);
        assert_eq!(conflict[0].ours.as_ref().unwrap().key(), "first");
        assert_eq!(conflict[0].theirs.as_ref().unwrap().key(), "second");
        let choose_ours = BTreeMap::from([(vec!["original".into()], DirectoryChoice::Ours)]);
        let resolved =
            ProjectDirectory::resolve_native_trees(base, ours, theirs, LIMITS, &choose_ours, load)
                .unwrap();
        let DirectoryTreeMerge::Candidate(resolved) = resolved else {
            panic!("resolved rename")
        };
        assert_eq!(resolved.root, ours);
        assert!(resolved.objects.is_empty());
        let unused = BTreeMap::from([(vec!["second".into()], DirectoryChoice::Ours)]);
        assert!(
            ProjectDirectory::resolve_native_trees(base, ours, theirs, LIMITS, &unused, load,)
                .is_err()
        );

        for incoming in [theirs, unrelated] {
            let merged =
                ProjectDirectory::merge_native_trees(empty, ours, incoming, LIMITS, load).unwrap();
            let DirectoryTreeMerge::Candidate(merged) = merged else {
                panic!("independent additions")
            };
            let decoded =
                ProjectDirectory::decode_native_object(&merged.objects[0].1, LIMITS.encoding)
                    .unwrap();
            assert_eq!(decoded.entries().len(), 2);
        }
    }

    #[test]
    fn resolves_rename_modify_without_an_alias_and_keeps_unrelated_edits() {
        let mut objects = BTreeMap::new();
        let original = artifact(b"original descriptor");
        let edited = artifact(b"edited descriptor");
        let unrelated = artifact(b"unrelated descriptor");
        let mut native = |entries: &[(&str, DirectoryTarget)]| {
            let entries = entries
                .iter()
                .map(|&(key, target)| DirectoryEntry::new(key.into(), key.into(), target).unwrap())
                .collect();
            let bytes = ProjectDirectory::new(entries, 4, 64)
                .unwrap()
                .encode_native_object(LIMITS.encoding)
                .unwrap();
            let id = ContentId::hash(&bytes);
            objects.insert(id, bytes);
            id
        };
        let base = native(&[("original", original)]);
        let ours = native(&[("renamed", original)]);
        let theirs = native(&[("original", edited), ("unrelated", unrelated)]);
        let collision = native(&[("original", edited), ("renamed", unrelated)]);
        let load = |id, _| objects.get(&id).cloned().ok_or(Error::Missing(id));

        let unresolved =
            ProjectDirectory::merge_native_trees(base, ours, theirs, LIMITS, load).unwrap();
        let DirectoryTreeMerge::Conflicts(conflicts) = unresolved else {
            panic!("rename versus modification requires a choice");
        };
        assert_eq!(conflicts[0].path, ["original"]);
        assert_eq!(conflicts[0].ours.as_ref().unwrap().key(), "renamed");
        assert_eq!(conflicts[0].theirs.as_ref().unwrap().target(), edited);

        let choices = BTreeMap::from([(vec!["original".into()], DirectoryChoice::Ours)]);
        let resolved =
            ProjectDirectory::resolve_native_trees(base, ours, theirs, LIMITS, &choices, load)
                .unwrap();
        let DirectoryTreeMerge::Candidate(resolved) = resolved else {
            panic!("resolved rename")
        };
        let directory =
            ProjectDirectory::decode_native_object(&resolved.objects[0].1, LIMITS.encoding)
                .unwrap();
        assert!(directory.get("original").is_none());
        assert_eq!(directory.get("renamed").unwrap().target(), original);
        assert_eq!(directory.get("unrelated").unwrap().target(), unrelated);

        let choices = BTreeMap::from([(vec!["original".into()], DirectoryChoice::Theirs)]);
        let resolved =
            ProjectDirectory::resolve_native_trees(base, ours, theirs, LIMITS, &choices, load)
                .unwrap();
        let DirectoryTreeMerge::Candidate(resolved) = resolved else {
            panic!("resolved edit")
        };
        assert_eq!(resolved.root, theirs);
        assert!(
            ProjectDirectory::resolve_native_trees(base, ours, collision, LIMITS, &choices, load,)
                .is_err()
        );
    }

    #[test]
    fn merges_independent_edits_in_a_nested_directory() {
        let mut objects = BTreeMap::new();
        let mut root = |a, b| {
            let child = put(&mut objects, &[("a", artifact(a)), ("b", artifact(b))]);
            put(
                &mut objects,
                &[("nested", DirectoryTarget::Directory(child))],
            )
        };
        let base = root(b"old a", b"old b");
        let ours = root(b"new a", b"old b");
        let theirs = root(b"old a", b"new b");
        let expected = root(b"new a", b"new b");
        let merged =
            ProjectDirectory::merge_experimental_trees(base, ours, theirs, LIMITS, |id, cap| {
                let bytes = objects.get(&id).ok_or(Error::Missing(id))?;
                assert!(bytes.len() <= cap);
                Ok(bytes.clone())
            })
            .unwrap();
        let DirectoryTreeMerge::Candidate(merged) = merged else {
            panic!("unexpected conflict")
        };
        assert_eq!(merged.root, expected);
        assert_eq!(merged.objects.len(), 2);
    }

    #[test]
    fn reports_delete_edit_without_returning_a_partial_candidate() {
        let mut objects = BTreeMap::new();
        let base = put(&mut objects, &[("doc", artifact(b"old"))]);
        let ours = put(&mut objects, &[]);
        let theirs = put(&mut objects, &[("doc", artifact(b"new"))]);
        let merged =
            ProjectDirectory::merge_experimental_trees(base, ours, theirs, LIMITS, |id, _| {
                objects.get(&id).cloned().ok_or(Error::Missing(id))
            })
            .unwrap();
        let DirectoryTreeMerge::Conflicts(conflicts) = merged else {
            panic!("missing conflict")
        };
        assert_eq!(
            conflicts,
            [DirectoryTreeConflict {
                path: vec!["doc".into()],
                ours_path: None,
                theirs_path: None,
                base: Some(
                    DirectoryEntry::new("doc".into(), "doc".into(), artifact(b"old")).unwrap()
                ),
                ours: None,
                theirs: Some(
                    DirectoryEntry::new("doc".into(), "doc".into(), artifact(b"new")).unwrap()
                ),
            }]
        );
        let merged =
            ProjectDirectory::merge_experimental_trees(base, base, theirs, LIMITS, |_, _| {
                panic!("a reused root must not be read")
            })
            .unwrap();
        let DirectoryTreeMerge::Candidate(merged) = merged else {
            panic!("unexpected conflict")
        };
        assert_eq!(merged.root, theirs);
        assert!(merged.objects.is_empty());
    }
}
