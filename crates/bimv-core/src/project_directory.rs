// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! In-memory directory entries for a multi-artifact project inventory.
//! The caller supplies name keys from its selected portable path policy.

use crate::{ContentId, Error, Result, adapter::OperationContext};
mod artifact;
pub use artifact::ProjectArtifact;
mod encoding;
mod storage_codec;
pub use encoding::DirectoryEncodingLimits;
mod edits;
pub use edits::{DirectoryEdit, DirectoryEditLimits};
mod delta;
pub use delta::{DirectoryDeltaLimits, DirectoryDeltaObject, plan_experimental_directory_delta};
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
mod native_diff;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
mod native_file_pack;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
mod native_history;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
mod native_merge;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
pub use native_diff::{InventoryChange, InventoryFileVersion};
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
pub use native_file_pack::{InventoryDirectoryInput, InventoryFileInput, InventoryFileRequest};
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
mod native_inventory_repository;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
pub use native_inventory_repository::InventoryRepository;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
mod native_opaque;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
mod native_pack;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
mod native_payload;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
pub use native_pack::StagedInventoryPack;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
mod native_preflight;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
mod native_publish;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
mod native_rename_pack;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
pub use native_rename_pack::{InventoryRemoveRequest, InventoryRenameRequest};
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
mod native_snapshot_artifacts;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
mod native_snapshot_checkout;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
pub use native_preflight::{
    InventoryMetadataPreflight, InventoryPayloadCommitment, InventoryPreflightLimits,
};
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
pub use native_snapshot_artifacts::{
    InventoryDirectoryPage, InventoryPathLimits, MAX_INVENTORY_DIRECTORY_PAGE,
    ResolvedInventoryArtifact,
};
mod path_edit;
pub use path_edit::{DirectoryPathEditLimits, DirectoryPathUpdate};
mod merge_tree;
pub use merge_tree::{
    DirectoryChoice, DirectoryTreeConflict, DirectoryTreeMerge, DirectoryTreeMergeLimits,
};
pub(crate) mod pack;
pub use pack::{
    InventoryPackEndpoints, InventoryPackLimits, read_experimental_inventory_pack,
    write_experimental_inventory_pack,
};

/// The expected kind of the object reached by a directory entry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DirectoryTarget {
    Directory(ContentId),
    Artifact(ContentId),
}

/// One immediate child of a project directory.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DirectoryEntry {
    name: String,
    key: String,
    target: DirectoryTarget,
}

impl DirectoryEntry {
    /// Construct an entry using a name and a precomputed portable name key.
    /// This checks the single-segment shape. The caller owns normalization.
    pub fn new(name: String, key: String, target: DirectoryTarget) -> Result<Self> {
        for segment in [&name, &key] {
            if segment.is_empty()
                || segment == "."
                || segment == ".."
                || segment.contains(['/', '\\', '\0'])
            {
                return Err(Error::Invalid("invalid project directory segment".into()));
            }
        }
        Ok(Self { name, key, target })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn key(&self) -> &str {
        &self.key
    }

    pub fn target(&self) -> DirectoryTarget {
        self.target
    }
}

/// A changed immediate child in the order of its portable name key.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DirectoryChange<'a> {
    Added(&'a DirectoryEntry),
    Removed(&'a DirectoryEntry),
    Modified {
        before: &'a DirectoryEntry,
        after: &'a DirectoryEntry,
    },
}

impl<'a> DirectoryChange<'a> {
    fn key(self) -> &'a str {
        match self {
            Self::Added(entry) | Self::Removed(entry) => entry.key(),
            Self::Modified { after, .. } => after.key(),
        }
    }
}

/// Three-way decision for one directory key.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DirectoryMerge<'a> {
    /// Keep a selected entry or remove the entry when the selection is absent.
    Selected(Option<&'a DirectoryEntry>),
    /// Both sides changed the key differently. A caller may descend into
    /// compatible child directories or ask for an explicit choice.
    Diverged {
        base: Option<&'a DirectoryEntry>,
        ours: Option<&'a DirectoryEntry>,
        theirs: Option<&'a DirectoryEntry>,
    },
}

/// A directory in canonical key order with unique immediate child names.
#[derive(Debug, Eq, PartialEq)]
pub struct ProjectDirectory {
    entries: Vec<DirectoryEntry>,
}

impl ProjectDirectory {
    /// Validate and order entries under caller-selected in-memory limits.
    pub fn new(
        mut entries: Vec<DirectoryEntry>,
        max_entries: usize,
        max_name_bytes: usize,
    ) -> Result<Self> {
        if entries.len() > max_entries {
            return Err(Error::Limit("project directory entries"));
        }
        let mut bytes = 0usize;
        for entry in &entries {
            bytes = bytes
                .checked_add(entry.name.len())
                .and_then(|total| total.checked_add(entry.key.len()))
                .filter(|&total| total <= max_name_bytes)
                .ok_or(Error::Limit("project directory name bytes"))?;
        }
        entries.sort_unstable_by(|left, right| left.key.cmp(&right.key));
        if entries.windows(2).any(|pair| pair[0].key == pair[1].key) {
            return Err(Error::Invalid("duplicate project directory key".into()));
        }
        Ok(Self { entries })
    }

    pub fn entries(&self) -> &[DirectoryEntry] {
        &self.entries
    }

    /// Stream changed immediate children in key order without loading targets.
    /// A rename to a different key appears as a removal and an addition.
    pub fn changes<'a>(&'a self, next: &'a Self) -> impl Iterator<Item = DirectoryChange<'a>> + 'a {
        use std::cmp::Ordering;

        let mut before = self.entries.iter().peekable();
        let mut after = next.entries.iter().peekable();
        std::iter::from_fn(move || {
            loop {
                match (before.peek(), after.peek()) {
                    (Some(old), Some(new)) => match old.key.cmp(&new.key) {
                        Ordering::Less => return before.next().map(DirectoryChange::Removed),
                        Ordering::Greater => return after.next().map(DirectoryChange::Added),
                        Ordering::Equal => {
                            let old = before.next().expect("entry was present");
                            let new = after.next().expect("entry was present");
                            if old != new {
                                return Some(DirectoryChange::Modified {
                                    before: old,
                                    after: new,
                                });
                            }
                        }
                    },
                    (Some(_), None) => return before.next().map(DirectoryChange::Removed),
                    (None, Some(_)) => return after.next().map(DirectoryChange::Added),
                    (None, None) => return None,
                }
            }
        })
    }

    /// Classify one key relative to this base directory.
    /// This step does not pair renames or recurse into changed child targets.
    pub fn merge_entry<'a>(
        &'a self,
        ours: &'a Self,
        theirs: &'a Self,
        key: &str,
    ) -> DirectoryMerge<'a> {
        let base = self.get(key);
        let ours = ours.get(key);
        let theirs = theirs.get(key);
        if ours == theirs || theirs == base {
            DirectoryMerge::Selected(ours)
        } else if ours == base {
            DirectoryMerge::Selected(theirs)
        } else {
            DirectoryMerge::Diverged { base, ours, theirs }
        }
    }

    /// Stream one decision for each key changed on either side of the base.
    /// This does not load directory targets or materialize a merged directory.
    pub fn merge_changes<'a>(
        &'a self,
        ours: &'a Self,
        theirs: &'a Self,
    ) -> impl Iterator<Item = (&'a str, DirectoryMerge<'a>)> + 'a {
        let mut left = self.changes(ours).map(DirectoryChange::key).peekable();
        let mut right = self.changes(theirs).map(DirectoryChange::key).peekable();
        std::iter::from_fn(move || {
            let key = match (left.peek().copied(), right.peek().copied()) {
                (Some(left_key), Some(right_key)) => left_key.min(right_key),
                (Some(key), None) | (None, Some(key)) => key,
                (None, None) => return None,
            };
            left.next_if_eq(&key);
            right.next_if_eq(&key);
            Some((key, self.merge_entry(ours, theirs, key)))
        })
    }

    /// Walk every directory edge in key order and visit the artifact targets.
    ///
    /// The caller loads and verifies each directory by its exact ID and checks
    /// each artifact target in the visitor. Every edge is charged to the
    /// shared work budget, including repeated links to the same target.
    pub fn visit_artifacts(
        self,
        max_depth: usize,
        context: &mut OperationContext<'_>,
        mut load_directory: impl FnMut(ContentId, &mut OperationContext<'_>) -> Result<Self>,
        mut visit_artifact: impl FnMut(ContentId, &mut OperationContext<'_>) -> Result<()>,
    ) -> Result<()> {
        context.check()?;
        let mut stack = vec![self.entries.into_iter()];
        while let Some(entries) = stack.last_mut() {
            let Some(entry) = entries.next() else {
                stack.pop();
                continue;
            };
            context.charge_work(1)?;
            context.charge_edges(1)?;
            match entry.target {
                DirectoryTarget::Artifact(id) => visit_artifact(id, context)?,
                DirectoryTarget::Directory(id) => {
                    if stack.len() > max_depth {
                        return Err(Error::Limit("project directory depth"));
                    }
                    stack
                        .try_reserve(1)
                        .map_err(|_| Error::Limit("project directory traversal stack"))?;
                    let child = load_directory(id, context)?;
                    stack.push(child.entries.into_iter());
                }
            }
        }
        context.check()
    }

    /// Resolve an artifact against this directory and its exact child targets.
    ///
    /// The caller supplies canonical path segment keys and a loader that
    /// verifies the requested directory ID, kind and resource limits.
    /// Missing entries and paths that end at a directory return `None`.
    pub fn resolve_artifact(
        &self,
        keys: &[&str],
        max_segments: usize,
        mut load_directory: impl FnMut(ContentId) -> Result<Self>,
    ) -> Result<Option<ContentId>> {
        if keys.len() > max_segments {
            return Err(Error::Limit("project artifact path segments"));
        }
        let Some((leaf, parents)) = keys.split_last() else {
            return Ok(None);
        };
        let mut loaded = None;
        for key in parents {
            let directory = loaded.as_ref().unwrap_or(self);
            let Some(DirectoryTarget::Directory(id)) =
                directory.get(key).map(DirectoryEntry::target)
            else {
                return Ok(None);
            };
            loaded = Some(load_directory(id)?);
        }
        match loaded
            .as_ref()
            .unwrap_or(self)
            .get(leaf)
            .map(DirectoryEntry::target)
        {
            Some(DirectoryTarget::Artifact(id)) => Ok(Some(id)),
            _ => Ok(None),
        }
    }

    /// Find a child by its portable name key.
    pub fn get(&self, key: &str) -> Option<&DirectoryEntry> {
        self.entries
            .binary_search_by(|entry| entry.key().cmp(key))
            .ok()
            .map(|index| &self.entries[index])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orders_immediate_children_and_distinguishes_target_kinds() {
        let id = ContentId::from_bytes([1; 32]);
        let models = DirectoryEntry::new(
            "Models".into(),
            "models".into(),
            DirectoryTarget::Directory(id),
        )
        .unwrap();
        let docs = DirectoryEntry::new(
            "LICENSE.md".into(),
            "license.md".into(),
            DirectoryTarget::Artifact(id),
        )
        .unwrap();
        let directory = ProjectDirectory::new(vec![models.clone(), docs.clone()], 2, 64).unwrap();
        assert_eq!(directory.get("models"), Some(&models));
        assert_eq!(directory.get("missing"), None);
        assert_eq!(directory.entries(), [docs, models]);
    }

    #[test]
    fn streams_only_changed_entries_in_key_order() {
        let target = DirectoryTarget::Artifact(ContentId::from_bytes([1; 32]));
        let entry =
            |name: &str, key: &str| DirectoryEntry::new(name.into(), key.into(), target).unwrap();
        let removed = entry("a.md", "a.md");
        let before = entry("b.md", "b.md");
        let after = entry("B.md", "b.md");
        let unchanged = DirectoryEntry::new(
            "models".into(),
            "models".into(),
            DirectoryTarget::Directory(ContentId::from_bytes([2; 32])),
        )
        .unwrap();
        let added = entry("z.md", "z.md");
        let old = ProjectDirectory::new(
            vec![unchanged.clone(), removed.clone(), before.clone()],
            3,
            64,
        )
        .unwrap();
        let new =
            ProjectDirectory::new(vec![added.clone(), after.clone(), unchanged], 3, 64).unwrap();
        assert_eq!(
            old.changes(&new).collect::<Vec<_>>(),
            [
                DirectoryChange::Removed(&removed),
                DirectoryChange::Modified {
                    before: &before,
                    after: &after,
                },
                DirectoryChange::Added(&added),
            ]
        );
        assert_eq!(old.changes(&old).next(), None);
    }

    #[test]
    fn resolves_only_directories_on_the_selected_path() {
        let directory_id = ContentId::from_bytes([1; 32]);
        let artifact_id = ContentId::from_bytes([2; 32]);
        let child =
            |name: &str, target| DirectoryEntry::new(name.into(), name.into(), target).unwrap();
        let root = ProjectDirectory::new(
            vec![
                child("models", DirectoryTarget::Directory(directory_id)),
                child("readme", DirectoryTarget::Artifact(artifact_id)),
            ],
            2,
            64,
        )
        .unwrap();
        let load = |id| {
            assert_eq!(id, directory_id);
            ProjectDirectory::new(
                vec![child("house", DirectoryTarget::Artifact(artifact_id))],
                1,
                64,
            )
        };
        assert_eq!(
            root.resolve_artifact(&["models", "house"], 2, load)
                .unwrap(),
            Some(artifact_id)
        );
        assert_eq!(
            root.resolve_artifact(&["readme", "house"], 2, |_| panic!("unexpected load"))
                .unwrap(),
            None
        );
        assert!(
            root.resolve_artifact(&["models", "house"], 1, |_| panic!("unexpected load"))
                .is_err()
        );
        assert!(
            root.resolve_artifact(&["models", "house"], 2, |_| {
                Err(Error::Integrity("missing directory object".into()))
            })
            .is_err()
        );
    }

    #[test]
    fn classifies_additions_deletions_and_divergent_edits() {
        let directory = |names: &[(&str, u8)]| {
            let entries = names
                .iter()
                .map(|&(name, id)| {
                    DirectoryEntry::new(
                        name.into(),
                        name.into(),
                        DirectoryTarget::Artifact(ContentId::from_bytes([id; 32])),
                    )
                    .unwrap()
                })
                .collect();
            ProjectDirectory::new(entries, 4, 64).unwrap()
        };
        let base = directory(&[("delete", 1), ("edit", 1), ("conflict", 1)]);
        let ours = directory(&[("edit", 2), ("added", 3)]);
        let theirs = directory(&[("delete", 1), ("edit", 2), ("conflict", 4)]);
        assert_eq!(
            base.merge_entry(&ours, &theirs, "added"),
            DirectoryMerge::Selected(ours.get("added"))
        );
        assert_eq!(
            base.merge_entry(&ours, &theirs, "delete"),
            DirectoryMerge::Selected(None)
        );
        assert_eq!(
            base.merge_entry(&ours, &theirs, "edit"),
            DirectoryMerge::Selected(theirs.get("edit"))
        );
        assert_eq!(
            base.merge_entry(&ours, &theirs, "conflict"),
            DirectoryMerge::Diverged {
                base: base.get("conflict"),
                ours: None,
                theirs: theirs.get("conflict"),
            }
        );
        let changes: Vec<_> = base.merge_changes(&ours, &theirs).collect();
        assert_eq!(
            changes.iter().map(|(key, _)| *key).collect::<Vec<_>>(),
            ["added", "conflict", "delete", "edit"]
        );
        for (key, decision) in changes {
            assert_eq!(decision, base.merge_entry(&ours, &theirs, key));
        }
        assert_eq!(base.merge_changes(&base, &base).next(), None);
    }

    #[test]
    fn visits_typed_edges_and_counts_repeated_targets() {
        use crate::adapter::{Clock, NeverCancelled, OperationLimits};
        use std::time::Duration;

        struct FixedClock;
        impl Clock for FixedClock {
            fn now(&self) -> Duration {
                Duration::ZERO
            }
        }

        let child = ContentId::from_bytes([1; 32]);
        let artifact = ContentId::from_bytes([2; 32]);
        let build = |entries: &[(&str, DirectoryTarget)]| {
            ProjectDirectory::new(
                entries
                    .iter()
                    .map(|(key, target)| {
                        DirectoryEntry::new((*key).into(), (*key).into(), *target).unwrap()
                    })
                    .collect(),
                2,
                64,
            )
            .unwrap()
        };
        let root = || {
            build(&[
                ("dir", DirectoryTarget::Directory(child)),
                ("readme", DirectoryTarget::Artifact(artifact)),
            ])
        };
        let load = |id, _: &mut OperationContext<'_>| {
            assert_eq!(id, child);
            Ok(build(&[("model", DirectoryTarget::Artifact(artifact))]))
        };
        let mut visited = Vec::new();
        let mut context =
            OperationContext::new(OperationLimits::default(), &FixedClock, &NeverCancelled)
                .unwrap();
        root()
            .visit_artifacts(1, &mut context, load, |id, _| {
                visited.push(id);
                Ok(())
            })
            .unwrap();
        assert_eq!(visited, [artifact, artifact]);

        let mut context = OperationContext::new(
            OperationLimits {
                max_edges: 2,
                ..OperationLimits::default()
            },
            &FixedClock,
            &NeverCancelled,
        )
        .unwrap();
        assert!(
            root()
                .visit_artifacts(1, &mut context, load, |_, _| Ok(()))
                .is_err()
        );
        assert!(
            root()
                .visit_artifacts(
                    0,
                    &mut context,
                    |_, _| panic!("over-depth load"),
                    |_, _| Ok(())
                )
                .is_err()
        );

        let mut context =
            OperationContext::new(OperationLimits::default(), &FixedClock, &NeverCancelled)
                .unwrap();
        assert!(matches!(
            root().visit_artifacts(
                1,
                &mut context,
                |_, _| { Err(Error::Integrity("missing directory".into())) },
                |_, _| panic!("walk continued after missing object")
            ),
            Err(Error::Integrity(_))
        ));
    }

    #[test]
    fn rejects_collisions_invalid_segments_and_limit_overruns() {
        let target = DirectoryTarget::Artifact(ContentId::from_bytes([1; 32]));
        let first = DirectoryEntry::new("Café".into(), "café".into(), target).unwrap();
        let second = DirectoryEntry::new("CAFÉ".into(), "café".into(), target).unwrap();
        assert!(ProjectDirectory::new(vec![first.clone(), second], 2, 64).is_err());
        assert!(ProjectDirectory::new(vec![first.clone()], 0, 64).is_err());
        assert!(ProjectDirectory::new(vec![first], 1, 9).is_err());
        for segment in ["", ".", "..", "one/two", "one\\two", "\0"] {
            assert!(DirectoryEntry::new(segment.into(), "key".into(), target).is_err());
            assert!(DirectoryEntry::new("name".into(), segment.into(), target).is_err());
        }
    }
}
