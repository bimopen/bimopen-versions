// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Bounded immutable draft-transition inspection without writes.
//! These checks establish exact local bytes and preconditions, not authorship,
//! shared admission, freshness or preservation beyond the storage fault boundary.
use crate::{
    CommitRequest, ContentId, ElementId, Error, Limits, Repository, Result, Revision,
    codec::{self, Reader},
    rebase_writer_limits::WriterBudget,
    repository::{META, OBJECTS},
    tree::{self, Objects},
};
use redb::ReadableTable;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

const MAX_NODE_BYTES: usize = 118;
const MAX_REVISION_BYTES: usize = crate::revision::MAX_LINEAR_REVISION_BYTES;
pub const MAX_VALUE_PAGE_ROWS: usize = 256;

/// One selected record in a bounded immutable value page.
#[derive(Debug, Serialize)]
pub struct SelectedValue {
    pub element: ElementId,
    pub blob: Option<ContentId>,
    pub value: Option<Vec<u8>>,
}

struct NativeObjects<T> {
    table: T,
    remaining: usize,
    bounds: Option<(WriterBudget, u64)>,
}

pub(crate) struct RevisionValues {
    root: Option<ContentId>,
    store: NativeObjects<redb::ReadOnlyTable<&'static [u8], &'static [u8]>>,
    // The pinned read is the lifetime of these verified decoded nodes.
    nodes: Vec<Option<(ContentId, tree::Node)>>,
}

impl RevisionValues {
    pub(crate) fn value(&mut self, element: ElementId, limit: usize) -> Result<Option<Vec<u8>>> {
        let blob = self.blob(element)?;
        blob.map(|id| self.store.value(id, limit)).transpose()
    }

    pub(crate) fn blob(&mut self, element: ElementId) -> Result<Option<ContentId>> {
        self.store.blob(self.root, element, &mut self.nodes)
    }
}

/// Two revision roots from a single pinned read. Each side charges its
/// own logical node visits; both can reuse the same verified decoding.
pub(crate) struct RevisionValuePair {
    before: RevisionValues,
    after: RevisionValues,
}

impl RevisionValuePair {
    pub(crate) fn blob(&mut self, after: bool, element: ElementId) -> Result<Option<ContentId>> {
        if after {
            self.after
                .store
                .blob(self.after.root, element, &mut self.before.nodes)
        } else {
            self.before.blob(element)
        }
    }

    pub(crate) fn value(
        &mut self,
        after: bool,
        element: ElementId,
        limit: usize,
    ) -> Result<Option<Vec<u8>>> {
        let blob = self.blob(after, element)?;
        let store = if after {
            &self.after.store
        } else {
            &self.before.store
        };
        blob.map(|id| store.value(id, limit)).transpose()
    }
}

pub(crate) fn read_bounded_blob(
    table: &impl ReadableTable<&'static [u8], &'static [u8]>,
    id: ContentId,
    limit: usize,
) -> Result<Vec<u8>> {
    let guard = table
        .get(id.as_bytes().as_slice())?
        .ok_or(Error::Missing(id))?;
    let bytes = guard.value();
    if bytes.len() > limit.saturating_add(4) {
        return Err(Error::Limit("bounded value bytes"));
    }
    Reader::new(bytes, codec::BLOB)?;
    if ContentId::hash(bytes) != id {
        return Err(Error::Integrity(format!("content hash mismatch: {id}")));
    }
    Ok(bytes[4..].to_vec())
}
impl<T: ReadableTable<&'static [u8], &'static [u8]>> NativeObjects<T> {
    fn value(&self, id: ContentId, limit: usize) -> Result<Vec<u8>> {
        read_bounded_blob(&self.table, id, limit)
    }

    fn blob(
        &mut self,
        root: Option<ContentId>,
        element: ElementId,
        nodes: &mut [Option<(ContentId, tree::Node)>],
    ) -> Result<Option<ContentId>> {
        if nodes.is_empty() {
            return tree::get(self, root, element);
        }
        tree::get_with(root, element, |id| {
            let prefix = u32::from_be_bytes(id.as_bytes()[..4].try_into().expect("fixed prefix"));
            let index = prefix as usize % nodes.len();
            let slot = &mut nodes[index];
            if let Some((cached_id, node)) = slot
                && *cached_id == id
            {
                self.charge_read()?;
                return Ok(node.clone());
            }
            let node = tree::Node::decode(&self.get(id)?)?;
            *slot = Some((id, node.clone()));
            Ok(node)
        })
    }

    fn charge_read(&mut self) -> Result<()> {
        self.remaining = self
            .remaining
            .checked_sub(1)
            .ok_or(Error::Limit("draft replay object reads"))?;
        if let Some((budget, _)) = &self.bounds {
            budget.fetch(0)?;
        }
        Ok(())
    }
}
impl<T: ReadableTable<&'static [u8], &'static [u8]>> Objects for NativeObjects<T> {
    fn get(&mut self, id: ContentId) -> Result<Vec<u8>> {
        self.charge_read()?;
        let guard = self
            .table
            .get(id.as_bytes().as_slice())?
            .ok_or(Error::Missing(id))?;
        let bytes = guard.value();
        if bytes.get(..3) != Some(codec::MAGIC.as_slice()) {
            return Err(Error::Integrity(
                "unsupported structural object profile".into(),
            ));
        }
        let limit = match bytes.get(3).copied() {
            Some(codec::NODE) => MAX_NODE_BYTES,
            Some(codec::REVISION) => MAX_REVISION_BYTES,
            Some(codec::MERGE_REVISION) => crate::revision::MAX_MERGE_REVISION_BYTES,
            _ => return Err(Error::Integrity("unexpected structural object kind".into())),
        };
        if bytes.len() > limit {
            return Err(Error::Integrity(
                "stored structural object exceeds its fixed encoded size".into(),
            ));
        }
        if let Some((budget, cap)) = &self.bounds {
            if bytes.len() as u64 > *cap {
                return Err(Error::Limit("retained model object bytes"));
            }
            budget.immutable_bytes(bytes.len() as u64)?;
        }
        if ContentId::hash(bytes) != id {
            return Err(Error::Integrity(format!("content hash mismatch: {id}")));
        }
        Ok(bytes.to_vec())
    }
    fn put(&mut self, _: &[u8]) -> Result<ContentId> {
        Err(Error::Invalid("read-only draft inspection".into()))
    }
}
pub(crate) enum DraftProof<'a> {
    Local,
    Writer(&'a WriterBudget, u64),
    Cooperative(&'a dyn Fn() -> Result<()>),
}

struct Overlay<'a, T> {
    checkpoint: Option<&'a dyn Fn() -> Result<()>>,
    native: NativeObjects<T>,
    objects: BTreeMap<ContentId, Vec<u8>>,
    remaining_reads: usize,
    remaining_puts: usize,
    remaining_bytes: usize,
    retained_charge: u64,
}
impl<T: ReadableTable<&'static [u8], &'static [u8]>> Objects for Overlay<'_, T> {
    fn get(&mut self, id: ContentId) -> Result<Vec<u8>> {
        self.checkpoint()?;
        if let Some((budget, _)) = &self.native.bounds {
            budget.delta_work(1)?;
        }
        self.remaining_reads = self
            .remaining_reads
            .checked_sub(1)
            .ok_or(Error::Limit("draft replay work"))?;
        match self.objects.get(&id) {
            Some(bytes) => {
                // A malformed inherited child may name a generated value blob.
                // Structural reads must reject it before cloning its payload.
                let structural = bytes.get(..3) == Some(codec::MAGIC.as_slice())
                    && match bytes.get(3).copied() {
                        Some(codec::NODE) => bytes.len() <= MAX_NODE_BYTES,
                        Some(codec::REVISION) => bytes.len() <= MAX_REVISION_BYTES,
                        Some(codec::MERGE_REVISION) => {
                            bytes.len() <= crate::revision::MAX_MERGE_REVISION_BYTES
                        }
                        _ => false,
                    };
                if !structural {
                    return Err(Error::Integrity(
                        "unexpected cached structural object".into(),
                    ));
                }
                Ok(bytes.clone())
            }
            None => self.native.get(id),
        }
    }
    fn put(&mut self, bytes: &[u8]) -> Result<ContentId> {
        self.checkpoint()?;
        self.remaining_puts = self
            .remaining_puts
            .checked_sub(1)
            .ok_or(Error::Limit("draft replay generated objects"))?;
        if let Some((budget, cap)) = &self.native.bounds {
            if bytes.len() as u64 > *cap {
                return Err(Error::Limit("retained model object bytes"));
            }
            budget.delta_work(1)?;
        }
        let id = ContentId::hash(bytes);
        if let Some(previous) = self.objects.get(&id) {
            if previous != bytes {
                return Err(Error::Integrity("draft replay content collision".into()));
            }
        } else {
            let charge = bytes
                .len()
                .checked_add(32)
                .ok_or(Error::Limit("draft replay scratch bytes"))?;
            self.remaining_bytes = self
                .remaining_bytes
                .checked_sub(charge)
                .ok_or(Error::Limit("draft replay scratch bytes"))?;
            if let Some((budget, _)) = &self.native.bounds {
                let charge = (charge as u64)
                    .checked_add(128)
                    .ok_or(Error::Limit("retained model scratch bytes"))?;
                budget.reserve(charge)?;
                self.retained_charge = self
                    .retained_charge
                    .checked_add(charge)
                    .ok_or(Error::Limit("retained model scratch bytes"))?;
            }
            self.objects.insert(id, bytes.to_vec());
        }
        Ok(id)
    }
}
impl<T: ReadableTable<&'static [u8], &'static [u8]>> Overlay<'_, T> {
    fn checkpoint(&self) -> Result<()> {
        self.checkpoint.map_or(Ok(()), |check| check())
    }

    fn verify_retained(
        &mut self,
        root: Option<ContentId>,
        values: BTreeSet<ContentId>,
    ) -> Result<()> {
        let mut pending: Vec<_> = values.into_iter().collect();
        pending.extend(root);
        let mut seen = BTreeSet::new();
        while let Some(id) = pending.pop() {
            self.checkpoint()?;
            if !seen.insert(id) {
                continue;
            }
            if let Some(expected) = self.objects.get(&id) {
                self.native.remaining = self
                    .native
                    .remaining
                    .checked_sub(1)
                    .ok_or(Error::Limit("draft replay retained objects"))?;
                if let Some((budget, _)) = &self.native.bounds {
                    budget.fetch(0)?;
                }
                let guard = self
                    .native
                    .table
                    .get(id.as_bytes().as_slice())?
                    .ok_or(Error::Missing(id))?;
                // Generated identities already hash these exact bounded bytes.
                // Compare borrowed native content without cloning value payloads.
                if let Some((budget, cap)) = &self.native.bounds {
                    if guard.value().len() as u64 > *cap {
                        return Err(Error::Limit("retained model object bytes"));
                    }
                    budget.immutable_bytes(guard.value().len() as u64)?;
                }
                if guard.value() != expected.as_slice() {
                    return Err(Error::Integrity(
                        "retained draft replay content mismatch".into(),
                    ));
                }
                if expected.get(3) == Some(&codec::NODE) {
                    let node = tree::Node::decode(expected)?;
                    for child in [node.left, node.right, Some(node.value)]
                        .into_iter()
                        .flatten()
                    {
                        if self.objects.contains_key(&child) {
                            pending.push(child);
                        }
                    }
                } else if expected.get(3) != Some(&codec::BLOB) {
                    return Err(Error::Integrity(
                        "unexpected generated draft replay kind".into(),
                    ));
                }
            } else if Some(id) == root {
                // A no-op request may keep an inherited root. Its opaque
                // descendants are outside this incremental transition proof.
                tree::Node::decode(&self.native.get(id)?)?;
            } else {
                return Err(Error::Integrity("missing generated replay content".into()));
            }
        }
        Ok(())
    }
}
fn same_project<T: ReadableTable<&'static str, &'static [u8]>>(
    table: &T,
    repository: &Repository,
) -> Result<()> {
    if table
        .get("project")?
        .is_none_or(|value| value.value() != repository.project.as_bytes())
    {
        return Err(Error::Integrity(
            "repository project identity changed".into(),
        ));
    }
    Ok(())
}
fn revision<T: ReadableTable<&'static [u8], &'static [u8]>>(
    store: &mut NativeObjects<T>,
    id: ContentId,
    repository: &Repository,
) -> Result<Revision> {
    let revision = Revision::decode(&store.get(id)?)?;
    if revision.project != repository.project {
        return Err(Error::Integrity("foreign project revision".into()));
    }
    Ok(revision)
}
fn revision_envelope<T: ReadableTable<&'static [u8], &'static [u8]>>(
    store: &mut NativeObjects<T>,
    id: ContentId,
    repository: &Repository,
    dag: bool,
) -> Result<crate::RevisionEnvelope> {
    let revision = crate::RevisionEnvelope::decode(&store.get(id)?)?;
    if revision.project() != repository.project || (revision.is_merge() && !dag) {
        return Err(Error::Integrity(
            "foreign or unsupported revision envelope".into(),
        ));
    }
    Ok(revision)
}
impl Repository {
    /// Decode a hash-verified immutable revision with its structural size cap
    /// checked before copying. All checks use one pinned read transaction.
    pub fn bounded_revision(&self, id: ContentId) -> Result<Revision> {
        let tx = self.db.begin_read()?;
        crate::schema::read_profile(&tx)?;
        same_project(&tx.open_table(META)?, self)?;
        let mut store = NativeObjects {
            table: tx.open_table(OBJECTS)?,
            remaining: 1,
            bounds: None,
        };
        revision(&mut store, id, self)
    }
    /// Read one opaque value, preserving present-empty versus absent. The raw
    /// value limit is checked before hashing or copying the stored payload.
    pub fn value_bounded(
        &self,
        revision_id: ContentId,
        element: ElementId,
        max_value_bytes: usize,
    ) -> Result<Option<Vec<u8>>> {
        let tx = self.db.begin_read()?;
        self.revision_values_at(&tx, revision_id, 1)?
            .value(element, max_value_bytes)
    }

    /// Read a prefix of requested IDs in their original order from one exact
    /// revision and pinned transaction. Absent and present-empty rows are
    /// distinct. Each occurrence charges its value bytes. An empty input or
    /// more than MAX_VALUE_PAGE_ROWS IDs is refused.
    ///
    /// A shorter page indicates that its next value exceeds the remaining
    /// byte allowance. Resume with the unconsumed suffix. If the first value
    /// exceeds the full allowance, return a limit error instead of an empty
    /// page. Payloads are size-checked before hashing and allocation.
    pub fn value_page_bounded(
        &self,
        revision_id: ContentId,
        elements: &[ElementId],
        max_value_bytes: usize,
    ) -> Result<Vec<SelectedValue>> {
        if !(1..=MAX_VALUE_PAGE_ROWS).contains(&elements.len()) {
            return Err(Error::Limit("bounded value page rows"));
        }
        let tx = self.db.begin_read()?;
        let mut values = self.revision_values_at(&tx, revision_id, elements.len())?;
        let mut remaining = max_value_bytes;
        let mut rows = Vec::with_capacity(elements.len());
        for &element in elements {
            let blob = values.blob(element)?;
            let value = match blob.map(|id| values.store.value(id, remaining)).transpose() {
                Err(Error::Limit(_)) if !rows.is_empty() => break,
                result => result?,
            };
            if let Some(value) = &value {
                remaining -= value.len();
            }
            rows.push(SelectedValue {
                element,
                blob,
                value,
            });
        }
        Ok(rows)
    }

    pub(crate) fn revision_values_at(
        &self,
        tx: &redb::ReadTransaction,
        revision_id: ContentId,
        points: usize,
    ) -> Result<RevisionValues> {
        self.open_revision_values(tx, revision_id, points, true)
    }

    pub(crate) fn revision_value_pair_at(
        &self,
        tx: &redb::ReadTransaction,
        [before, after]: [ContentId; 2],
        points: usize,
    ) -> Result<RevisionValuePair> {
        Ok(RevisionValuePair {
            before: self.open_revision_values(tx, before, points, true)?,
            after: self.open_revision_values(tx, after, points, false)?,
        })
    }

    fn open_revision_values(
        &self,
        tx: &redb::ReadTransaction,
        revision_id: ContentId,
        points: usize,
        cache_nodes: bool,
    ) -> Result<RevisionValues> {
        let profile = crate::schema::read_profile(tx)?;
        same_project(&tx.open_table(META)?, self)?;
        let remaining = points
            .checked_mul(tree::MAX_DEPTH + 1)
            .and_then(|count| count.checked_add(1))
            .ok_or(Error::Limit("bounded revision point reads"))?;
        let mut store = NativeObjects {
            table: tx.open_table(OBJECTS)?,
            remaining,
            bounds: None,
        };
        let revision = revision_envelope(&mut store, revision_id, self, profile.has_dag())?;
        let mut nodes = Vec::new();
        if cache_nodes && points > 1 {
            let slots = points.min(32) * 4;
            nodes
                .try_reserve_exact(slots)
                .map_err(|_| Error::Limit("revision point cache allocation"))?;
            nodes.resize_with(slots, || None);
        }
        Ok(RevisionValues {
            root: revision.root(),
            store,
            nodes,
        })
    }
    /// Verify that a retained draft revision is the exact result of this
    /// request, including preconditions and the resulting immutable root.
    ///
    /// This requires the local-draft profile. It reads one pinned snapshot and
    /// replays into memory only. Work and transient canonical bytes are bounded
    /// by the actual change count, payload bytes and persistent-tree depth.
    /// Generated live outputs and replacement blobs must exist with exact bytes.
    /// Untouched inherited subtrees are not exhaustively scanned; complete
    /// retained closure requires separate snapshot/history verification.
    /// These are not total process RSS or wall-clock limits. No branch/receipt,
    /// cache, authentication or filesystem write is performed.
    pub fn verify_draft_revision(
        &self,
        revision_id: ContentId,
        request: &CommitRequest,
        limits: Limits,
    ) -> Result<()> {
        let fingerprint =
            ContentId::hash(&crate::draft::request_bytes(self.project, request, limits)?);
        self.verify_model_revision(revision_id, request.into(), fingerprint, None, limits)
    }
    /// Independently reconstruct the first-parent result of an exact merge request.
    /// All ordered parent IDs are bound; selected full closure is a separate proof.
    pub fn verify_merge_revision(
        &self,
        revision_id: ContentId,
        request: &crate::MergeCommitRequest,
        limits: Limits,
    ) -> Result<()> {
        let fingerprint = ContentId::hash(&crate::merge_commit::request_bytes(
            self.project,
            request,
            limits,
        )?);
        self.verify_model_revision(
            revision_id,
            request.into(),
            fingerprint,
            Some(&request.additional_parents),
            limits,
        )
    }
    fn verify_model_revision(
        &self,
        revision_id: ContentId,
        request: crate::merge_commit::ModelRequest<'_>,
        fingerprint: ContentId,
        additional: Option<&[ContentId]>,
        _limits: Limits,
    ) -> Result<()> {
        let tx = self.db.begin_read()?;
        self.verify_model_revision_at(
            &tx,
            revision_id,
            request,
            fingerprint,
            additional,
            DraftProof::Local,
        )
    }

    pub(crate) fn verify_model_revision_at(
        &self,
        tx: &redb::ReadTransaction,
        revision_id: ContentId,
        request: crate::merge_commit::ModelRequest<'_>,
        fingerprint: ContentId,
        additional: Option<&[ContentId]>,
        proof: DraftProof<'_>,
    ) -> Result<()> {
        let (bounds, checkpoint) = match proof {
            DraftProof::Local => (None, None),
            DraftProof::Writer(budget, cap) => (Some((budget, cap)), None),
            DraftProof::Cooperative(check) => (None, Some(check)),
        };
        if let Some(check) = checkpoint {
            check()?;
        }
        let profile = crate::schema::read_profile(tx)?;
        if profile.base() != crate::schema::Profile::Draft
            || (additional.is_some() && !profile.has_dag())
        {
            return Err(Error::Invalid(
                "draft replay requires matching local draft capability".into(),
            ));
        }
        same_project(&tx.open_table(META)?, self)?;
        // Ordinary paths and generated output are bounded by changes * depth.
        // Resulting-depth proofs may additionally scan displaced subtrees. Give
        // those reads a separate allowance without widening puts or scratch.
        let work = request
            .changes
            .len()
            .checked_mul(tree::MAX_DEPTH + 1)
            .and_then(|n| n.checked_mul(8))
            .and_then(|n| n.checked_add(2))
            .ok_or(Error::Limit("draft replay work"))?;
        let read_work = work
            .checked_add(tree::DEFAULT_MAX_SHAPE_READS)
            .ok_or(Error::Limit("draft replay read work"))?;
        let base_charge = (request.changes.len() as u64)
            .checked_mul(128)
            .and_then(|n| n.checked_add(16 << 10))
            .ok_or(Error::Limit("retained model scratch bytes"))?;
        if let Some((budget, _)) = bounds {
            budget.reserve(base_charge)?;
        }
        let mut shape_budget = tree::EditBudget::default();
        let mut native = NativeObjects {
            table: tx.open_table(OBJECTS)?,
            remaining: read_work,
            bounds: bounds.map(|(budget, cap)| (budget.clone(), cap)),
        };
        let actual = revision_envelope(&mut native, revision_id, self, profile.has_dag())?;
        if actual.transaction() != request.transaction
            || actual.first_parent() != request.expected_head
            || actual.request() != fingerprint
            || actual.message() != request.message
            || actual.is_merge() != additional.is_some()
            || additional.is_some_and(|parents| actual.additional_parents() != parents)
        {
            return Err(Error::Integrity(
                "draft request does not match revision context".into(),
            ));
        }
        let parent_root = request
            .expected_head
            .map(|id| {
                revision_envelope(&mut native, id, self, profile.has_dag())
                    .map(|revision| revision.root())
            })
            .transpose()?
            .flatten();
        let mut value_bytes = 0usize;
        for change in request.changes {
            if let Some(value) = &change.value {
                value_bytes = value_bytes
                    .checked_add(value.len())
                    .and_then(|n| n.checked_add(36))
                    .ok_or(Error::Limit("draft replay scratch bytes"))?;
            }
        }
        let scratch = work
            .checked_mul(MAX_NODE_BYTES + 32)
            .and_then(|n| n.checked_add(value_bytes))
            .ok_or(Error::Limit("draft replay scratch bytes"))?;
        let mut store = Overlay {
            checkpoint,
            native,
            objects: BTreeMap::new(),
            remaining_reads: read_work,
            remaining_puts: work,
            remaining_bytes: scratch,
            retained_charge: 0,
        };
        for change in request.changes {
            if tree::get(&mut store, parent_root, change.element)? != change.expected {
                return Err(Error::Precondition(change.element.to_string()));
            }
        }
        let mut changes: Vec<_> = request.changes.iter().collect();
        changes.sort_unstable_by_key(|change| change.element);
        let mut root = parent_root;
        let empty = root.is_none();
        let mut initial = Vec::new();
        let mut new_values = BTreeSet::new();
        for change in changes {
            let value = change
                .value
                .as_ref()
                .map(|value| {
                    let charge = value.len() as u64 + 4;
                    if let Some((budget, cap)) = bounds {
                        if charge > cap {
                            return Err(Error::Limit("retained model object bytes"));
                        }
                        budget.reserve(charge)?;
                    }
                    let mut bytes = codec::header(codec::BLOB);
                    bytes.extend_from_slice(value);
                    let result = store.put(&bytes);
                    drop(bytes);
                    if let Some((budget, _)) = bounds {
                        budget.release(charge)?;
                    }
                    result
                })
                .transpose()?;
            if let Some(value) = value {
                new_values.insert(value);
            }
            if empty {
                if let Some(value) = value {
                    initial.push((change.element, value));
                }
            } else {
                root = tree::set_with_budget(
                    &mut store,
                    root,
                    change.element,
                    value,
                    &mut shape_budget,
                )?;
            }
        }
        if empty {
            root = tree::build(&mut store, &initial)?;
        }
        if root != actual.root() {
            return Err(Error::Integrity("draft replay result root mismatch".into()));
        }
        store.verify_retained(root, new_values)?;
        let retained = store.retained_charge;
        drop(store);
        if let Some((budget, _)) = bounds {
            budget.release(retained)?;
            budget.release(base_charge)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Change, ProjectId, TransactionId};
    fn key(value: u128) -> ElementId {
        ElementId::from_bytes(value.to_be_bytes())
    }
    fn request(transaction: u8, parent: Option<ContentId>, changes: Vec<Change>) -> CommitRequest {
        CommitRequest {
            branch: "main".into(),
            transaction: TransactionId::from_bytes([transaction; 16]),
            expected_head: parent,
            changes,
            message: "Exact draft replay".into(),
        }
    }
    fn change(element: u128, old: Option<&[u8]>, value: Option<&[u8]>) -> Change {
        Change {
            element: key(element),
            expected: old.map(Repository::blob_id),
            value: value.map(<[u8]>::to_vec),
        }
    }
    fn fixture() -> (tempfile::TempDir, Repository, CommitRequest, ContentId) {
        let directory = tempfile::tempdir().unwrap();
        let repository = Repository::create(
            directory.path().join("model"),
            ProjectId::from_bytes([1; 16]),
        )
        .unwrap();
        let request = request(
            1,
            None,
            vec![
                change(2, None, Some(b"two")),
                change(1, None, Some(b"")),
                change(3, None, Some(b"three")),
            ],
        );
        let revision = repository.commit(&request).unwrap().revision;
        (directory, repository, request, revision)
    }
    fn store_revision(repository: &Repository, revision: &Revision) -> ContentId {
        let bytes = revision.encode();
        let id = ContentId::hash(&bytes);
        let tx = repository.db.begin_write().unwrap();
        tx.open_table(OBJECTS)
            .unwrap()
            .insert(id.as_bytes().as_slice(), bytes.as_slice())
            .unwrap();
        tx.commit().unwrap();
        id
    }
    fn inventory(repository: &Repository) -> Vec<(Vec<u8>, Vec<u8>)> {
        let tx = repository.db.begin_read().unwrap();
        tx.open_table(OBJECTS)
            .unwrap()
            .iter()
            .unwrap()
            .map(|row| {
                let (key, value) = row.unwrap();
                (key.value().to_vec(), value.value().to_vec())
            })
            .collect()
    }
    #[test]
    fn grouped_draft_keeps_exact_receipts_and_recovers_with_its_final_nodes() {
        let (directory, repository, _, before) = fixture();
        let replacements = request(
            7,
            Some(before),
            vec![
                change(3, Some(b"three"), Some(b"third")),
                change(1, Some(b""), Some(b"")),
                change(2, Some(b"two"), Some(b"second")),
            ],
        );
        let after = repository.commit(&replacements).unwrap().revision;
        repository
            .verify_draft_revision(after, &replacements, Limits::default())
            .unwrap();
        let latest = repository
            .commit(&request(
                8,
                Some(after),
                vec![change(1, Some(b""), Some(b"later"))],
            ))
            .unwrap()
            .revision;
        drop(repository);

        let (replica, _) = Repository::recover_completed_storage(
            directory.path().join("model"),
            directory.path().join("recovered"),
            crate::RecoveryLimits::default(),
        )
        .unwrap();
        let receipt = replica.commit(&replacements).unwrap();
        assert!(receipt.replayed);
        assert_eq!(receipt.revision, after);
        assert_eq!(replica.head("main").unwrap(), Some(latest));
        replica
            .verify_draft_revision(after, &replacements, Limits::default())
            .unwrap();
        assert_eq!(
            replica.value(after, key(2)).unwrap(),
            Some(b"second".to_vec())
        );
        assert_eq!(
            replica.value(before, key(2)).unwrap(),
            Some(b"two".to_vec())
        );
    }

    #[test]
    fn exact_initial_bulk_sparse_delete_and_empty_model_replay_without_writes() {
        let (_directory, repository, first, revision) = fixture();
        let before = inventory(&repository);
        repository
            .verify_draft_revision(revision, &first, Limits::default())
            .unwrap();
        assert_eq!(inventory(&repository), before);
        let next = request(
            2,
            Some(revision),
            vec![
                change(2, Some(b"two"), None),
                change(1, Some(b""), Some(b"updated")),
            ],
        );
        let second = repository.commit(&next).unwrap().revision;
        repository
            .verify_draft_revision(second, &next, Limits::default())
            .unwrap();
        let delete = request(
            3,
            Some(second),
            vec![
                change(1, Some(b"updated"), None),
                change(3, Some(b"three"), None),
            ],
        );
        let empty = repository.commit(&delete).unwrap().revision;
        repository
            .verify_draft_revision(empty, &delete, Limits::default())
            .unwrap();
        assert!(repository.bounded_revision(empty).unwrap().root.is_none());
        assert_eq!(
            repository.value_bounded(revision, key(1), 0).unwrap(),
            Some(vec![])
        );
        assert_eq!(
            repository.value_bounded(revision, key(99), 0).unwrap(),
            None
        );
        assert_eq!(
            repository.value_bounded(second, key(1), 7).unwrap(),
            Some(b"updated".to_vec())
        );
    }
    #[test]
    fn coherent_result_root_forgery_with_exact_request_fingerprint_is_rejected() {
        let (_directory, repository, _first, revision) = fixture();
        let next = request(
            2,
            Some(revision),
            vec![change(2, Some(b"two"), Some(b"changed"))],
        );
        let correct = repository.commit(&next).unwrap().revision;
        let mut forged = repository.bounded_revision(correct).unwrap();
        forged.root = repository.bounded_revision(revision).unwrap().root;
        let forged = store_revision(&repository, &forged);
        assert!(matches!(
            repository.verify_draft_revision(forged, &next, Limits::default()),
            Err(Error::Integrity(_))
        ));
        // Generic content verification still sees a valid old model root; the
        // transition check is what binds it to the claimed request.
        assert_eq!(
            repository.value_bounded(forged, key(2), 64).unwrap(),
            Some(b"two".to_vec())
        );
        repository
            .verify_draft_revision(correct, &next, Limits::default())
            .unwrap();
    }
    #[test]
    fn request_context_and_false_preconditions_cannot_be_forged() {
        let (_directory, repository, first, revision) = fixture();
        let mut wrong = first.clone();
        wrong.message.push('!');
        assert!(
            repository
                .verify_draft_revision(revision, &wrong, Limits::default())
                .is_err()
        );
        let mut foreign = repository.bounded_revision(revision).unwrap();
        foreign.project = ProjectId::from_bytes([2; 16]);
        let foreign = store_revision(&repository, &foreign);
        assert!(repository.bounded_revision(foreign).is_err());
        assert!(
            repository
                .verify_draft_revision(foreign, &first, Limits::default())
                .is_err()
        );
        let invalid = request(2, Some(revision), vec![change(2, None, Some(b"changed"))]);
        let mut claimed = repository.bounded_revision(revision).unwrap();
        claimed.transaction = invalid.transaction;
        claimed.parent = invalid.expected_head;
        claimed.message = invalid.message.clone();
        claimed.request = ContentId::hash(
            &crate::draft::request_bytes(repository.project(), &invalid, Limits::default())
                .unwrap(),
        );
        let claimed = store_revision(&repository, &claimed);
        assert!(matches!(
            repository.verify_draft_revision(claimed, &invalid, Limits::default()),
            Err(Error::Precondition(_))
        ));
    }
    #[test]
    fn request_and_stored_object_caps_are_enforced_before_delivery() {
        let (_directory, repository, first, revision) = fixture();
        for limits in [
            Limits {
                max_changes: 2,
                ..Limits::default()
            },
            Limits {
                max_value_bytes: 2,
                ..Limits::default()
            },
            Limits {
                max_commit_bytes: 2,
                ..Limits::default()
            },
        ] {
            assert!(matches!(
                repository.verify_draft_revision(revision, &first, limits),
                Err(Error::Limit(_))
            ));
        }
        assert!(matches!(
            repository.value_bounded(revision, key(2), 2),
            Err(Error::Limit(_))
        ));
        let mut oversized = codec::header(codec::REVISION);
        oversized.extend(vec![0; MAX_REVISION_BYTES]);
        let id = ContentId::hash(&oversized);
        let tx = repository.db.begin_write().unwrap();
        tx.open_table(OBJECTS)
            .unwrap()
            .insert(id.as_bytes().as_slice(), oversized.as_slice())
            .unwrap();
        tx.commit().unwrap();
        assert!(matches!(
            repository.bounded_revision(id),
            Err(Error::Integrity(_))
        ));
        assert!(matches!(
            repository.verify_draft_revision(id, &first, Limits::default()),
            Err(Error::Integrity(_))
        ));
    }
    #[test]
    fn oversized_retained_structures_are_integrity_failures_not_caller_limits() {
        for revision_object in [false, true] {
            let (_directory, repository, first, revision) = fixture();
            // A caller's smaller payload allowance does not imply corruption;
            // the same immutable value remains readable with sufficient room.
            assert!(matches!(
                repository.value_bounded(revision, key(2), 2),
                Err(Error::Limit("bounded value bytes"))
            ));
            assert_eq!(
                repository.value_bounded(revision, key(2), 3).unwrap(),
                Some(b"two".to_vec())
            );
            let root = repository.bounded_revision(revision).unwrap().root.unwrap();
            let (id, kind, cap) = if revision_object {
                (revision, codec::REVISION, MAX_REVISION_BYTES)
            } else {
                (root, codec::NODE, MAX_NODE_BYTES)
            };
            let mut oversized = codec::header(kind);
            oversized.resize(cap + 1, 0);
            assert_ne!(ContentId::hash(&oversized), id);
            // Replace an actual previously valid immutable object under its old
            // identity. Fixed structural bounds reject it before hashing or
            // copying, but this is stored corruption, not a caller work quota.
            let tx = repository.db.begin_write().unwrap();
            tx.open_table(OBJECTS)
                .unwrap()
                .insert(id.as_bytes().as_slice(), oversized.as_slice())
                .unwrap();
            tx.commit().unwrap();
            assert!(matches!(
                repository.value_bounded(revision, key(2), 64),
                Err(Error::Integrity(_))
            ));
            assert!(matches!(
                repository.verify_draft_revision(revision, &first, Limits::default()),
                Err(Error::Integrity(_))
            ));
            if revision_object {
                assert!(matches!(
                    repository.bounded_revision(revision),
                    Err(Error::Integrity(_))
                ));
            }
        }
    }
    #[test]
    fn missing_corrupt_and_wrong_kind_content_fail_without_model_changes() {
        let (_directory, repository, first, revision) = fixture();
        assert!(matches!(
            repository.bounded_revision(ContentId::from_bytes([99; 32])),
            Err(Error::Missing(_))
        ));
        let root = repository.bounded_revision(revision).unwrap().root.unwrap();
        let tx = repository.db.begin_write().unwrap();
        tx.open_table(OBJECTS)
            .unwrap()
            .insert(
                root.as_bytes().as_slice(),
                codec::header(codec::BLOB).as_slice(),
            )
            .unwrap();
        tx.commit().unwrap();
        assert!(
            repository
                .verify_draft_revision(revision, &first, Limits::default())
                .is_err()
        );
        assert!(repository.value_bounded(revision, key(2), 64).is_err());
        assert_eq!(repository.head("main").unwrap(), Some(revision));
    }
    #[test]
    fn missing_generated_result_node_or_value_is_not_recreated_as_valid_evidence() {
        for remove_blob in [false, true] {
            let (_directory, repository, _first, revision) = fixture();
            let next = request(
                2,
                Some(revision),
                vec![change(2, Some(b"two"), Some(b"changed"))],
            );
            let result = repository.commit(&next).unwrap().revision;
            let missing = if remove_blob {
                Repository::blob_id(b"changed")
            } else {
                repository.bounded_revision(result).unwrap().root.unwrap()
            };
            let tx = repository.db.begin_write().unwrap();
            tx.open_table(OBJECTS)
                .unwrap()
                .remove(missing.as_bytes().as_slice())
                .unwrap();
            tx.commit().unwrap();
            assert!(matches!(
                repository.verify_draft_revision(result, &next, Limits::default()),
                Err(Error::Missing(_))
            ));
        }
    }
    #[test]
    fn corrupt_generated_child_and_noop_value_are_detected() {
        let (_directory, repository, first, revision) = fixture();
        let root = repository.bounded_revision(revision).unwrap().root.unwrap();
        let tx = repository.db.begin_read().unwrap();
        let table = tx.open_table(OBJECTS).unwrap();
        let node = tree::Node::decode(
            table
                .get(root.as_bytes().as_slice())
                .unwrap()
                .unwrap()
                .value(),
        )
        .unwrap();
        let child = node.left.or(node.right).unwrap();
        drop(table);
        drop(tx);
        let tx = repository.db.begin_write().unwrap();
        tx.open_table(OBJECTS)
            .unwrap()
            .insert(
                child.as_bytes().as_slice(),
                codec::header(codec::BLOB).as_slice(),
            )
            .unwrap();
        tx.commit().unwrap();
        assert!(
            repository
                .verify_draft_revision(revision, &first, Limits::default())
                .is_err()
        );
        let (_directory, repository, _first, revision) = fixture();
        let noop = request(
            2,
            Some(revision),
            vec![change(2, Some(b"two"), Some(b"two"))],
        );
        let result = repository.commit(&noop).unwrap().revision;
        let tx = repository.db.begin_write().unwrap();
        tx.open_table(OBJECTS)
            .unwrap()
            .remove(Repository::blob_id(b"two").as_bytes().as_slice())
            .unwrap();
        tx.commit().unwrap();
        assert!(matches!(
            repository.verify_draft_revision(result, &noop, Limits::default()),
            Err(Error::Missing(_))
        ));
    }
    #[test]
    fn retained_replay_checks_deadline_during_reconstruction() {
        let (_directory, repository, request, revision) = fixture();
        let fingerprint = repository.bounded_revision(revision).unwrap().request;
        let tx = repository.db.begin_read().unwrap();
        let checks = std::cell::Cell::new(0);
        let check = || {
            checks.set(checks.get() + 1);
            if checks.get() == 3 {
                return Err(Error::Limit("test replay deadline"));
            }
            Ok(())
        };
        assert!(matches!(
            repository.verify_model_revision_at(
                &tx,
                revision,
                (&request).into(),
                fingerprint,
                None,
                DraftProof::Cooperative(&check),
            ),
            Err(Error::Limit("test replay deadline"))
        ));
        assert_eq!(checks.get(), 3);
    }

    #[test]
    fn cached_payload_is_not_cloned_as_a_structural_node() {
        let (_directory, repository, _first, _revision) = fixture();
        let tx = repository.db.begin_read().unwrap();
        let mut overlay = Overlay {
            checkpoint: None,
            native: NativeObjects {
                table: tx.open_table(OBJECTS).unwrap(),
                remaining: 1,
                bounds: None,
            },
            objects: BTreeMap::new(),
            remaining_reads: 1,
            remaining_puts: 1,
            remaining_bytes: 2048,
            retained_charge: 0,
        };
        let bytes = [codec::header(codec::BLOB), vec![7; 1024]].concat();
        let id = overlay.put(&bytes).unwrap();
        assert!(matches!(overlay.get(id), Err(Error::Integrity(_))));
    }
}
