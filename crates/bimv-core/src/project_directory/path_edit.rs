// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::{DirectoryEncodingLimits, DirectoryTarget, ProjectDirectory};
use crate::{ContentId, Error, Result};

/// Limits for a single experimental directory path update.
#[derive(Clone, Copy, Debug)]
pub struct DirectoryPathEditLimits {
    pub encoding: DirectoryEncodingLimits,
    pub max_path_segments: usize,
    /// Cumulative encoded bytes read along the path.
    pub max_input_bytes: usize,
    /// Cumulative encoded bytes retained in the result.
    pub max_staged_bytes: usize,
}

/// Newly encoded directories, ordered from the edited directory to the root.
/// Unchanged objects remain available through their original IDs.
#[derive(Debug)]
pub struct DirectoryPathUpdate {
    pub root: ContentId,
    pub objects: Vec<(ContentId, Vec<u8>)>,
}

impl ProjectDirectory {
    /// Stage replacement of an existing artifact descriptor on an exact path.
    ///
    /// The caller supplies canonical keys and verifies the replacement descriptor
    /// separately. The loader must enforce the byte cap before copying data.
    /// No repository objects or refs are written by this operation.
    pub fn replace_experimental_artifact(
        root: ContentId,
        path: &[&str],
        expected: ContentId,
        replacement: ContentId,
        limits: DirectoryPathEditLimits,
        mut load: impl FnMut(ContentId, usize) -> Result<Vec<u8>>,
    ) -> Result<DirectoryPathUpdate> {
        if path.is_empty() {
            return Err(Error::Invalid("empty project artifact path".into()));
        }
        if path.len() > limits.max_path_segments {
            return Err(Error::Limit("project artifact path depth"));
        }

        let mut frames = Vec::new();
        frames
            .try_reserve_exact(path.len())
            .map_err(|_| Error::Limit("project artifact path allocation"))?;
        let mut next = root;
        let mut remaining_input = limits.max_input_bytes;
        for (depth, key) in path.iter().enumerate() {
            let cap = remaining_input.min(limits.encoding.max_encoded_bytes);
            let bytes = load(next, cap)?;
            if bytes.len() > cap {
                return Err(Error::Limit("project artifact path input bytes"));
            }
            remaining_input -= bytes.len();
            if ContentId::hash(&bytes) != next {
                return Err(Error::Integrity("project directory ID mismatch".into()));
            }
            let directory = Self::decode_experimental(&bytes, limits.encoding)?;
            let index = directory
                .entries
                .binary_search_by(|entry| entry.key().cmp(key))
                .map_err(|_| Error::HeadChanged)?;
            match directory.entries[index].target {
                DirectoryTarget::Directory(id) if depth + 1 < path.len() => next = id,
                DirectoryTarget::Artifact(id) if depth + 1 == path.len() && id == expected => {}
                _ => return Err(Error::HeadChanged),
            }
            frames.push((directory, index));
        }

        let mut objects = Vec::new();
        if expected == replacement {
            return Ok(DirectoryPathUpdate { root, objects });
        }
        objects
            .try_reserve_exact(frames.len())
            .map_err(|_| Error::Limit("project artifact path staging allocation"))?;
        let mut target = DirectoryTarget::Artifact(replacement);
        let mut remaining_staged = limits.max_staged_bytes;
        for (mut directory, index) in frames.into_iter().rev() {
            directory.entries[index].target = target;
            let encoding = DirectoryEncodingLimits {
                max_encoded_bytes: remaining_staged.min(limits.encoding.max_encoded_bytes),
                ..limits.encoding
            };
            let bytes = directory.encode_experimental(encoding)?;
            remaining_staged -= bytes.len();
            next = ContentId::hash(&bytes);
            objects.push((next, bytes));
            target = DirectoryTarget::Directory(next);
        }
        Ok(DirectoryPathUpdate {
            root: next,
            objects,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project_directory::DirectoryEntry;

    const LIMITS: DirectoryPathEditLimits = DirectoryPathEditLimits {
        encoding: DirectoryEncodingLimits {
            max_entries: 4,
            max_name_bytes: 64,
            max_encoded_bytes: 512,
        },
        max_path_segments: 2,
        max_input_bytes: 1_024,
        max_staged_bytes: 1_024,
    };

    fn directory(entries: &[(&str, DirectoryTarget)]) -> (ContentId, Vec<u8>) {
        let entries = entries
            .iter()
            .map(|&(key, target)| DirectoryEntry::new(key.into(), key.into(), target).unwrap())
            .collect();
        let bytes = ProjectDirectory::new(entries, 4, 64)
            .unwrap()
            .encode_experimental(LIMITS.encoding)
            .unwrap();
        (ContentId::hash(&bytes), bytes)
    }

    #[test]
    fn replaces_only_verified_directories_on_the_selected_path() {
        let old = ContentId::hash(b"old");
        let new = ContentId::hash(b"new");
        let (child, child_bytes) = directory(&[("model", DirectoryTarget::Artifact(old))]);
        let sibling = ContentId::hash(b"sibling directory");
        let (root, root_bytes) = directory(&[
            ("area", DirectoryTarget::Directory(child)),
            ("sibling", DirectoryTarget::Directory(sibling)),
        ]);
        let load = |id, cap| {
            let bytes = if id == root {
                &root_bytes
            } else if id == child {
                &child_bytes
            } else {
                panic!("unexpected load");
            };
            assert!(bytes.len() <= cap);
            Ok(bytes.clone())
        };
        let path = ["area", "model"];
        let update =
            ProjectDirectory::replace_experimental_artifact(root, &path, old, new, LIMITS, load)
                .unwrap();
        assert_eq!(update.objects.len(), 2);
        let (new_child, bytes) = &update.objects[0];
        let edited = ProjectDirectory::decode_experimental(bytes, LIMITS.encoding).unwrap();
        assert_eq!(
            edited.get("model").unwrap().target(),
            DirectoryTarget::Artifact(new)
        );
        let (new_root, bytes) = &update.objects[1];
        assert_eq!(update.root, *new_root);
        let edited = ProjectDirectory::decode_experimental(bytes, LIMITS.encoding).unwrap();
        assert_eq!(
            edited.get("area").unwrap().target(),
            DirectoryTarget::Directory(*new_child)
        );
        assert_eq!(
            edited.get("sibling").unwrap().target(),
            DirectoryTarget::Directory(sibling)
        );

        let unchanged =
            ProjectDirectory::replace_experimental_artifact(root, &path, old, old, LIMITS, load)
                .unwrap();
        assert_eq!(unchanged.root, root);
        assert!(unchanged.objects.is_empty());
    }

    #[test]
    fn rejects_wrong_preimage_invalid_child_and_exhausted_staging() {
        let old = ContentId::hash(b"old");
        let new = ContentId::hash(b"new");
        let (child, child_bytes) = directory(&[("model", DirectoryTarget::Artifact(old))]);
        let (root, root_bytes) = directory(&[("area", DirectoryTarget::Directory(child))]);
        let path = ["area", "model"];
        let load = |id, _| {
            Ok(if id == root {
                root_bytes.clone()
            } else {
                child_bytes.clone()
            })
        };
        assert!(matches!(
            ProjectDirectory::replace_experimental_artifact(root, &path, new, old, LIMITS, load),
            Err(Error::HeadChanged)
        ));
        assert!(matches!(
            ProjectDirectory::replace_experimental_artifact(
                root,
                &path,
                old,
                new,
                LIMITS,
                |_, _| { Ok(root_bytes.clone()) }
            ),
            Err(Error::Integrity(_))
        ));
        let tight = DirectoryPathEditLimits {
            max_staged_bytes: child_bytes.len() + root_bytes.len() - 1,
            ..LIMITS
        };
        assert!(matches!(
            ProjectDirectory::replace_experimental_artifact(root, &path, old, new, tight, load),
            Err(Error::Limit(_))
        ));
    }
}
