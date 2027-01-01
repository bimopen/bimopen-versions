// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::{
    DirectoryEdit, DirectoryEditLimits, DirectoryEntry, DirectoryTarget, InventoryPackEndpoints,
    InventoryPackLimits, InventoryPathLimits, ProjectArtifact, ProjectDirectory,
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

#[derive(Clone, Copy)]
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

/// A new directory required by at least one file in this revision.
/// Keys include the directory itself. Display spelling is provided separately.
pub struct InventoryDirectoryInput<'a> {
    pub keys: &'a [&'a str],
    pub name: &'a str,
}

pub struct InventoryFileInput<'a> {
    pub request: InventoryFileRequest<'a>,
    pub input: &'a mut dyn ByteSource,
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

    /// Prepare one atomic revision for multiple opaque-file changes. All
    /// inputs share the exact base, transaction and message. Requests are
    /// processed in canonical path order, and any refused request refuses the
    /// entire pack. Output is provisional until the call succeeds.
    pub fn write_inventory_batch_pack(
        &self,
        files: &mut [InventoryFileInput<'_>],
        limits: InventoryPathLimits,
        pack_limits: InventoryPackLimits,
        context: &mut OperationContext<'_>,
        output: impl Write,
    ) -> Result<InventoryPackEndpoints> {
        self.write_inventory_batch_with_directories(
            files,
            &[],
            limits,
            pack_limits,
            context,
            output,
        )
    }

    /// Create explicitly named parent directories and save their files in one
    /// revision. Existing, duplicate and unused declarations are errors.
    pub fn write_inventory_batch_with_directories(
        &self,
        files: &mut [InventoryFileInput<'_>],
        create: &[InventoryDirectoryInput<'_>],
        limits: InventoryPathLimits,
        pack_limits: InventoryPackLimits,
        context: &mut OperationContext<'_>,
        output: impl Write,
    ) -> Result<InventoryPackEndpoints> {
        let baseline = context.work().staging_bytes;
        let result =
            self.prepare_inventory_batch(files, create, limits, pack_limits, context, output);
        let staged = context.work().staging_bytes.saturating_sub(baseline);
        context.release_staging(staged)?;
        result
    }

    fn prepare_inventory_batch(
        &self,
        files: &mut [InventoryFileInput<'_>],
        create: &[InventoryDirectoryInput<'_>],
        limits: InventoryPathLimits,
        pack_limits: InventoryPackLimits,
        context: &mut OperationContext<'_>,
        output: impl Write,
    ) -> Result<InventoryPackEndpoints> {
        let witness = files
            .first()
            .ok_or_else(|| Error::Invalid("inventory file batch is empty".into()))?
            .request;
        if files.len().saturating_add(create.len()) > context.limits().max_records {
            return Err(Error::Limit("inventory file batch requests"));
        }
        let mut pending = BTreeMap::new();
        for directory in create {
            check_path(directory.keys, limits, context)?;
            check_key(directory.name, context)?;
            if directory.keys.is_empty() || directory.keys.len() >= limits.max_path_segments {
                return Err(Error::Invalid(
                    "invalid new inventory directory depth".into(),
                ));
            }
            context.reserve_staging(96)?;
            if pending.insert(directory.keys, directory.name).is_some() {
                return Err(Error::Invalid(
                    "duplicate inventory directory declaration".into(),
                ));
            }
        }
        let order_bytes = files
            .len()
            .checked_mul(size_of::<usize>())
            .ok_or(Error::Limit("inventory file batch order bytes"))?;
        context.reserve_staging(order_bytes)?;
        let mut order = Vec::new();
        order
            .try_reserve_exact(files.len())
            .map_err(|_| Error::Limit("inventory file batch order allocation"))?;
        let mut identities = BTreeSet::new();
        for (index, item) in files.iter().enumerate() {
            let request = &item.request;
            if request.base != witness.base
                || request.transaction != witness.transaction
                || request.message != witness.message
            {
                return Err(Error::Invalid(
                    "inventory file batch bindings disagree".into(),
                ));
            }
            validate_file_request(request, limits, context)?;
            if identities.contains(&request.identity) {
                return Err(Error::Invalid(
                    "duplicate inventory file batch artifact identity".into(),
                ));
            }
            remember_id(&mut identities, request.identity, context)?;
            order.push(index);
        }
        context.charge_work(order.len().saturating_mul(usize::BITS as usize))?;
        order.sort_unstable_by(|&left, &right| {
            let left = &files[left].request;
            let right = &files[right].request;
            left.directory_keys
                .cmp(right.directory_keys)
                .then_with(|| left.key.cmp(right.key))
        });
        if order.windows(2).any(|pair| {
            let left = &files[pair[0]].request;
            let right = &files[pair[1]].request;
            left.directory_keys == right.directory_keys && left.key == right.key
        }) {
            return Err(Error::Invalid("duplicate inventory file batch path".into()));
        }
        let identities_bytes = identities.len() * 96;
        drop(identities);
        context.release_staging(identities_bytes)?;

        let objects = self.backup_transaction().open_table(OBJECTS)?;
        let root = inventory_root(self, witness.base, context)?;
        let root = read_retained_directory(&objects, root, limits.directory, context)?;
        let mut directories = BTreeMap::new();
        directories.insert(Vec::new(), BatchDirectory::new(root));
        let mut pack = FilePack::new(pack_limits);
        for index in order {
            let InventoryFileInput { request, input } = &mut files[index];
            let path = request.directory_keys;
            for (index, key) in path.iter().enumerate() {
                let prefix = &path[..=index];
                context.charge_edges(1)?;
                if directories.contains_key(prefix) {
                    continue;
                }
                let parent = directories.get(&path[..index]).ok_or_else(|| {
                    Error::Integrity("missing inventory file batch parent".into())
                })?;
                let declared = pending.remove(prefix);
                let child = match (
                    parent.retained.get(key).map(DirectoryEntry::target),
                    declared,
                ) {
                    (Some(DirectoryTarget::Directory(id)), None) => BatchDirectory::new(
                        read_retained_directory(&objects, id, limits.directory, context)?,
                    ),
                    (None, Some(name)) => {
                        let mut directory =
                            BatchDirectory::new((ProjectDirectory::new(Vec::new(), 0, 0)?, 0));
                        directory.new_name = Some(name);
                        directory
                    }
                    (None, None) => {
                        return Err(Error::Invalid(
                            "inventory file directory does not exist".into(),
                        ));
                    }
                    _ => {
                        return Err(Error::Invalid(
                            "inventory directory path is occupied".into(),
                        ));
                    }
                };
                let bytes = prefix
                    .len()
                    .checked_mul(size_of::<&str>())
                    .and_then(|bytes| bytes.checked_add(96 + size_of::<BatchDirectory>()))
                    .ok_or(Error::Limit("inventory file batch directory key bytes"))?;
                context.reserve_staging(bytes)?;
                directories.insert(prefix.to_vec(), child);
            }
            let target = directories
                .get_mut(path)
                .ok_or_else(|| Error::Integrity("missing inventory file batch directory".into()))?;
            let descriptor = self.prepare_file_payload(
                request,
                target.retained.get(request.key),
                limits,
                &mut pack,
                context,
                &mut **input,
            )?;
            target.push(
                DirectoryEntry::new(
                    request.name.into(),
                    request.key.into(),
                    DirectoryTarget::Artifact(descriptor),
                )?,
                context,
            )?;
        }

        if !pending.is_empty() {
            return Err(Error::Invalid(
                "unused inventory directory declaration".into(),
            ));
        }
        // Every prefix sorts before its descendants. Popping from the back
        // rewrites each changed directory exactly once, after its children.
        while let Some((mut path, mut directory)) = directories.pop_last() {
            let new_root = directory.encode(limits, &mut pack, context)?;
            let new_name = directory.new_name;
            let stored_bytes = directory.retained_bytes + directory.replacement_bytes;
            drop(directory);
            context.release_staging(stored_bytes)?;
            let Some(key) = path.pop() else {
                return pack.finish(self.project(), &witness, new_root, context, output);
            };
            let parent = directories
                .get_mut(path.as_slice())
                .ok_or_else(|| Error::Integrity("missing inventory file batch parent".into()))?;
            let name = new_name
                .or_else(|| parent.retained.get(key).map(DirectoryEntry::name))
                .ok_or_else(|| {
                    Error::Integrity("missing inventory file batch parent edge".into())
                })?;
            parent.push(
                DirectoryEntry::new(
                    name.into(),
                    key.into(),
                    DirectoryTarget::Directory(new_root),
                )?,
                context,
            )?;
        }
        Err(Error::Integrity("missing inventory file batch root".into()))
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
        validate_file_request(request, limits, context)?;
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
        let mut pack = FilePack::new(pack_limits);
        let descriptor =
            self.prepare_file_payload(request, previous_entry, limits, &mut pack, context, input)?;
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
        let mut new_root = pack.add(bytes, context)?;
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
            new_root = pack.add(bytes, context)?;
        }
        pack.finish(self.project(), request, new_root, context, output)
    }

    fn prepare_file_payload(
        &self,
        request: &InventoryFileRequest<'_>,
        previous_entry: Option<&DirectoryEntry>,
        limits: InventoryPathLimits,
        pack: &mut FilePack,
        context: &mut OperationContext<'_>,
        input: &mut dyn ByteSource,
    ) -> Result<ContentId> {
        if previous_entry.map(DirectoryEntry::target)
            != request.expected.map(DirectoryTarget::Artifact)
        {
            return Err(Error::HeadChanged);
        }
        let objects = self.backup_transaction().open_table(OBJECTS)?;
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
        let staged_index_bytes =
            (needed.len() + prior.len() + records.entries.len()).saturating_mul(96);
        for id in needed {
            if !prior.contains(&id) {
                let frame = records.frames.remove(&id).ok_or(Error::Missing(id))?;
                context.release_staging(frame.len().saturating_add(96))?;
                pack.add(frame, context)?;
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
        pack.add(descriptor, context)
    }
}

fn validate_file_request(
    request: &InventoryFileRequest<'_>,
    limits: InventoryPathLimits,
    context: &mut OperationContext<'_>,
) -> Result<()> {
    check_path(request.directory_keys, limits, context)?;
    check_key(request.key, context)?;
    check_key(request.name, context)?;
    if request.directory_keys.len() >= limits.max_path_segments {
        return Err(Error::Limit("project artifact path segments"));
    }
    if request.message.len() > crate::revision::MAX_REVISION_MESSAGE_BYTES {
        return Err(Error::Limit("inventory file message bytes"));
    }
    Ok(())
}

struct BatchDirectory<'a> {
    new_name: Option<&'a str>,
    retained: ProjectDirectory,
    retained_bytes: usize,
    replacements: Vec<DirectoryEntry>,
    replacement_bytes: usize,
}

impl BatchDirectory<'_> {
    fn new((retained, retained_bytes): (ProjectDirectory, usize)) -> Self {
        Self {
            new_name: None,
            retained,
            retained_bytes,
            replacements: Vec::new(),
            replacement_bytes: 0,
        }
    }

    fn push(&mut self, entry: DirectoryEntry, context: &mut OperationContext<'_>) -> Result<()> {
        let bytes = size_of::<DirectoryEntry>()
            .checked_add(entry.name().len())
            .and_then(|total| total.checked_add(entry.key().len()))
            .ok_or(Error::Limit("inventory file batch edit bytes"))?;
        context.reserve_staging(bytes)?;
        self.replacements
            .try_reserve(1)
            .map_err(|_| Error::Limit("inventory file batch edits allocation"))?;
        self.replacements.push(entry);
        self.replacement_bytes = self
            .replacement_bytes
            .checked_add(bytes)
            .ok_or(Error::Limit("inventory file batch edit bytes"))?;
        Ok(())
    }

    fn encode(
        &mut self,
        limits: InventoryPathLimits,
        pack: &mut FilePack,
        context: &mut OperationContext<'_>,
    ) -> Result<ContentId> {
        context.charge_work(
            self.replacements
                .len()
                .saturating_mul(usize::BITS as usize)
                .saturating_add(self.retained.entries().len()),
        )?;
        self.replacements
            .sort_unstable_by(|left, right| left.key().cmp(right.key()));
        let edit_bytes = self
            .replacements
            .len()
            .checked_mul(size_of::<DirectoryEdit<'_>>())
            .ok_or(Error::Limit("inventory file batch edit index bytes"))?;
        let next_bytes = self
            .retained_bytes
            .checked_add(self.replacement_bytes)
            .ok_or(Error::Limit("inventory file batch directory bytes"))?;
        context.reserve_staging(edit_bytes)?;
        context.reserve_staging(next_bytes)?;
        let mut edits = Vec::new();
        edits
            .try_reserve_exact(self.replacements.len())
            .map_err(|_| Error::Limit("inventory file batch edit index allocation"))?;
        edits.extend(self.replacements.iter().map(|entry| DirectoryEdit {
            key: entry.key(),
            before: self.retained.get(entry.key()),
            after: Some(entry),
        }));
        let directory = self.retained.apply_edits(
            &edits,
            DirectoryEditLimits {
                max_edits: limits.directory.max_entries,
                max_entries: limits.directory.max_entries,
                max_name_bytes: limits.directory.max_name_bytes,
            },
        )?;
        drop(edits);
        context.release_staging(edit_bytes)?;
        let bytes = directory.encode_native_object(limits.directory)?;
        drop(directory);
        context.release_staging(next_bytes)?;
        pack.add(bytes, context)
    }
}

struct FilePack {
    limits: InventoryPackLimits,
    frames: BTreeMap<ContentId, Vec<u8>>,
    payload_bytes: u64,
}

impl FilePack {
    fn new(limits: InventoryPackLimits) -> Self {
        Self {
            limits,
            frames: BTreeMap::new(),
            payload_bytes: 0,
        }
    }

    fn add(&mut self, bytes: Vec<u8>, context: &mut OperationContext<'_>) -> Result<ContentId> {
        add_frame(
            bytes,
            self.limits,
            &mut self.frames,
            &mut self.payload_bytes,
            context,
        )
    }

    fn finish(
        mut self,
        project: crate::ProjectId,
        request: &InventoryFileRequest<'_>,
        root: ContentId,
        context: &mut OperationContext<'_>,
        output: impl Write,
    ) -> Result<InventoryPackEndpoints> {
        let mut revision = ProjectInventoryRevision {
            project,
            transaction: request.transaction,
            parents: vec![request.base],
            directory_root: root,
            request: ContentId::from_bytes([0; 32]),
            message: request.message.into(),
        };
        let unsigned = revision.encode_stored()?;
        context.charge_work(unsigned.len())?;
        let mut digest = Sha256::new();
        digest.update(b"bimv/inventory-file-request/v1\0");
        digest.update(&unsigned);
        revision.request = ContentId::from_bytes(digest.finalize().into());
        let head = self.add(revision.encode_stored()?, context)?;
        let endpoints = InventoryPackEndpoints {
            base: request.base,
            head,
        };
        let mut borrowed = Vec::new();
        borrowed
            .try_reserve_exact(self.frames.len())
            .map_err(|_| Error::Limit("inventory file pack frame allocation"))?;
        borrowed.extend(
            self.frames
                .iter()
                .map(|(id, bytes)| (*id, bytes.as_slice())),
        );
        let wire_bytes = pack_size(self.payload_bytes, self.frames.len())?;
        context.charge_output(
            usize::try_from(wire_bytes).map_err(|_| Error::Limit("inventory file output bytes"))?,
        )?;
        write_experimental_inventory_pack(output, endpoints, &borrowed, self.limits)?;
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
