// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Typed, append-only application catalog over the unchanged local-draft format.
use crate::{
    Advertisement, BundleReport, CATALOG_BRANCH, ExchangeLimits, branch_identity, stage_bundle,
    tracking_ref, write_bundle,
};
use gitb_core::record_read::RecordChangeEvent;
use gitb_core::{
    Change, CommitRequest, ContentId, ElementId, Error, IncomingRef, IntakeReport, Limits, NodeId,
    ProjectId, Receipt, RecordReadLimits, Repository, RepositoryProfile, Result, TransactionId,
    tree,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    time::Instant,
};

#[derive(Clone, Debug, Serialize)]
pub struct CatalogStatus {
    pub project: ProjectId,
    /// A validated observation, which concurrent publication can make historical.
    pub head: ContentId,
    pub advertisements: u64,
}
#[derive(Clone, Debug)]
pub struct PublishRequest {
    pub branch: String,
    pub origin: NodeId,
    pub expected_head: Option<ContentId>,
    pub expected_catalog_head: ContentId,
    pub transaction: TransactionId,
}
#[derive(Clone, Debug, Serialize)]
pub struct PublishReport {
    pub advertisement: Advertisement,
    pub receipt: Option<Receipt>,
    pub catalog: CatalogStatus,
}
#[derive(Clone, Debug)]
pub struct ImportRequest {
    pub transaction: TransactionId,
    pub expected_catalog_head: ContentId,
    pub expected_bundle: Option<ContentId>,
}
#[derive(Clone, Debug, Serialize)]
pub struct ImportReport {
    pub bundle: BundleReport,
    pub intake: IntakeReport,
    pub catalog: CatalogStatus,
    /// Requested logical additions relative to the guarded base; unchanged on an exact replay.
    pub advertisements_added: u64,
}
#[derive(Clone, Debug, Serialize)]
pub struct AdvertisementPage {
    pub catalog: CatalogStatus,
    pub items: Vec<Advertisement>,
    pub next: Option<ContentId>,
}
#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", deny_unknown_fields)]
enum Record {
    Header { profile: u16, project: ProjectId },
    Advertisement { value: Advertisement },
}
struct Catalog {
    head: ContentId,
    ads: BTreeMap<ContentId, Advertisement>,
    rows: BTreeMap<ElementId, ContentId>,
    row_ads: BTreeMap<ElementId, ContentId>,
    bytes: usize,
    history: BTreeSet<ContentId>,
    work: usize,
    tree_work: u64,
    tree_reads: u64,
    tree_bytes: u64,
    staging_bytes: u64,
}
fn key(domain: &[u8], id: Option<ContentId>) -> ElementId {
    let mut hash = Sha256::new();
    hash.update(domain);
    if let Some(id) = id {
        hash.update(id.as_bytes());
    }
    ElementId::from_bytes(
        hash.finalize()[..16]
            .try_into()
            .expect("fixed digest length"),
    )
}
const MAX_TREE_NODE_BYTES: u64 = 128;
// A Compare task can expose one depth-bounded search spine in each tree.
const MAX_TREE_NODES_PER_TASK: u64 = 2 * (tree::MAX_DEPTH as u64 + 1);
// Reserve sixteen maximum tree depths per newly appended row for comparison,
// pivot and emission tasks before making the catalog transition durable.
const MAX_TREE_TASKS_PER_ADVERTISEMENT: u64 = 4096;
// Conservative logical charges for the retained maps, B-tree nodes and values.
const ROW_INDEX_ENTRY_BYTES: u64 = 96;
const ADVERTISEMENT_INDEX_ENTRY_BYTES: u64 = 96;
const ADVERTISEMENT_VALUE_OVERHEAD_BYTES: u64 = 256;
const HISTORY_INDEX_ENTRY_BYTES: u64 = 64;
fn header_key() -> ElementId {
    key(b"gitb/exchange/catalog/header/v1\0", None)
}
fn ad_key(id: ContentId) -> ElementId {
    key(b"gitb/exchange/catalog/advertisement/v1\0", Some(id))
}
fn encode(record: &Record) -> Result<Vec<u8>> {
    serde_json::to_vec(record).map_err(|_| Error::Invalid("catalog encoding".into()))
}
fn native(repo: &Repository) -> Result<()> {
    if repo.profile()? != RepositoryProfile::LocalDraft {
        return Err(Error::Invalid(
            "offline exchange requires LocalDraft".into(),
        ));
    }
    Ok(())
}
fn draft_limits(limits: ExchangeLimits) -> Result<Limits> {
    let max_changes = limits
        .catalog
        .max_advertisements
        .checked_add(1)
        .ok_or(Error::Limit("catalog records"))?;
    Ok(Limits {
        max_changes,
        max_value_bytes: limits.catalog.max_record_bytes,
        max_commit_bytes: limits.catalog.max_catalog_bytes,
        max_message_bytes: 4096,
    })
}
fn current_head(repo: &Repository) -> Result<ContentId> {
    repo.head(CATALOG_BRANCH)?
        .ok_or_else(|| Error::Invalid("exchange catalog is not initialized".into()))
}
struct Audit {
    start: Instant,
    remaining: usize,
    used: usize,
    tree_work_remaining: u64,
    tree_reads_remaining: u64,
    tree_bytes_remaining: u64,
    tree_work: u64,
    tree_reads: u64,
    tree_bytes: u64,
    staging_remaining: u64,
    staging_used: u64,
    catalog_staging: u64,
}
impl Audit {
    fn new(limits: ExchangeLimits) -> Self {
        let structural = u64::try_from(limits.catalog.max_history_work)
            .unwrap_or(u64::MAX)
            .saturating_mul(MAX_TREE_TASKS_PER_ADVERTISEMENT);
        let tree_reads = structural.saturating_mul(MAX_TREE_NODES_PER_TASK);
        Self {
            start: Instant::now(),
            remaining: limits.catalog.max_history_work,
            used: 0,
            tree_work_remaining: structural,
            tree_reads_remaining: tree_reads,
            tree_bytes_remaining: tree_reads.saturating_mul(MAX_TREE_NODE_BYTES),
            tree_work: 0,
            tree_reads: 0,
            tree_bytes: 0,
            staging_remaining: limits.maintenance.max_scratch_bytes,
            staging_used: 0,
            catalog_staging: 0,
        }
    }

    fn charge(&mut self, limits: ExchangeLimits) -> Result<()> {
        deadline(limits, self.start)?;
        self.remaining = self
            .remaining
            .checked_sub(1)
            .ok_or(Error::Limit("catalog history work"))?;
        self.used += 1;
        Ok(())
    }

    fn change_limits(&self) -> tree::ChangeLimits {
        tree::ChangeLimits {
            max_node_reads: self.tree_reads_remaining,
            max_read_bytes: self.tree_bytes_remaining,
            max_changes: self.remaining,
            max_pending_work: 2048,
            max_work: self.tree_work_remaining,
        }
    }

    fn charge_tree(&mut self, report: tree::ChangeReport, limits: ExchangeLimits) -> Result<()> {
        deadline(limits, self.start)?;
        self.tree_work_remaining = self
            .tree_work_remaining
            .checked_sub(report.work)
            .ok_or(Error::Limit("catalog history tree work"))?;
        self.tree_reads_remaining = self
            .tree_reads_remaining
            .checked_sub(report.nodes_read)
            .ok_or(Error::Limit("catalog history tree reads"))?;
        self.tree_bytes_remaining = self
            .tree_bytes_remaining
            .checked_sub(report.node_bytes)
            .ok_or(Error::Limit("catalog history tree bytes"))?;
        self.tree_work = self
            .tree_work
            .checked_add(report.work)
            .ok_or(Error::Limit("catalog history tree work"))?;
        self.tree_reads = self
            .tree_reads
            .checked_add(report.nodes_read)
            .ok_or(Error::Limit("catalog history tree reads"))?;
        self.tree_bytes = self
            .tree_bytes
            .checked_add(report.node_bytes)
            .ok_or(Error::Limit("catalog history tree bytes"))?;
        Ok(())
    }

    fn charge_catalog_staging(&mut self, bytes: u64) -> Result<()> {
        self.staging_remaining = self
            .staging_remaining
            .checked_sub(bytes)
            .ok_or(Error::Limit("catalog staging bytes"))?;
        self.staging_used = self
            .staging_used
            .checked_add(bytes)
            .ok_or(Error::Limit("catalog staging bytes"))?;
        self.catalog_staging = self
            .catalog_staging
            .checked_add(bytes)
            .ok_or(Error::Limit("catalog staging bytes"))?;
        Ok(())
    }

    fn charge_temporary_staging(&mut self, bytes: u64) -> Result<()> {
        self.staging_remaining = self
            .staging_remaining
            .checked_sub(bytes)
            .ok_or(Error::Limit("catalog staging bytes"))?;
        self.staging_used = self
            .staging_used
            .checked_add(bytes)
            .ok_or(Error::Limit("catalog staging bytes"))?;
        Ok(())
    }
}

fn staging_bytes_for(count: usize, per_entry: u64) -> Result<u64> {
    u64::try_from(count)
        .unwrap_or(u64::MAX)
        .checked_mul(per_entry)
        .ok_or(Error::Limit("catalog staging bytes"))
}

fn decode_row(
    repo: &Repository,
    element: ElementId,
    value: &[u8],
    max_record_bytes: usize,
) -> Result<Record> {
    if value.len() > max_record_bytes {
        return Err(Error::Limit("catalog record bytes"));
    }
    let record: Record = serde_json::from_slice(value)
        .map_err(|_| Error::Integrity("invalid exchange catalog record".into()))?;
    if encode(&record)? != value {
        return Err(Error::Integrity(
            "noncanonical exchange catalog record".into(),
        ));
    }
    match &record {
        Record::Header { profile, project } => {
            if element != header_key() || *profile != 1 || *project != repo.project() {
                return Err(Error::Integrity(
                    "incompatible exchange catalog header".into(),
                ));
            }
        }
        Record::Advertisement { value: ad } => {
            ad.validate()?;
            if ad.project != repo.project() || element != ad_key(ad.id()) {
                return Err(Error::Integrity(
                    "exchange catalog identity mismatch".into(),
                ));
            }
            if let Some(head) = ad.head {
                repo.bounded_revision_envelope(head)?;
            }
        }
    }
    Ok(record)
}
fn snapshot(
    repo: &Repository,
    head: ContentId,
    limits: ExchangeLimits,
    audit: &mut Audit,
) -> Result<Catalog> {
    let mut catalog = Catalog {
        head,
        ads: BTreeMap::new(),
        rows: BTreeMap::new(),
        row_ads: BTreeMap::new(),
        bytes: 0,
        history: BTreeSet::new(),
        work: 0,
        tree_work: 0,
        tree_reads: 0,
        tree_bytes: 0,
        staging_bytes: 0,
    };
    let mut header = false;
    repo.visit_records(
        head,
        RecordReadLimits {
            max_records: limits
                .catalog
                .max_advertisements
                .checked_add(1)
                .ok_or(Error::Limit("catalog records"))?,
            max_total_bytes: limits.catalog.max_catalog_bytes,
            max_value_bytes: limits.catalog.max_record_bytes,
        },
        |element, value| {
            audit.charge(limits)?;
            let record = decode_row(repo, element, value, limits.catalog.max_record_bytes)?;
            match record {
                Record::Header { profile, project } => {
                    audit.charge_catalog_staging(ROW_INDEX_ENTRY_BYTES)?;
                    if header || profile != 1 || project != repo.project() {
                        return Err(Error::Integrity(
                            "incompatible exchange catalog header".into(),
                        ));
                    }
                    header = true;
                }
                Record::Advertisement { value: ad } => {
                    let value_overhead = ADVERTISEMENT_VALUE_OVERHEAD_BYTES
                        .checked_add(u64::try_from(ad.name.len()).unwrap_or(u64::MAX))
                        .ok_or(Error::Limit("catalog staging bytes"))?;
                    audit.charge_catalog_staging(
                        ROW_INDEX_ENTRY_BYTES
                            .checked_add(ADVERTISEMENT_INDEX_ENTRY_BYTES)
                            .and_then(|bytes| bytes.checked_add(value_overhead))
                            .ok_or(Error::Limit("catalog staging bytes"))?,
                    )?;
                    let id = ad.id();
                    if catalog.ads.len() >= limits.catalog.max_advertisements {
                        return Err(Error::Limit("catalog advertisements"));
                    }
                    if catalog.ads.insert(id, ad).is_some() {
                        return Err(Error::Integrity("duplicate catalog advertisement".into()));
                    }
                    catalog.row_ads.insert(element, id);
                }
            }
            catalog.bytes = catalog
                .bytes
                .checked_add(value.len())
                .ok_or(Error::Limit("catalog bytes"))?;
            catalog.rows.insert(element, Repository::blob_id(value));
            Ok(())
        },
    )?;
    if !header {
        return Err(Error::Integrity("missing exchange catalog header".into()));
    }
    Ok(catalog)
}
/// Inspect the latest complete catalog and then audit each changed catalog row
/// along its retained first-parent history. Historical append-only checks read
/// only the previous values of changed rows.
fn load(repo: &Repository, head: ContentId, limits: ExchangeLimits) -> Result<Catalog> {
    native(repo)?;
    let mut audit = Audit::new(limits);
    audit.charge_temporary_staging(
        u64::try_from(limits.catalog.max_record_bytes).unwrap_or(u64::MAX),
    )?;
    audit.charge(limits)?;
    let mut revision_id = head;
    let mut revision = repo.bounded_revision(revision_id)?;
    let mut latest = snapshot(repo, head, limits, &mut audit)?;
    audit.charge_catalog_staging(HISTORY_INDEX_ENTRY_BYTES)?;
    latest.history.insert(head);
    let child_set_bytes = staging_bytes_for(latest.ads.len(), 64)?;
    let child_rows_bytes = staging_bytes_for(latest.rows.len(), ROW_INDEX_ENTRY_BYTES)?;
    let child_row_ads_bytes =
        staging_bytes_for(latest.row_ads.len(), ADVERTISEMENT_INDEX_ENTRY_BYTES)?;
    let child_staging = child_set_bytes
        .checked_add(child_rows_bytes)
        .and_then(|bytes| bytes.checked_add(child_row_ads_bytes))
        .ok_or(Error::Limit("catalog staging bytes"))?;
    audit.charge_temporary_staging(child_staging)?;
    let mut child = latest.ads.keys().copied().collect::<BTreeSet<_>>();
    let mut child_rows = latest.rows.clone();
    let mut child_row_ads = latest.row_ads.clone();
    while let Some(parent) = revision.parent {
        audit.charge(limits)?;
        audit.charge_catalog_staging(HISTORY_INDEX_ENTRY_BYTES)?;
        if !latest.history.insert(parent) {
            return Err(Error::Integrity("cyclic catalog history".into()));
        }
        let older = repo.bounded_revision(parent)?;
        if older.root != revision.root {
            let changes = repo.visit_changes_preflight(
                parent,
                revision_id,
                audit.change_limits(),
                |event| match event {
                    RecordChangeEvent::BeforeStructureHash { .. }
                    | RecordChangeEvent::BeforeTask => deadline(limits, audit.start),
                    RecordChangeEvent::Changed {
                        element,
                        before,
                        after,
                    } => {
                        audit.charge(limits)?;
                        let current = child_rows.get(&element);
                        if current.copied() != after {
                            return Err(Error::Integrity(
                                "catalog transition child value mismatch".into(),
                            ));
                        }
                        match before {
                            Some(expected) => {
                                let previous = repo
                                    .value_with_limit(
                                        parent,
                                        element,
                                        limits.catalog.max_record_bytes,
                                    )?
                                    .ok_or_else(|| {
                                        Error::Integrity(
                                            "catalog transition parent value is missing".into(),
                                        )
                                    })?;
                                if Repository::blob_id(&previous) != expected {
                                    return Err(Error::Integrity(
                                        "catalog transition parent value mismatch".into(),
                                    ));
                                }
                                match decode_row(
                                    repo,
                                    element,
                                    &previous,
                                    limits.catalog.max_record_bytes,
                                )? {
                                    Record::Header { .. } => {
                                        if current.copied() != before {
                                            return Err(Error::Integrity(
                                                "catalog history changed its header".into(),
                                            ));
                                        }
                                    }
                                    Record::Advertisement { value: ad } => {
                                        let id = ad.id();
                                        if !child.contains(&id) || current.copied() != before {
                                            return Err(Error::Integrity(
                                                "catalog history removed or changed an advertisement".into(),
                                            ));
                                        }
                                        child_row_ads.insert(element, id);
                                    }
                                }
                                child_rows.insert(element, expected);
                            }
                            None => {
                                if element == header_key() {
                                    return Err(Error::Integrity(
                                        "catalog history added a header after initialization".into(),
                                    ));
                                }
                                let id = child_row_ads.remove(&element).ok_or_else(|| {
                                    Error::Integrity(
                                        "catalog history added a non-advertisement record".into(),
                                    )
                                })?;
                                if !child.remove(&id) {
                                    return Err(Error::Integrity(
                                        "catalog history added an unknown advertisement".into(),
                                    ));
                                }
                                child_rows.remove(&element);
                            }
                        }
                        Ok(())
                    }
                },
            )?;
            audit.charge_tree(changes, limits)?;
        }
        revision_id = parent;
        revision = older;
    }
    latest.work = audit.used;
    latest.tree_work = audit.tree_work;
    latest.tree_reads = audit.tree_reads;
    latest.tree_bytes = audit.tree_bytes;
    latest.staging_bytes = audit.catalog_staging;
    Ok(latest)
}
fn preflight_append(
    current: &Catalog,
    request: &CommitRequest,
    limits: ExchangeLimits,
) -> Result<()> {
    let work = current
        .work
        .checked_add(
            request
                .changes
                .len()
                .checked_mul(2)
                .ok_or(Error::Limit("catalog history work"))?,
        )
        .and_then(|n| n.checked_add(1))
        .ok_or(Error::Limit("catalog history work"))?;
    if work > limits.catalog.max_history_work {
        return Err(Error::Limit("catalog history work"));
    }
    let tree_limit = u64::try_from(limits.catalog.max_history_work)
        .unwrap_or(u64::MAX)
        .saturating_mul(MAX_TREE_TASKS_PER_ADVERTISEMENT);
    let next_tree_work = u64::try_from(request.changes.len())
        .unwrap_or(u64::MAX)
        .saturating_mul(MAX_TREE_TASKS_PER_ADVERTISEMENT)
        .saturating_add(2);
    if current.tree_work.saturating_add(next_tree_work) > tree_limit {
        return Err(Error::Limit("catalog history tree work"));
    }
    let read_limit = tree_limit.saturating_mul(MAX_TREE_NODES_PER_TASK);
    let next_tree_reads = next_tree_work.saturating_mul(MAX_TREE_NODES_PER_TASK);
    if current.tree_reads.saturating_add(next_tree_reads) > read_limit {
        return Err(Error::Limit("catalog history tree reads"));
    }
    let byte_limit = read_limit.saturating_mul(MAX_TREE_NODE_BYTES);
    let next_tree_bytes = next_tree_reads.saturating_mul(MAX_TREE_NODE_BYTES);
    if current.tree_bytes.saturating_add(next_tree_bytes) > byte_limit {
        return Err(Error::Limit("catalog history tree bytes"));
    }
    Ok(())
}
fn status(repo: &Repository, catalog: &Catalog) -> CatalogStatus {
    CatalogStatus {
        project: repo.project(),
        head: catalog.head,
        advertisements: catalog.ads.len() as u64,
    }
}
fn aliases(repo: &Repository, catalog: &Catalog, limits: ExchangeLimits) -> Result<()> {
    advertisement_aliases(repo, &catalog.ads, limits)
}
fn advertisement_aliases(
    repo: &Repository,
    advertisements: &BTreeMap<ContentId, Advertisement>,
    limits: ExchangeLimits,
) -> Result<()> {
    let start = Instant::now();
    for (id, ad) in advertisements {
        deadline(limits, start)?;
        match repo.head(&tracking_ref(*id)) {
            Ok(head) if head != ad.head => {
                return Err(Error::Integrity(
                    "tracking reference disagrees with catalog".into(),
                ));
            }
            Ok(_) | Err(Error::BranchMissing(_)) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}
fn deadline(limits: ExchangeLimits, start: Instant) -> Result<()> {
    if start.elapsed() >= limits.maintenance.max_duration {
        return Err(Error::Limit("exchange duration"));
    }
    Ok(())
}
fn remaining(mut limits: ExchangeLimits, start: Instant) -> Result<ExchangeLimits> {
    limits.maintenance = crate::bundle::remaining_after(limits, start.elapsed())?;
    Ok(limits)
}
fn staging_remaining(mut limits: ExchangeLimits, used: u64) -> Result<ExchangeLimits> {
    limits.maintenance.max_scratch_bytes = limits
        .maintenance
        .max_scratch_bytes
        .checked_sub(used)
        .ok_or(Error::Limit("catalog staging bytes"))?;
    Ok(limits)
}

fn merged(
    base: &Catalog,
    ads: &[Advertisement],
    limits: ExchangeLimits,
) -> Result<BTreeMap<ContentId, Advertisement>> {
    let mut all = base.ads.clone();
    if ads.len() > limits.catalog.max_advertisements {
        return Err(Error::Limit("catalog advertisements"));
    }
    for ad in ads {
        ad.validate()?;
        let id = ad.id();
        if let Some(existing) = all.get(&id) {
            if existing != ad {
                return Err(Error::Integrity("advertisement identity collision".into()));
            }
        } else {
            if all.len() >= limits.catalog.max_advertisements {
                return Err(Error::Limit("catalog advertisements"));
            }
            all.insert(id, ad.clone());
        }
    }
    Ok(all)
}
fn request(
    base: &Catalog,
    all: &BTreeMap<ContentId, Advertisement>,
    transaction: TransactionId,
    message: &str,
    limits: ExchangeLimits,
) -> Result<Option<CommitRequest>> {
    let mut changes = Vec::new();
    let mut bytes = base.bytes;
    let mut keys = base
        .rows
        .keys()
        .copied()
        .collect::<std::collections::BTreeSet<_>>();
    for (id, ad) in all {
        if base.ads.contains_key(id) {
            continue;
        }
        let element = ad_key(*id);
        if !keys.insert(element) {
            return Err(Error::Integrity("catalog record identity collision".into()));
        }
        let value = encode(&Record::Advertisement { value: ad.clone() })?;
        if value.len() > limits.catalog.max_record_bytes {
            return Err(Error::Limit("catalog record bytes"));
        }
        bytes = bytes
            .checked_add(value.len())
            .ok_or(Error::Limit("catalog bytes"))?;
        if bytes > limits.catalog.max_catalog_bytes {
            return Err(Error::Limit("catalog bytes"));
        }
        changes.push(Change {
            element,
            expected: None,
            value: Some(value),
        });
    }
    if changes.is_empty() {
        return Ok(None);
    }
    let request = CommitRequest {
        branch: CATALOG_BRANCH.into(),
        transaction,
        expected_head: Some(base.head),
        changes,
        message: message.into(),
    };
    gitb_core::draft::request_bytes(
        all.values().next().expect("nonempty additions").project,
        &request,
        draft_limits(limits)?,
    )?;
    Ok(Some(request))
}
/// A copied transaction row alone cannot establish a local catalog transition.
/// Replays must be exact and remain in the current catalog branch's ancestry.
fn guard(
    repo: &Repository,
    current: &Catalog,
    request: &CommitRequest,
    all: &BTreeMap<ContentId, Advertisement>,
    limits: ExchangeLimits,
    start: Instant,
) -> Result<Option<Receipt>> {
    if let Some(receipt) = repo.retained_draft_receipt(request)? {
        repo.verify_draft_revision(receipt.revision, request, draft_limits(limits)?)?;
        deadline(limits, start)?;
        if !current.history.contains(&receipt.revision) {
            return Err(Error::Integrity(
                "catalog receipt is not in local catalog history".into(),
            ));
        }
        if all.iter().any(|(id, ad)| current.ads.get(id) != Some(ad)) {
            return Err(Error::Integrity(
                "catalog replay lost advertisements".into(),
            ));
        }
        Ok(Some(receipt))
    } else {
        if request.expected_head != Some(current.head) {
            return Err(Error::HeadChanged);
        }
        Ok(None)
    }
}

pub fn initialize(
    repo: &mut Repository,
    transaction: TransactionId,
    limits: ExchangeLimits,
) -> Result<CatalogStatus> {
    native(repo)?;
    let start = Instant::now();
    deadline(limits, start)?;
    if limits.catalog.max_history_work < 2 {
        return Err(Error::Limit("catalog history work"));
    }
    match repo.head(CATALOG_BRANCH) {
        Ok(Some(head)) => return catalog_status_at(repo, head, limits),
        Ok(None) => {}
        Err(Error::BranchMissing(_)) => repo.create_branch(CATALOG_BRANCH, None)?,
        Err(e) => return Err(e),
    }
    let value = encode(&Record::Header {
        profile: 1,
        project: repo.project(),
    })?;
    if value.len() > limits.catalog.max_record_bytes
        || value.len() > limits.catalog.max_catalog_bytes
    {
        return Err(Error::Limit("catalog header bytes"));
    }
    repo.set_limits(draft_limits(limits)?)?;
    // The complete prospective catalog is this already canonical, bounded
    // header alone. Capture return facts before any authoritative publication.
    let project = repo.project();
    deadline(limits, start)?;
    let request = CommitRequest {
        branch: CATALOG_BRANCH.into(),
        transaction,
        expected_head: None,
        changes: vec![Change {
            element: header_key(),
            expected: None,
            value: Some(value),
        }],
        message: "Initialize offline exchange catalog v1".into(),
    };
    let receipt = repo.commit(&request)?;
    if receipt.replayed {
        // A retained matching header is not proof of its actual tree result.
        // This historical verification never follows a fresh acknowledgment.
        repo.verify_draft_revision(receipt.revision, &request, draft_limits(limits)?)?;
    }
    // Only fixed return fields follow a fresh durable acknowledgment. The
    // verified retained request has this same known header-only result.
    Ok(CatalogStatus {
        project,
        head: receipt.revision,
        advertisements: 0,
    })
}
fn catalog_status_at(
    repo: &Repository,
    head: ContentId,
    limits: ExchangeLimits,
) -> Result<CatalogStatus> {
    let start = Instant::now();
    let catalog = load(repo, head, remaining(limits, start)?)?;
    aliases(repo, &catalog, remaining(limits, start)?)?;
    Ok(status(repo, &catalog))
}
pub fn catalog_status(repo: &Repository, limits: ExchangeLimits) -> Result<CatalogStatus> {
    catalog_status_at(repo, current_head(repo)?, limits)
}

pub fn publish(
    repo: &mut Repository,
    input: &PublishRequest,
    limits: ExchangeLimits,
) -> Result<PublishReport> {
    let start = Instant::now();
    deadline(limits, start)?;
    let current = load(repo, current_head(repo)?, remaining(limits, start)?)?;
    aliases(repo, &current, remaining(limits, start)?)?;
    let alternate_base = if current.head == input.expected_catalog_head {
        None
    } else {
        Some(load(
            repo,
            input.expected_catalog_head,
            staging_remaining(remaining(limits, start)?, current.staging_bytes)?,
        )?)
    };
    let base = alternate_base.as_ref().unwrap_or(&current);
    let ad = Advertisement {
        project: repo.project(),
        origin: input.origin,
        branch: branch_identity(repo.project(), input.origin, &input.branch),
        name: input.branch.clone(),
        head: input.expected_head,
    };
    ad.validate()?;
    if let Some(head) = ad.head {
        repo.bounded_revision_envelope(head)?;
    }
    let all = merged(base, std::slice::from_ref(&ad), limits)?;
    // Validate new aliases as well as the current catalog before the writer.
    // Otherwise a pre-existing mismatched alias could make post-ACK catalog
    // inspection fail after this publication had already become durable.
    advertisement_aliases(repo, &all, remaining(limits, start)?)?;
    let request = request(
        base,
        &all,
        input.transaction,
        "Publish offline branch observation v1",
        limits,
    )?;
    repo.set_limits(draft_limits(limits)?)?;
    // This is a validated captured observation, not a promise that concurrent
    // publication cannot advance the catalog before the caller receives it.
    let mut observed_catalog = status(repo, &current);
    let next_advertisements = all.len() as u64;
    let receipt = if let Some(request) = request {
        if let Some(receipt) = guard(repo, &current, &request, &all, limits, start)? {
            Some(receipt)
        } else {
            if repo.head(&input.branch)? != input.expected_head {
                return Err(Error::HeadChanged);
            }
            preflight_append(&current, &request, limits)?;
            deadline(limits, start)?;
            let receipt = repo.commit(&request)?;
            if receipt.replayed {
                // A concurrent exact publication can win after our first
                // retained lookup. Its acknowledgment is historical, so prove
                // its actual transition and current typed ancestry before
                // returning any retained success. Fresh ACKs never enter here.
                let occupied_staging = current
                    .staging_bytes
                    .checked_add(base.staging_bytes)
                    .ok_or(Error::Limit("catalog staging bytes"))?;
                let current = load(
                    repo,
                    current_head(repo)?,
                    staging_remaining(remaining(limits, start)?, occupied_staging)?,
                )?;
                aliases(repo, &current, remaining(limits, start)?)?;
                let verified =
                    guard(repo, &current, &request, &all, limits, start)?.ok_or_else(|| {
                        Error::Integrity("raced catalog receipt is no longer retained".into())
                    })?;
                if verified.revision != receipt.revision {
                    return Err(Error::Integrity("raced catalog receipt changed".into()));
                }
                observed_catalog = status(repo, &current);
            }
            Some(receipt)
        }
    } else {
        if current.head != input.expected_catalog_head
            || repo.head(&input.branch)? != input.expected_head
        {
            return Err(Error::HeadChanged);
        }
        None
    };
    let catalog = match &receipt {
        Some(receipt) if !receipt.replayed => CatalogStatus {
            project: observed_catalog.project,
            head: receipt.revision,
            advertisements: next_advertisements,
        },
        _ => observed_catalog,
    };
    Ok(PublishReport {
        advertisement: ad,
        receipt,
        catalog,
    })
}
pub fn export(
    repo: &mut Repository,
    destination: &Path,
    staging: &Path,
    limits: ExchangeLimits,
) -> Result<BundleReport> {
    let start = Instant::now();
    let catalog = load(repo, current_head(repo)?, remaining(limits, start)?)?;
    aliases(repo, &catalog, remaining(limits, start)?)?;
    let ads = catalog.ads.values().cloned().collect::<Vec<_>>();
    write_bundle(repo, &ads, destination, staging, remaining(limits, start)?)
}
pub fn import(
    repo: &mut Repository,
    path: &Path,
    staging: &Path,
    input: &ImportRequest,
    limits: ExchangeLimits,
) -> Result<ImportReport> {
    let start = Instant::now();
    deadline(limits, start)?;
    let source = stage_bundle(path, staging, remaining(limits, start)?)?;
    if source.project() != repo.project() {
        return Err(Error::Invalid("exchange project mismatch".into()));
    }
    if input
        .expected_bundle
        .is_some_and(|id| id != source.checksum())
    {
        return Err(Error::Integrity(
            "unexpected exchange bundle checksum".into(),
        ));
    }
    let current = load(repo, current_head(repo)?, remaining(limits, start)?)?;
    aliases(repo, &current, remaining(limits, start)?)?;
    let base = load(
        repo,
        input.expected_catalog_head,
        staging_remaining(remaining(limits, start)?, current.staging_bytes)?,
    )?;
    let all = merged(&base, source.advertisements(), limits)?;
    let mut incoming = Vec::with_capacity(source.advertisements().len());
    for ad in source.advertisements() {
        deadline(limits, start)?;
        let id = ad.id();
        let alias = tracking_ref(id);
        match repo.head(&alias) {
            Ok(head) => {
                if current.ads.get(&id) != Some(ad) || head != ad.head {
                    return Err(Error::Integrity(
                        "occupied incoming reference has no exact catalog mapping".into(),
                    ));
                }
            }
            Err(Error::BranchMissing(_)) => {}
            Err(error) => return Err(error),
        }
        incoming.push(IncomingRef {
            alias,
            head: ad.head,
        });
    }
    let request = request(
        &base,
        &all,
        input.transaction,
        "Retain incoming branch observations v1",
        limits,
    )?;
    repo.set_limits(draft_limits(limits)?)?;
    if let Some(request) = &request {
        if guard(repo, &current, request, &all, limits, start)?.is_none() {
            preflight_append(&current, request, limits)?;
        }
    } else if current.head != input.expected_catalog_head {
        return Err(Error::HeadChanged);
    }
    let added = all.len() - base.ads.len();
    let mut intake_limits = remaining(limits, start)?.maintenance;
    intake_limits.rebase_audit =
        crate::bundle::subtract_audit(intake_limits.rebase_audit, source.report().ref_event_audit)?;
    // Stage the entire return state before authoritative publication. An exact
    // historical retry reports this validated preflight observation; a fresh
    // catalog ACK supplies its exact new head below. Neither promises a head
    // that remains current after another participant publishes.
    let observed_catalog = CatalogStatus {
        project: repo.project(),
        head: current.head,
        advertisements: current.ads.len() as u64,
    };
    let next_advertisements = all.len() as u64;
    let bundle = source.report().clone();
    let intake = repo.intake_local_draft(
        source.repository(),
        &incoming,
        request.as_ref(),
        intake_limits,
    )?;
    let catalog = match &intake.catalog {
        Some(receipt) if !receipt.replayed => CatalogStatus {
            project: observed_catalog.project,
            head: receipt.revision,
            advertisements: next_advertisements,
        },
        _ => observed_catalog,
    };
    Ok(ImportReport {
        bundle,
        intake,
        catalog,
        advertisements_added: added as u64,
    })
}
pub fn list(
    repo: &Repository,
    after: Option<ContentId>,
    limit: usize,
    limits: ExchangeLimits,
) -> Result<AdvertisementPage> {
    if limit == 0 || limit > 1000 {
        return Err(Error::Limit("advertisement page size"));
    }
    let start = Instant::now();
    let catalog = load(repo, current_head(repo)?, remaining(limits, start)?)?;
    aliases(repo, &catalog, remaining(limits, start)?)?;
    let mut values = catalog
        .ads
        .iter()
        .filter(|(id, _)| after.is_none_or(|after| **id > after));
    let items = values
        .by_ref()
        .take(limit)
        .map(|(_, ad)| ad.clone())
        .collect::<Vec<_>>();
    let next = if values.next().is_some() {
        items.last().map(Advertisement::id)
    } else {
        None
    };
    Ok(AdvertisementPage {
        catalog: status(repo, &catalog),
        items,
        next,
    })
}
