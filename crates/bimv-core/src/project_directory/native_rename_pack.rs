// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::{
    DirectoryEdit, DirectoryEditLimits, DirectoryEntry, DirectoryTarget, InventoryPackEndpoints,
    InventoryPackLimits, InventoryPathLimits, ProjectDirectory,
    native_snapshot_artifacts::{check_key, check_path, inventory_root, read_directory},
    write_experimental_inventory_pack,
};
use crate::{
    ContentId, Error, InventorySnapshot, Result, TransactionId, adapter::OperationContext,
    repository::OBJECTS, revision::ProjectInventoryRevision,
};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, io::Write, mem::size_of};

pub struct InventoryRenameRequest<'a> {
    pub base: ContentId,
    pub directory_keys: &'a [&'a str],
    pub old_key: &'a str,
    pub new_name: &'a str,
    pub new_key: &'a str,
    pub transaction: TransactionId,
    pub message: &'a str,
}

/// Remove only the artifact described by this exact retained descriptor.
pub struct InventoryRemoveRequest<'a> {
    pub base: ContentId,
    pub directory_keys: &'a [&'a str],
    pub old_key: &'a str,
    pub expected: ContentId,
    pub transaction: TransactionId,
    pub message: &'a str,
}

#[derive(Clone, Copy)]
enum PathAction<'a> {
    Move {
        destination: &'a [&'a str],
        key: &'a str,
        name: &'a str,
    },
    Remove {
        expected: ContentId,
    },
}

struct PathEdit<'a> {
    base: ContentId,
    directory_keys: &'a [&'a str],
    old_key: &'a str,
    transaction: TransactionId,
    message: &'a str,
    action: PathAction<'a>,
}

// Two paths can touch a directory through at most two edges, including
// when the source directory is an ancestor of the destination or vice versa.
struct MoveDirectory<'a> {
    tree: ProjectDirectory,
    memory: usize,
    changes: Vec<(&'a str, Option<DirectoryEntry>)>,
}

impl MoveDirectory<'_> {
    fn new(
        (tree, memory): (ProjectDirectory, usize),
        context: &mut OperationContext<'_>,
    ) -> Result<Self> {
        context.reserve_staging(
            96 + size_of::<Self>() + 2 * size_of::<(&str, Option<DirectoryEntry>)>(),
        )?;
        Ok(Self {
            tree,
            memory,
            changes: Vec::with_capacity(2),
        })
    }
}

impl InventorySnapshot {
    /// Write a native staged advance that renames one artifact within its
    /// directory. The descriptor and record tree are reused by ID. The
    /// requested keys are supplied by the caller's portable name policy.
    ///
    /// The caller owns a private output and publishes it only after success.
    /// No repository objects or references are changed.
    pub fn write_inventory_rename_pack(
        &self,
        request: &InventoryRenameRequest<'_>,
        limits: InventoryPathLimits,
        pack_limits: InventoryPackLimits,
        context: &mut OperationContext<'_>,
        output: impl Write,
    ) -> Result<InventoryPackEndpoints> {
        self.write_inventory_move_pack(
            request,
            request.directory_keys,
            limits,
            pack_limits,
            context,
            output,
        )
    }

    /// Move one artifact into an existing directory of the pinned revision.
    /// An empty destination selects the root. The pack contains only changed
    /// directory objects and the revision, never the artifact payload.
    pub fn write_inventory_move_pack(
        &self,
        request: &InventoryRenameRequest<'_>,
        destination: &[&str],
        limits: InventoryPathLimits,
        pack_limits: InventoryPackLimits,
        context: &mut OperationContext<'_>,
        output: impl Write,
    ) -> Result<InventoryPackEndpoints> {
        self.write_path_edit(
            PathEdit {
                base: request.base,
                directory_keys: request.directory_keys,
                old_key: request.old_key,
                transaction: request.transaction,
                message: request.message,
                action: PathAction::Move {
                    destination,
                    key: request.new_key,
                    name: request.new_name,
                },
            },
            limits,
            pack_limits,
            context,
            output,
        )
    }

    /// Prepare a nonrecursive removal. Retained revisions and local files
    /// are untouched. The caller publishes the output only on success.
    pub fn write_inventory_remove_pack(
        &self,
        request: &InventoryRemoveRequest<'_>,
        limits: InventoryPathLimits,
        pack_limits: InventoryPackLimits,
        context: &mut OperationContext<'_>,
        output: impl Write,
    ) -> Result<InventoryPackEndpoints> {
        self.write_path_edit(
            PathEdit {
                base: request.base,
                directory_keys: request.directory_keys,
                old_key: request.old_key,
                transaction: request.transaction,
                message: request.message,
                action: PathAction::Remove {
                    expected: request.expected,
                },
            },
            limits,
            pack_limits,
            context,
            output,
        )
    }

    fn write_path_edit(
        &self,
        request: PathEdit<'_>,
        limits: InventoryPathLimits,
        pack_limits: InventoryPackLimits,
        context: &mut OperationContext<'_>,
        output: impl Write,
    ) -> Result<InventoryPackEndpoints> {
        let baseline = context.work().staging_bytes;
        let result = self.prepare_path_edit(request, limits, pack_limits, context, output);
        let staged = context.work().staging_bytes.saturating_sub(baseline);
        context.release_staging(staged)?;
        result
    }

    fn prepare_path_edit(
        &self,
        request: PathEdit<'_>,
        limits: InventoryPathLimits,
        pack_limits: InventoryPackLimits,
        context: &mut OperationContext<'_>,
        output: impl Write,
    ) -> Result<InventoryPackEndpoints> {
        check_path(request.directory_keys, limits, context)?;
        let source = request.directory_keys;
        let destination = match request.action {
            PathAction::Move {
                destination,
                key,
                name,
            } => {
                check_key(key, context)?;
                check_key(name, context)?;
                destination
            }
            PathAction::Remove { .. } => source,
        };
        if destination != source {
            check_path(destination, limits, context)?;
        }
        if destination.len().max(source.len()) >= limits.max_path_segments {
            return Err(Error::Limit("inventory move path depth"));
        }
        check_key(request.old_key, context)?;
        if request.message.len() > crate::revision::MAX_REVISION_MESSAGE_BYTES {
            return Err(Error::Limit("inventory path edit message bytes"));
        }
        let root = inventory_root(self, request.base, context)?;
        let objects = self.backup_transaction().open_table(OBJECTS)?;
        let mut directories = BTreeMap::new();
        directories.insert(
            &source[..0],
            MoveDirectory::new(
                read_retained_directory(&objects, root, limits.directory, context)?,
                context,
            )?,
        );
        for path in [source, destination] {
            for (depth, key) in path.iter().enumerate() {
                let prefix = &path[..=depth];
                if directories.contains_key(prefix) {
                    continue;
                }
                context.charge_edges(1)?;
                let parent = &directories[&path[..depth]].tree;
                let Some(DirectoryTarget::Directory(id)) =
                    parent.get(key).map(DirectoryEntry::target)
                else {
                    return Err(Error::Invalid(
                        "inventory path edit directory does not exist".into(),
                    ));
                };
                let child = read_retained_directory(&objects, id, limits.directory, context)?;
                directories.insert(prefix, MoveDirectory::new(child, context)?);
            }
        }
        let old = directories[source]
            .tree
            .get(request.old_key)
            .ok_or_else(|| Error::Invalid("inventory path edit artifact does not exist".into()))?;
        let DirectoryTarget::Artifact(descriptor) = old.target() else {
            return Err(Error::Invalid(
                "inventory path edit requires an artifact".into(),
            ));
        };
        let replacement = match request.action {
            PathAction::Remove { expected } => {
                if descriptor != expected {
                    return Err(Error::HeadChanged);
                }
                None
            }
            PathAction::Move { key, name, .. } => {
                let entry = DirectoryEntry::new(name.into(), key.into(), old.target())?;
                if source == destination && old == &entry {
                    return Err(Error::Invalid("inventory rename has no effect".into()));
                }
                if (source != destination || request.old_key != key)
                    && directories[destination].tree.get(key).is_some()
                {
                    return Err(Error::Invalid(
                        "inventory rename destination is occupied".into(),
                    ));
                }
                Some((key, entry))
            }
        };

        // Resolve the exact retained descriptor and its declaration without
        // scanning any other payload records.
        let mut path = Vec::new();
        path.try_reserve_exact(request.directory_keys.len().saturating_add(1))
            .map_err(|_| Error::Limit("inventory path edit path allocation"))?;
        path.extend_from_slice(request.directory_keys);
        path.push(request.old_key);
        let resolved = self
            .inventory_artifact_at(request.base, &path, limits, context)?
            .ok_or_else(|| {
                Error::Integrity("inventory path edit artifact resolution disagrees".into())
            })?;
        if resolved.id != descriptor {
            return Err(Error::Integrity(
                "inventory path edit descriptor changed".into(),
            ));
        }

        let edit_limits = DirectoryEditLimits {
            max_edits: 2,
            max_entries: limits.directory.max_entries,
            max_name_bytes: limits.directory.max_name_bytes,
        };
        let mut frames = BTreeMap::new();
        let mut payload_bytes = 0u64;
        if source != destination
            || replacement
                .as_ref()
                .is_none_or(|(key, _)| *key != request.old_key)
        {
            directories
                .get_mut(source)
                .expect("loaded source")
                .changes
                .push((request.old_key, None));
        }
        if let Some((key, entry)) = replacement {
            context.reserve_staging(entry.name().len() + entry.key().len())?;
            directories
                .get_mut(destination)
                .expect("loaded destination")
                .changes
                .push((key, Some(entry)));
        }

        // Descendants sort after their prefixes. Fold both paths into the
        // common ancestor before encoding it, with no transient root in the pack.
        let new_root = loop {
            let (path, mut directory) = directories
                .pop_last()
                .ok_or_else(|| Error::Integrity("missing inventory move root".into()))?;
            directory.changes.sort_unstable_by_key(|(key, _)| *key);
            let mut next_bytes = directory.memory;
            let mut edits = Vec::with_capacity(2);
            for (key, after) in &directory.changes {
                let before = directory.tree.get(key);
                if let Some(entry) = after {
                    next_bytes = next_bytes
                        .checked_add(size_of::<DirectoryEntry>())
                        .and_then(|bytes| bytes.checked_add(entry.name().len()))
                        .and_then(|bytes| bytes.checked_add(entry.key().len()))
                        .ok_or(Error::Limit("inventory move staging bytes"))?;
                }
                edits.push(DirectoryEdit {
                    key,
                    before,
                    after: after.as_ref(),
                });
            }
            context.charge_work(directory.tree.entries().len())?;
            context.reserve_staging(next_bytes)?;
            let next = directory.tree.apply_edits(&edits, edit_limits)?;
            drop(edits);
            let old_memory = directory.memory;
            drop(directory);
            context.release_staging(old_memory)?;
            let encoded = next.encode_native_object(limits.directory)?;
            drop(next);
            context.release_staging(next_bytes)?;
            let id = add_frame(
                encoded,
                pack_limits,
                &mut frames,
                &mut payload_bytes,
                context,
            )?;
            let Some((&key, parent_path)) = path.split_last() else {
                break id;
            };
            let parent = directories
                .get_mut(parent_path)
                .ok_or_else(|| Error::Integrity("missing inventory move parent".into()))?;
            let entry = parent
                .tree
                .get(key)
                .ok_or_else(|| Error::Integrity("missing inventory move edge".into()))?;
            context.reserve_staging(entry.name().len() + entry.key().len())?;
            let child = DirectoryEntry::new(
                entry.name().into(),
                key.into(),
                DirectoryTarget::Directory(id),
            )?;
            parent.changes.push((key, Some(child)));
        };
        let mut revision = ProjectInventoryRevision {
            project: self.project(),
            transaction: request.transaction,
            parents: vec![request.base],
            directory_root: new_root,
            request: ContentId::from_bytes([0; 32]),
            message: request.message.into(),
        };
        let unsigned = revision.encode_stored()?;
        context.charge_work(unsigned.len())?;
        let mut digest = Sha256::new();
        match request.action {
            PathAction::Move { .. } => digest.update(b"bimv/inventory-rename-request/v1\0"),
            PathAction::Remove { .. } => digest.update(b"bimv/inventory-remove-request/v1\0"),
        }
        digest.update(&unsigned);
        revision.request = ContentId::from_bytes(digest.finalize().into());
        let head = add_frame(
            revision.encode_stored()?,
            pack_limits,
            &mut frames,
            &mut payload_bytes,
            context,
        )?;
        let endpoints = InventoryPackEndpoints {
            base: request.base,
            head,
        };
        let mut borrowed = Vec::new();
        borrowed
            .try_reserve_exact(frames.len())
            .map_err(|_| Error::Limit("inventory rename pack frame allocation"))?;
        borrowed.extend(frames.iter().map(|(id, bytes)| (*id, bytes.as_slice())));
        let wire_bytes = pack_size(payload_bytes, frames.len())?;
        context.charge_output(
            usize::try_from(wire_bytes)
                .map_err(|_| Error::Limit("inventory rename output bytes"))?,
        )?;
        write_experimental_inventory_pack(output, endpoints, &borrowed, pack_limits)?;
        context.check()?;
        Ok(endpoints)
    }
}

pub(super) fn read_retained_directory(
    objects: &impl redb::ReadableTable<&'static [u8], &'static [u8]>,
    id: ContentId,
    mut limits: super::DirectoryEncodingLimits,
    context: &mut OperationContext<'_>,
) -> Result<(ProjectDirectory, usize)> {
    limits.max_encoded_bytes = limits
        .max_encoded_bytes
        .min(context.remaining_staging_bytes());
    let directory = read_directory(objects, id, limits, context)?;
    let memory = directory_memory(&directory)?;
    context.reserve_staging(memory)?;
    Ok((directory, memory))
}

fn directory_memory(directory: &ProjectDirectory) -> Result<usize> {
    directory
        .entries()
        .iter()
        .try_fold(size_of::<ProjectDirectory>(), |total, entry| {
            total
                .checked_add(size_of::<DirectoryEntry>())
                .and_then(|total| total.checked_add(entry.name().len()))
                .and_then(|total| total.checked_add(entry.key().len()))
                .ok_or(Error::Limit("inventory rename directory staging"))
        })
}

pub(super) fn pack_size(payload_bytes: u64, frames: usize) -> Result<u64> {
    // Pack header: magic, two content IDs, object count. Frame prefix:
    // content ID and payload byte length.
    (frames as u64)
        .checked_mul(super::pack::FRAME_BYTES)
        .and_then(|size| size.checked_add(super::pack::HEADER_BYTES))
        .and_then(|size| size.checked_add(payload_bytes))
        .ok_or(Error::Limit("inventory rename pack bytes"))
}

pub(super) fn add_frame(
    bytes: Vec<u8>,
    limits: InventoryPackLimits,
    frames: &mut BTreeMap<ContentId, Vec<u8>>,
    payload_bytes: &mut u64,
    context: &mut OperationContext<'_>,
) -> Result<ContentId> {
    context.charge_work(bytes.len().saturating_mul(2))?;
    let id = ContentId::hash(&bytes);
    if let Some(retained) = frames.get(&id) {
        if retained != &bytes {
            return Err(Error::Integrity(
                "inventory rename object ID collision".into(),
            ));
        }
        return Ok(id);
    }
    if frames.len() >= limits.max_objects as usize {
        return Err(Error::Limit("inventory rename pack object count"));
    }
    if bytes.len() as u64 > limits.max_object_bytes {
        return Err(Error::Limit("inventory rename pack object bytes"));
    }
    let total = payload_bytes
        .checked_add(bytes.len() as u64)
        .ok_or(Error::Limit("inventory rename pack bytes"))?;
    if pack_size(total, frames.len() + 1)? > limits.max_total_bytes {
        return Err(Error::Limit("inventory rename pack bytes"));
    }
    context.reserve_staging(bytes.len())?;
    frames.insert(id, bytes);
    *payload_bytes = total;
    Ok(id)
}
