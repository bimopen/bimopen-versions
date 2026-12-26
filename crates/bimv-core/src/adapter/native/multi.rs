// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Complete comparison endpoint opening in one native read.
//!
//! Large verified subtrees may share a bounded summary inside this read.
//! Each occurrence still checks its placement and pays its logical byte and
//! record charges. Nothing from this cache survives the pinned snapshot.
use super::{
    AdapterDeclaration, ContentId, ElementId, Error, LocalDraftCapabilities, NativeRecordSnapshot,
    OperationContext, Repository, Result, SnapshotSummary, add, codec, envelope_cap, invalid,
    size_of,
};
use crate::{
    ProjectId, merge_store,
    repository::{META, OBJECTS},
    revision::MAX_MERGE_REVISION_BYTES,
    schema,
    tree::{self, Node},
};
use redb::ReadOnlyTable;

const CACHE_SLOTS: usize = 32 * 1024;
const CACHE_MIN_RECORDS: usize = 128;

#[derive(Clone, Copy, Default)]
struct Totals {
    records: usize,
    namespace: usize,
    key: usize,
    value: usize,
    input: usize,
    metadata: usize,
}

impl Totals {
    fn combined(self, rhs: Self) -> Result<Self> {
        Ok(Self {
            records: add(self.records, rhs.records)?,
            namespace: add(self.namespace, rhs.namespace)?,
            key: add(self.key, rhs.key)?,
            value: add(self.value, rhs.value)?,
            input: add(self.input, rhs.input)?,
            metadata: add(self.metadata, rhs.metadata)?,
        })
    }

    fn charge(self, cx: &mut OperationContext<'_>) -> Result<()> {
        cx.charge_input(self.input)?;
        cx.charge_metadata(self.metadata)?;
        cx.charge_record_totals(self.records, self.namespace, self.key, self.value)
    }

    fn snapshot(self) -> Result<SnapshotSummary> {
        Ok(SnapshotSummary {
            records: self.records,
            record_bytes: add(self.namespace, add(self.key, self.value)?)?,
        })
    }
}

#[derive(Clone, Copy)]
struct Subtree {
    root: ElementId,
    min: ElementId,
    max: ElementId,
    height: usize,
    totals: Totals,
    manifest: bool,
}

#[derive(Clone, Copy)]
struct Slot {
    id: ContentId,
    tree: Subtree,
}

struct Cache {
    slots: usize,
    entries: Vec<Option<Slot>>,
}

impl Cache {
    fn index(&self, id: ContentId) -> Option<usize> {
        // The key is already a SHA-256 digest. A collision only loses a
        // reusable summary. Lookup still requires the full content identity.
        if self.entries.is_empty() {
            return None;
        }
        let prefix = u32::from_be_bytes(id.as_bytes()[..4].try_into().expect("fixed prefix"));
        Some(prefix as usize % self.entries.len())
    }

    fn get(&self, id: ContentId) -> Option<Subtree> {
        self.entries[self.index(id)?]
            .filter(|slot| slot.id == id)
            .map(|slot| slot.tree)
    }

    fn remember(&mut self, id: ContentId, tree: Subtree) -> Result<()> {
        if tree.totals.records < CACHE_MIN_RECORDS || self.slots == 0 {
            return Ok(());
        }
        if self.entries.is_empty() {
            self.entries
                .try_reserve_exact(self.slots)
                .map_err(|_| Error::Limit("merge opening cache allocation"))?;
            self.entries.resize(self.slots, None);
        }
        if let Some(index) = self.index(id)
            && self.entries[index]
                .is_none_or(|slot| tree.totals.records >= slot.tree.totals.records)
        {
            self.entries[index] = Some(Slot { id, tree });
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Default)]
struct Placement {
    lower: Option<ElementId>,
    upper: Option<ElementId>,
    parent: Option<tree::Rank>,
    depth: usize,
}

impl Placement {
    fn check(self, rank: tree::Rank, min: ElementId, max: ElementId, height: usize) -> Result<()> {
        if self.depth + height > tree::MAX_DEPTH {
            return Err(Error::Limit("persistent tree depth"));
        }
        if self.lower.is_some_and(|key| min <= key)
            || self.upper.is_some_and(|key| max >= key)
            || self.parent.is_some_and(|parent| parent >= rank)
        {
            return Err(Error::Integrity("invalid persistent tree order".into()));
        }
        Ok(())
    }
}

struct Scan<'a, 'clock> {
    objects: ReadOnlyTable<&'static [u8], &'static [u8]>,
    cx: &'a mut OperationContext<'clock>,
    cache: Cache,
    project: ProjectId,
    expected_declaration: Option<ContentId>,
    declaration: Option<(AdapterDeclaration, ContentId)>,
    manifest_key: ElementId,
    value_cap: usize,
}

impl Scan<'_, '_> {
    fn node(&mut self, id: ContentId) -> Result<Node> {
        self.cx.charge_work(tree::MAX_NODE_BYTES + 1)?;
        let row = self
            .objects
            .get(id.as_bytes().as_slice())?
            .ok_or(Error::Missing(id))?;
        let bytes = row.value();
        if bytes.len() > tree::MAX_NODE_BYTES {
            return Err(Error::Limit("record encoded object bytes"));
        }
        if ContentId::hash(bytes) != id {
            return Err(Error::Integrity(format!("content hash mismatch: {id}")));
        }
        Node::decode(bytes)
    }

    fn row(&mut self, element: ElementId, id: ContentId) -> Result<Totals> {
        let row = self
            .objects
            .get(id.as_bytes().as_slice())?
            .ok_or(Error::Missing(id))?;
        let bytes = row.value();
        let length = bytes.len().saturating_sub(4);
        if length > self.value_cap {
            return Err(Error::Limit("record value bytes"));
        }
        if length > self.cx.remaining_input_bytes() {
            return Err(Error::Limit("adapter input bytes"));
        }
        crate::codec::Reader::new(bytes, crate::codec::BLOB)?;
        self.cx.charge_work(bytes.len())?;
        if ContentId::hash(bytes) != id {
            return Err(Error::Integrity(format!("content hash mismatch: {id}")));
        }
        let value = &bytes[4..];
        if element == self.manifest_key {
            let declaration = codec::decode_declaration(value, self.cx)?;
            let digest = ContentId::hash(value);
            if declaration.project != self.project
                || self
                    .expected_declaration
                    .is_some_and(|expected| digest != expected)
                || self
                    .declaration
                    .as_ref()
                    .is_some_and(|(_, previous)| digest != *previous)
            {
                return Err(invalid("comparison adapter declaration differs"));
            }
            self.declaration = Some((declaration, digest));
            return Ok(Totals {
                input: value.len(),
                metadata: value.len(),
                ..Totals::default()
            });
        }
        let record = codec::decode_record(element, value, self.cx)?;
        Ok(Totals {
            records: 1,
            namespace: record.address.namespace.len(),
            key: record.address.key.len(),
            value: record.value.len(),
            input: value.len(),
            metadata: 0,
        })
    }

    fn subtree(
        &mut self,
        root: Option<ContentId>,
        placement: Placement,
    ) -> Result<Option<Subtree>> {
        let Some(id) = root else { return Ok(None) };
        if let Some(hit) = self.cache.get(id) {
            self.cx.charge_work(tree::MAX_NODE_BYTES + 1)?;
            placement.check(tree::rank(hit.root), hit.min, hit.max, hit.height)?;
            hit.totals.charge(self.cx)?;
            return Ok(Some(hit));
        }
        if placement.depth > tree::MAX_DEPTH {
            return Err(Error::Limit("persistent tree depth"));
        }
        let node = self.node(id)?;
        let rank = tree::rank(node.key);
        placement.check(rank, node.key, node.key, 0)?;
        let child = Placement {
            parent: Some(rank),
            depth: placement.depth + 1,
            ..placement
        };
        let left = self.subtree(
            node.left,
            Placement {
                upper: Some(node.key),
                ..child
            },
        )?;
        let mut totals = self.row(node.key, node.value)?;
        let right = self.subtree(
            node.right,
            Placement {
                lower: Some(node.key),
                ..child
            },
        )?;
        let mut summary = Subtree {
            root: node.key,
            min: node.key,
            max: node.key,
            height: 0,
            totals,
            manifest: node.key == self.manifest_key,
        };
        for subtree in [left, right].into_iter().flatten() {
            totals = totals.combined(subtree.totals)?;
            summary.height = summary.height.max(subtree.height + 1);
            summary.manifest |= subtree.manifest;
        }
        summary.totals = totals;
        summary.min = left.map_or(node.key, |tree| tree.min);
        summary.max = right.map_or(node.key, |tree| tree.max);
        self.cache.remember(id, summary)?;
        Ok(Some(summary))
    }

    fn revision(
        &mut self,
        revision: ContentId,
        has_dag: bool,
        checked_roots: &[Option<(ContentId, Totals)>],
    ) -> Result<(ContentId, Totals)> {
        self.cx.charge_work(MAX_MERGE_REVISION_BYTES + 1)?;
        let revision = merge_store::envelope(&self.objects, revision, has_dag)?;
        if revision.project() != self.project {
            return Err(Error::Integrity("foreign project revision".into()));
        }
        let root = revision
            .root()
            .ok_or_else(|| invalid("missing generic adapter declaration"))?;
        // A root verified in this read has the same declaration and placement.
        // Each endpoint still consumes its full logical input and record budgets.
        if let Some((_, totals)) = checked_roots.iter().flatten().find(|(id, _)| *id == root) {
            self.cx.charge_work(1)?;
            totals.charge(self.cx)?;
            return Ok((root, *totals));
        }
        let tree = self
            .subtree(Some(root), Placement::default())?
            .filter(|tree| tree.manifest)
            .ok_or_else(|| invalid("missing generic adapter declaration"))?;
        Ok((root, tree.totals))
    }
}

pub(super) fn open<'repo, const N: usize>(
    repository: &'repo Repository,
    project: ProjectId,
    revisions: [ContentId; N],
    expected_declaration: Option<ContentId>,
    capabilities: LocalDraftCapabilities,
    cx: &mut OperationContext<'_>,
) -> Result<[NativeRecordSnapshot<'repo>; N]> {
    repository.check_storage_health()?;
    let read = repository.db.begin_read()?;
    let profile = schema::read_profile(&read)?;
    capabilities.check(project, profile)?;
    if read
        .open_table(META)?
        .get("project")?
        .is_none_or(|row| row.value() != project.as_bytes())
    {
        return Err(Error::Integrity(
            "repository project identity changed".into(),
        ));
    }
    let slot = size_of::<Option<Slot>>();
    // A declaration may need temporary ownership during decoding. Keep
    // that allowance available, including for tight caller staging limits.
    let available = cx
        .remaining_staging_bytes()
        .saturating_sub(cx.remaining_metadata_bytes());
    let slots = (available / slot / 2).min(CACHE_SLOTS);
    let charge = slots * slot;
    cx.reserve_staging(charge)?;
    let result: Result<_> = (|| {
        let value_cap = envelope_cap(cx)?;
        let mut scan = Scan {
            objects: read.open_table(OBJECTS)?,
            cx,
            cache: Cache {
                slots,
                entries: Vec::new(),
            },
            project,
            expected_declaration,
            declaration: None,
            manifest_key: codec::manifest_id(),
            value_cap,
        };
        let mut summaries = [SnapshotSummary::default(); N];
        let mut checked_roots = [None; N];
        for (index, revision) in revisions.into_iter().enumerate() {
            let (root, totals) =
                scan.revision(revision, profile.has_dag(), &checked_roots[..index])?;
            summaries[index] = totals.snapshot()?;
            checked_roots[index] = Some((root, totals));
        }
        let declaration = scan
            .declaration
            .ok_or_else(|| invalid("missing generic adapter declaration"))?;
        Ok((summaries, declaration))
    })();
    cx.release_staging(charge)?;
    let (summaries, (declaration, declaration_id)) = result?;
    drop(read);
    repository.check_local_draft_capabilities(capabilities)?;
    repository.check_storage_health()?;
    cx.check()?;
    Ok(std::array::from_fn(|index| NativeRecordSnapshot {
        repository,
        revision: revisions[index],
        summary: summaries[index],
        declaration: declaration.clone(),
        declaration_id,
        capabilities,
        limits: cx.limits(),
        core_limits: repository.draft_limits(),
    }))
}
