// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::{
    DirectoryEdit, DirectoryEditLimits, DirectoryEntry, DirectoryTarget, InventoryPackEndpoints,
    InventoryPackLimits, InventoryPathLimits, ProjectArtifact,
    native_payload::read_node,
    native_rename_pack::{add_frame, pack_size, read_retained_directory},
    native_snapshot_artifacts::{check_key, check_path, inventory_root},
    write_experimental_inventory_pack,
};
use crate::{
    ContentId, ElementId, Error, InventorySnapshot, Result, TransactionId,
    adapter::{
        AdapterDeclaration, ByteSource, FileAdapter, ModelAdapter, OperationContext, RecordRef,
        RecordSink, codec as adapter_codec, opaque::OpaqueAdapter,
    },
    codec,
    repository::OBJECTS,
    revision::ProjectInventoryRevision,
    tree,
};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
    mem::size_of,
};

pub struct InventoryFileRequest<'a> {
    pub base: ContentId,
    pub directory_keys: &'a [&'a str],
    pub key: &'a str,
    pub name: &'a str,
    pub identity: ContentId,
    pub expected: Option<ContentId>,
    pub transaction: TransactionId,
    pub message: &'a str,
}

impl InventorySnapshot {
    /// Prepare a pack that inserts or replaces one opaque file. Replacement
    /// preserves the display name, artifact identity and exact declaration.
    /// The caller owns a private output and publishes it only after success.
    pub fn write_inventory_file_pack(
        &self,
        request: &InventoryFileRequest<'_>,
        limits: InventoryPathLimits,
        pack_limits: InventoryPackLimits,
        context: &mut OperationContext<'_>,
        input: &mut dyn ByteSource,
        output: impl Write,
    ) -> Result<InventoryPackEndpoints> {
        let baseline = context.work().staging_bytes;
        let result =
            self.prepare_inventory_file(request, limits, pack_limits, context, input, output);
        let staged = context.work().staging_bytes.saturating_sub(baseline);
        context.release_staging(staged)?;
        result
    }

    fn prepare_inventory_file(
        &self,
        request: &InventoryFileRequest<'_>,
        limits: InventoryPathLimits,
        pack_limits: InventoryPackLimits,
        context: &mut OperationContext<'_>,
        input: &mut dyn ByteSource,
        output: impl Write,
    ) -> Result<InventoryPackEndpoints> {
        check_path(request.directory_keys, limits, context)?;
        check_key(request.key, context)?;
        check_key(request.name, context)?;
        if request.directory_keys.len() >= limits.max_path_segments {
            return Err(Error::Limit("project artifact path segments"));
        }
        if request.message.len() > crate::revision::MAX_REVISION_MESSAGE_BYTES {
            return Err(Error::Limit("inventory file message bytes"));
        }
        let root = inventory_root(self, request.base, context)?;
        let objects = self.backup_transaction().open_table(OBJECTS)?;
        let mut current = read_retained_directory(&objects, root, limits.directory, context)?;
        let mut parents = Vec::new();
        for key in request.directory_keys {
            context.charge_edges(1)?;
            let child = match current.0.get(key).map(DirectoryEntry::target) {
                Some(DirectoryTarget::Directory(id)) => id,
                _ => {
                    return Err(Error::Invalid(
                        "inventory file directory does not exist".into(),
                    ));
                }
            };
            parents
                .try_reserve(1)
                .map_err(|_| Error::Limit("inventory file parent allocation"))?;
            parents.push(current);
            current = read_retained_directory(&objects, child, limits.directory, context)?;
        }
        let previous_entry = current.0.get(request.key);
        if previous_entry.map(DirectoryEntry::target)
            != request.expected.map(DirectoryTarget::Artifact)
        {
            return Err(Error::HeadChanged);
        }
        let adapter = OpaqueAdapter::default();
        let (declaration, previous_root) = if let Some(previous_entry) = previous_entry {
            if previous_entry.name() != request.name {
                return Err(Error::Invalid(
                    "inventory file replacement cannot change its name".into(),
                ));
            }
            let mut path = Vec::new();
            path.try_reserve_exact(request.directory_keys.len() + 1)
                .map_err(|_| Error::Limit("inventory file path allocation"))?;
            path.extend_from_slice(request.directory_keys);
            path.push(request.key);
            let resolved = self
                .inventory_artifact_at(request.base, &path, limits, context)?
                .ok_or_else(|| Error::Integrity("inventory file resolution disagrees".into()))?;
            if resolved.descriptor.identity != request.identity
                || &resolved.descriptor.declaration.descriptor != adapter.descriptor()
            {
                return Err(Error::Invalid(
                    "inventory file replacement requires the same opaque artifact".into(),
                ));
            }
            (
                resolved.descriptor.declaration,
                resolved.descriptor.record_root,
            )
        } else {
            (
                AdapterDeclaration {
                    project: self.project(),
                    lineage: Vec::new(),
                    descriptor: adapter.descriptor().clone(),
                },
                None,
            )
        };

        let mut records = Records::default();
        adapter.decompose(input, &mut records, context)?;
        let manifest = adapter_codec::encode_declaration(&declaration, context)?;
        records.insert(adapter_codec::manifest_id(), &manifest, context)?;
        let entry_bytes = records
            .entries
            .len()
            .checked_mul(size_of::<(ElementId, ContentId)>())
            .ok_or(Error::Limit("inventory file record index bytes"))?;
        context.reserve_staging(entry_bytes)?;
        let mut entries = Vec::new();
        entries
            .try_reserve_exact(records.entries.len())
            .map_err(|_| Error::Limit("inventory file record index allocation"))?;
        entries.extend(records.entries.iter().map(|(key, value)| (*key, *value)));
        context.charge_work(entries.len())?;
        let root = tree::build(
            &mut TreeAssembly {
                frames: &mut records.frames,
                context,
            },
            &entries,
        )?
        .ok_or_else(|| Error::Integrity("opaque artifact tree lacks its declaration".into()))?;
        drop(entries);
        context.release_staging(entry_bytes)?;
        if previous_root == Some(root) {
            return Err(Error::Invalid(
                "inventory file replacement has no effect".into(),
            ));
        }
        let mut prior = BTreeSet::new();
        if let Some(previous_root) = previous_root {
            let previous_limit = context.limits().max_records.saturating_add(1);
            tree::visit_in_order_report_with(
                &mut (&mut prior, &mut *context),
                Some(previous_root),
                previous_limit,
                |(ids, context), id| {
                    let node = read_node(&objects, id, context)?;
                    remember_id(ids, id, context)?;
                    Ok(node)
                },
                |(ids, context), _, value| remember_id(ids, value, context),
            )?;
        }
        let mut needed = BTreeSet::new();
        tree::visit_in_order_report_with(
            &mut (&mut needed, &mut *context),
            Some(root),
            records.entries.len(),
            |(ids, context), id| {
                context.charge_edges(1)?;
                remember_id(ids, id, context)?;
                let bytes = records.frames.get(&id).ok_or(Error::Missing(id))?;
                tree::Node::decode(bytes)
            },
            |(ids, context), _, value| remember_id(ids, value, context),
        )?;
        let mut frames = BTreeMap::new();
        let mut payload_bytes = 0;
        let staged_index_bytes =
            (needed.len() + prior.len() + records.entries.len()).saturating_mul(96);
        for id in needed {
            if !prior.contains(&id) {
                let frame = records.frames.remove(&id).ok_or(Error::Missing(id))?;
                context.release_staging(frame.len().saturating_add(96))?;
                add_frame(frame, pack_limits, &mut frames, &mut payload_bytes, context)?;
            }
        }
        let discarded_bytes =
            records
                .frames
                .values()
                .try_fold(staged_index_bytes, |total, frame| {
                    total
                        .checked_add(frame.len().saturating_add(96))
                        .ok_or(Error::Limit("inventory file frame staging"))
                })?;
        drop(records);
        drop(prior);
        context.release_staging(discarded_bytes)?;
        let descriptor = ProjectArtifact {
            identity: request.identity,
            declaration,
            record_root: Some(root),
        }
        .encode_native_object(context)?;
        let descriptor = add_frame(
            descriptor,
            pack_limits,
            &mut frames,
            &mut payload_bytes,
            context,
        )?;
        let replacement = DirectoryEntry::new(
            request.name.into(),
            request.key.into(),
            DirectoryTarget::Artifact(descriptor),
        )?;
        let edit_limits = DirectoryEditLimits {
            max_edits: 1,
            max_entries: limits.directory.max_entries,
            max_name_bytes: limits.directory.max_name_bytes,
        };
        context.charge_work(current.0.entries().len())?;
        let changed_memory = current
            .1
            .checked_add(size_of::<DirectoryEntry>())
            .and_then(|total| total.checked_add(replacement.name().len()))
            .and_then(|total| total.checked_add(replacement.key().len()))
            .ok_or(Error::Limit("inventory file directory staging"))?;
        context.reserve_staging(changed_memory)?;
        let changed = current.0.apply_edits(
            &[DirectoryEdit {
                key: request.key,
                before: previous_entry,
                after: Some(&replacement),
            }],
            edit_limits,
        )?;
        drop(current.0);
        context.release_staging(current.1)?;
        let bytes = changed.encode_native_object(limits.directory)?;
        drop(changed);
        context.release_staging(changed_memory)?;
        let mut new_root = add_frame(bytes, pack_limits, &mut frames, &mut payload_bytes, context)?;
        for ((parent, memory), key) in parents.into_iter().zip(request.directory_keys).rev() {
            let previous = parent
                .get(key)
                .ok_or_else(|| Error::Integrity("missing inventory file parent edge".into()))?;
            let next_entry = DirectoryEntry::new(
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
                    after: Some(&next_entry),
                }],
                edit_limits,
            )?;
            drop(parent);
            context.release_staging(memory)?;
            let bytes = next.encode_native_object(limits.directory)?;
            drop(next);
            context.release_staging(memory)?;
            new_root = add_frame(bytes, pack_limits, &mut frames, &mut payload_bytes, context)?;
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
        digest.update(b"bimv/inventory-file-request/v1\0");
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
            .map_err(|_| Error::Limit("inventory file pack frame allocation"))?;
        borrowed.extend(frames.iter().map(|(id, bytes)| (*id, bytes.as_slice())));
        let wire_bytes = pack_size(payload_bytes, frames.len())?;
        context.charge_output(
            usize::try_from(wire_bytes).map_err(|_| Error::Limit("inventory file output bytes"))?,
        )?;
        write_experimental_inventory_pack(output, endpoints, &borrowed, pack_limits)?;
        context.check()?;
        Ok(endpoints)
    }
}

fn remember_id(
    ids: &mut BTreeSet<ContentId>,
    id: ContentId,
    context: &mut OperationContext<'_>,
) -> Result<()> {
    context.charge_work(1)?;
    if !ids.contains(&id) {
        context.reserve_staging(96)?;
        ids.insert(id);
    }
    Ok(())
}

#[derive(Default)]
struct Records {
    entries: BTreeMap<ElementId, ContentId>,
    frames: BTreeMap<ContentId, Vec<u8>>,
}

impl Records {
    fn insert(
        &mut self,
        key: ElementId,
        payload: &[u8],
        context: &mut OperationContext<'_>,
    ) -> Result<()> {
        if self.entries.contains_key(&key) {
            return Err(Error::Integrity(
                "duplicate opaque inventory record key".into(),
            ));
        }
        context.reserve_staging(96)?;
        let mut bytes = codec::header(codec::BLOB);
        let temporary = payload
            .len()
            .checked_add(bytes.len())
            .ok_or(Error::Limit("inventory file record bytes"))?;
        context.reserve_staging(temporary)?;
        bytes
            .try_reserve_exact(payload.len())
            .map_err(|_| Error::Limit("inventory file record allocation"))?;
        bytes.extend_from_slice(payload);
        let id = store_frame(&mut self.frames, &bytes, context)?;
        drop(bytes);
        context.release_staging(temporary)?;
        self.entries.insert(key, id);
        Ok(())
    }
}

impl RecordSink for Records {
    fn record(&mut self, record: RecordRef<'_>, context: &mut OperationContext<'_>) -> Result<()> {
        let key = adapter_codec::record_id(record.address, context)?;
        adapter_codec::with_encoded_record(record, context, |bytes, context| {
            self.insert(key, bytes, context)
        })
    }
}

struct TreeAssembly<'a, 'scope> {
    frames: &'a mut BTreeMap<ContentId, Vec<u8>>,
    context: &'a mut OperationContext<'scope>,
}

impl tree::Objects for TreeAssembly<'_, '_> {
    fn get(&mut self, id: ContentId) -> Result<Vec<u8>> {
        let bytes = self.frames.get(&id).ok_or(Error::Missing(id))?;
        self.context.charge_work(bytes.len())?;
        if bytes.len() > self.context.remaining_staging_bytes() {
            return Err(Error::Limit("inventory file tree read staging"));
        }
        Ok(bytes.clone())
    }

    fn put(&mut self, bytes: &[u8]) -> Result<ContentId> {
        store_frame(self.frames, bytes, self.context)
    }
}

fn store_frame(
    frames: &mut BTreeMap<ContentId, Vec<u8>>,
    bytes: &[u8],
    context: &mut OperationContext<'_>,
) -> Result<ContentId> {
    context.charge_work(bytes.len())?;
    let id = ContentId::hash(bytes);
    if let Some(retained) = frames.get(&id) {
        if retained != bytes {
            return Err(Error::Integrity(
                "inventory file object ID collision".into(),
            ));
        }
    } else {
        context.reserve_staging(bytes.len().saturating_add(96))?;
        let mut value = Vec::new();
        value
            .try_reserve_exact(bytes.len())
            .map_err(|_| Error::Limit("inventory file frame allocation"))?;
        value.extend_from_slice(bytes);
        frames.insert(id, value);
    }
    Ok(id)
}
