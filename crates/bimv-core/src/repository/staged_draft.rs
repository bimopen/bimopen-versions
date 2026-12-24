// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use crate::{LocalDraftCapabilities, adapter::OperationContext, draft, merge_commit::ModelRequest};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
};

/// Private scratch. Payloads never enter the changeset index.
pub(crate) struct DraftSpool {
    file: File,
    len: u64,
    max_bytes: usize,
    max_value_len: usize,
}
#[derive(Clone, Copy)]
pub(crate) struct StagedValue {
    pub(crate) offset: u64,
    pub(crate) len: usize,
    pub(crate) digest: ContentId,
}
#[derive(Clone, Copy)]
pub(crate) struct StagedChange {
    pub expected: Option<ContentId>,
    pub value: Option<StagedValue>,
}

/// A repeatable, strictly ordered view of staged changes. The backing store
/// may be an in-memory map or a private disk index; callers never materialize
/// the complete index merely to fingerprint or commit it.
pub(crate) trait StagedChanges {
    fn len(&self) -> usize;
    fn visit(
        &self,
        cx: &mut OperationContext<'_>,
        visitor: &mut dyn FnMut(ElementId, StagedChange, &mut OperationContext<'_>) -> Result<()>,
    ) -> Result<()>;
}

impl StagedChanges for BTreeMap<ElementId, StagedChange> {
    fn len(&self) -> usize {
        BTreeMap::len(self)
    }

    fn visit(
        &self,
        cx: &mut OperationContext<'_>,
        visitor: &mut dyn FnMut(ElementId, StagedChange, &mut OperationContext<'_>) -> Result<()>,
    ) -> Result<()> {
        for (&id, &change) in self {
            cx.check()?;
            visitor(id, change, cx)?;
        }
        Ok(())
    }
}

impl DraftSpool {
    pub fn new(directory: &Path, max_bytes: usize) -> Result<Self> {
        Ok(Self {
            file: tempfile::tempfile_in(directory)?,
            len: 0,
            max_bytes,
            max_value_len: 0,
        })
    }

    pub fn append(&mut self, value: &[u8]) -> Result<StagedValue> {
        let end = self
            .len
            .checked_add(value.len() as u64)
            .filter(|&end| end <= self.max_bytes as u64)
            .ok_or(Error::Limit("staged draft disk bytes"))?;
        self.file.seek(SeekFrom::Start(self.len))?;
        self.file.write_all(value)?;
        let staged = StagedValue {
            offset: self.len,
            len: value.len(),
            digest: draft::blob_id(value),
        };
        self.len = end;
        self.max_value_len = self.max_value_len.max(value.len());
        Ok(staged)
    }

    pub fn with_buffer<T>(
        &mut self,
        cx: &mut OperationContext<'_>,
        action: impl FnOnce(&mut Self, &mut [u8], &mut OperationContext<'_>) -> Result<T>,
    ) -> Result<T> {
        let size = self
            .max_value_len
            .checked_add(4)
            .ok_or(Error::Limit("staged draft value bytes"))?;
        cx.reserve_staging(size)?;
        let result = (|| {
            let mut buffer = Vec::new();
            buffer
                .try_reserve_exact(size)
                .map_err(|_| Error::Limit("staged draft value allocation"))?;
            buffer.resize(size, 0);
            action(self, &mut buffer, cx)
        })();
        let released = cx.release_staging(size);
        let output = result?;
        released?;
        Ok(output)
    }

    fn read<'a>(&mut self, value: StagedValue, buffer: &'a mut [u8]) -> Result<&'a [u8]> {
        let buffer = &mut buffer[..4 + value.len];
        buffer[..4].copy_from_slice(&[b'G', b'B', 1, codec::BLOB]);
        self.file.seek(SeekFrom::Start(value.offset))?;
        self.file.read_exact(&mut buffer[4..])?;
        Ok(buffer)
    }

    pub fn matches(
        &mut self,
        value: StagedValue,
        bytes: &[u8],
        digest: ContentId,
        buffer: &mut [u8],
    ) -> Result<bool> {
        if bytes.len() != value.len || digest != value.digest {
            return Ok(false);
        }
        Ok(self.read(value, buffer)?[4..] == *bytes)
    }

    fn fingerprint(
        &mut self,
        project: ProjectId,
        request: ModelRequest<'_>,
        changes: &impl StagedChanges,
        buffer: &mut [u8],
        cx: &mut OperationContext<'_>,
    ) -> Result<ContentId> {
        let mut digest = Sha256::new();
        digest.update(draft::request_header(
            project,
            request.transaction,
            request.branch,
            request.expected_head,
            request.message,
            changes.len(),
        ));
        let mut frame = Vec::new();
        changes.visit(cx, &mut |id, change, cx| {
            cx.charge_work(1)?;
            frame.clear();
            draft::change_header(
                &mut frame,
                id,
                change.expected,
                change.value.map(|value| value.len),
            );
            digest.update(&frame);
            if let Some(value) = change.value {
                cx.charge_work(value.len)?;
                let bytes = self.read(value, buffer)?;
                if ContentId::hash(bytes) != value.digest {
                    return Err(Error::Integrity("staged draft value changed".into()));
                }
                digest.update(&bytes[4..]);
            }
            Ok(())
        })?;
        Ok(ContentId::from_bytes(digest.finalize().into()))
    }
}

impl Repository {
    pub(crate) fn commit_staged_draft(
        &self,
        request: ModelRequest<'_>,
        capabilities: LocalDraftCapabilities,
        spool: &mut DraftSpool,
        changes: &impl StagedChanges,
        cx: &mut OperationContext<'_>,
    ) -> Result<Receipt> {
        draft::validate_header(request.branch, request.message, changes.len(), self.limits)?;
        let mut total = 0usize;
        changes.visit(cx, &mut |_, change, cx| {
            cx.check()?;
            cx.charge_work(1)?;
            if let Some(value) = change.value {
                if value.len > self.limits.max_value_bytes {
                    return Err(Error::Limit("element value bytes"));
                }
                total = total
                    .checked_add(value.len)
                    .filter(|&total| total <= self.limits.max_commit_bytes)
                    .ok_or(Error::Limit("changeset bytes"))?;
            }
            Ok(())
        })?;
        cx.charge_work(total)?;
        let fingerprint = spool.with_buffer(cx, |spool, buffer, cx| {
            spool.fingerprint(self.project, request, changes, buffer, cx)
        })?;
        let mut tx = self.db.begin_write()?;
        tx.set_durability(Durability::Immediate)?;
        self.check_draft_writer(&tx, request.transaction, true, None, Some(capabilities))?;
        let (head, dag) = match self.admit_model_write(&tx, request, fingerprint, None, None)? {
            ModelAdmission::Replay(receipt) => return Ok(receipt),
            ModelAdmission::Fresh { head, dag } => (head, dag),
        };
        let (revision, stats) = spool.with_buffer(cx, |spool, buffer, cx| {
            let mut shape_proofs = tx.shape_context();
            let mut shape_budget = tree::EditBudget::default();
            let mut store = WriteObjects {
                table: tx.open_table(OBJECTS)?,
                stats: WriteStats::default(),
                budget: None,
                staging_limit: None,
                staged_bytes: 0,
                deadline: None,
            };
            let mut root = self.model_parent_root(&mut store, head, dag, None)?;
            changes.visit(cx, &mut |id, change, cx| {
                cx.check()?;
                if tree::get(&mut store, root, id)? != change.expected {
                    return Err(Error::Precondition(id.to_string()));
                }
                Ok(())
            })?;
            let empty = root.is_none();
            if empty {
                let mut builder = tree::SortedTreeBuilder::new();
                changes.visit(cx, &mut |id, change, cx| {
                    cx.check()?;
                    if let Some(value) = change.value {
                        let blob = store.put(spool.read(value, buffer)?)?;
                        if blob != value.digest {
                            return Err(Error::Integrity("staged draft value changed".into()));
                        }
                        builder.push(&mut store, id, blob, &mut shape_proofs)?;
                    }
                    Ok(())
                })?;
                root = builder.finish(&mut store, &mut shape_proofs)?;
            } else {
                changes.visit(cx, &mut |id, change, cx| {
                    cx.check()?;
                    let blob = if let Some(value) = change.value {
                        let id = store.put(spool.read(value, buffer)?)?;
                        if id != value.digest {
                            return Err(Error::Integrity("staged draft value changed".into()));
                        }
                        Some(id)
                    } else {
                        None
                    };
                    root = tree::set_with_proofs(
                        &mut store,
                        root,
                        id,
                        blob,
                        &mut shape_budget,
                        &mut shape_proofs,
                    )?;
                    Ok(())
                })?;
            }
            let encoded = Revision {
                project: self.project,
                transaction: request.transaction,
                parent: head,
                root,
                request: fingerprint,
                message: request.message.into(),
            }
            .encode();
            Ok((store.put(&encoded)?, store.stats))
        })?;
        let receipt = Self::finish_model_write(&tx, request, fingerprint, revision, stats, None)?;
        cx.check()?;
        tx.commit()?;
        Ok(receipt)
    }
}
