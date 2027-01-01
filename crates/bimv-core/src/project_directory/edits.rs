// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::{DirectoryEntry, ProjectDirectory};
use crate::{Error, Result};

/// An exact update at one portable directory key.
#[derive(Clone, Copy, Debug)]
pub struct DirectoryEdit<'a> {
    pub key: &'a str,
    pub before: Option<&'a DirectoryEntry>,
    pub after: Option<&'a DirectoryEntry>,
}

#[derive(Clone, Copy, Debug)]
pub struct DirectoryEditLimits {
    pub max_edits: usize,
    pub max_entries: usize,
    pub max_name_bytes: usize,
}

impl ProjectDirectory {
    /// Apply a batch ordered by unique keys. A cross-key rename is an
    /// explicit deletion and insertion in the same batch.
    pub fn apply_edits(
        &self,
        edits: &[DirectoryEdit<'_>],
        limits: DirectoryEditLimits,
    ) -> Result<Self> {
        if edits.len() > limits.max_edits {
            return Err(Error::Limit("project directory edits"));
        }
        if edits.windows(2).any(|pair| pair[0].key >= pair[1].key) {
            return Err(Error::Invalid(
                "unordered or duplicate project directory edits".into(),
            ));
        }
        for edit in edits {
            if (edit.before.is_none() && edit.after.is_none())
                || edit
                    .before
                    .into_iter()
                    .chain(edit.after)
                    .any(|entry| entry.key() != edit.key)
            {
                return Err(Error::Invalid("invalid project directory edit key".into()));
            }
            if self.get(edit.key) != edit.before {
                return Err(Error::HeadChanged);
            }
        }
        let mut count = 0;
        let mut name_bytes = 0usize;
        for entry in self.edited_entries(edits) {
            if count == limits.max_entries {
                return Err(Error::Limit("project directory entries"));
            }
            count += 1;
            name_bytes = name_bytes
                .checked_add(entry.name().len())
                .and_then(|total| total.checked_add(entry.key().len()))
                .filter(|&total| total <= limits.max_name_bytes)
                .ok_or(Error::Limit("project directory name bytes"))?;
        }
        let mut entries = Vec::new();
        entries
            .try_reserve_exact(count)
            .map_err(|_| Error::Limit("project directory entry allocation"))?;
        entries.extend(self.edited_entries(edits).cloned());
        Ok(Self { entries })
    }

    fn edited_entries<'a>(
        &'a self,
        edits: &'a [DirectoryEdit<'a>],
    ) -> impl Iterator<Item = &'a DirectoryEntry> {
        let mut old = self.entries.iter().peekable();
        let mut edits = edits.iter().peekable();
        std::iter::from_fn(move || {
            loop {
                let Some(&edit) = edits.peek() else {
                    return old.next();
                };
                if old.peek().is_some_and(|entry| entry.key() < edit.key) {
                    return old.next();
                }
                if old.peek().is_some_and(|entry| entry.key() == edit.key) {
                    old.next();
                }
                edits.next();
                if let Some(after) = edit.after {
                    return Some(after);
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ContentId, project_directory::DirectoryTarget};

    const LIMITS: DirectoryEditLimits = DirectoryEditLimits {
        max_edits: 2,
        max_entries: 2,
        max_name_bytes: 16,
    };

    fn entry(name: &str, id: u8) -> DirectoryEntry {
        DirectoryEntry::new(
            name.into(),
            name.into(),
            DirectoryTarget::Artifact(ContentId::from_bytes([id; 32])),
        )
        .unwrap()
    }

    #[test]
    fn moves_an_entry_atomically_and_preserves_its_target() {
        let old = entry("a", 1);
        let same = entry("b", 2);
        let new = entry("c", 1);
        let directory = ProjectDirectory::new(vec![old.clone(), same.clone()], 2, 16).unwrap();
        let edits = [
            DirectoryEdit {
                key: "a",
                before: Some(&old),
                after: None,
            },
            DirectoryEdit {
                key: "c",
                before: None,
                after: Some(&new),
            },
        ];
        let result = directory.apply_edits(&edits, LIMITS).unwrap();
        assert_eq!(result.entries(), &[same.clone(), new]);
        assert_eq!(directory.entries(), &[old, same]);
    }

    #[test]
    fn rejects_stale_preimages_and_limits_before_returning_a_result() {
        let old = entry("a", 1);
        let stale = entry("a", 2);
        let directory = ProjectDirectory::new(vec![old.clone()], 2, 16).unwrap();
        let replacement = DirectoryEdit {
            key: "a",
            before: Some(&stale),
            after: Some(&old),
        };
        assert!(matches!(
            directory.apply_edits(&[replacement], LIMITS),
            Err(Error::HeadChanged)
        ));
        let extra = entry("b", 2);
        let insert = DirectoryEdit {
            key: "b",
            before: None,
            after: Some(&extra),
        };
        assert!(matches!(
            directory.apply_edits(
                &[insert],
                DirectoryEditLimits {
                    max_entries: 1,
                    ..LIMITS
                }
            ),
            Err(Error::Limit(_))
        ));
        assert!(directory.apply_edits(&[insert, insert], LIMITS).is_err());
        assert_eq!(directory.entries(), &[old]);
    }
}
