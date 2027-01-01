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
        let baseline = context.work().staging_bytes;
        let result = self.prepare_inventory_rename(request, limits, pack_limits, context, output);
        let staged = context.work().staging_bytes.saturating_sub(baseline);
        context.release_staging(staged)?;
        result
    }

    fn prepare_inventory_rename(
        &self,
        request: &InventoryRenameRequest<'_>,
        limits: InventoryPathLimits,
        pack_limits: InventoryPackLimits,
        context: &mut OperationContext<'_>,
        output: impl Write,
    ) -> Result<InventoryPackEndpoints> {
        check_path(request.directory_keys, limits, context)?;
        check_key(request.old_key, context)?;
        check_key(request.new_key, context)?;
        check_key(request.new_name, context)?;
        if request.message.len() > crate::revision::MAX_REVISION_MESSAGE_BYTES {
            return Err(Error::Limit("inventory rename message bytes"));
        }
        let root = inventory_root(self, request.base, context)?;
        let objects = self.backup_transaction().open_table(OBJECTS)?;
        let (mut current, mut current_memory) =
            read_retained_directory(&objects, root, limits.directory, context)?;
        let mut parents = Vec::new();
        for key in request.directory_keys {
            context.charge_edges(1)?;
            let child = match current.get(key).map(DirectoryEntry::target) {
                Some(DirectoryTarget::Directory(id)) => id,
                _ => {
                    return Err(Error::Invalid(
                        "inventory rename directory does not exist".into(),
                    ));
                }
            };
            parents
                .try_reserve(1)
                .map_err(|_| Error::Limit("inventory rename parent allocation"))?;
            parents.push((current, current_memory));
            (current, current_memory) =
                read_retained_directory(&objects, child, limits.directory, context)?;
        }
        let old = current
            .get(request.old_key)
            .ok_or_else(|| Error::Invalid("inventory rename artifact does not exist".into()))?;
        let DirectoryTarget::Artifact(descriptor) = old.target() else {
            return Err(Error::Invalid(
                "inventory rename requires an artifact".into(),
            ));
        };
        let replacement = DirectoryEntry::new(
            request.new_name.into(),
            request.new_key.into(),
            old.target(),
        )?;
        if old == &replacement {
            return Err(Error::Invalid("inventory rename has no effect".into()));
        }
        if request.old_key != request.new_key && current.get(request.new_key).is_some() {
            return Err(Error::Invalid(
                "inventory rename destination is occupied".into(),
            ));
        }

        // Resolve the exact retained descriptor and its declaration without
        // scanning any other payload records.
        let mut path = Vec::new();
        path.try_reserve_exact(request.directory_keys.len().saturating_add(1))
            .map_err(|_| Error::Limit("inventory rename path allocation"))?;
        path.extend_from_slice(request.directory_keys);
        path.push(request.old_key);
        let resolved = self
            .inventory_artifact_at(request.base, &path, limits, context)?
            .ok_or_else(|| {
                Error::Integrity("inventory rename artifact resolution disagrees".into())
            })?;
        if resolved.id != descriptor {
            return Err(Error::Integrity(
                "inventory rename descriptor changed".into(),
            ));
        }

        let edit_limits = DirectoryEditLimits {
            max_edits: 2,
            max_entries: limits.directory.max_entries,
            max_name_bytes: limits.directory.max_name_bytes,
        };
        let mut frames = BTreeMap::new();
        let mut payload_bytes = 0u64;
        let mut edits = [
            DirectoryEdit {
                key: old.key(),
                before: Some(old),
                after: None,
            },
            DirectoryEdit {
                key: replacement.key(),
                before: None,
                after: Some(&replacement),
            },
        ];
        context.charge_work(current.entries().len())?;
        let renamed_memory = current_memory
            .checked_add(replacement.name().len())
            .and_then(|total| total.checked_add(replacement.key().len()))
            .ok_or(Error::Limit("inventory rename directory staging"))?;
        context.reserve_staging(renamed_memory)?;
        let renamed = if old.key() == replacement.key() {
            edits[0].after = Some(&replacement);
            current.apply_edits(&edits[..1], edit_limits)?
        } else {
            edits.sort_unstable_by_key(|edit| edit.key);
            current.apply_edits(&edits, edit_limits)?
        };
        drop(current);
        context.release_staging(current_memory)?;
        let encoded = renamed.encode_native_object(limits.directory)?;
        drop(renamed);
        context.release_staging(renamed_memory)?;
        let mut new_root = add_frame(
            encoded,
            pack_limits,
            &mut frames,
            &mut payload_bytes,
            context,
        )?;
        for ((parent, memory), key) in parents.into_iter().zip(request.directory_keys).rev() {
            let previous = parent
                .get(key)
                .ok_or_else(|| Error::Integrity("missing inventory rename parent edge".into()))?;
            let replacement = DirectoryEntry::new(
                previous.name().into(),
                previous.key().into(),
                DirectoryTarget::Directory(new_root),
            )?;
            context.charge_work(parent.entries().len())?;
            context.reserve_staging(memory)?;
            let next = parent.apply_edits(
                &[DirectoryEdit {
                    key,
                    before: Some(previous),
                    after: Some(&replacement),
                }],
                edit_limits,
            )?;
            drop(parent);
            context.release_staging(memory)?;
            let encoded = next.encode_native_object(limits.directory)?;
            drop(next);
            context.release_staging(memory)?;
            new_root = add_frame(
                encoded,
                pack_limits,
                &mut frames,
                &mut payload_bytes,
                context,
            )?;
        }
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
        digest.update(b"bimv/inventory-rename-request/v1\0");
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
