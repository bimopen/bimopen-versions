// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use crate::{ContentId, ElementId, Error, ProjectId, Repository, Result, Revision, TransactionId};
use crate::{
    codec,
    repository::{META, OBJECTS, REFS, TRANSACTIONS, branch_name, read_head},
    tree::{self, Node},
};
use redb::{
    Database, Durability, ReadTransaction, ReadableTable, ReadableTableMetadata, TableDefinition,
};
use serde::Serialize;
use std::time::{Duration, Instant};

/// Explicit work budgets for full inspection and snapshot transfer. These are
/// cooperative deadlines; they cannot interrupt an operating-system I/O call.
#[derive(Clone, Copy, Debug)]
pub struct MaintenanceLimits {
    pub max_objects: u64,
    pub max_branches: u64,
    pub max_transactions: u64,
    pub max_object_bytes: u64,
    pub max_resource_bytes: u64,
    pub max_descriptor_bytes: u64,
    /// Temporary keys and canonical content per realization replay, independent of retained bytes.
    pub max_scratch_bytes: u64,
    pub max_bytes: u64,
    pub max_pending_work: usize,
    /// Additional resulting-depth node reads shared across one complete signed-history pass.
    /// Independent of the fixed per-request writer allowance and generated replay scratch.
    pub max_shape_reads: usize,
    pub max_duration: Duration,
}
impl Default for MaintenanceLimits {
    fn default() -> Self {
        Self {
            max_objects: 10_000_000,
            max_branches: 100_000,
            max_transactions: 2_000_000,
            max_object_bytes: 16 * 1024 * 1024 + 4,
            max_resource_bytes: 16 * 1024 * 1024 + 128,
            max_descriptor_bytes: 32 * 1024 * 1024,
            max_scratch_bytes: 64 * 1024 * 1024,
            max_bytes: 4 * 1024 * 1024 * 1024,
            max_pending_work: 100_000,
            max_shape_reads: tree::DEFAULT_MAX_SHAPE_READS,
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
    pub branches: u64,
    pub transactions: u64,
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
const VISITING: u8 = 255;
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
    fn encode(self) -> Vec<u8> {
        let mut b = vec![self.kind];
        b.extend_from_slice(self.key.as_bytes());
        b.extend_from_slice(self.min.as_bytes());
        b.extend_from_slice(self.max.as_bytes());
        b.extend_from_slice(&self.height.to_be_bytes());
        b
    }
    fn decode(b: &[u8]) -> Result<Self> {
        if b.len() != 51 {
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
    Revision,
}
enum Work {
    Enter(ContentId, Option<u8>),
    Finish(ContentId, Finish),
}
struct Inspector<'a> {
    objects: redb::ReadOnlyTable<&'static [u8], &'static [u8]>,
    transactions: redb::ReadOnlyTable<&'static [u8], &'static [u8]>,
    summaries: redb::Table<'a, &'static [u8], &'static [u8]>,
    limits: MaintenanceLimits,
    start: Instant,
    report: VerificationReport,
}
impl Inspector<'_> {
    fn cached(&self, id: ContentId) -> Result<Option<Summary>> {
        self.summaries
            .get(id.as_bytes().as_slice())?
            .map(|v| {
                if v.value() == [VISITING] {
                    Err(Error::Integrity("cyclic object dependency".into()))
                } else {
                    Summary::decode(v.value())
                }
            })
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
        self.summaries
            .insert(id.as_bytes().as_slice(), summary.encode().as_slice())?;
        Ok(())
    }
    fn inspect(&mut self, id: ContentId, expected: Option<u8>) -> Result<()> {
        let mut work = vec![Work::Enter(id, expected)];
        while let Some(step) = work.pop() {
            self.limits.deadline(self.start)?;
            if work.len().saturating_add(4) > self.limits.max_pending_work {
                return Err(Error::Limit("inspection pending work"));
            }
            match step {
                Work::Enter(id, expected) => {
                    if let Some(summary) = self.cached(id)? {
                        if expected.is_some_and(|kind| kind != summary.kind) {
                            return Err(Error::Integrity(
                                "dependency references the wrong object kind".into(),
                            ));
                        }
                        continue;
                    }
                    let bytes = self
                        .objects
                        .get(id.as_bytes().as_slice())?
                        .ok_or(Error::Missing(id))?;
                    let bytes = bytes.value();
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
                    if expected.is_some_and(|want| want != kind) {
                        return Err(Error::Integrity(
                            "dependency references the wrong object kind".into(),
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
                            self.report.blobs += 1;
                            self.save(id, Summary::simple(codec::BLOB))?;
                        }
                        codec::NODE => {
                            let node = Node::decode(bytes)?;
                            self.report.nodes += 1;
                            self.summaries
                                .insert(id.as_bytes().as_slice(), [VISITING].as_slice())?;
                            let (value, left, right) = (node.value, node.left, node.right);
                            work.push(Work::Finish(id, Finish::Node(node)));
                            if let Some(right) = right {
                                work.push(Work::Enter(right, Some(codec::NODE)));
                            }
                            if let Some(left) = left {
                                work.push(Work::Enter(left, Some(codec::NODE)));
                            }
                            work.push(Work::Enter(value, Some(codec::BLOB)));
                        }
                        codec::REVISION => {
                            let revision = Revision::decode(bytes)?;
                            self.report.revisions += 1;
                            if revision.project != self.report.project {
                                return Err(Error::Integrity("foreign project revision".into()));
                            }
                            let receipt = self
                                .transactions
                                .get(revision.transaction.as_bytes().as_slice())?
                                .ok_or_else(|| {
                                    Error::Integrity("revision has no transaction receipt".into())
                                })?;
                            if receipt.value().len() != 64
                                || receipt.value()[..32] != revision.request.as_bytes()[..]
                                || receipt.value()[32..] != id.as_bytes()[..]
                            {
                                return Err(Error::Integrity(
                                    "revision and transaction receipt disagree".into(),
                                ));
                            }
                            self.summaries
                                .insert(id.as_bytes().as_slice(), [VISITING].as_slice())?;
                            work.push(Work::Finish(id, Finish::Revision));
                            if let Some(root) = revision.root {
                                work.push(Work::Enter(root, Some(codec::NODE)));
                            }
                            if let Some(parent) = revision.parent {
                                work.push(Work::Enter(parent, Some(codec::REVISION)));
                            }
                        }
                        _ => return Err(Error::Integrity("unsupported object kind".into())),
                    }
                }
                Work::Finish(id, Finish::Revision) => {
                    self.save(id, Summary::simple(codec::REVISION))?
                }
                Work::Finish(id, Finish::Node(node)) => {
                    let mut summary = Summary {
                        kind: codec::NODE,
                        key: node.key,
                        min: node.key,
                        max: node.key,
                        height: 1,
                    };
                    self.summary(node.value, codec::BLOB)?;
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
                    self.save(id, summary)?;
                }
            }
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
    let profile = crate::schema::read_profile(tx)?;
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
    let file = tempfile::tempfile()?;
    let scratch = Database::builder()
        .set_cache_size(16 * 1024 * 1024)
        .create_file(file)?;
    let mut scratch_tx = scratch.begin_write()?;
    scratch_tx.set_durability(Durability::None)?;
    let mut inspector = Inspector {
        objects,
        transactions,
        summaries: scratch_tx.open_table(SUMMARIES)?,
        limits,
        start,
        report: VerificationReport {
            project,
            objects: 0,
            blobs: 0,
            nodes: 0,
            revisions: 0,
            branches: refs.len()?,
            transactions: tx.open_table(TRANSACTIONS)?.len()?,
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
        },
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
            inspector.inspect(head, Some(codec::REVISION))?;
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
        let bytes = receipt.value();
        if bytes.len() != 64 {
            return Err(Error::Integrity(
                "invalid transaction receipt length".into(),
            ));
        }
        let id = ContentId::from_bytes(bytes[32..].try_into().expect("length checked"));
        inspector.summary(id, codec::REVISION)?;
        let value = inspector
            .objects
            .get(id.as_bytes().as_slice())?
            .ok_or(Error::Missing(id))?;
        let revision = Revision::decode(value.value())?;
        if revision.transaction != transaction || revision.request.as_bytes() != &bytes[..32] {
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
impl Repository {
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
        insert(&r, b"GB\x01\x03unsupported");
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
}
