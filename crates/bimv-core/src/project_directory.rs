// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! In-memory directory entries for a multi-artifact project inventory.
//! The caller supplies name keys from its selected portable path policy.

use crate::{ContentId, Error, Result};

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
