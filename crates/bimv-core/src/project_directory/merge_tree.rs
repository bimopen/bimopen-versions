// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later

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
    pub base: Option<DirectoryEntry>,
    pub ours: Option<DirectoryEntry>,
    pub theirs: Option<DirectoryEntry>,
}

#[derive(Debug)]
pub enum DirectoryTreeMerge {
    Candidate(DirectoryPathUpdate),
    Conflicts(Vec<DirectoryTreeConflict>),
}

#[derive(Clone, Copy)]
enum Encoding {
    Experimental,
    Native,
}

struct Planner<F> {
    encoding: Encoding,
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
        merge_trees(base, ours, theirs, limits, Encoding::Experimental, load)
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
        merge_trees(base, ours, theirs, limits, Encoding::Native, load)
    }
}

fn merge_trees(
    base: ContentId,
    ours: ContentId,
    theirs: ContentId,
    limits: DirectoryTreeMergeLimits,
    encoding: Encoding,
    load: impl FnMut(ContentId, usize) -> Result<Vec<u8>>,
) -> Result<DirectoryTreeMerge> {
    let mut planner = Planner {
        encoding,
        load,
        limits,
        remaining_reads: limits.max_reads,
        remaining_input: limits.max_input_bytes,
        remaining_staged: limits.max_staged_bytes,
        remaining_conflict_name_bytes: limits.max_conflict_name_bytes,
        objects: Vec::new(),
        conflicts: Vec::new(),
    };
    let root = planner.merge(base, ours, theirs, &mut Vec::new())?;
    if planner.conflicts.is_empty() {
        Ok(DirectoryTreeMerge::Candidate(DirectoryPathUpdate {
            root: root.expect("a conflict-free merge has a root"),
            objects: planner.objects,
        }))
    } else {
        Ok(DirectoryTreeMerge::Conflicts(planner.conflicts))
    }
}

impl<F: FnMut(ContentId, usize) -> Result<Vec<u8>>> Planner<F> {
    fn read(&mut self, id: ContentId) -> Result<ProjectDirectory> {
        self.remaining_reads = self
            .remaining_reads
            .checked_sub(1)
            .ok_or(Error::Limit("project directory merge reads"))?;
        let cap = self
            .remaining_input
            .min(self.limits.encoding.max_encoded_bytes);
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
        match self.encoding {
            Encoding::Experimental => {
                ProjectDirectory::decode_experimental(&bytes, self.limits.encoding)
            }
            Encoding::Native => {
                ProjectDirectory::decode_native_object(&bytes, self.limits.encoding)
            }
        }
    }

    fn merge(
        &mut self,
        base_id: ContentId,
        ours_id: ContentId,
        theirs_id: ContentId,
        path: &mut Vec<String>,
    ) -> Result<Option<ContentId>> {
        // Cap recursion independently of caller-configured budgets.
        if path.len() > self.limits.max_depth.min(64) {
            return Err(Error::Limit("project directory merge depth"));
        }
        if ours_id == theirs_id || theirs_id == base_id {
            return Ok(Some(ours_id));
        }
        if ours_id == base_id {
            return Ok(Some(theirs_id));
        }
        let base = self.read(base_id)?;
        let ours = self.read(ours_id)?;
        let theirs = self.read(theirs_id)?;
        let conflict_count = self.conflicts.len();
        if matches!(self.encoding, Encoding::Native) {
            let competing = divergent_renames(&base, &ours, &theirs);
            for entry in base.entries() {
                let DirectoryTarget::Artifact(id) = entry.target() else {
                    continue;
                };
                if ours.get(entry.key()).is_some() || theirs.get(entry.key()).is_some() {
                    continue;
                }
                if let Some(&(left, right)) = competing.get(&id) {
                    path.push(entry.key().to_owned());
                    let result = self.conflict(path, Some(entry), Some(left), Some(right));
                    path.pop();
                    result?;
                }
            }
        }
        let mut changes = Vec::new();
        for (key, decision) in base.merge_changes(&ours, &theirs) {
            let after = match decision {
                DirectoryMerge::Selected(entry) => entry.cloned(),
                DirectoryMerge::Diverged { base, ours, theirs } => {
                    path.push(key.to_owned());
                    let result = if let Some((template, b, o, t)) = directories(base, ours, theirs)
                    {
                        self.merge(b, o, t, path).map(|id| {
                            id.map(|id| {
                                let mut entry = template.clone();
                                entry.target = DirectoryTarget::Directory(id);
                                entry
                            })
                        })
                    } else {
                        self.conflict(path, base, ours, theirs).map(|()| None)
                    };
                    path.pop();
                    let Some(entry) = result? else { continue };
                    Some(entry)
                }
            };
            let before = base.get(key);
            if before != after.as_ref() {
                changes
                    .try_reserve(1)
                    .map_err(|_| Error::Limit("project directory merge edits allocation"))?;
                changes.push((key, before, after));
            }
        }
        if self.conflicts.len() != conflict_count {
            return Ok(None);
        }
        let edits: Vec<_> = changes
            .iter()
            .map(|(key, before, after)| DirectoryEdit {
                key,
                before: *before,
                after: after.as_ref(),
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
        if merged == base {
            return Ok(Some(base_id));
        }
        if merged == ours {
            return Ok(Some(ours_id));
        }
        if merged == theirs {
            return Ok(Some(theirs_id));
        }
        let encoding = DirectoryEncodingLimits {
            max_encoded_bytes: self
                .remaining_staged
                .min(self.limits.encoding.max_encoded_bytes),
            ..self.limits.encoding
        };
        let bytes = match self.encoding {
            Encoding::Experimental => merged.encode_experimental(encoding)?,
            Encoding::Native => merged.encode_native_object(encoding)?,
        };
        let id = ContentId::hash(&bytes);
        self.objects
            .try_reserve(1)
            .map_err(|_| Error::Limit("project directory merge staging allocation"))?;
        self.remaining_staged -= bytes.len();
        self.objects.push((id, bytes));
        Ok(Some(id))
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
) -> BTreeMap<ContentId, Vec<&'a DirectoryEntry>> {
    let mut additions: BTreeMap<_, Vec<_>> = BTreeMap::new();
    for change in base.changes(branch) {
        if let DirectoryChange::Added(entry) = change
            && let DirectoryTarget::Artifact(id) = entry.target()
        {
            additions.entry(id).or_default().push(entry);
        }
    }
    additions
}

/// Each branch's ordered additions are indexed once by exact descriptor.
/// Only distinct new keys are relevant here; ordinary same-key changes
/// are already classified by the directory merge.
fn divergent_renames<'a>(
    base: &'a ProjectDirectory,
    ours: &'a ProjectDirectory,
    theirs: &'a ProjectDirectory,
) -> BTreeMap<ContentId, (&'a DirectoryEntry, &'a DirectoryEntry)> {
    let left = added_artifacts(base, ours);
    let right = added_artifacts(base, theirs);
    left.into_iter()
        .filter_map(|(id, ours)| {
            let theirs = right.get(&id)?;
            let different = ours
                .iter()
                .copied()
                .zip(theirs.iter().copied())
                .find(|(left, right)| left.key() != right.key())
                .or_else(|| {
                    if ours.len() > theirs.len() {
                        Some((ours[theirs.len()], theirs[0]))
                    } else if theirs.len() > ours.len() {
                        Some((ours[0], theirs[ours.len()]))
                    } else {
                        None
                    }
                })?;
            Some((id, different))
        })
        .collect()
}

fn directories<'a>(
    base: Option<&'a DirectoryEntry>,
    ours: Option<&'a DirectoryEntry>,
    theirs: Option<&'a DirectoryEntry>,
) -> Option<(&'a DirectoryEntry, ContentId, ContentId, ContentId)> {
    let (base, ours, theirs) = (base?, ours?, theirs?);
    if base.name() != ours.name() || base.name() != theirs.name() {
        return None;
    }
    match (base.target(), ours.target(), theirs.target()) {
        (
            DirectoryTarget::Directory(b),
            DirectoryTarget::Directory(o),
            DirectoryTarget::Directory(t),
        ) => Some((base, b, o, t)),
        _ => None,
    }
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
