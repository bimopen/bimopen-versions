// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
mod inventory_export;
use crate::{
    ContentId, ElementId, Error, ProjectId, Repository, Result, RevisionEnvelope, TransactionId,
};
use crate::{
    codec,
    repository::{META, OBJECTS, REFS, TRANSACTIONS, branch_name, read_head},
    revision::RevisionContent,
    tree::{self, Node},
};
use redb::{
    Database, Durability, ReadTransaction, ReadableTable, ReadableTableMetadata, TableDefinition,
};
use serde::Serialize;
use std::{
    collections::HashSet,
    time::{Duration, Instant},
};

/// Explicit work budgets for full inspection and snapshot transfer. These are
/// cooperative deadlines; they cannot interrupt an operating-system I/O call.
#[derive(Clone, Copy, Debug)]
pub struct MaintenanceLimits {
    pub max_objects: u64,
    pub max_branches: u64,
    pub max_transactions: u64,
    /// Aggregate typed rebase/event audit, shared across every event.
    pub rebase_audit: crate::RebaseAuditLimits,
    pub max_object_bytes: u64,
    pub max_resource_bytes: u64,
    pub max_descriptor_bytes: u64,
    /// Temporary keys and canonical content per realization replay, independent of retained bytes.
    pub max_scratch_bytes: u64,
    pub max_bytes: u64,
    pub max_pending_work: usize,
    /// Cache capacity in MiB for the disposable verification summary index.
    pub verification_cache_mib: u16,
    /// Additional resulting-depth node reads shared across one complete signed-history pass.
    /// Independent of the fixed per-request writer allowance and generated replay scratch.
    pub max_shape_reads: usize,
    /// Directed revision-parent edges across one complete inspection.
    pub max_revision_edges: u64,
    pub max_duration: Duration,
}
impl Default for MaintenanceLimits {
    fn default() -> Self {
        Self {
            max_objects: 10_000_000,
            max_branches: 100_000,
            max_transactions: 2_000_000,
            rebase_audit: crate::RebaseAuditLimits::default(),
            max_object_bytes: 16 * 1024 * 1024 + 4,
            max_resource_bytes: 16 * 1024 * 1024 + 128,
            max_descriptor_bytes: 32 * 1024 * 1024,
            max_scratch_bytes: 64 * 1024 * 1024,
            max_bytes: 4 * 1024 * 1024 * 1024,
            max_pending_work: 100_000,
            verification_cache_mib: Self::MIN_VERIFICATION_CACHE_MIB,
            max_shape_reads: tree::DEFAULT_MAX_SHAPE_READS,
            max_revision_edges: 16_000_000,
            max_duration: Duration::from_secs(600),
        }
    }
}
#[derive(Clone, Debug, Serialize)]
pub struct VerificationReport {
    pub project: ProjectId,
    pub objects: u64,
    pub blobs: u64,
    pub nodes: u64,
    pub revisions: u64,
    pub merge_revisions: u64,
    pub revision_parent_edges: u64,
    pub branches: u64,
    pub transactions: u64,
    pub ref_events: u64,
    /// Event key plus canonical value bytes; part of the shared maintenance bytes.
    pub ref_event_bytes: u64,
    pub ref_event_audit: crate::RebaseAuditReport,
    pub object_bytes: u64,
    pub authorities: u64,
    pub authority_controls: u64,
    pub retained_actions: u64,
    pub authority_bytes: u64,
    pub project_credentials: u64,
    pub enrollment_challenges: u64,
    /// Subset of authority bytes used by lifecycle indexes.
    pub credential_bytes: u64,
    pub realization_branches: u64,
    pub edit_descriptors: u64,
    pub edit_resources: u64,
    pub edit_realizations: u64,
    pub realization_transactions: u64,
    pub realization_bytes: u64,
}
impl MaintenanceLimits {
    pub const MIN_VERIFICATION_CACHE_MIB: u16 = 16;
    pub const MAX_VERIFICATION_CACHE_MIB: u16 = 256;

    pub(crate) fn deadline(&self, start: Instant) -> Result<()> {
        if start.elapsed() >= self.max_duration {
            return Err(Error::Limit("maintenance duration"));
        }
        Ok(())
    }
    pub(crate) fn counts(&self, objects: u64, branches: u64, transactions: u64) -> Result<()> {
        if objects > self.max_objects {
            return Err(Error::Limit("maintenance object count"));
        }
        if branches > self.max_branches {
            return Err(Error::Limit("maintenance branch count"));
        }
        if transactions > self.max_transactions {
            return Err(Error::Limit("maintenance transaction count"));
        }
        Ok(())
    }
}

const SUMMARIES: TableDefinition<&[u8], &[u8]> = TableDefinition::new("verified");
const NODE_SUMMARY_BYTES: usize = 51;
#[derive(Clone, Copy)]
struct Summary {
    kind: u8,
    key: ElementId,
    min: ElementId,
    max: ElementId,
    height: u16,
}
impl Summary {
    fn simple(kind: u8) -> Self {
        Self {
            kind,
            key: ElementId::from_bytes([0; 16]),
            min: ElementId::from_bytes([0; 16]),
            max: ElementId::from_bytes([0; 16]),
            height: 0,
        }
    }
    fn encode_node(self) -> [u8; NODE_SUMMARY_BYTES] {
        let mut b = [0; NODE_SUMMARY_BYTES];
        b[0] = self.kind;
        b[1..17].copy_from_slice(self.key.as_bytes());
        b[17..33].copy_from_slice(self.min.as_bytes());
        b[33..49].copy_from_slice(self.max.as_bytes());
        b[49..51].copy_from_slice(&self.height.to_be_bytes());
        b
    }
    fn decode(b: &[u8]) -> Result<Self> {
        if let [
            kind @ (codec::BLOB
            | codec::REVISION
            | codec::MERGE_REVISION
            | codec::PROJECT_REVISION
            | codec::PROJECT_DIRECTORY
            | codec::PROJECT_ARTIFACT),
        ] = b
        {
            return Ok(Self::simple(*kind));
        }
        if b.len() != NODE_SUMMARY_BYTES || b[0] != codec::NODE {
            return Err(Error::Integrity("invalid inspection summary".into()));
        }
        Ok(Self {
            kind: b[0],
            key: ElementId::from_bytes(b[1..17].try_into().expect("length checked")),
            min: ElementId::from_bytes(b[17..33].try_into().expect("length checked")),
            max: ElementId::from_bytes(b[33..49].try_into().expect("length checked")),
            height: u16::from_be_bytes(b[49..51].try_into().expect("length checked")),
        })
    }
}
enum Finish {
    Node(Node),
    Revision(u8),
    ProjectArtifact {
        record_root: ContentId,
        declaration: ContentId,
    },
}
#[derive(Clone, Copy)]
enum ExpectedKind {
    Exact(u8),
    RevisionFamily,
    InventoryRevisionFamily,
}
impl ExpectedKind {
    fn accepts(self, kind: u8) -> bool {
        match self {
            Self::Exact(value) => value == kind,
            Self::RevisionFamily => matches!(kind, codec::REVISION | codec::MERGE_REVISION),
            Self::InventoryRevisionFamily => matches!(
                kind,
                codec::REVISION | codec::MERGE_REVISION | codec::PROJECT_REVISION
            ),
        }
    }
}
enum Work {
    Enter(ContentId, Option<ExpectedKind>),
    Finish(ContentId, Finish),
}
struct InventoryInspectionClock(Instant);

impl crate::adapter::Clock for InventoryInspectionClock {
    fn now(&self) -> Duration {
        self.0.elapsed()
    }
}

type PinnedObjectTable = redb::ReadOnlyTable<&'static [u8], &'static [u8]>;

#[derive(Clone, Copy)]
enum InventoryVerification {
    Disabled,
    Committed,
    Staged(crate::project_directory::InventoryPackEndpoints),
}

impl InventoryVerification {
    fn accepts_inventory(self) -> bool {
        !matches!(self, Self::Disabled)
    }

    fn revision_family(self) -> ExpectedKind {
        if self.accepts_inventory() {
            ExpectedKind::InventoryRevisionFamily
        } else {
            ExpectedKind::RevisionFamily
        }
    }

    fn staged_endpoints(self) -> Option<crate::project_directory::InventoryPackEndpoints> {
        match self {
            Self::Staged(endpoints) => Some(endpoints),
            _ => None,
        }
    }
}

#[derive(Clone, Copy)]
struct StagedInventoryVerification {
    range: bool,
    endpoints: crate::project_directory::InventoryPackEndpoints,
    legacy_root: Option<ContentId>,
}

struct Inspector<'a, T> {
    objects: T,
    alternate_objects: Option<PinnedObjectTable>,
    inventory: InventoryVerification,
    range: bool,
    inventory_edges: u64,
    missing_inventory_root: Option<ContentId>,
    transactions: T,
    // Optional only in declared event formats; selected closures must enforce
    // the same namespace exclusion as complete-snapshot transaction scans.
    ref_events: Option<T>,
    source_ref_events: Option<&'a PinnedObjectTable>,
    summaries: redb::Table<'a, &'static [u8], &'static [u8]>,
    // Each active structural object owns a pending Finish item. The existing
    // pending-work limit bounds this set, including for long histories.
    active: HashSet<ContentId>,
    limits: MaintenanceLimits,
    start: Instant,
    report: VerificationReport,
    allow_merge: bool,
    selected: bool,
}
impl<T: ReadableTable<&'static [u8], &'static [u8]>> Inspector<'_, T> {
    fn object(&self, id: ContentId) -> Result<redb::AccessGuard<'_, &'static [u8]>> {
        let key = id.as_bytes().as_slice();
        match self.objects.get(key)? {
            Some(row) => Ok(row),
            None => self
                .alternate_objects
                .as_ref()
                .ok_or(Error::Missing(id))?
                .get(key)?
                .ok_or(Error::Missing(id)),
        }
    }

    fn charge_inventory_edges(&mut self, count: usize) -> Result<()> {
        self.inventory_edges = self
            .inventory_edges
            .checked_add(count as u64)
            .filter(|&count| count <= self.limits.max_revision_edges)
            .ok_or(Error::Limit("inventory inspection edges"))?;
        Ok(())
    }

    fn cached(&self, id: ContentId) -> Result<Option<Summary>> {
        self.summaries
            .get(id.as_bytes().as_slice())?
            .map(|v| Summary::decode(v.value()))
            .transpose()
    }
    fn summary(&self, id: ContentId, kind: u8) -> Result<Summary> {
        let value = self
            .cached(id)?
            .ok_or_else(|| Error::Integrity("missing inspection summary".into()))?;
        if value.kind != kind {
            return Err(Error::Integrity(
                "dependency references the wrong object kind".into(),
            ));
        }
        Ok(value)
    }
    fn save(&mut self, id: ContentId, summary: Summary) -> Result<()> {
        let key = id.as_bytes().as_slice();
        if summary.kind == codec::NODE {
            self.summaries
                .insert(key, summary.encode_node().as_slice())?;
        } else {
            self.summaries.insert(key, [summary.kind].as_slice())?;
        }
        Ok(())
    }
    fn begin_structural(&mut self, id: ContentId) -> Result<()> {
        self.active
            .try_reserve(1)
            .map_err(|_| Error::Limit("inspection active objects"))?;
        self.active.insert(id);
        Ok(())
    }
    fn finish_structural(&mut self, id: ContentId, summary: Summary) -> Result<()> {
        self.save(id, summary)?;
        self.active.remove(&id);
        Ok(())
    }
    fn summary_revision(&self, id: ContentId) -> Result<Summary> {
        let value = self
            .cached(id)?
            .ok_or_else(|| Error::Integrity("missing revision summary".into()))?;
        if !self.inventory.revision_family().accepts(value.kind)
            || (value.kind == codec::MERGE_REVISION && !self.allow_merge)
        {
            return Err(Error::Integrity(
                "dependency is not a declared revision family".into(),
            ));
        }
        Ok(value)
    }
    fn reserve_work(&self, current: usize, extra: usize) -> Result<()> {
        if current
            .checked_add(extra)
            .is_none_or(|next| next > self.limits.max_pending_work)
        {
            return Err(Error::Limit("inspection pending work"));
        }
        Ok(())
    }
    fn inspect(&mut self, id: ContentId, expected: Option<ExpectedKind>) -> Result<()> {
        self.reserve_work(0, 1)?;
        let mut work = vec![Work::Enter(id, expected)];
        while let Some(step) = work.pop() {
            self.limits.deadline(self.start)?;
            if work.len() > self.limits.max_pending_work {
                return Err(Error::Limit("inspection pending work"));
            }
            match step {
                Work::Enter(id, expected) => {
                    if let Some(summary) = self.cached(id)? {
                        if expected.is_some_and(|kind| !kind.accepts(summary.kind)) {
                            return Err(Error::Integrity(
                                "dependency references the wrong object kind".into(),
                            ));
                        }
                        continue;
                    }
                    if self.active.contains(&id) {
                        return Err(Error::Integrity("cyclic object dependency".into()));
                    }
                    let key = id.as_bytes().as_slice();
                    let row = match self.objects.get(key)? {
                        Some(row) => row,
                        None => self
                            .alternate_objects
                            .as_ref()
                            .ok_or(Error::Missing(id))?
                            .get(key)?
                            .ok_or(Error::Missing(id))?,
                    };
                    let bytes = row.value();
                    if bytes.len() as u64 > self.limits.max_object_bytes {
                        return Err(Error::Limit("inspection object bytes"));
                    }
                    if ContentId::hash(bytes) != id {
                        return Err(Error::Integrity(format!("content hash mismatch: {id}")));
                    }
                    if bytes.get(..3) != Some(codec::MAGIC.as_slice()) {
                        return Err(Error::Integrity("unsupported object profile".into()));
                    }
                    let kind = *bytes
                        .get(3)
                        .ok_or_else(|| Error::Integrity("truncated object".into()))?;
                    if expected.is_some_and(|want| !want.accepts(kind)) {
                        return Err(Error::Integrity(
                            "dependency references the wrong object kind".into(),
                        ));
                    }
                    if matches!(
                        kind,
                        codec::PROJECT_REVISION
                            | codec::PROJECT_DIRECTORY
                            | codec::PROJECT_ARTIFACT
                    ) && !self.inventory.accepts_inventory()
                    {
                        return Err(Error::Integrity(
                            "inventory inspection is not enabled".into(),
                        ));
                    }
                    if kind == codec::MERGE_REVISION && !self.allow_merge {
                        return Err(Error::Integrity(
                            "merge revision requires declared DAG capability".into(),
                        ));
                    }
                    let structural_cap = match kind {
                        codec::NODE => Some(118),
                        codec::REVISION => Some(crate::revision::MAX_LINEAR_REVISION_BYTES),
                        codec::MERGE_REVISION => Some(crate::revision::MAX_MERGE_REVISION_BYTES),
                        _ => None,
                    };
                    if structural_cap.is_some_and(|cap| bytes.len() > cap) {
                        return Err(Error::Integrity(
                            "oversized structural inspection object".into(),
                        ));
                    }
                    self.report.objects += 1;
                    self.report.object_bytes = self
                        .report
                        .object_bytes
                        .checked_add(bytes.len() as u64)
                        .ok_or(Error::Limit("inspection total bytes"))?;
                    self.limits.counts(
                        self.report.objects,
                        self.report.branches,
                        self.report.transactions,
                    )?;
                    if self.report.object_bytes > self.limits.max_bytes {
                        return Err(Error::Limit("inspection total bytes"));
                    }
                    match kind {
                        codec::BLOB => {
                            drop(row);
                            self.report.blobs += 1;
                            self.save(id, Summary::simple(codec::BLOB))?;
                        }
                        codec::NODE => {
                            let node = Node::decode(bytes)?;
                            drop(row);
                            self.report.nodes += 1;
                            let (value, left, right) = (node.value, node.left, node.right);
                            self.reserve_work(
                                work.len(),
                                2 + usize::from(left.is_some()) + usize::from(right.is_some()),
                            )?;
                            self.begin_structural(id)?;
                            work.push(Work::Finish(id, Finish::Node(node)));
                            if let Some(right) = right {
                                work.push(Work::Enter(
                                    right,
                                    Some(ExpectedKind::Exact(codec::NODE)),
                                ));
                            }
                            if let Some(left) = left {
                                work.push(Work::Enter(
                                    left,
                                    Some(ExpectedKind::Exact(codec::NODE)),
                                ));
                            }
                            work.push(Work::Enter(value, Some(ExpectedKind::Exact(codec::BLOB))));
                        }
                        codec::REVISION | codec::MERGE_REVISION => {
                            let revision = RevisionEnvelope::decode(bytes)?;
                            drop(row);
                            self.report.revisions += 1;
                            if revision.is_merge() {
                                self.report.merge_revisions += 1;
                            }
                            if self.selected {
                                self.report.transactions += 1;
                            }
                            self.limits.counts(
                                self.report.objects,
                                self.report.branches,
                                self.report.transactions,
                            )?;
                            if revision.project() != self.report.project {
                                return Err(Error::Integrity("foreign project revision".into()));
                            }
                            self.report.revision_parent_edges = self
                                .report
                                .revision_parent_edges
                                .checked_add(revision.parents().len() as u64)
                                .ok_or(Error::Limit("inspection revision parent edges"))?;
                            if self.report.revision_parent_edges > self.limits.max_revision_edges {
                                return Err(Error::Limit("inspection revision parent edges"));
                            }
                            if let Some(events) = &self.ref_events
                                && events
                                    .get(revision.transaction().as_bytes().as_slice())?
                                    .is_some()
                            {
                                return Err(Error::Integrity(
                                    "revision transaction belongs to a reference event".into(),
                                ));
                            }
                            if let Some(events) = self.source_ref_events
                                && events
                                    .get(revision.transaction().as_bytes().as_slice())?
                                    .is_some()
                            {
                                return Err(Error::Integrity(
                                    "source revision transaction belongs to a reference event"
                                        .into(),
                                ));
                            }
                            let receipt = self
                                .transactions
                                .get(revision.transaction().as_bytes().as_slice())?
                                .ok_or_else(|| {
                                    Error::Integrity("revision has no transaction receipt".into())
                                })?;
                            if receipt.value().len() != 64
                                || receipt.value()[..32] != revision.request().as_bytes()[..]
                                || receipt.value()[32..] != id.as_bytes()[..]
                            {
                                return Err(Error::Integrity(
                                    "revision and transaction receipt disagree".into(),
                                ));
                            }
                            drop(receipt);
                            let record_root = match revision.content() {
                                RevisionContent::Records(root) => root,
                                RevisionContent::Inventory(_) => {
                                    return Err(Error::Integrity(
                                        "project inventory requires a supported repository profile"
                                            .into(),
                                    ));
                                }
                            };
                            self.reserve_work(
                                work.len(),
                                1 + usize::from(record_root.is_some()) + revision.parents().len(),
                            )?;
                            self.begin_structural(id)?;
                            work.push(Work::Finish(id, Finish::Revision(kind)));
                            if let Some(root) = record_root {
                                work.push(Work::Enter(
                                    root,
                                    Some(ExpectedKind::Exact(codec::NODE)),
                                ));
                            }
                            for parent in revision.parents().iter().rev() {
                                work.push(Work::Enter(*parent, Some(ExpectedKind::RevisionFamily)));
                            }
                        }
                        codec::PROJECT_REVISION => {
                            let revision =
                                crate::revision::ProjectInventoryRevision::decode_stored(bytes)?;
                            drop(row);
                            if revision.project != self.report.project {
                                return Err(Error::Integrity("foreign project revision".into()));
                            }
                            if let Some(endpoints) = self.inventory.staged_endpoints()
                                && endpoints.head == id
                                && !self.range
                                && revision.parents.first() != Some(&endpoints.base)
                            {
                                return Err(Error::Integrity(
                                    "inventory pack base disagrees with head parent".into(),
                                ));
                            }
                            if revision.parents.len() > 1 {
                                if !self.allow_merge {
                                    return Err(Error::Integrity(
                                        "inventory merge requires declared DAG capability".into(),
                                    ));
                                }
                                self.report.merge_revisions += 1;
                            }
                            self.report.revisions += 1;
                            if self.selected {
                                self.report.transactions += 1;
                            }
                            self.limits.counts(
                                self.report.objects,
                                self.report.branches,
                                self.report.transactions,
                            )?;
                            self.report.revision_parent_edges = self
                                .report
                                .revision_parent_edges
                                .checked_add(revision.parents.len() as u64)
                                .filter(|&count| count <= self.limits.max_revision_edges)
                                .ok_or(Error::Limit("inspection revision parent edges"))?;
                            if let Some(events) = &self.ref_events
                                && events
                                    .get(revision.transaction.as_bytes().as_slice())?
                                    .is_some()
                            {
                                return Err(Error::Integrity(
                                    "revision transaction belongs to a reference event".into(),
                                ));
                            }
                            match self
                                .transactions
                                .get(revision.transaction.as_bytes().as_slice())?
                            {
                                Some(receipt) => {
                                    let receipt = receipt.value();
                                    if receipt.len() != 64
                                        || receipt[..32] != revision.request.as_bytes()[..]
                                        || receipt[32..] != id.as_bytes()[..]
                                    {
                                        return Err(Error::Integrity(
                                            "revision and transaction receipt disagree".into(),
                                        ));
                                    }
                                }
                                None if self.inventory.staged_endpoints().is_some_and(
                                    |endpoints| endpoints.head == id || self.range,
                                ) && self
                                    .objects
                                    .get(id.as_bytes().as_slice())?
                                    .is_none() => {}
                                None => {
                                    return Err(Error::Integrity(
                                        "revision has no transaction receipt".into(),
                                    ));
                                }
                            }
                            self.charge_inventory_edges(1)?;
                            self.reserve_work(work.len(), 2 + revision.parents.len())?;
                            self.begin_structural(id)?;
                            work.push(Work::Finish(id, Finish::Revision(kind)));
                            work.push(Work::Enter(
                                revision.directory_root,
                                Some(ExpectedKind::Exact(codec::PROJECT_DIRECTORY)),
                            ));
                            for parent in revision.parents.into_iter().rev() {
                                work.push(Work::Enter(
                                    parent,
                                    Some(ExpectedKind::InventoryRevisionFamily),
                                ));
                            }
                        }
                        codec::PROJECT_DIRECTORY => {
                            let cap = self
                                .limits
                                .max_object_bytes
                                .min(self.limits.max_scratch_bytes);
                            let cap = usize::try_from(cap).unwrap_or(usize::MAX);
                            let directory =
                                crate::project_directory::ProjectDirectory::decode_native_object(
                                    bytes,
                                    crate::project_directory::DirectoryEncodingLimits {
                                        max_entries: self.limits.max_pending_work,
                                        max_name_bytes: cap,
                                        max_encoded_bytes: cap,
                                    },
                                )?;
                            drop(row);
                            self.charge_inventory_edges(directory.entries().len())?;
                            self.reserve_work(work.len(), 1 + directory.entries().len())?;
                            self.begin_structural(id)?;
                            work.push(Work::Finish(id, Finish::Revision(kind)));
                            for entry in directory.entries().iter().rev() {
                                use crate::project_directory::DirectoryTarget;
                                let (child, kind) = match entry.target() {
                                    DirectoryTarget::Directory(child) => {
                                        (child, codec::PROJECT_DIRECTORY)
                                    }
                                    DirectoryTarget::Artifact(child) => {
                                        (child, codec::PROJECT_ARTIFACT)
                                    }
                                };
                                work.push(Work::Enter(child, Some(ExpectedKind::Exact(kind))));
                            }
                        }
                        codec::PROJECT_ARTIFACT => {
                            if bytes.len() as u64 > self.limits.max_descriptor_bytes {
                                return Err(Error::Limit("inventory inspection descriptor bytes"));
                            }
                            let clock = InventoryInspectionClock(self.start);
                            let mut context = crate::adapter::OperationContext::new(
                                crate::adapter::OperationLimits {
                                    max_duration: self.limits.max_duration,
                                    ..Default::default()
                                },
                                &clock,
                                &crate::adapter::NeverCancelled,
                            )?;
                            let artifact =
                                crate::project_directory::ProjectArtifact::decode_native_object(
                                    bytes,
                                    self.report.project,
                                    &mut context,
                                )?;
                            drop(row);
                            let record_root = artifact.record_root.ok_or_else(|| {
                                Error::Integrity("missing project artifact declaration tree".into())
                            })?;
                            let expected = crate::adapter::codec::encode_declaration(
                                &artifact.declaration,
                                &mut context,
                            )?;
                            let declaration = Repository::blob_id(&expected);
                            self.charge_inventory_edges(1)?;
                            self.reserve_work(work.len(), 2)?;
                            self.begin_structural(id)?;
                            work.push(Work::Finish(
                                id,
                                Finish::ProjectArtifact {
                                    record_root,
                                    declaration,
                                },
                            ));
                            work.push(Work::Enter(
                                record_root,
                                Some(ExpectedKind::Exact(codec::NODE)),
                            ));
                        }
                        _ => return Err(Error::Integrity("unsupported object kind".into())),
                    }
                }
                Work::Finish(id, Finish::Revision(kind)) => {
                    self.finish_structural(id, Summary::simple(kind))?;
                }
                Work::Finish(
                    id,
                    Finish::ProjectArtifact {
                        record_root,
                        declaration,
                    },
                ) => {
                    let actual = tree::get_with(
                        Some(record_root),
                        crate::adapter::codec::manifest_id(),
                        |id| {
                            self.limits.deadline(self.start)?;
                            let row = self.object(id)?;
                            Node::decode(row.value())
                        },
                    )?;
                    if actual != Some(declaration) {
                        return Err(Error::Integrity(
                            "project artifact declaration disagrees with record tree".into(),
                        ));
                    }
                    if self.missing_inventory_root == Some(record_root) {
                        self.missing_inventory_root = None;
                    }
                    self.finish_structural(id, Summary::simple(codec::PROJECT_ARTIFACT))?;
                }
                Work::Finish(id, Finish::Node(node)) => {
                    let mut summary = Summary {
                        kind: codec::NODE,
                        key: node.key,
                        min: node.key,
                        max: node.key,
                        height: 1,
                    };
                    // The preceding Enter already checked the exact blob kind.
                    if let Some(left) = node.left {
                        let child = self.summary(left, codec::NODE)?;
                        if child.max >= node.key || !tree::above(node.key, child.key) {
                            return Err(Error::Integrity(
                                "invalid left tree ordering or priority".into(),
                            ));
                        }
                        summary.min = child.min;
                        summary.height = summary.height.max(child.height + 1);
                    }
                    if let Some(right) = node.right {
                        let child = self.summary(right, codec::NODE)?;
                        if child.min <= node.key || !tree::above(node.key, child.key) {
                            return Err(Error::Integrity(
                                "invalid right tree ordering or priority".into(),
                            ));
                        }
                        summary.max = child.max;
                        summary.height = summary.height.max(child.height + 1);
                    }
                    if summary.height as usize > tree::MAX_DEPTH + 1 {
                        return Err(Error::Limit("verified tree height"));
                    }
                    self.finish_structural(id, summary)?;
                }
            }
        }
        Ok(())
    }
}

fn empty_report(project: ProjectId, branches: u64, transactions: u64) -> VerificationReport {
    VerificationReport {
        project,
        objects: 0,
        blobs: 0,
        nodes: 0,
        revisions: 0,
        merge_revisions: 0,
        revision_parent_edges: 0,
        branches,
        transactions,
        ref_events: 0,
        ref_event_bytes: 0,
        ref_event_audit: crate::RebaseAuditReport::default(),
        object_bytes: 0,
        authorities: 0,
        authority_controls: 0,
        retained_actions: 0,
        authority_bytes: 0,
        project_credentials: 0,
        enrollment_challenges: 0,
        credential_bytes: 0,
        realization_branches: 0,
        edit_descriptors: 0,
        edit_resources: 0,
        edit_realizations: 0,
        realization_transactions: 0,
        realization_bytes: 0,
    }
}
/// Verify only selected immutable model/revision closures in this pinned snapshot.
/// Unrelated branches, unreachable objects and authority/realization side indexes
/// are not inspected. The result is internal evidence, never a caller-minted proof.
pub(crate) fn verify_selected_revisions(
    tx: &ReadTransaction,
    project: ProjectId,
    revisions: &[ContentId],
    limits: MaintenanceLimits,
    start: Instant,
) -> Result<VerificationReport> {
    limits.deadline(start)?;
    let profile = crate::schema::read_profile(tx)?;
    if tx
        .open_table(META)?
        .get("project")?
        .is_none_or(|value| value.value() != project.as_bytes())
    {
        return Err(Error::Integrity("selected closure project mismatch".into()));
    }
    verify_selected_tables(
        IntegrityTables {
            source_ref_events: None,
            objects: tx.open_table(OBJECTS)?,
            transactions: tx.open_table(TRANSACTIONS)?,
            ref_events: if profile.has_ref_events() {
                Some(tx.open_table(crate::schema::REF_EVENTS)?)
            } else {
                None
            },
        },
        project,
        profile.has_dag(),
        revisions,
        limits,
        start,
    )
}

/// Verify one retained inventory closure before creating or advancing a branch.
/// Only parent edges can reach another inventory revision from this root.
pub(crate) fn verify_inventory_target(
    tx: &ReadTransaction,
    project: ProjectId,
    target: ContentId,
    ancestor: Option<ContentId>,
    limits: MaintenanceLimits,
    start: Instant,
) -> Result<VerificationReport> {
    limits.deadline(start)?;
    let profile = crate::schema::read_verification_profile(tx)?;
    if profile != crate::schema::Profile::InventoryDraft {
        return Err(Error::Invalid("expected an inventory draft".into()));
    }
    if tx
        .open_table(META)?
        .get("project")?
        .is_none_or(|value| value.value() != project.as_bytes())
    {
        return Err(Error::Integrity("inventory target project mismatch".into()));
    }
    verify_selected_objects_then(
        IntegrityTables {
            source_ref_events: None,
            objects: tx.open_table(OBJECTS)?,
            transactions: tx.open_table(TRANSACTIONS)?,
            ref_events: Some(tx.open_table(crate::schema::REF_EVENTS)?),
        },
        project,
        profile.has_dag(),
        (
            &[target],
            ExpectedKind::Exact(codec::PROJECT_REVISION),
            None,
            None,
        ),
        limits,
        start,
        |summaries, report| {
            if let Some(base) = ancestor
                && (base == target
                    || summaries
                        .get(base.as_bytes().as_slice())?
                        .is_none_or(|row| row.value() != [codec::PROJECT_REVISION]))
            {
                return Err(Error::Invalid(
                    "expected a strict inventory revision ancestor".into(),
                ));
            }
            limits.deadline(start)?;
            Ok(report)
        },
    )
}

pub(crate) struct IntegrityTables<'a, T> {
    /// Optional independent source namespace for shared pull frontiers.
    pub(crate) source_ref_events: Option<&'a PinnedObjectTable>,
    pub(crate) objects: T,
    pub(crate) transactions: T,
    pub(crate) ref_events: Option<T>,
}

/// Verify the same closure over either a pinned read or an atomic writer's
/// provisional tables. The caller checks project and schema before opening them.
pub(crate) fn verify_selected_tables<T: ReadableTable<&'static [u8], &'static [u8]>>(
    tables: IntegrityTables<'_, T>,
    project: ProjectId,
    allow_merge: bool,
    revisions: &[ContentId],
    limits: MaintenanceLimits,
    start: Instant,
) -> Result<VerificationReport> {
    verify_selected_tables_then(
        tables,
        project,
        allow_merge,
        revisions,
        limits,
        start,
        |_, report| Ok(report),
    )
}

fn open_summary_database(limits: MaintenanceLimits) -> Result<Database> {
    let mib = limits.verification_cache_mib;
    if !(MaintenanceLimits::MIN_VERIFICATION_CACHE_MIB
        ..=MaintenanceLimits::MAX_VERIFICATION_CACHE_MIB)
        .contains(&mib)
    {
        return Err(Error::Limit("verification summary cache size"));
    }
    let file = tempfile::tempfile()?;
    Ok(Database::builder()
        .set_cache_size(usize::from(mib) * 1024 * 1024)
        .create_file(file)?)
}

/// Use the completed object set while the selected verification's scratch is pinned.
pub(crate) fn verify_selected_tables_then<T: ReadableTable<&'static [u8], &'static [u8]>, U>(
    tables: IntegrityTables<'_, T>,
    project: ProjectId,
    allow_merge: bool,
    revisions: &[ContentId],
    limits: MaintenanceLimits,
    start: Instant,
    done: impl FnOnce(&redb::Table<'_, &'static [u8], &'static [u8]>, VerificationReport) -> Result<U>,
) -> Result<U> {
    verify_selected_objects_then(
        tables,
        project,
        allow_merge,
        (revisions, ExpectedKind::RevisionFamily, None, None),
        limits,
        start,
        done,
    )
}

fn verify_selected_objects_then<T: ReadableTable<&'static [u8], &'static [u8]>, U>(
    tables: IntegrityTables<'_, T>,
    project: ProjectId,
    allow_merge: bool,
    selected: (
        &[ContentId],
        ExpectedKind,
        Option<PinnedObjectTable>,
        Option<StagedInventoryVerification>,
    ),
    limits: MaintenanceLimits,
    start: Instant,
    done: impl FnOnce(&redb::Table<'_, &'static [u8], &'static [u8]>, VerificationReport) -> Result<U>,
) -> Result<U> {
    let (roots, kind, alternate_objects, provisional_inventory) = selected;
    limits.deadline(start)?;
    if roots.is_empty() {
        return Err(Error::Invalid("empty selected object closure".into()));
    }
    if roots.len() > limits.max_pending_work
        || matches!(kind, ExpectedKind::RevisionFamily)
            && roots.len() as u64 > limits.max_transactions
    {
        return Err(Error::Limit("selected root count"));
    }
    let scratch = open_summary_database(limits)?;
    let mut scratch_tx = scratch.begin_write()?;
    scratch_tx.set_durability(Durability::None)?;
    let mut inspector = Inspector {
        objects: tables.objects,
        alternate_objects,
        range: provisional_inventory.is_some_and(|scope| scope.range),
        inventory: match provisional_inventory {
            Some(scope) => InventoryVerification::Staged(scope.endpoints),
            None if matches!(kind, ExpectedKind::Exact(codec::PROJECT_REVISION)) => {
                InventoryVerification::Committed
            }
            None => InventoryVerification::Disabled,
        },
        inventory_edges: 0,
        missing_inventory_root: provisional_inventory.and_then(|scope| scope.legacy_root),
        transactions: tables.transactions,
        ref_events: tables.ref_events,
        source_ref_events: tables.source_ref_events,
        summaries: scratch_tx.open_table(SUMMARIES)?,
        active: HashSet::new(),
        limits,
        start,
        report: empty_report(project, 0, 0),
        allow_merge,
        selected: true,
    };
    for root in roots {
        inspector.inspect(*root, Some(kind))?;
    }
    if inspector.missing_inventory_root.is_some() {
        return Err(Error::Integrity(
            "first project inventory does not include the previous model records".into(),
        ));
    }
    done(&inspector.summaries, inspector.report)
}

/// Capability created only after the complete generic object/graph/receipt pass.
/// It is neither a public report nor authority; it belongs to one pinned read.
pub(crate) struct VerifiedGenericSnapshot<'tx> {
    tx: &'tx ReadTransaction,
    project: ProjectId,
}
impl VerifiedGenericSnapshot<'_> {
    pub(crate) fn matches(&self, tx: &ReadTransaction, project: ProjectId) -> Result<()> {
        if !std::ptr::eq(self.tx, tx) || self.project != project {
            return Err(Error::Integrity(
                "generic snapshot proof belongs to another read/project".into(),
            ));
        }
        Ok(())
    }
}

pub(crate) fn verify_snapshot(
    tx: &ReadTransaction,
    project: ProjectId,
    limits: MaintenanceLimits,
    start: Instant,
) -> Result<VerificationReport> {
    limits.deadline(start)?;
    let profile = crate::schema::read_verification_profile(tx)?;
    let inventory = if profile == crate::schema::Profile::InventoryDraft {
        InventoryVerification::Committed
    } else {
        InventoryVerification::Disabled
    };
    let metadata = tx.open_table(META)?;
    if metadata.get("project")?.as_ref().map(|v| v.value()) != Some(project.as_bytes().as_slice()) {
        return Err(Error::Integrity("invalid repository project".into()));
    }
    let objects = tx.open_table(OBJECTS)?;
    let transactions = tx.open_table(TRANSACTIONS)?;
    let refs = tx.open_table(REFS)?;
    limits.counts(objects.len()?, refs.len()?, transactions.len()?)?;
    // Disk-backed summaries reuse immutable subtrees across every retained root.
    // Scratch state is disposable and is never a durability source.
    let scratch = open_summary_database(limits)?;
    let mut scratch_tx = scratch.begin_write()?;
    scratch_tx.set_durability(Durability::None)?;
    let mut inspector = Inspector {
        source_ref_events: None,
        objects,
        alternate_objects: None,
        inventory,
        range: false,
        inventory_edges: 0,
        missing_inventory_root: None,
        transactions,
        ref_events: if profile.has_ref_events() {
            Some(tx.open_table(crate::schema::REF_EVENTS)?)
        } else {
            None
        },
        summaries: scratch_tx.open_table(SUMMARIES)?,
        active: HashSet::new(),
        limits,
        start,
        report: empty_report(project, refs.len()?, tx.open_table(TRANSACTIONS)?.len()?),
        allow_merge: profile.has_dag(),
        selected: false,
    };
    let all_objects = tx.open_table(OBJECTS)?;
    for item in all_objects.iter()? {
        let (key, _) = item?;
        let id = ContentId::from_bytes(
            key.value()
                .try_into()
                .map_err(|_| Error::Integrity("invalid object identifier length".into()))?,
        );
        inspector.inspect(id, None)?;
    }
    for item in refs.iter()? {
        limits.deadline(start)?;
        let (name, head) = item?;
        branch_name(name.value())
            .map_err(|_| Error::Integrity("invalid stored branch name".into()))?;
        if let Some(head) = read_head(head.value())? {
            inspector.inspect(head, Some(inventory.revision_family()))?;
        }
    }
    for item in inspector.transactions.iter()? {
        limits.deadline(start)?;
        let (key, receipt) = item?;
        let transaction = TransactionId::from_bytes(
            key.value()
                .try_into()
                .map_err(|_| Error::Integrity("invalid transaction identifier length".into()))?,
        );
        crate::ref_namespace::ensure_model_read(tx, profile, transaction)
            .map_err(crate::ref_namespace::retained_error)?;
        let bytes = receipt.value();
        if bytes.len() != 64 {
            return Err(Error::Integrity(
                "invalid transaction receipt length".into(),
            ));
        }
        let id = ContentId::from_bytes(bytes[32..].try_into().expect("length checked"));
        let summary = inspector.summary_revision(id)?;
        let value = inspector
            .objects
            .get(id.as_bytes().as_slice())?
            .ok_or(Error::Missing(id))?;
        let (revision_transaction, request) = if summary.kind == codec::PROJECT_REVISION {
            let revision = crate::revision::ProjectInventoryRevision::decode_stored(value.value())?;
            (revision.transaction, revision.request)
        } else {
            let revision = RevisionEnvelope::decode(value.value())?;
            (revision.transaction(), revision.request())
        };
        if revision_transaction != transaction || request.as_bytes() != &bytes[..32] {
            return Err(Error::Integrity(
                "transaction receipt references a different request".into(),
            ));
        }
    }
    let mut report = inspector.report.clone();
    // Release native summary storage before allocating other verification caches.
    drop(inspector);
    drop(scratch_tx);
    drop(scratch);
    let mut remaining = MaintenanceLimits {
        max_objects: limits
            .max_objects
            .checked_sub(report.objects)
            .ok_or(Error::Limit("maintenance object count"))?,
        max_branches: limits
            .max_branches
            .checked_sub(report.branches)
            .ok_or(Error::Limit("maintenance branch count"))?,
        max_transactions: limits
            .max_transactions
            .checked_sub(report.transactions)
            .ok_or(Error::Limit("maintenance transaction count"))?,
        max_bytes: limits
            .max_bytes
            .checked_sub(report.object_bytes)
            .ok_or(Error::Limit("maintenance bytes"))?,
        ..limits
    };
    if profile.has_ref_events() {
        let proof = VerifiedGenericSnapshot { tx, project };
        let audit =
            crate::ref_verification::verify_ref_events(tx, project, remaining, start, &proof)?;
        report.ref_events = audit.events;
        report.ref_event_bytes = audit.bytes;
        report.ref_event_audit = audit.work;
        remaining.max_transactions = remaining
            .max_transactions
            .checked_sub(audit.events)
            .ok_or(Error::Limit("maintenance transaction count"))?;
        remaining.max_bytes = remaining
            .max_bytes
            .checked_sub(audit.bytes)
            .ok_or(Error::Limit("maintenance bytes"))?;
    }
    if profile.has_realizations() {
        let realized =
            crate::realization_verification::verify_realizations(tx, project, remaining, start)?;
        report.realization_branches = realized.branches;
        report.edit_descriptors = realized.descriptors;
        report.edit_resources = realized.resources;
        report.edit_realizations = realized.realizations;
        report.realization_transactions = realized.reverse_transactions;
        report.realization_bytes = realized.bytes;
        let objects = realized
            .descriptors
            .checked_add(realized.resources)
            .and_then(|n| n.checked_add(realized.realizations))
            .ok_or(Error::Limit("realization object records"))?;
        let transaction_rows = realized
            .realizations
            .checked_add(realized.reverse_transactions)
            .ok_or(Error::Limit("realization transaction rows"))?;
        remaining.max_objects = remaining
            .max_objects
            .checked_sub(objects)
            .ok_or(Error::Limit("maintenance object count"))?;
        remaining.max_branches = remaining
            .max_branches
            .checked_sub(realized.branches)
            .ok_or(Error::Limit("maintenance branch count"))?;
        remaining.max_transactions = remaining
            .max_transactions
            .checked_sub(transaction_rows)
            .ok_or(Error::Limit("maintenance transaction count"))?;
        remaining.max_bytes = remaining
            .max_bytes
            .checked_sub(realized.bytes)
            .ok_or(Error::Limit("maintenance bytes"))?;
    }
    if profile.has_journal() {
        let audit =
            crate::authority_verification::verify_authority_journal(tx, project, remaining, start)?;
        report.authorities = audit.authorities;
        report.authority_controls = audit.controls;
        report.retained_actions = audit.actions;
        report.authority_bytes = audit.bytes;
        report.project_credentials = audit.project_credentials;
        report.enrollment_challenges = audit.enrollment_challenges;
        report.credential_bytes = audit.credential_bytes;
    }

    Ok(report)
}
/// Result of inspecting a native inventory pack against one retained snapshot.
/// This is not a storage capability. A future writer must recheck the captured
/// endpoint, project, and object presence in its write transaction.
#[derive(Debug)]
pub struct PreparedNativeInventoryClosure {
    endpoints: crate::project_directory::InventoryPackEndpoints,
    report: VerificationReport,
    staged_object_ids: Vec<ContentId>,
}

impl PreparedNativeInventoryClosure {
    pub fn endpoints(&self) -> crate::project_directory::InventoryPackEndpoints {
        self.endpoints
    }

    pub fn report(&self) -> &VerificationReport {
        &self.report
    }

    /// Strictly ordered identifiers absent from the retained snapshot.
    pub fn staged_object_ids(&self) -> &[ContentId] {
        &self.staged_object_ids
    }
}

impl Repository {
    /// Verify the immutable model and ancestry of one exact LocalDraft revision.
    /// This does not inspect unrelated references, certify adapter semantics or
    /// authorize publication.
    pub fn verify_revision(
        &self,
        revision: ContentId,
        limits: MaintenanceLimits,
    ) -> Result<VerificationReport> {
        let start = Instant::now();
        let tx = self.db.begin_read()?;
        if crate::schema::read_profile(&tx)?.base() != crate::schema::Profile::Draft {
            return Err(Error::Invalid(
                "revision verification requires a LocalDraft repository".into(),
            ));
        }
        verify_selected_revisions(&tx, self.project, &[revision], limits, start)
    }

    /// Verify the immutable record trees at these exact roots in one read.
    /// This checks the storage closure and deduplicates shared objects.
    /// Adapter semantics, revision ancestry, and permissions are independent.
    pub fn verify_record_roots(
        &self,
        roots: &[ContentId],
        limits: MaintenanceLimits,
    ) -> Result<VerificationReport> {
        let start = Instant::now();
        let tx = self.db.begin_read()?;
        self.verify_record_roots_at(&tx, roots, limits, start, None)
    }

    /// Check experimental inventory metadata and its referenced native record
    /// trees. The metadata loader must bound allocation before returning.
    /// This does not admit a revision or certify its projection semantics.
    pub fn verify_experimental_inventory_payloads(
        &self,
        revision: &crate::revision::ProjectInventoryRevision,
        directory_limits: crate::project_directory::DirectoryEncodingLimits,
        max_depth: usize,
        context: &mut crate::adapter::OperationContext<'_>,
        limits: MaintenanceLimits,
        load_object: impl Fn(ContentId, usize) -> Result<Vec<u8>>,
    ) -> Result<VerificationReport> {
        let start = Instant::now();
        if revision.project != self.project {
            return Err(Error::Integrity(
                "foreign project inventory revision".into(),
            ));
        }
        let mut roots = Vec::new();
        let mut declarations = Vec::new();
        revision.verify_experimental_content(
            directory_limits,
            max_depth,
            context,
            |id, cap| {
                limits.deadline(start)?;
                load_object(id, cap)
            },
            |artifact, context| {
                let root = artifact.record_root.ok_or_else(|| {
                    Error::Integrity("missing project artifact declaration tree".into())
                })?;
                if roots.len() >= limits.max_pending_work {
                    return Err(Error::Limit("project inventory payload roots"));
                }
                roots
                    .try_reserve(1)
                    .map_err(|_| Error::Limit("project inventory payload roots allocation"))?;
                declarations
                    .try_reserve(1)
                    .map_err(|_| Error::Limit("project inventory declaration allocation"))?;
                let expected =
                    crate::adapter::codec::encode_declaration(&artifact.declaration, context)?;
                roots.push(root);
                declarations.push(Self::blob_id(&expected));
                Ok(())
            },
        )?;
        limits.deadline(start)?;
        if roots.is_empty() {
            return Ok(empty_report(self.project, 0, 0));
        }
        let tx = self.db.begin_read()?;
        let report = self.verify_record_roots_at(&tx, &roots, limits, start, None)?;
        let objects = tx.open_table(OBJECTS)?;
        for (root, expected) in roots.into_iter().zip(declarations) {
            let actual = tree::get_with(Some(root), crate::adapter::codec::manifest_id(), |id| {
                limits.deadline(start)?;
                context.charge_work(1)?;
                let row = objects
                    .get(id.as_bytes().as_slice())?
                    .ok_or(Error::Missing(id))?;
                Node::decode(row.value())
            })?;
            if actual != Some(expected) {
                return Err(Error::Integrity(
                    "project artifact declaration disagrees with record tree".into(),
                ));
            }
        }
        Ok(report)
    }

    /// Verify a native inventory revision and all typed dependencies in one
    /// retained snapshot and one staged snapshot. Only the exact staged head
    /// may lack a transaction receipt. Any existing receipt must match, and
    /// every ancestor requires a retained receipt. No objects are published.
    pub fn verify_staged_native_inventory_closure(
        &self,
        head: ContentId,
        staged: &crate::project_directory::StagedInventoryPack,
        limits: MaintenanceLimits,
    ) -> Result<VerificationReport> {
        Ok(self
            .prepare_staged_native_inventory_closure(head, staged, limits)?
            .report)
    }

    /// Verify the closure and collect only the staged object IDs a receiver
    /// lacks. A staged frame outside the exact verified closure is rejected.
    /// No payload bytes are copied into the result.
    pub fn prepare_staged_native_inventory_closure(
        &self,
        head: ContentId,
        staged: &crate::project_directory::StagedInventoryPack,
        limits: MaintenanceLimits,
    ) -> Result<PreparedNativeInventoryClosure> {
        self.prepare_staged_native_inventory_transition(head, staged, limits, false, None)
    }

    pub(crate) fn prepare_staged_native_inventory_transition(
        &self,
        head: ContentId,
        staged: &crate::project_directory::StagedInventoryPack,
        limits: MaintenanceLimits,
        range: bool,
        legacy_root: Option<ContentId>,
    ) -> Result<PreparedNativeInventoryClosure> {
        let start = Instant::now();
        if staged.endpoints().head != head {
            return Err(Error::Integrity("inventory pack head disagrees".into()));
        }
        self.check_storage_health()?;
        let tx = self.db.begin_read()?;
        let profile = crate::schema::read_verification_profile(&tx)?;
        if profile != crate::schema::Profile::InventoryDraft {
            profile.require_operational()?;
        }
        crate::merge_store::project(&tx.open_table(META)?, self)?;
        let staged_tx = staged.begin_read()?;
        let staged_objects =
            crate::project_directory::StagedInventoryPack::open_frames(&staged_tx)?;
        if staged_objects.len()? > limits.max_objects {
            return Err(Error::Limit("staged inventory frame count"));
        }
        let retained = tx.open_table(OBJECTS)?;
        let frame_index = crate::project_directory::StagedInventoryPack::open_frames(&staged_tx)?;
        let prepared = verify_selected_objects_then(
            IntegrityTables {
                source_ref_events: None,
                objects: tx.open_table(OBJECTS)?,
                transactions: tx.open_table(TRANSACTIONS)?,
                ref_events: if profile.has_ref_events() {
                    Some(tx.open_table(crate::schema::REF_EVENTS)?)
                } else {
                    None
                },
            },
            self.project,
            profile.has_dag(),
            (
                &[head],
                ExpectedKind::Exact(codec::PROJECT_REVISION),
                Some(staged_objects),
                Some(StagedInventoryVerification {
                    range,
                    endpoints: staged.endpoints(),
                    legacy_root,
                }),
            ),
            limits,
            start,
            |summaries, report| {
                // The retained base is an inventory revision. Only a parent
                // edge can bring it into this verified single-head closure.
                let base = staged.endpoints().base;
                if range && (base == head || summaries.get(base.as_bytes().as_slice())?.is_none()) {
                    return Err(Error::Invalid(
                        "inventory base must be a strict ancestor".into(),
                    ));
                }
                let mut staged_object_ids = Vec::new();
                for frame in frame_index.iter()? {
                    limits.deadline(start)?;
                    let (key, _) = frame?;
                    let key = key.value();
                    if summaries.get(key)?.is_none() {
                        return Err(Error::Integrity(
                            "staged object is outside the verified inventory closure".into(),
                        ));
                    }
                    if retained.get(key)?.is_some() {
                        continue;
                    }
                    let id = ContentId::from_bytes(key.try_into().map_err(|_| {
                        Error::Integrity("invalid staged inventory object identifier".into())
                    })?);
                    if (staged_object_ids.len() as u64) >= limits.max_scratch_bytes / 32 {
                        return Err(Error::Limit("staged inventory object identifier bytes"));
                    }
                    staged_object_ids.try_reserve_exact(1).map_err(|_| {
                        Error::Limit("staged inventory object identifiers allocation")
                    })?;
                    staged_object_ids.push(id);
                }
                Ok(PreparedNativeInventoryClosure {
                    endpoints: staged.endpoints(),
                    report,
                    staged_object_ids,
                })
            },
        )?;
        self.check_storage_health()?;
        limits.deadline(start)?;
        Ok(prepared)
    }

    /// Verify exact native record roots across retained objects and staged pack
    /// frames, using one pinned read per store. Staging fills only absences.
    /// No repository objects or references are changed.
    pub fn verify_experimental_staged_record_roots(
        &self,
        roots: &[ContentId],
        staged: &crate::project_directory::StagedInventoryPack,
        limits: MaintenanceLimits,
    ) -> Result<VerificationReport> {
        let start = Instant::now();
        self.check_storage_health()?;
        let tx = self.db.begin_read()?;
        let staged_tx = staged.begin_read()?;
        let staged_objects =
            crate::project_directory::StagedInventoryPack::open_frames(&staged_tx)?;
        let report =
            self.verify_record_roots_at(&tx, roots, limits, start, Some(staged_objects))?;
        self.check_storage_health()?;
        limits.deadline(start)?;
        Ok(report)
    }

    /// Verify the record closure and exact stored declarations selected by
    /// a metadata preflight. This is read-only and never authorizes intake.
    pub fn verify_experimental_inventory_preflight(
        &self,
        preflight: &crate::project_directory::InventoryMetadataPreflight,
        staged: &crate::project_directory::StagedInventoryPack,
        limits: MaintenanceLimits,
    ) -> Result<VerificationReport> {
        let start = Instant::now();
        if preflight.endpoints() != staged.endpoints()
            || preflight.revision().project != self.project
        {
            return Err(Error::Integrity(
                "inventory preflight binding disagrees".into(),
            ));
        }
        self.check_storage_health()?;
        let tx = self.db.begin_read()?;
        let profile = crate::schema::read_profile(&tx)?;
        preflight.capabilities().check(self.project, profile)?;
        let refs = tx.open_table(REFS)?;
        let head = refs.get(preflight.branch())?.ok_or(Error::HeadChanged)?;
        if read_head(head.value())? != Some(preflight.endpoints().base) {
            return Err(Error::HeadChanged);
        }
        let payloads = preflight.payloads();
        if payloads.len() > limits.max_pending_work {
            return Err(Error::Limit("project inventory payload roots"));
        }
        let mut roots = Vec::new();
        roots
            .try_reserve_exact(payloads.len())
            .map_err(|_| Error::Limit("project inventory payload roots allocation"))?;
        roots.extend(payloads.iter().map(|payload| payload.record_root));
        let staged_tx = staged.begin_read()?;
        let alternate = crate::project_directory::StagedInventoryPack::open_frames(&staged_tx)?;
        let report = if roots.is_empty() {
            empty_report(self.project, 0, 0)
        } else {
            self.verify_record_roots_at(&tx, &roots, limits, start, Some(alternate))?
        };
        let objects = tx.open_table(OBJECTS)?;
        let alternate = crate::project_directory::StagedInventoryPack::open_frames(&staged_tx)?;
        for payload in payloads {
            let actual = tree::get_with(
                Some(payload.record_root),
                crate::adapter::codec::manifest_id(),
                |id| {
                    limits.deadline(start)?;
                    let key = id.as_bytes().as_slice();
                    let row = match objects.get(key)? {
                        Some(row) => row,
                        None => alternate.get(key)?.ok_or(Error::Missing(id))?,
                    };
                    Node::decode(row.value())
                },
            )?;
            if actual != Some(payload.declaration_blob) {
                return Err(Error::Integrity(
                    "project artifact declaration disagrees with record tree".into(),
                ));
            }
        }
        self.check_storage_health()?;
        if self.head(preflight.branch())? != Some(preflight.endpoints().base) {
            return Err(Error::HeadChanged);
        }
        limits.deadline(start)?;
        Ok(report)
    }

    fn verify_record_roots_at(
        &self,
        tx: &ReadTransaction,
        roots: &[ContentId],
        limits: MaintenanceLimits,
        start: Instant,
        alternate_objects: Option<PinnedObjectTable>,
    ) -> Result<VerificationReport> {
        crate::schema::read_profile(tx)?;
        if tx
            .open_table(META)?
            .get("project")?
            .is_none_or(|value| value.value() != self.project.as_bytes())
        {
            return Err(Error::Integrity(
                "selected record roots project mismatch".into(),
            ));
        }
        verify_selected_objects_then(
            IntegrityTables {
                source_ref_events: None,
                objects: tx.open_table(OBJECTS)?,
                transactions: tx.open_table(TRANSACTIONS)?,
                ref_events: None,
            },
            self.project,
            false,
            (
                roots,
                ExpectedKind::Exact(codec::NODE),
                alternate_objects,
                None,
            ),
            limits,
            start,
            |_, report| Ok(report),
        )
    }

    /// Inspect all retained content and references without modifying project data.
    pub fn verify(&self, limits: MaintenanceLimits) -> Result<VerificationReport> {
        let start = Instant::now();
        let tx = self.db.begin_read()?;
        verify_snapshot(&tx, self.project, limits, start)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Change, CommitRequest};
    #[test]
    fn verifies_staged_record_node_with_retained_blob() {
        use crate::project_directory::{
            InventoryPackEndpoints, InventoryPackLimits, StagedInventoryPack,
            write_experimental_inventory_pack,
        };
        let (_temp, repository) = repo();
        let blob = b"retained contents";
        let retained = repository
            .commit(&CommitRequest {
                branch: "main".into(),
                expected_head: None,
                transaction: TransactionId::from_bytes([1; 16]),
                message: "Retain a blob".into(),
                changes: vec![Change {
                    element: ElementId::from_bytes([1; 16]),
                    expected: None,
                    value: Some(blob.to_vec()),
                }],
            })
            .unwrap()
            .revision;
        let node = Node {
            key: ElementId::from_bytes([2; 16]),
            value: Repository::blob_id(blob),
            left: None,
            right: None,
        }
        .encode();
        let root = ContentId::hash(&node);
        let endpoints = InventoryPackEndpoints {
            base: retained,
            head: ContentId::hash(b"head"),
        };
        let pack_limits = InventoryPackLimits {
            max_objects: 1,
            max_object_bytes: 256,
            max_total_bytes: 1024,
        };
        let mut bytes = Vec::new();
        write_experimental_inventory_pack(&mut bytes, endpoints, &[(root, &node)], pack_limits)
            .unwrap();
        let staged = StagedInventoryPack::stage(bytes.as_slice(), endpoints, pack_limits).unwrap();
        let limits = MaintenanceLimits::default();
        assert!(
            matches!(repository.verify_record_roots(&[root], limits), Err(Error::Missing(id)) if id == root)
        );
        let report = repository
            .verify_experimental_staged_record_roots(&[root], &staged, limits)
            .unwrap();
        assert_eq!(report.nodes, 1);
        assert_eq!(report.blobs, 1);
        assert_eq!(repository.head("main").unwrap(), Some(retained));
        assert!(
            matches!(repository.verify_record_roots(&[root], limits), Err(Error::Missing(id)) if id == root)
        );
    }

    #[test]
    fn verifies_staged_native_inventory_with_retained_ancestor() {
        use crate::adapter::{
            AdapterDeclaration, ModelAdapter, NeverCancelled, OperationContext, OperationLimits,
            opaque::OpaqueAdapter,
        };
        use crate::project_directory::{
            DirectoryEncodingLimits, DirectoryEntry, DirectoryTarget, InventoryPackEndpoints,
            InventoryPackLimits, ProjectArtifact, ProjectDirectory, StagedInventoryPack,
            write_experimental_inventory_pack,
        };
        use crate::revision::ProjectInventoryRevision;

        let (_temp, repository) = repo();
        let base = repository
            .commit(&CommitRequest {
                branch: "main".into(),
                expected_head: None,
                transaction: TransactionId::from_bytes([1; 16]),
                message: "Initial model".into(),
                changes: vec![Change {
                    element: ElementId::from_bytes([1; 16]),
                    expected: None,
                    value: Some(b"retained contents".to_vec()),
                }],
            })
            .unwrap()
            .revision;
        let clock = InventoryInspectionClock(Instant::now());
        let mut context =
            OperationContext::new(OperationLimits::default(), &clock, &NeverCancelled).unwrap();
        let adapter = OpaqueAdapter::default();
        let declaration = AdapterDeclaration {
            project: repository.project(),
            lineage: Vec::new(),
            descriptor: adapter.descriptor().clone(),
        };
        let manifest =
            crate::adapter::codec::encode_declaration(&declaration, &mut context).unwrap();
        let blob = [codec::header(codec::BLOB), manifest].concat();
        let node = Node {
            key: crate::adapter::codec::manifest_id(),
            value: ContentId::hash(&blob),
            left: None,
            right: None,
        }
        .encode();
        let artifact = ProjectArtifact {
            identity: ContentId::hash(b"birth"),
            declaration,
            record_root: Some(ContentId::hash(&node)),
        }
        .encode_native_object(&mut context)
        .unwrap();
        let directory = ProjectDirectory::new(
            vec![
                DirectoryEntry::new(
                    "model".into(),
                    "model".into(),
                    DirectoryTarget::Artifact(ContentId::hash(&artifact)),
                )
                .unwrap(),
            ],
            2,
            64,
        )
        .unwrap()
        .encode_native_object(DirectoryEncodingLimits {
            max_entries: 2,
            max_name_bytes: 64,
            max_encoded_bytes: 256,
        })
        .unwrap();
        let revision = ProjectInventoryRevision {
            project: repository.project(),
            transaction: TransactionId::from_bytes([2; 16]),
            parents: vec![base],
            directory_root: ContentId::hash(&directory),
            request: ContentId::hash(b"request"),
            message: "First inventory".into(),
        }
        .encode_stored()
        .unwrap();
        let head = ContentId::hash(&revision);
        let stage = |omit_blob: bool, extra: Option<&[u8]>| {
            let endpoints = InventoryPackEndpoints { base, head };
            let pack_limits = InventoryPackLimits {
                max_objects: 6,
                max_object_bytes: 1024,
                max_total_bytes: 65536,
            };
            let mut frames = vec![&revision[..], &directory, &artifact, &node];
            if !omit_blob {
                frames.push(&blob);
            }
            frames.extend(extra);
            let mut frames: Vec<_> = frames
                .into_iter()
                .map(|bytes| (ContentId::hash(bytes), bytes))
                .collect();
            frames.sort_unstable_by_key(|frame| frame.0);
            let mut bytes = Vec::new();
            write_experimental_inventory_pack(&mut bytes, endpoints, &frames, pack_limits).unwrap();
            StagedInventoryPack::stage(bytes.as_slice(), endpoints, pack_limits).unwrap()
        };
        let limits = MaintenanceLimits::default();
        let verified = repository
            .verify_staged_native_inventory_closure(head, &stage(false, None), limits)
            .unwrap();
        assert_eq!(verified.revisions, 2);
        assert!(matches!(
            repository.verify_staged_native_inventory_closure(head, &stage(true, None), limits),
            Err(Error::Missing(id)) if id == ContentId::hash(&blob)
        ));
        let redundant = repository.revision(base).unwrap().encode();
        let prepared = repository
            .prepare_staged_native_inventory_closure(head, &stage(false, Some(&redundant)), limits)
            .unwrap();
        let mut expected = [
            head,
            ContentId::hash(&directory),
            ContentId::hash(&artifact),
            ContentId::hash(&node),
            ContentId::hash(&blob),
        ];
        expected.sort_unstable();
        assert_eq!(prepared.staged_object_ids(), expected.as_slice());
        assert_eq!(prepared.endpoints(), InventoryPackEndpoints { base, head });
        assert!(matches!(
            repository.prepare_staged_native_inventory_closure(
                head, &stage(false, Some(b"unreferenced object")), limits,
            ),
            Err(Error::Integrity(message)) if message.contains("outside the verified inventory closure")
        ));
        assert_eq!(repository.head("main").unwrap(), Some(base));
    }

    #[test]
    fn verifies_committed_inventory_only_under_its_profile_and_with_receipts() {
        use crate::project_directory::{DirectoryEncodingLimits, ProjectDirectory};
        use crate::revision::ProjectInventoryRevision;
        use crate::schema::{Profile, REF_EVENTS};
        use redb::ReadableDatabase;

        let db = Database::builder()
            .create_file(tempfile::tempfile().unwrap())
            .unwrap();
        let project = ProjectId::from_bytes([1; 16]);
        let directory = ProjectDirectory::new(Vec::new(), 0, 0)
            .unwrap()
            .encode_native_object(DirectoryEncodingLimits {
                max_entries: 0,
                max_name_bytes: 0,
                max_encoded_bytes: 64,
            })
            .unwrap();
        let root = ContentId::hash(&directory);
        let revision = ProjectInventoryRevision {
            project,
            transaction: TransactionId::from_bytes([1; 16]),
            parents: Vec::new(),
            directory_root: root,
            request: ContentId::hash(b"request"),
            message: "Initial inventory".into(),
        };
        let bytes = revision.encode_stored().unwrap();
        let head = ContentId::hash(&bytes);
        let write = db.begin_write().unwrap();
        {
            let mut metadata = write.open_table(META).unwrap();
            metadata
                .insert("project", project.as_bytes().as_slice())
                .unwrap();
            metadata
                .insert("format", Profile::RefDraft.marker())
                .unwrap();
            let mut objects = write.open_table(OBJECTS).unwrap();
            objects
                .insert(root.as_bytes().as_slice(), directory.as_slice())
                .unwrap();
            objects
                .insert(head.as_bytes().as_slice(), bytes.as_slice())
                .unwrap();
            write
                .open_table(REFS)
                .unwrap()
                .insert("main", head.as_bytes().as_slice())
                .unwrap();
            write.open_table(TRANSACTIONS).unwrap();
            write.open_table(REF_EVENTS).unwrap();
        }
        write.commit().unwrap();
        let limits = MaintenanceLimits::default();
        let verify = || verify_snapshot(&db.begin_read().unwrap(), project, limits, Instant::now());
        assert!(
            matches!(verify(), Err(Error::Integrity(message)) if message.contains("inventory inspection is not enabled"))
        );

        let write = db.begin_write().unwrap();
        write
            .open_table(META)
            .unwrap()
            .insert("format", Profile::InventoryDraft.marker())
            .unwrap();
        write.commit().unwrap();
        assert!(
            matches!(verify(), Err(Error::Integrity(message)) if message.contains("no transaction receipt"))
        );

        let receipt = [
            revision.request.as_bytes().as_slice(),
            head.as_bytes().as_slice(),
        ]
        .concat();
        let write = db.begin_write().unwrap();
        write
            .open_table(TRANSACTIONS)
            .unwrap()
            .insert(
                revision.transaction.as_bytes().as_slice(),
                receipt.as_slice(),
            )
            .unwrap();
        write.commit().unwrap();
        let report = verify().unwrap();
        assert_eq!(report.objects, 2);
        assert_eq!(report.revisions, 1);
        assert_eq!(report.transactions, 1);
    }

    fn repo() -> (tempfile::TempDir, Repository) {
        let t = tempfile::TempDir::new().unwrap();
        let r = Repository::create(t.path().join("repo"), ProjectId::from_bytes([1; 16])).unwrap();
        (t, r)
    }
    fn insert(repo: &Repository, bytes: &[u8]) -> ContentId {
        let id = ContentId::hash(bytes);
        let tx = repo.db.begin_write().unwrap();
        tx.open_table(OBJECTS)
            .unwrap()
            .insert(id.as_bytes().as_slice(), bytes)
            .unwrap();
        tx.commit().unwrap();
        id
    }
    fn blob(repo: &Repository) -> ContentId {
        let mut bytes = codec::header(codec::BLOB);
        bytes.extend_from_slice(b"resource");
        insert(repo, &bytes)
    }
    fn node(
        repo: &Repository,
        key: u128,
        value: ContentId,
        left: Option<ContentId>,
        right: Option<ContentId>,
    ) -> ContentId {
        insert(
            repo,
            &Node {
                key: ElementId::from_bytes(key.to_be_bytes()),
                value,
                left,
                right,
            }
            .encode(),
        )
    }
    fn error(repo: &Repository) -> String {
        repo.verify(MaintenanceLimits::default())
            .unwrap_err()
            .to_string()
    }
    #[test]
    fn missing_and_wrong_kind_dependencies_are_rejected() {
        let (_t, r) = repo();
        node(&r, 1, ContentId::from_bytes([9; 32]), None, None);
        assert!(error(&r).contains("missing object"));
        let (_t, r) = repo();
        let value = blob(&r);
        let child = node(&r, 2, value, None, None);
        node(&r, 1, child, None, None);
        assert!(error(&r).contains("wrong object kind"));
    }
    #[test]
    fn descendant_bounds_and_heap_order_are_verified() {
        let (_t, r) = repo();
        let value = blob(&r);
        let (parent, left, right) = (3u128..40)
            .find_map(|parent| {
                (1..parent).find_map(|left| {
                    ((parent + 1)..50).find_map(|right| {
                        let p = ElementId::from_bytes(parent.to_be_bytes());
                        let l = ElementId::from_bytes(left.to_be_bytes());
                        let r = ElementId::from_bytes(right.to_be_bytes());
                        (tree::above(p, l) && tree::above(l, r)).then_some((parent, left, right))
                    })
                })
            })
            .unwrap();
        let right_id = node(&r, right, value, None, None);
        let left_id = node(&r, left, value, None, Some(right_id));
        node(&r, parent, value, Some(left_id), None);
        assert!(error(&r).contains("invalid left tree ordering"));
        let (_t, r) = repo();
        let value = blob(&r);
        let (a, b) = (1u128..40)
            .find_map(|a| {
                ((a + 1)..50).find_map(|b| {
                    tree::above(
                        ElementId::from_bytes(b.to_be_bytes()),
                        ElementId::from_bytes(a.to_be_bytes()),
                    )
                    .then_some((a, b))
                })
            })
            .unwrap();
        let child = node(&r, b, value, None, None);
        node(&r, a, value, None, Some(child));
        assert!(error(&r).contains("priority"));
    }
    #[test]
    fn metadata_unknown_content_and_broken_receipts_are_not_silently_skipped() {
        let (_t, r) = repo();
        insert(&r, b"GB\x01\xfeunsupported");
        assert!(error(&r).contains("unsupported object kind"));
        let (_t, r) = repo();
        let tx = r.db.raw_write_for_test().unwrap();
        tx.open_table(TableDefinition::<&str, &[u8]>::new("future-data"))
            .unwrap();
        tx.commit().unwrap();
        assert!(error(&r).contains("repository table inventory does not match its format"));
        let (_t, r) = repo();
        let request = CommitRequest {
            branch: "main".into(),
            transaction: TransactionId::from_bytes([1; 16]),
            expected_head: None,
            changes: vec![Change {
                element: ElementId::from_bytes([2; 16]),
                expected: None,
                value: Some(b"wall".to_vec()),
            }],
            message: "Draft".into(),
        };
        r.commit(&request).unwrap();
        let tx = r.db.raw_write_for_test().unwrap();
        tx.open_table(TRANSACTIONS)
            .unwrap()
            .remove(request.transaction.as_bytes().as_slice())
            .unwrap();
        tx.commit().unwrap();
        assert!(error(&r).contains("no transaction receipt"));
    }
    #[test]
    fn long_history_reuses_shared_node_verification() {
        let (_t, r) = repo();
        let mut head = None;
        for n in 0..200u128 {
            head = Some(
                r.commit(&CommitRequest {
                    branch: "main".into(),
                    transaction: TransactionId::from_bytes(n.to_be_bytes()),
                    expected_head: head,
                    changes: vec![Change {
                        element: ElementId::from_bytes(n.to_be_bytes()),
                        expected: None,
                        value: Some(b"shared resource".to_vec()),
                    }],
                    message: "Draft".into(),
                })
                .unwrap()
                .revision,
            );
        }
        let report = r.verify(MaintenanceLimits::default()).unwrap();
        let tx = r.db.begin_read().unwrap();
        assert_eq!(report.revisions, 200);
        assert_eq!(
            report.objects,
            tx.open_table(OBJECTS).unwrap().len().unwrap()
        );
        assert_eq!(report.blobs, 1);
    }

    #[test]
    fn compact_inspection_summaries_preserve_kinds_and_node_bounds() {
        for kind in [codec::BLOB, codec::REVISION, codec::MERGE_REVISION] {
            assert_eq!(Summary::decode(&[kind]).unwrap().kind, kind);
            let mut wrong_shape = [0; NODE_SUMMARY_BYTES];
            wrong_shape[0] = kind;
            assert!(Summary::decode(&wrong_shape).is_err());
        }
        let node = Summary {
            kind: codec::NODE,
            key: ElementId::from_bytes([2; 16]),
            min: ElementId::from_bytes([1; 16]),
            max: ElementId::from_bytes([3; 16]),
            height: 256,
        };
        assert!(Summary::decode(&[codec::NODE]).is_err());
        let decoded = Summary::decode(&node.encode_node()).unwrap();
        assert_eq!(
            (
                decoded.kind,
                decoded.key,
                decoded.min,
                decoded.max,
                decoded.height
            ),
            (node.kind, node.key, node.min, node.max, node.height)
        );
    }

    #[test]
    fn selected_parent_closure_deduplicates_shared_ancestors_and_limits_all_edges() {
        let (_directory, repository) = repo();
        let commit = |branch: &str, transaction: u8, expected_head, element: u8| {
            repository
                .commit(&CommitRequest {
                    branch: branch.into(),
                    transaction: TransactionId::from_bytes([transaction; 16]),
                    expected_head,
                    changes: vec![Change {
                        element: ElementId::from_bytes([element; 16]),
                        expected: None,
                        value: Some(vec![element]),
                    }],
                    message: "Selected closure".into(),
                })
                .unwrap()
                .revision
        };
        let base = commit("main", 31, None, 1);
        repository.create_branch("other", Some(base)).unwrap();
        let ours = commit("main", 32, Some(base), 2);
        let theirs = commit("other", 33, Some(base), 3);
        let tx = repository.db.begin_read().unwrap();
        let limits = MaintenanceLimits {
            max_revision_edges: 2,
            ..MaintenanceLimits::default()
        };
        let report = verify_selected_revisions(
            &tx,
            repository.project(),
            &[ours, theirs],
            limits,
            Instant::now(),
        )
        .unwrap();
        assert_eq!(report.revisions, 3);
        assert_eq!(report.transactions, 3);
        assert_eq!(report.revision_parent_edges, 2);
        assert_eq!(report.branches, 0);
        assert!(
            verify_selected_revisions(
                &tx,
                repository.project(),
                &[ours, theirs],
                MaintenanceLimits {
                    max_revision_edges: 1,
                    ..limits
                },
                Instant::now()
            )
            .is_err()
        );
    }
    #[test]
    fn selected_closure_rejects_wrong_kind_but_does_not_scan_unrelated_orphans() {
        let (_directory, repository) = repo();
        let revision = repository
            .commit(&CommitRequest {
                branch: "main".into(),
                transaction: TransactionId::from_bytes([34; 16]),
                expected_head: None,
                changes: vec![Change {
                    element: ElementId::from_bytes([1; 16]),
                    expected: None,
                    value: Some(vec![1]),
                }],
                message: "Selected evidence".into(),
            })
            .unwrap()
            .revision;
        let wrong = blob(&repository);
        insert(&repository, &codec::header(254));
        assert!(repository.verify(MaintenanceLimits::default()).is_err());
        let tx = repository.db.begin_read().unwrap();
        let report = verify_selected_revisions(
            &tx,
            repository.project(),
            &[revision],
            MaintenanceLimits::default(),
            Instant::now(),
        )
        .unwrap();
        assert_eq!(report.revisions, 1);
        assert!(
            verify_selected_revisions(
                &tx,
                repository.project(),
                &[wrong],
                MaintenanceLimits::default(),
                Instant::now()
            )
            .is_err()
        );
        assert!(
            verify_selected_revisions(
                &tx,
                ProjectId::from_bytes([255; 16]),
                &[revision],
                MaintenanceLimits::default(),
                Instant::now()
            )
            .is_err()
        );
    }
}
