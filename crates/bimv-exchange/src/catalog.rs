// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Typed, append-only application catalog over the unchanged local-draft format.
use crate::bundle::write_bundle_checked;
use crate::{
    Advertisement, BundleReport, CATALOG_BRANCH, ExchangeLimits, branch_identity, stage_bundle,
    tracking_ref,
};
use bimv_core::record_read::RecordChangeEvent;
use bimv_core::{
    Change, CommitRequest, ContentId, ElementId, Error, IncomingRef, IntakeReport, Limits, NodeId,
    ProjectId, Receipt, RecordReadLimits, Repository, RepositoryProfile, Result, TransactionId,
    tree,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Bound::{Excluded, Unbounded},
    path::Path,
    sync::{Arc, Mutex, OnceLock},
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
/// A named local branch and the exact head expected when it is observed.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BranchObservation {
    pub branch: String,
    pub origin: NodeId,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub expected_head: Option<ContentId>,
}

#[derive(Clone, Debug, Serialize)]
pub struct PublishBatchReport {
    pub advertisements: Vec<Advertisement>,
    pub receipt: Option<Receipt>,
    pub catalog: CatalogStatus,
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
#[derive(Clone)]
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
    max_record_bytes: usize,
}

struct CatalogCacheEntry {
    epoch: bimv_core::RepositoryCacheEpoch,
    catalog: Arc<Catalog>,
}

#[derive(Clone, Copy)]
struct AppendAuditDelta {
    work: usize,
    tree_work: u64,
    tree_reads: u64,
    tree_bytes: u64,
}

struct AppendCacheUpdate {
    before_epoch: Option<bimv_core::RepositoryCacheEpoch>,
    delta: AppendAuditDelta,
}

// One bounded entry keeps memory predictable. The epoch is process-local and
// changes after every native write; reopening a repository cannot reuse it.
static CATALOG_CACHE: OnceLock<Mutex<Option<CatalogCacheEntry>>> = OnceLock::new();

fn catalog_cache() -> &'static Mutex<Option<CatalogCacheEntry>> {
    CATALOG_CACHE.get_or_init(|| Mutex::new(None))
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
// Hard ceiling for historical tree-comparison work. Each new append is
// measured exactly with the core's prospective-tree preview before commit.
const MAX_TREE_TASKS_PER_HISTORY_WORK: u64 = 4096;
// Conservative logical charges for the retained maps, B-tree nodes and values.
const ROW_INDEX_ENTRY_BYTES: u64 = 96;
const ADVERTISEMENT_INDEX_ENTRY_BYTES: u64 = 96;
const ADVERTISEMENT_VALUE_OVERHEAD_BYTES: u64 = 256;
const HISTORY_INDEX_ENTRY_BYTES: u64 = 64;
const MAX_CACHED_CATALOG_BYTES: usize = 32 << 20;
const MAX_CACHED_CATALOG_STAGING_BYTES: u64 = 64 << 20;
fn header_key() -> ElementId {
    key(b"bimv/exchange/catalog/header/v1\0", None)
}
fn ad_key(id: ContentId) -> ElementId {
    key(b"bimv/exchange/catalog/advertisement/v1\0", Some(id))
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
            .saturating_mul(MAX_TREE_TASKS_PER_HISTORY_WORK);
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
        max_record_bytes: 0,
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
            catalog.max_record_bytes = catalog.max_record_bytes.max(value.len());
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
fn cache_fits(catalog: &Catalog, limits: ExchangeLimits) -> bool {
    let tree_work_limit = u64::try_from(limits.catalog.max_history_work)
        .unwrap_or(u64::MAX)
        .saturating_mul(MAX_TREE_TASKS_PER_HISTORY_WORK);
    let tree_read_limit = tree_work_limit.saturating_mul(MAX_TREE_NODES_PER_TASK);
    let scratch_required = u64::try_from(limits.catalog.max_record_bytes)
        .unwrap_or(u64::MAX)
        .checked_add(catalog.staging_bytes)
        .and_then(|bytes| {
            let children = staging_bytes_for(catalog.ads.len(), 64)
                .ok()?
                .checked_add(staging_bytes_for(catalog.rows.len(), ROW_INDEX_ENTRY_BYTES).ok()?)?
                .checked_add(
                    staging_bytes_for(catalog.row_ads.len(), ADVERTISEMENT_INDEX_ENTRY_BYTES)
                        .ok()?,
                )?;
            bytes.checked_add(children)
        });
    catalog.bytes <= MAX_CACHED_CATALOG_BYTES
        && catalog.staging_bytes <= MAX_CACHED_CATALOG_STAGING_BYTES
        && catalog.ads.len() <= limits.catalog.max_advertisements
        && catalog.bytes <= limits.catalog.max_catalog_bytes
        && catalog.max_record_bytes <= limits.catalog.max_record_bytes
        && catalog.work <= limits.catalog.max_history_work
        && catalog.tree_work <= tree_work_limit
        && catalog.tree_reads <= tree_read_limit
        && catalog.tree_bytes <= tree_read_limit.saturating_mul(MAX_TREE_NODE_BYTES)
        && scratch_required.is_some_and(|required| required <= limits.maintenance.max_scratch_bytes)
}

fn load(repo: &Repository, head: ContentId, limits: ExchangeLimits) -> Result<Arc<Catalog>> {
    native(repo)?;
    let epoch = repo.cache_epoch();
    if let Some(epoch) = &epoch
        && let Ok(cache) = catalog_cache().lock()
        && let Some(entry) = cache.as_ref()
        && entry.epoch == *epoch
        && entry.catalog.head == head
        && cache_fits(&entry.catalog, limits)
        && repo.cache_epoch().as_ref() == Some(epoch)
    {
        return Ok(Arc::clone(&entry.catalog));
    }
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
    Ok(Arc::new(latest))
}
fn preflight_append(
    repo: &Repository,
    current: &Catalog,
    request: &CommitRequest,
    limits: ExchangeLimits,
    start: Instant,
) -> Result<AppendAuditDelta> {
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
        .saturating_mul(MAX_TREE_TASKS_PER_HISTORY_WORK);
    let read_limit = tree_limit.saturating_mul(MAX_TREE_NODES_PER_TASK);
    let byte_limit = read_limit.saturating_mul(MAX_TREE_NODE_BYTES);
    let remaining_work = tree_limit
        .checked_sub(current.tree_work)
        .ok_or(Error::Limit("catalog history tree work"))?;
    let remaining_reads = read_limit
        .checked_sub(current.tree_reads)
        .ok_or(Error::Limit("catalog history tree reads"))?;
    let remaining_bytes = byte_limit
        .checked_sub(current.tree_bytes)
        .ok_or(Error::Limit("catalog history tree bytes"))?;
    let staging_remaining = limits
        .maintenance
        .max_scratch_bytes
        .checked_sub(current.staging_bytes)
        .ok_or(Error::Limit("catalog staging bytes"))?;
    let report = repo.preview_commit_changes(
        request,
        tree::ChangeLimits {
            max_node_reads: remaining_reads,
            max_read_bytes: remaining_bytes,
            max_changes: request.changes.len(),
            max_pending_work: 2048,
            max_work: remaining_work,
        },
        staging_remaining,
        remaining(limits, start)?.maintenance.max_duration,
    )?;
    current
        .tree_work
        .checked_add(report.work)
        .filter(|value| *value <= tree_limit)
        .ok_or(Error::Limit("catalog history tree work"))?;
    current
        .tree_reads
        .checked_add(report.nodes_read)
        .filter(|value| *value <= read_limit)
        .ok_or(Error::Limit("catalog history tree reads"))?;
    current
        .tree_bytes
        .checked_add(report.node_bytes)
        .filter(|value| *value <= byte_limit)
        .ok_or(Error::Limit("catalog history tree bytes"))?;
    Ok(AppendAuditDelta {
        work: request
            .changes
            .len()
            .checked_mul(2)
            .and_then(|work| work.checked_add(1))
            .ok_or(Error::Limit("catalog history work"))?,
        tree_work: report.work,
        tree_reads: report.nodes_read,
        tree_bytes: report.node_bytes,
    })
}

/// Advance only a cache entry that was fully audited at the immediately prior
/// generation. A fresh, preflighted append has a complete deterministic delta;
/// ambiguous receipts, intervening writes, or shared references fall back to a
/// cold audit on the next operation.
fn advance_catalog_cache(
    repo: &Repository,
    catalog_handle: &mut Arc<Catalog>,
    additions: &[Advertisement],
    request: &CommitRequest,
    receipt: &Receipt,
    update: AppendCacheUpdate,
    limits: ExchangeLimits,
) {
    if receipt.replayed
        || request.expected_head != Some(catalog_handle.head)
        || additions.is_empty()
        || additions.len() != request.changes.len()
    {
        return;
    }
    let Some(after_epoch) = repo.cache_epoch() else {
        return;
    };
    if current_head(repo).ok() != Some(receipt.revision) {
        return;
    }
    let Ok(mut cache) = catalog_cache().lock() else {
        return;
    };
    let was_cached = cache.as_ref().is_some_and(|entry| {
        Some(entry.epoch.clone()) == update.before_epoch
            && Arc::ptr_eq(&entry.catalog, catalog_handle)
    });
    if !was_cached {
        return;
    }
    drop(cache.take());
    let Some(catalog) = Arc::get_mut(catalog_handle) else {
        return;
    };
    let mut added_bytes = 0usize;
    let mut added_staging = HISTORY_INDEX_ENTRY_BYTES;
    // The private request was built from these additions in the same order.
    // Reuse the exact committed record bytes for the cached row commitments.
    for (ad, change) in additions.iter().zip(&request.changes) {
        let id = ad.id();
        let element = ad_key(id);
        if change.element != element
            || change.expected.is_some()
            || catalog.ads.contains_key(&id)
            || catalog.rows.contains_key(&element)
        {
            return;
        }
        let Some(value) = change.value.as_deref() else {
            return;
        };
        let Some(overhead) = u64::try_from(ad.name.len())
            .ok()
            .and_then(|name| ADVERTISEMENT_VALUE_OVERHEAD_BYTES.checked_add(name))
        else {
            return;
        };
        let Some(staging) = ROW_INDEX_ENTRY_BYTES
            .checked_add(ADVERTISEMENT_INDEX_ENTRY_BYTES)
            .and_then(|bytes| bytes.checked_add(overhead))
        else {
            return;
        };
        let Some(next_bytes) = added_bytes.checked_add(value.len()) else {
            return;
        };
        let Some(next_staging) = added_staging.checked_add(staging) else {
            return;
        };
        added_bytes = next_bytes;
        added_staging = next_staging;
        catalog.max_record_bytes = catalog.max_record_bytes.max(value.len());
        catalog.rows.insert(element, Repository::blob_id(value));
        catalog.row_ads.insert(element, id);
        catalog.ads.insert(id, ad.clone());
    }
    let Some(total_bytes) = catalog.bytes.checked_add(added_bytes) else {
        return;
    };
    let Some(staging_bytes) = catalog.staging_bytes.checked_add(added_staging) else {
        return;
    };
    let Some(work) = catalog.work.checked_add(update.delta.work) else {
        return;
    };
    let Some(tree_work) = catalog.tree_work.checked_add(update.delta.tree_work) else {
        return;
    };
    let Some(tree_reads) = catalog.tree_reads.checked_add(update.delta.tree_reads) else {
        return;
    };
    let Some(tree_bytes) = catalog.tree_bytes.checked_add(update.delta.tree_bytes) else {
        return;
    };
    if !catalog.history.insert(receipt.revision) {
        return;
    }
    catalog.head = receipt.revision;
    catalog.bytes = total_bytes;
    catalog.staging_bytes = staging_bytes;
    catalog.work = work;
    catalog.tree_work = tree_work;
    catalog.tree_reads = tree_reads;
    catalog.tree_bytes = tree_bytes;
    if !cache_fits(catalog, limits) || repo.cache_epoch().as_ref() != Some(&after_epoch) {
        return;
    }
    *cache = Some(CatalogCacheEntry {
        epoch: after_epoch,
        catalog: Arc::clone(catalog_handle),
    });
}
fn status(repo: &Repository, catalog: &Catalog) -> CatalogStatus {
    CatalogStatus {
        project: repo.project(),
        head: catalog.head,
        advertisements: catalog.ads.len() as u64,
    }
}
fn aliases(repo: &Repository, catalog: &Arc<Catalog>, limits: ExchangeLimits) -> Result<()> {
    let epoch = repo.cache_epoch();
    if let (Some(epoch), Ok(cache)) = (epoch.as_ref(), catalog_cache().lock())
        && cache
            .as_ref()
            .is_some_and(|entry| entry.epoch == *epoch && Arc::ptr_eq(&entry.catalog, catalog))
        && repo.cache_epoch().as_ref() == Some(epoch)
    {
        return Ok(());
    }
    advertisement_aliases(repo, &catalog.ads, limits)?;
    if let Some(epoch) = epoch.filter(|epoch| repo.cache_epoch().as_ref() == Some(epoch))
        && let Ok(mut cache) = catalog_cache().lock()
    {
        *cache = Some(CatalogCacheEntry {
            epoch,
            catalog: Arc::clone(catalog),
        });
    }
    Ok(())
}
fn cached_alias_epoch(
    repo: &Repository,
    catalog: &Arc<Catalog>,
    limits: ExchangeLimits,
) -> Option<bimv_core::RepositoryCacheEpoch> {
    let epoch = repo.cache_epoch()?;
    if !cache_fits(catalog, limits) {
        return None;
    }
    let cache = catalog_cache().lock().ok()?;
    cache.as_ref().and_then(|entry| {
        (entry.epoch == epoch && Arc::ptr_eq(&entry.catalog, catalog)).then_some(epoch)
    })
}
fn advertisement_aliases(
    repo: &Repository,
    advertisements: &BTreeMap<ContentId, Advertisement>,
    limits: ExchangeLimits,
) -> Result<()> {
    let start = Instant::now();
    for (id, ad) in advertisements {
        deadline(limits, start)?;
        advertisement_alias(repo, *id, ad, limits, start)?;
    }
    Ok(())
}
fn advertisement_alias(
    repo: &Repository,
    id: ContentId,
    ad: &Advertisement,
    limits: ExchangeLimits,
    start: Instant,
) -> Result<()> {
    deadline(limits, start)?;
    match repo.head(&tracking_ref(id)) {
        Ok(head) if head != ad.head => Err(Error::Integrity(
            "tracking reference disagrees with catalog".into(),
        )),
        Ok(_) | Err(Error::BranchMissing(_)) => Ok(()),
        Err(error) => Err(error),
    }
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
    let additions = all
        .iter()
        .filter(|(id, _)| !base.ads.contains_key(id))
        .map(|(_, advertisement)| advertisement.clone())
        .collect::<Vec<_>>();
    request_additions(base, &additions, transaction, message, limits)
}
fn request_additions(
    base: &Catalog,
    additions: &[Advertisement],
    transaction: TransactionId,
    message: &str,
    limits: ExchangeLimits,
) -> Result<Option<CommitRequest>> {
    if additions.len()
        > limits
            .catalog
            .max_advertisements
            .saturating_sub(base.ads.len())
    {
        return Err(Error::Limit("catalog advertisements"));
    }
    let mut changes = Vec::new();
    let mut bytes = base.bytes;
    let mut new_ids = BTreeSet::new();
    let mut new_elements = BTreeSet::new();
    for ad in additions {
        ad.validate()?;
        if ad.project != additions[0].project {
            return Err(Error::Invalid("mixed projects in catalog additions".into()));
        }
        let id = ad.id();
        if base.ads.contains_key(&id) || !new_ids.insert(id) {
            return Err(Error::Integrity("duplicate catalog addition".into()));
        }
        let element = ad_key(id);
        if base.rows.contains_key(&element) || !new_elements.insert(element) {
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
    bimv_core::draft::request_bytes(
        additions.first().expect("nonempty additions").project,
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

fn guard_additions(
    repo: &Repository,
    current: &Catalog,
    request: &CommitRequest,
    additions: &[Advertisement],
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
        if additions
            .iter()
            .any(|ad| current.ads.get(&ad.id()) != Some(ad))
        {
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
    let batch = publish_batch(
        repo,
        &[BranchObservation {
            branch: input.branch.clone(),
            origin: input.origin,
            expected_head: input.expected_head,
        }],
        input.expected_catalog_head,
        input.transaction,
        limits,
    )?;
    Ok(PublishReport {
        advertisement: batch
            .advertisements
            .into_iter()
            .next()
            .expect("one observation"),
        receipt: batch.receipt,
        catalog: batch.catalog,
    })
}

fn check_observed_heads(repo: &Repository, observations: &[BranchObservation]) -> Result<()> {
    for observation in observations {
        if repo.head(&observation.branch)? != observation.expected_head {
            return Err(Error::HeadChanged);
        }
    }
    Ok(())
}

/// Publish a bounded set of branch observations in one durable catalog
/// transaction. Branch heads are checked before a fresh commit; observations
/// name immutable revisions and do not promise future branch freshness.
pub fn publish_batch(
    repo: &mut Repository,
    observations: &[BranchObservation],
    expected_catalog_head: ContentId,
    transaction: TransactionId,
    limits: ExchangeLimits,
) -> Result<PublishBatchReport> {
    let start = Instant::now();
    if observations.is_empty() {
        return Err(Error::Invalid("empty catalog publication batch".into()));
    }
    if observations.len() > limits.catalog.max_advertisements {
        return Err(Error::Limit("catalog advertisements"));
    }
    deadline(limits, start)?;
    let mut current = load(repo, current_head(repo)?, remaining(limits, start)?)?;
    let alias_epoch = repo.cache_epoch();
    aliases(repo, &current, remaining(limits, start)?)?;
    let verified_alias_epoch = cached_alias_epoch(repo, &current, limits);
    let alternate_base = if current.head == expected_catalog_head {
        None
    } else {
        Some(load(
            repo,
            expected_catalog_head,
            staging_remaining(remaining(limits, start)?, current.staging_bytes)?,
        )?)
    };
    let base = alternate_base.as_ref().unwrap_or(&current);
    let base_staging_bytes = base.staging_bytes;
    let mut advertisements = Vec::new();
    let mut observed = BTreeSet::new();
    let mut expected_heads = BTreeMap::new();
    for observation in observations {
        deadline(limits, start)?;
        if !observed.insert((observation.origin, observation.branch.as_str())) {
            return Err(Error::Invalid(
                "duplicate branch observation in catalog batch".into(),
            ));
        }
        if expected_heads
            .insert(observation.branch.as_str(), observation.expected_head)
            .is_some_and(|prior| prior != observation.expected_head)
        {
            return Err(Error::HeadChanged);
        }
        let ad = Advertisement {
            project: repo.project(),
            origin: observation.origin,
            branch: branch_identity(repo.project(), observation.origin, &observation.branch),
            name: observation.branch.clone(),
            head: observation.expected_head,
        };
        ad.validate()?;
        if let Some(head) = ad.head {
            repo.bounded_revision_envelope(head)?;
        }
        advertisements.push(ad);
    }
    let same_base = alternate_base.is_none();
    let mut additions = Vec::new();
    if same_base {
        for ad in &advertisements {
            match current.ads.get(&ad.id()) {
                Some(existing) if existing == ad => {}
                Some(_) => return Err(Error::Integrity("advertisement identity collision".into())),
                None => additions.push(ad.clone()),
            }
        }
    }
    let all = if same_base {
        None
    } else {
        Some(merged(base, &advertisements, limits)?)
    };
    let changes = if same_base {
        if !additions.is_empty() {
            let before_alias_check = repo.cache_epoch();
            if verified_alias_epoch.is_some() && before_alias_check == verified_alias_epoch {
                for ad in &additions {
                    advertisement_alias(repo, ad.id(), ad, limits, start)?;
                }
                if repo.cache_epoch() != verified_alias_epoch {
                    return Err(Error::HeadChanged);
                }
            } else {
                let mut candidate = current.ads.clone();
                for ad in &additions {
                    candidate.insert(ad.id(), ad.clone());
                }
                advertisement_aliases(repo, &candidate, remaining(limits, start)?)?;
            }
        }
        request_additions(
            base,
            &additions,
            transaction,
            "Publish offline branch observation v1",
            limits,
        )?
    } else {
        let all = all.as_ref().expect("stale base has merged catalog");
        advertisement_aliases(repo, all, remaining(limits, start)?)?;
        request(
            base,
            all,
            transaction,
            "Publish offline branch observation v1",
            limits,
        )?
    };
    repo.set_limits(draft_limits(limits)?)?;
    // This is a validated captured observation, not a promise that concurrent
    // publication cannot advance the catalog before the caller receives it.
    let mut observed_catalog = status(repo, &current);
    let next_advertisements = if same_base {
        current.ads.len().saturating_add(additions.len()) as u64
    } else {
        all.as_ref().expect("stale base has merged catalog").len() as u64
    };
    let receipt = if let Some(request) = changes {
        let retained = if same_base {
            guard_additions(repo, &current, &request, &additions, limits, start)?
        } else {
            guard(
                repo,
                &current,
                &request,
                all.as_ref().expect("stale base has merged catalog"),
                limits,
                start,
            )?
        };
        if let Some(receipt) = retained {
            Some(receipt)
        } else {
            let head_guards: Vec<_> = expected_heads.into_iter().collect();
            let before_epoch = repo.cache_epoch();
            let append_delta = preflight_append(repo, &current, &request, limits, start)?;
            deadline(limits, start)?;
            let receipt = repo.commit_in_local_draft_with_head_guards(
                &request,
                &head_guards,
                Some(alias_epoch.as_ref().ok_or(Error::HeadChanged)?),
            )?;
            if !receipt.replayed {
                let additions = if same_base {
                    additions.clone()
                } else {
                    all.as_ref()
                        .expect("stale base has merged catalog")
                        .values()
                        .filter(|ad| current.ads.get(&ad.id()) != Some(*ad))
                        .cloned()
                        .collect::<Vec<_>>()
                };
                advance_catalog_cache(
                    repo,
                    &mut current,
                    &additions,
                    &request,
                    &receipt,
                    AppendCacheUpdate {
                        before_epoch,
                        delta: append_delta,
                    },
                    limits,
                );
            }
            if receipt.replayed {
                // A concurrent exact publication can win after our first
                // retained lookup. Its acknowledgment is historical, so prove
                // its actual transition and current typed ancestry before
                // returning any retained success. Fresh ACKs never enter here.
                let occupied_staging = current
                    .staging_bytes
                    .checked_add(base_staging_bytes)
                    .ok_or(Error::Limit("catalog staging bytes"))?;
                let current = load(
                    repo,
                    current_head(repo)?,
                    staging_remaining(remaining(limits, start)?, occupied_staging)?,
                )?;
                aliases(repo, &current, remaining(limits, start)?)?;
                let verified = (if same_base {
                    guard_additions(repo, &current, &request, &additions, limits, start)?
                } else {
                    guard(
                        repo,
                        &current,
                        &request,
                        all.as_ref().expect("stale base has merged catalog"),
                        limits,
                        start,
                    )?
                })
                .ok_or_else(|| {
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
        if current.head != expected_catalog_head {
            return Err(Error::HeadChanged);
        }
        check_observed_heads(repo, observations)?;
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
    Ok(PublishBatchReport {
        advertisements,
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
    write_bundle_checked(
        repo,
        &ads,
        destination,
        staging,
        remaining(limits, start)?,
        |snapshot, limits| check_export_catalog(snapshot, &catalog, limits),
    )
}
fn check_export_catalog(
    repo: &Repository,
    catalog: &Catalog,
    limits: ExchangeLimits,
) -> Result<()> {
    if current_head(repo)? != catalog.head {
        return Err(Error::HeadChanged);
    }
    advertisement_aliases(repo, &catalog.ads, limits)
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
    let mut current = load(repo, current_head(repo)?, remaining(limits, start)?)?;
    let alias_epoch = repo.cache_epoch().ok_or(Error::HeadChanged)?;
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
    let mut append_update = None;
    if let Some(request) = &request {
        if guard(repo, &current, request, &all, limits, start)?.is_none() {
            let before_epoch = repo.cache_epoch();
            let delta = preflight_append(repo, &current, request, limits, start)?;
            append_update = Some(AppendCacheUpdate {
                before_epoch,
                delta,
            });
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
    let intake = repo.intake_local_draft_at_epoch(
        source.repository(),
        &incoming,
        request.as_ref(),
        intake_limits,
        &alias_epoch,
    )?;
    if let (Some(receipt), Some(update), Some(request)) =
        (&intake.catalog, append_update, request.as_ref())
        && !receipt.replayed
    {
        let additions = all
            .values()
            .filter(|ad| current.ads.get(&ad.id()) != Some(*ad))
            .cloned()
            .collect::<Vec<_>>();
        advance_catalog_cache(
            repo,
            &mut current,
            &additions,
            request,
            receipt,
            update,
            limits,
        );
    }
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
        .range((after.map_or(Unbounded, Excluded), Unbounded));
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

#[cfg(test)]
mod export_tests {
    use super::*;

    #[test]
    fn export_refuses_a_backup_with_a_newer_catalog_than_its_captured_observations() {
        let directory = tempfile::tempdir().unwrap();
        let mut repo = Repository::create(
            directory.path().join("repo"),
            ProjectId::from_bytes([31; 16]),
        )
        .unwrap();
        let limits = ExchangeLimits::default();
        let first = initialize(&mut repo, TransactionId::from_bytes([1; 16]), limits).unwrap();
        let captured = load(&repo, first.head, limits).unwrap();
        publish(
            &mut repo,
            &PublishRequest {
                branch: "main".into(),
                origin: NodeId::from_bytes([1; 16]),
                expected_head: None,
                expected_catalog_head: first.head,
                transaction: TransactionId::from_bytes([2; 16]),
            },
            limits,
        )
        .unwrap();
        let destination = directory.path().join("bundle");
        assert!(matches!(
            write_bundle_checked(
                &mut repo,
                &[],
                &destination,
                directory.path(),
                limits,
                |snapshot, limits| check_export_catalog(snapshot, &captured, limits)
            ),
            Err(Error::HeadChanged)
        ));
        assert!(!destination.exists());
    }
}
