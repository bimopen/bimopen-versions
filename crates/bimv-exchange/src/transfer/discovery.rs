// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Read-only cache observations; no project-history or maintenance authority.
use super::*;
use bimv_core::adapter::{Cancellation, NeverCancelled};
use std::{collections::BTreeMap, io};
#[derive(Clone, Copy, Debug)]
pub struct DiscoveryLimits {
    pub max_output_transfers: usize,
    pub max_output_bytes: usize,
    pub max_scanned_files: usize,
    pub max_reference_edges: usize,
    pub max_hash_bytes: u64,
    pub max_control_bytes: usize,
}
impl Default for DiscoveryLimits {
    fn default() -> Self {
        Self {
            max_output_transfers: 100,
            max_output_bytes: 1 << 20,
            max_scanned_files: 200_000,
            max_reference_edges: 1_000_000,
            max_hash_bytes: 2 << 30,
            max_control_bytes: 16 << 20,
        }
    }
}
#[derive(Clone, Debug, Serialize)]
pub struct CacheTransfer {
    pub id: ContentId,
    pub project: bimv_core::ProjectId,
    pub checksum: ContentId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delta_head: Option<ContentId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replica_snapshot: Option<ContentId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ref_event: Option<ContentId>,
    pub total_bytes: u64,
    pub total_chunks: usize,
    pub retained_chunks: usize,
    pub missing_chunks: usize,
    pub transport_complete: bool,
    pub assembly_present: bool,
    pub assembly_verified: bool,
}
#[derive(Clone, Debug, Serialize)]
pub struct CacheListReport {
    pub transfers: Vec<CacheTransfer>,
    pub next: Option<ContentId>,
    pub omitted_pending_transfer: Option<ContentId>,
    pub pending_maintenance: bool,
}
/// Retained metadata from one complete verified cache scan.
/// Paging this observation does not reopen the cache or authorize intake.
pub struct CacheObservation {
    rows: Vec<CacheTransfer>,
    omitted_pending_transfer: Option<ContentId>,
    pending_maintenance: bool,
    limits: DiscoveryLimits,
    duration: std::time::Duration,
}

impl CacheObservation {
    /// Return a page from the same observation using an exclusive transfer ID.
    pub fn page(&self, after: Option<ContentId>, limit: usize) -> Result<CacheListReport> {
        self.page_with_deadline(after, limit, Deadline::new(self.duration))
    }

    fn page_with_deadline(
        &self,
        after: Option<ContentId>,
        limit: usize,
        deadline: Deadline,
    ) -> Result<CacheListReport> {
        if !(1..=self.limits.max_output_transfers).contains(&limit) {
            return Err(Error::Limit("discovery output count"));
        }
        let start = after.map_or(0, |after| self.rows.partition_point(|row| row.id <= after));
        let end = start.saturating_add(limit).min(self.rows.len());
        let transfers = self.rows[start..end].to_vec();
        let next = if end < self.rows.len() {
            transfers.last().map(|row| row.id)
        } else {
            None
        };
        let report = CacheListReport {
            transfers,
            next,
            omitted_pending_transfer: self.omitted_pending_transfer,
            pending_maintenance: self.pending_maintenance,
        };
        output(&report, self.limits, deadline)?;
        Ok(report)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MaintenancePhase {
    Pending,
    Completed,
}
#[derive(Debug, Serialize)]
pub struct MaintenanceObservation {
    pub phase: MaintenancePhase,
    pub request: MaintenanceRequest,
    pub checkpoint: ContentId,
    pub removed_files: usize,
    pub removed_bytes: u64,
    pub retired_transfer: Option<ContentId>,
}
#[derive(Debug, Serialize)]
pub struct MaintenanceStatus {
    pub published: Option<MaintenanceObservation>,
    pub unpublished: Option<MaintenanceObservation>,
    pub remaining_files_verified: bool,
}
fn observation(c: &Checkpoint) -> MaintenanceObservation {
    MaintenanceObservation {
        phase: if c.done == 0 {
            MaintenancePhase::Pending
        } else {
            MaintenancePhase::Completed
        },
        request: c.plan.request.clone(),
        checkpoint: c.id,
        removed_files: c.plan.removed_files,
        removed_bytes: c.plan.removed_bytes,
        retired_transfer: c.plan.retire.as_ref().and_then(|s| s.parse().ok()),
    }
}
struct Counter {
    bytes: usize,
    maximum: usize,
}
impl io::Write for Counter {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        let n = self
            .bytes
            .checked_add(b.len())
            .filter(|n| *n <= self.maximum)
            .ok_or_else(|| io::Error::other("discovery output bytes"))?;
        self.bytes = n;
        Ok(b.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
fn output<T: Serialize>(value: &T, l: DiscoveryLimits, d: Deadline) -> Result<()> {
    d.check()?;
    let mut count = Counter {
        bytes: 0,
        maximum: l.max_output_bytes,
    };
    serde_json::to_writer(&mut count, value).map_err(|_| Error::Limit("discovery output bytes"))?;
    d.check()
}
fn controls(
    root: &Path,
    t: Limits,
    l: DiscoveryLimits,
    d: Deadline,
) -> Result<(Option<Checkpoint>, Option<Checkpoint>)> {
    for name in names(root, 5, || d.check())? {
        if !matches!(
            name.as_str(),
            "chunks" | "transfers" | ".bimv-transfer.lock" | MARKER | PARTIAL
        ) {
            return Err(invalid("unknown discovery cache root entry"));
        }
    }
    let mut remaining = l.max_control_bytes.min(t.max_manifest_bytes);
    let mut read = |name: &str| -> Result<Option<Checkpoint>> {
        let path = root.join(name);
        let Some(len) = cache::regular(&path)? else {
            return Ok(None);
        };
        let len = usize::try_from(len).map_err(|_| limit())?;
        if len > remaining {
            return Err(Error::Limit("discovery control bytes"));
        }
        remaining -= len;
        Ok(Some(read_checkpoint(&path, len, d)?))
    };
    let published = read(MARKER)?;
    let unpublished = read(PARTIAL)?;
    if let Some(c) = &unpublished {
        if c.done != 0 {
            return Err(invalid("unpublished maintenance phase"));
        }
        match &published {
            Some(p) if p.id == c.id && p.plan.request == c.plan.request => {}
            Some(p) if p.done == 1 && c.plan.request.expected_previous == Some(p.id) => {}
            None if c.plan.request.expected_previous.is_none() => {}
            _ => return Err(invalid("unpublished maintenance predecessor")),
        }
    }
    d.check()?;
    Ok((published, unpublished))
}
/// Inspect exact control claims only. Remaining cache contents are not proved.
pub fn maintenance_status(root: &Path, t: Limits, l: DiscoveryLimits) -> Result<MaintenanceStatus> {
    let d = Deadline::new(t.max_duration);
    let owner = CacheOwner::maintenance_open(root, t, d)?;
    let (published, unpublished) = controls(&owner.root, t, l, d)?;
    let report = MaintenanceStatus {
        published: published.as_ref().map(observation),
        unpublished: unpublished.as_ref().map(observation),
        remaining_files_verified: false,
    };
    output(&report, l, d)?;
    Ok(report)
}
struct Scan {
    files: usize,
    edges: usize,
    bytes: u64,
}
impl Scan {
    fn file(&mut self, len: u64, l: DiscoveryLimits) -> Result<()> {
        self.files = self.files.checked_add(1).ok_or_else(limit)?;
        self.bytes = self.bytes.checked_add(len).ok_or_else(limit)?;
        if self.files > l.max_scanned_files || self.bytes > l.max_hash_bytes {
            return Err(Error::Limit("discovery content work"));
        }
        Ok(())
    }
    fn edges(&mut self, n: usize, l: DiscoveryLimits) -> Result<()> {
        self.edges = self.edges.checked_add(n).ok_or_else(limit)?;
        if self.edges > l.max_reference_edges {
            return Err(Error::Limit("discovery reference work"));
        }
        Ok(())
    }
}
#[derive(Clone, Copy)]
enum CacheScope {
    All,
    ModelDeltas(ProjectId),
    RefEvents(ProjectId),
}

/// Validate the complete bounded cache once, then return an exclusive-ID page.
pub fn list_cache(
    root: &Path,
    t: Limits,
    l: DiscoveryLimits,
    after: Option<ContentId>,
) -> Result<CacheListReport> {
    list_cache_scope(root, t, l, after, CacheScope::All, &NeverCancelled)
}

/// Validate the bounded cache and page only model deltas for this project.
pub fn list_cached_model_deltas(
    root: &Path,
    project: ProjectId,
    t: Limits,
    l: DiscoveryLimits,
    after: Option<ContentId>,
) -> Result<CacheListReport> {
    list_cached_model_deltas_cancellable(root, project, t, l, after, &NeverCancelled)
}

/// Cooperatively stop cache verification between directory entries and hash blocks.
/// Cancellation drops the cache lock and returns an interrupted I/O error.
pub fn list_cached_model_deltas_cancellable(
    root: &Path,
    project: ProjectId,
    t: Limits,
    l: DiscoveryLimits,
    after: Option<ContentId>,
    cancellation: &dyn Cancellation,
) -> Result<CacheListReport> {
    list_cache_scope(
        root,
        t,
        l,
        after,
        CacheScope::ModelDeltas(project),
        cancellation,
    )
}

/// Capture all eligible model delta descriptors and release the cache lock.
/// A later page describes this observation even if the cache has changed.
pub fn observe_cached_model_deltas(
    root: &Path,
    project: ProjectId,
    t: Limits,
    l: DiscoveryLimits,
    cancellation: &dyn Cancellation,
) -> Result<CacheObservation> {
    scan_cache_scope(
        root,
        t,
        l,
        CacheScope::ModelDeltas(project),
        cancellation,
        Deadline::new(t.max_duration),
    )
}

/// Validate the bounded cache and page explicit reference events for a project.
pub fn list_cached_ref_events(
    root: &Path,
    project: ProjectId,
    t: Limits,
    l: DiscoveryLimits,
    after: Option<ContentId>,
) -> Result<CacheListReport> {
    list_cache_scope(
        root,
        t,
        l,
        after,
        CacheScope::RefEvents(project),
        &NeverCancelled,
    )
}

fn list_cache_scope(
    root: &Path,
    t: Limits,
    l: DiscoveryLimits,
    after: Option<ContentId>,
    scope: CacheScope,
    cancellation: &dyn Cancellation,
) -> Result<CacheListReport> {
    let deadline = Deadline::new(t.max_duration);
    let observation = scan_cache_scope(root, t, l, scope, cancellation, deadline)?;
    let report = observation.page_with_deadline(after, l.max_output_transfers, deadline)?;
    if cancellation.is_cancelled() {
        return Err(io::Error::from(io::ErrorKind::Interrupted).into());
    }
    Ok(report)
}

fn scan_cache_scope(
    root: &Path,
    t: Limits,
    l: DiscoveryLimits,
    scope: CacheScope,
    cancellation: &dyn Cancellation,
    d: Deadline,
) -> Result<CacheObservation> {
    if l.max_output_transfers == 0 {
        return Err(Error::Limit("discovery output count"));
    }
    let check = || {
        if cancellation.is_cancelled() {
            return Err(io::Error::from(io::ErrorKind::Interrupted).into());
        }
        d.check()
    };
    check()?;
    let owner = CacheOwner::maintenance_open(root, t, d)?;
    let root = &owner.root;
    let (published, unpublished) = controls(root, t, l, d)?;
    check()?;
    let pending = unpublished
        .as_ref()
        .or_else(|| published.as_ref().filter(|c| c.done == 0));
    let mut scan = Scan {
        files: 0,
        edges: 0,
        bytes: 0,
    };
    let mut actual = BTreeMap::new();
    let mut chunks = BTreeMap::new();
    let mut cache_bytes = 0u64;
    for name in names(&root.join("chunks"), t.max_cache_entries, check)? {
        let id: ContentId = name.parse()?;
        if id.to_string() != name {
            return Err(invalid("noncanonical discovery chunk name"));
        }
        let path = root.join("chunks").join(&name);
        let len = cache::regular(&path)?.ok_or_else(|| invalid("missing discovery chunk"))?;
        if len == 0 || len > t.max_chunk_bytes as u64 {
            return Err(Error::Limit("discovery chunk size"));
        }
        cache_bytes = cache_bytes.checked_add(len).ok_or_else(limit)?;
        if cache_bytes > t.max_cache_bytes {
            return Err(Error::Limit("discovery cache bytes"));
        }
        scan.file(len, l)?;
        let hash = file_hash(&path, len, check)?;
        if hash != id {
            return Err(invalid("discovery cached chunk hash"));
        }
        chunks.insert(id, len);
        if pending.is_some() {
            actual.insert(format!("chunks/{name}"), (len, hash));
        }
    }
    let dirs = names(&root.join("transfers"), t.max_transfers, check)?;
    let mut rows = Vec::new();
    let mut omitted = None;
    for name in &dirs {
        check()?;
        let id: ContentId = name.parse()?;
        if id.to_string() != *name {
            return Err(invalid("noncanonical discovery transfer name"));
        }
        let dir = root.join("transfers").join(name);
        cache::directory(&dir)?;
        let entries = names(&dir, 2, check)?;
        if entries
            .iter()
            .any(|n| !matches!(n.as_str(), "manifest.bin" | "assembled.bundle"))
        {
            return Err(invalid("unknown discovery transfer file"));
        }
        if !entries.iter().any(|n| n == "manifest.bin") {
            if pending.is_some_and(|c| c.plan.retire.as_ref() == Some(name)) {
                omitted = Some(id);
                for file in entries {
                    let path = dir.join(&file);
                    let guard_name = format!("transfers/{name}/{file}");
                    let guard = pending
                        .and_then(|c| {
                            c.plan
                                .files
                                .binary_search_by(|g| g.name.cmp(&guard_name))
                                .ok()
                                .and_then(|index| c.plan.files.get(index))
                                .filter(|guard| guard.remove)
                        })
                        .ok_or_else(|| invalid("unplanned pending transfer file"))?;
                    if guard.length > t.max_bundle_bytes {
                        return Err(Error::Limit("discovery pending assembly bytes"));
                    }
                    scan.file(guard.length, l)?;
                    let hash = file_hash(&path, guard.length, check)?;
                    actual.insert(guard.name.clone(), (guard.length, hash));
                }
                continue;
            }
            return Err(invalid("unproved empty discovery transfer"));
        }
        let path = dir.join("manifest.bin");
        let len = cache::regular(&path)?.ok_or_else(|| invalid("missing discovery manifest"))?;
        scan.file(len, l)?;
        let bytes = cache::read_bounded(&path, t.max_manifest_bytes, d)?;
        let count = u64::from_be_bytes(
            bytes
                .get(98..106)
                .ok_or_else(|| invalid("truncated discovery manifest count"))?
                .try_into()
                .map_err(|_| limit())?,
        );
        scan.edges(usize::try_from(count).map_err(|_| limit())?, l)?;
        let manifest = Manifest::decode(
            &bytes,
            Limits {
                max_duration: d.remaining()?,
                ..t
            },
        )?;
        if manifest.id(Limits {
            max_duration: d.remaining()?,
            ..t
        })? != id
        {
            return Err(invalid("discovery manifest identity"));
        }
        if pending.is_some() {
            actual.insert(format!("transfers/{name}/manifest.bin"), (len, id));
        }
        let mut retained = 0usize;
        for chunk in &manifest.chunks {
            check()?;
            if let Some(len) = chunks.get(&chunk.hash) {
                if *len != chunk.length {
                    return Err(invalid("discovery referenced chunk length"));
                }
                retained = retained.checked_add(1).ok_or_else(limit)?;
            }
        }
        let present = entries.iter().any(|n| n == "assembled.bundle");
        if present {
            let path = dir.join("assembled.bundle");
            let len =
                cache::regular(&path)?.ok_or_else(|| invalid("missing discovery assembly"))?;
            let verification_bytes = if pending.is_some() {
                len.checked_mul(2).ok_or_else(limit)?
            } else {
                len
            };
            scan.file(verification_bytes, l)?;
            assembled(&path, &manifest, check)?;
            if pending.is_some() {
                let hash = file_hash(&path, len, check)?;
                actual.insert(format!("transfers/{name}/assembled.bundle"), (len, hash));
            }
        }
        rows.push(CacheTransfer {
            id,
            project: manifest.project,
            checksum: manifest.checksum,
            delta_head: manifest.is_delta().then_some(manifest.backup_snapshot),
            replica_snapshot: manifest.is_replica().then_some(manifest.backup_snapshot),
            ref_event: manifest.is_event().then_some(manifest.backup_snapshot),
            total_bytes: manifest.total_bytes,
            total_chunks: manifest.chunks.len(),
            retained_chunks: retained,
            missing_chunks: manifest.chunks.len() - retained,
            transport_complete: retained == manifest.chunks.len(),
            assembly_present: present,
            assembly_verified: present,
        });
    }
    if let Some(c) = pending {
        for name in &dirs {
            check()?;
            if c.plan.transfers.binary_search(name).is_err() {
                return Err(invalid("new transfer during pending discovery"));
            }
        }
        for name in &c.plan.transfers {
            check()?;
            if dirs.binary_search(name).is_err() {
                if c.plan.retire.as_ref() == Some(name) {
                    omitted = Some(name.parse()?);
                } else {
                    return Err(invalid("retained discovery transfer disappeared"));
                }
            }
        }
        for g in &c.plan.files {
            check()?;
            match actual.remove(&g.name) {
                Some((len, hash)) if len == g.length && hash == g.hash => {}
                None if g.remove => {}
                _ => return Err(invalid("pending discovery guarded content changed")),
            }
        }
        if !actual.is_empty() {
            return Err(invalid("unplanned pending discovery content"));
        }
    }
    match scope {
        CacheScope::All => {}
        CacheScope::ModelDeltas(project) => {
            rows.retain(|row| row.project == project && row.delta_head.is_some());
        }
        CacheScope::RefEvents(project) => {
            rows.retain(|row| row.project == project && row.ref_event.is_some());
        }
    }
    rows.sort_by_key(|row| row.id);
    check()?;
    Ok(CacheObservation {
        rows,
        omitted_pending_transfer: if matches!(scope, CacheScope::All) {
            omitted
        } else {
            None
        },
        pending_maintenance: pending.is_some(),
        limits: l,
        duration: t.max_duration,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transfer::{Chunk, ChunkKind, Receiver, quiescent_cache};
    use std::process::Command;
    // These fixtures have no live cache owner. Intentional busy-refusal checks
    // remain in the public integration tests and use the production APIs.
    fn list_cache(
        root: &Path,
        t: Limits,
        l: DiscoveryLimits,
        after: Option<ContentId>,
    ) -> Result<CacheListReport> {
        quiescent_cache(|| super::list_cache(root, t, l, after))
    }
    fn maintenance_status(root: &Path, t: Limits, l: DiscoveryLimits) -> Result<MaintenanceStatus> {
        quiescent_cache(|| super::maintenance_status(root, t, l))
    }
    fn manifest() -> Manifest {
        Manifest {
            project: bimv_core::ProjectId::from_bytes([194; 16]),
            exchange_profile: 1,
            backup_profile: 1,
            checksum: ContentId::hash(b"discovery-checksum"),
            backup_snapshot: ContentId::hash(b"discovery-snapshot"),
            total_bytes: 80,
            chunks: vec![
                Chunk {
                    kind: ChunkKind::Prefix,
                    offset: 0,
                    length: 16,
                    hash: ContentId::hash(&[1; 16]),
                    object: None,
                },
                Chunk {
                    kind: ChunkKind::Trailer,
                    offset: 16,
                    length: 64,
                    hash: ContentId::hash(&[2; 64]),
                    object: None,
                },
            ],
        }
    }
    fn request() -> MaintenanceRequest {
        MaintenanceRequest {
            operation: ContentId::hash(b"discovery-maintenance-operation"),
            expected_previous: None,
            action: MaintenanceAction::Retire {
                transfer: manifest().id(Limits::default()).unwrap(),
                collect_unreferenced: false,
            },
        }
    }
    fn private_directory() -> tempfile::TempDir {
        let b = tempfile::Builder::new();
        #[cfg(unix)]
        let mut b = b;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            b.permissions(fs::Permissions::from_mode(0o700));
        }
        b.tempdir().unwrap()
    }
    fn snapshot(root: &Path) -> BTreeMap<String, Vec<u8>> {
        fn visit(root: &Path, path: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
            for e in fs::read_dir(path).unwrap() {
                let e = e.unwrap();
                if e.file_type().unwrap().is_dir() {
                    visit(root, &e.path(), out);
                } else {
                    out.insert(
                        e.path()
                            .strip_prefix(root)
                            .unwrap()
                            .to_str()
                            .unwrap()
                            .to_owned(),
                        fs::read(e.path()).unwrap(),
                    );
                }
            }
        }
        let mut out = BTreeMap::new();
        visit(root, root, &mut out);
        out
    }
    #[test]
    fn model_delta_discovery_filters_by_project_and_payload_before_paging() {
        let directory = private_directory();
        let root = directory.path().join("cache");
        let limits = Limits::default();
        let archive = manifest();
        let project = archive.project;
        let first_head = ContentId::hash(b"discovery-delta-first");
        let second_head = ContentId::hash(b"discovery-delta-second");
        let mut delta = Manifest {
            exchange_profile: 0,
            backup_snapshot: first_head,
            total_bytes: 122,
            ..manifest()
        };
        delta.chunks[0].length = 89;
        delta.chunks[0].hash = ContentId::hash(&[3; 89]);
        delta.chunks[1].offset = 89;
        delta.chunks[1].length = 33;
        delta.chunks[1].hash = ContentId::hash(&[4; 33]);
        let second = Manifest {
            backup_snapshot: second_head,
            ..delta.clone()
        };
        let unrelated = Manifest {
            project: ProjectId::from_bytes([195; 16]),
            ..delta.clone()
        };
        let mut expected = [
            (delta.id(limits).unwrap(), first_head),
            (second.id(limits).unwrap(), second_head),
        ];
        expected.sort_by_key(|(id, _)| *id);
        for manifest in [archive, delta, second, unrelated] {
            drop(quiescent_cache(|| Receiver::open(&root, manifest.clone(), limits)).unwrap());
        }
        let all = list_cache(&root, limits, DiscoveryLimits::default(), None).unwrap();
        assert_eq!(all.transfers.len(), 4);

        let page_limits = DiscoveryLimits {
            max_output_transfers: 1,
            ..DiscoveryLimits::default()
        };
        let page = |after| {
            quiescent_cache(|| list_cached_model_deltas(&root, project, limits, page_limits, after))
                .unwrap()
        };
        let first = page(None);
        let second = page(first.next);
        assert_eq!(first.next, Some(expected[0].0));
        assert_eq!(second.next, None);
        for (page, (id, head)) in [first, second].into_iter().zip(expected) {
            assert_eq!(page.transfers.len(), 1);
            let transfer = &page.transfers[0];
            assert_eq!(transfer.project, project);
            assert_eq!(transfer.id, id);
            assert_eq!(transfer.delta_head, Some(head));
        }
        let observation = quiescent_cache(|| {
            observe_cached_model_deltas(&root, project, limits, page_limits, &NeverCancelled)
        })
        .unwrap();
        let first = observation.page(None, 1).unwrap();
        drop(directory);
        assert!(!root.exists());
        let second = observation.page(first.next, 1).unwrap();
        assert_eq!(second.transfers[0].id, expected[1].0);
        assert_eq!(second.next, None);
        assert!(observation.page(None, 2).is_err());
    }
    #[test]
    fn cancelled_cache_listing_releases_ownership_and_preserves_the_cache() {
        struct StopDuringHash(std::cell::Cell<u8>);
        impl Cancellation for StopDuringHash {
            fn is_cancelled(&self) -> bool {
                let left = self.0.get().saturating_sub(1);
                self.0.set(left);
                left == 0
            }
        }
        let directory = private_directory();
        let root = directory.path().join("cache");
        let fixture = manifest();
        let project = fixture.project;
        let limits = Limits::default();
        let mut receiver = Receiver::open(&root, fixture, limits).unwrap();
        receiver.receive_chunk(0, &[1; 16]).unwrap();
        drop(receiver);
        let before = snapshot(&root);
        let stop = StopDuringHash(std::cell::Cell::new(4));
        let result = quiescent_cache(|| {
            list_cached_model_deltas_cancellable(
                &root,
                project,
                limits,
                DiscoveryLimits::default(),
                None,
                &stop,
            )
        });
        assert!(
            matches!(result, Err(Error::Io(error)) if error.kind() == io::ErrorKind::Interrupted)
        );
        assert_eq!(snapshot(&root), before);
        assert_eq!(
            list_cache(&root, limits, DiscoveryLimits::default(), None)
                .unwrap()
                .transfers
                .len(),
            1
        );
    }

    #[test]
    #[ignore = "explicit subprocess worker only"]
    fn discovery_crash_worker() {
        let Some(path) = std::env::var_os("BIMV_DISCOVERY_WORKER_ROOT") else {
            return;
        };
        // Concurrent subprocess launches can briefly inherit a quiescent
        // fixture's lock until exec. Use the same bounded retry as the parent
        // discovery checks; persistent contention still fails the test.
        quiescent_cache(|| {
            maintenance(
                Path::new(&path),
                &request(),
                Limits::default(),
                MaintenanceLimits::default(),
            )
        })
        .unwrap();
    }
    #[test]
    fn real_pending_removal_and_unpublished_plan_discovery_are_read_only() {
        for phase in [
            "before-plan-rename",
            "after-plan",
            "after-removal",
            "after-directory",
        ] {
            let directory = private_directory();
            let root = directory.path().join("cache");
            drop(Receiver::open(&root, manifest(), Limits::default()).unwrap());
            let status = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "transfer::maintenance::discovery::tests::discovery_crash_worker",
                    "--ignored",
                    "--nocapture",
                ])
                .env("BIMV_DISCOVERY_WORKER_ROOT", &root)
                .env("BIMV_CACHE_MAINTENANCE_FAULT", phase)
                .status()
                .unwrap();
            assert_eq!(status.code(), Some(73));
            let before = snapshot(&root);
            let status =
                maintenance_status(&root, Limits::default(), DiscoveryLimits::default()).unwrap();
            assert!(!status.remaining_files_verified);
            if phase == "before-plan-rename" {
                assert!(status.published.is_none());
                assert_eq!(status.unpublished.unwrap().phase, MaintenancePhase::Pending);
            } else {
                assert_eq!(status.published.unwrap().phase, MaintenancePhase::Pending);
                assert!(status.unpublished.is_none());
            }
            let rows =
                list_cache(&root, Limits::default(), DiscoveryLimits::default(), None).unwrap();
            assert!(rows.pending_maintenance);
            if matches!(phase, "after-removal" | "after-directory") {
                assert!(rows.transfers.is_empty());
                assert_eq!(
                    rows.omitted_pending_transfer,
                    Some(manifest().id(Limits::default()).unwrap())
                );
            } else {
                assert_eq!(rows.transfers.len(), 1);
                assert_eq!(rows.transfers[0].missing_chunks, 2);
            }
            assert_eq!(snapshot(&root), before);
        }
    }
    #[test]
    fn exact_content_edge_file_and_encoded_output_budgets_are_enforced() {
        let directory = private_directory();
        let root = directory.path().join("cache");
        let receiver = Receiver::open(&root, manifest(), Limits::default()).unwrap();
        let id = receiver.id();
        drop(receiver);
        let path = root
            .join("transfers")
            .join(id.to_string())
            .join("manifest.bin");
        let bytes = fs::metadata(path).unwrap().len();
        let exact = DiscoveryLimits {
            max_scanned_files: 1,
            max_reference_edges: 2,
            max_hash_bytes: bytes,
            ..Default::default()
        };
        let report = list_cache(&root, Limits::default(), exact, None).unwrap();
        let output = serde_json::to_vec(&report).unwrap().len();
        let exact = DiscoveryLimits {
            max_output_bytes: output,
            ..exact
        };
        assert!(list_cache(&root, Limits::default(), exact, None).is_ok());
        for below in [
            DiscoveryLimits {
                max_scanned_files: 0,
                ..exact
            },
            DiscoveryLimits {
                max_reference_edges: 1,
                ..exact
            },
            DiscoveryLimits {
                max_hash_bytes: bytes - 1,
                ..exact
            },
            DiscoveryLimits {
                max_output_bytes: output - 1,
                ..exact
            },
        ] {
            assert!(list_cache(&root, Limits::default(), below, None).is_err());
        }
    }
    // These are genuinely prepared canonical control fixtures, not assertions
    // of process death. The separate worker tests cover actual process exits.
    #[test]
    fn published_and_unpublished_controls_share_one_bound_and_require_exact_context() {
        let directory = private_directory();
        let root = directory.path().join("cache");
        drop(Receiver::open(&root, manifest(), Limits::default()).unwrap());
        let initial = MaintenanceRequest {
            operation: ContentId::hash(b"discovery-completed-collect-A"),
            action: MaintenanceAction::CollectUnreferenced,
            ..request()
        };
        let previous = quiescent_cache(|| {
            maintenance(
                &root,
                &initial,
                Limits::default(),
                MaintenanceLimits::default(),
            )
        })
        .unwrap();
        let successor = MaintenanceRequest {
            expected_previous: Some(previous.checkpoint),
            ..request()
        };
        let deadline = Deadline::new(Limits::default().max_duration);
        let owner =
            quiescent_cache(|| CacheOwner::maintenance_open(&root, Limits::default(), deadline))
                .unwrap();
        let plan = prepare(
            &owner.root,
            &successor,
            Limits::default(),
            MaintenanceLimits::default(),
            deadline,
        )
        .unwrap();
        let candidate = Checkpoint {
            id: plan_id(&plan, deadline).unwrap(),
            plan,
            done: 0,
        };
        let partial = root.join(PARTIAL);
        let encoded = serde_json::to_vec(&candidate).unwrap();
        let mut file = cache::options(true)
            .create_new(true)
            .open(&partial)
            .unwrap();
        file.write_all(&encoded).unwrap();
        file.sync_all().unwrap();
        drop(file);
        drop(owner);

        let combined = fs::read(root.join(MARKER)).unwrap().len() + encoded.len();
        let exact = DiscoveryLimits {
            max_control_bytes: combined,
            ..Default::default()
        };
        let exact_transfer = Limits {
            max_manifest_bytes: combined,
            ..Default::default()
        };
        let before = snapshot(&root);
        let status = maintenance_status(&root, exact_transfer, exact).unwrap();
        assert_eq!(status.published.unwrap().phase, MaintenancePhase::Completed);
        assert_eq!(status.unpublished.unwrap().phase, MaintenancePhase::Pending);
        assert!(!status.remaining_files_verified);
        let listed = list_cache(&root, exact_transfer, exact, None).unwrap();
        assert_eq!(listed.transfers.len(), 1);
        assert!(listed.pending_maintenance);
        assert_eq!(snapshot(&root), before);
        let below = DiscoveryLimits {
            max_control_bytes: combined - 1,
            ..exact
        };
        assert!(maintenance_status(&root, exact_transfer, below).is_err());
        assert!(list_cache(&root, exact_transfer, below, None).is_err());
        let below_transfer = Limits {
            max_manifest_bytes: combined - 1,
            ..exact_transfer
        };
        assert!(maintenance_status(&root, below_transfer, exact).is_err());
        assert!(list_cache(&root, below_transfer, exact, None).is_err());
        assert_eq!(snapshot(&root), before);
        assert!(maintenance_status(&root, exact_transfer, exact).is_ok());
        assert!(list_cache(&root, exact_transfer, exact, None).is_ok());
        assert_eq!(snapshot(&root), before);

        let replace = |checkpoint: &Checkpoint| {
            let bytes = serde_json::to_vec(checkpoint).unwrap();
            let mut file = cache::open_file(&partial, true).unwrap();
            file.set_len(0).unwrap();
            file.write_all(&bytes).unwrap();
            file.sync_all().unwrap();
        };
        let mut wrong = Checkpoint {
            plan: candidate.plan.clone(),
            id: candidate.id,
            done: 0,
        };
        wrong.plan.request.expected_previous = Some(ContentId::hash(b"wrong predecessor"));
        wrong.id = plan_id(&wrong.plan, Deadline::new(Limits::default().max_duration)).unwrap();
        replace(&wrong);
        let wrong_before = snapshot(&root);
        assert!(maintenance_status(&root, Limits::default(), DiscoveryLimits::default()).is_err());
        assert!(list_cache(&root, Limits::default(), DiscoveryLimits::default(), None).is_err());
        assert_eq!(snapshot(&root), wrong_before);
        let wrong_phase = Checkpoint {
            plan: candidate.plan.clone(),
            id: candidate.id,
            done: 1,
        };
        replace(&wrong_phase);
        let wrong_before = snapshot(&root);
        assert!(maintenance_status(&root, Limits::default(), DiscoveryLimits::default()).is_err());
        assert!(list_cache(&root, Limits::default(), DiscoveryLimits::default(), None).is_err());
        assert_eq!(snapshot(&root), wrong_before);
        replace(&candidate);
        assert!(maintenance_status(&root, exact_transfer, exact).is_ok());
        assert!(list_cache(&root, exact_transfer, exact, None).is_ok());
        assert_eq!(snapshot(&root), before);
    }

    #[test]
    fn complete_assembly_uses_one_read_except_with_a_pending_file_guard() {
        let directory = private_directory();
        let root = directory.path().join("cache");
        let fixture = manifest();
        let limits = Limits::default();
        let mut receiver = Receiver::open(&root, fixture.clone(), limits).unwrap();
        let id = receiver.id();
        receiver.receive_chunk(0, &[1; 16]).unwrap();
        receiver.receive_chunk(1, &[2; 64]).unwrap();
        receiver.reconstruct().unwrap();
        drop(receiver);
        let assembly = root
            .join("transfers")
            .join(id.to_string())
            .join("assembled.bundle");
        let manifest_bytes = fs::metadata(
            root.join("transfers")
                .join(id.to_string())
                .join("manifest.bin"),
        )
        .unwrap()
        .len();
        let one_pass = DiscoveryLimits {
            max_hash_bytes: manifest_bytes + 2 * fixture.total_bytes,
            ..DiscoveryLimits::default()
        };
        let report = list_cache(&root, limits, one_pass, None).unwrap();
        assert!(report.transfers[0].assembly_verified);
        let below = DiscoveryLimits {
            max_hash_bytes: one_pass.max_hash_bytes - 1,
            ..one_pass
        };
        assert!(matches!(
            list_cache(&root, limits, below, None),
            Err(Error::Limit(_))
        ));

        let d = Deadline::new(limits.max_duration);
        let owner = quiescent_cache(|| CacheOwner::maintenance_open(&root, limits, d)).unwrap();
        let plan = prepare(
            &owner.root,
            &request(),
            limits,
            MaintenanceLimits::default(),
            d,
        )
        .unwrap();
        let checkpoint = Checkpoint {
            id: plan_id(&plan, d).unwrap(),
            plan,
            done: 0,
        };
        save(&owner.root, &checkpoint, MaintenanceLimits::default(), d).unwrap();
        drop(owner);
        assert!(matches!(
            list_cache(&root, limits, one_pass, None),
            Err(Error::Limit(_))
        ));
        let two_pass = DiscoveryLimits {
            max_hash_bytes: one_pass.max_hash_bytes + fixture.total_bytes,
            ..one_pass
        };
        let report = list_cache(&root, limits, two_pass, None).unwrap();
        assert!(report.pending_maintenance && report.transfers[0].assembly_verified);

        fs::remove_file(root.join(MARKER)).unwrap();
        let mut bad = fs::read(&assembly).unwrap();
        bad[0] ^= 1;
        fs::write(&assembly, bad).unwrap();
        assert!(list_cache(&root, limits, one_pass, None).is_err());
    }

    #[test]
    fn partly_removed_assembly_honors_current_size_and_work_caps() {
        // Canonical accepted pending-state fixture, not an observed crash order:
        // ordinary retirement currently removes the assembly before its manifest.
        let directory = private_directory();
        let root = directory.path().join("cache");
        let mut receiver = Receiver::open(&root, manifest(), Limits::default()).unwrap();
        let transfer = receiver.id();
        receiver.receive_chunk(0, &[1; 16]).unwrap();
        receiver.receive_chunk(1, &[2; 64]).unwrap();
        receiver.reconstruct().unwrap();
        drop(receiver);
        let d = Deadline::new(Limits::default().max_duration);
        let owner =
            quiescent_cache(|| CacheOwner::maintenance_open(&root, Limits::default(), d)).unwrap();
        let plan = prepare(
            &owner.root,
            &request(),
            Limits::default(),
            MaintenanceLimits::default(),
            d,
        )
        .unwrap();
        let c = Checkpoint {
            id: plan_id(&plan, d).unwrap(),
            plan,
            done: 0,
        };
        save(&owner.root, &c, MaintenanceLimits::default(), d).unwrap();
        drop(owner);
        // Explicit fixture action removes the known manifest; readers must
        // neither reconstruct it nor ignore current bounds on remaining bytes.
        fs::remove_file(
            root.join("transfers")
                .join(transfer.to_string())
                .join("manifest.bin"),
        )
        .unwrap();
        let before = snapshot(&root);
        let below = Limits {
            max_bundle_bytes: 79,
            ..Limits::default()
        };
        assert!(list_cache(&root, below, DiscoveryLimits::default(), None).is_err());
        assert_eq!(snapshot(&root), before);
        let exact = Limits {
            max_bundle_bytes: 80,
            ..Limits::default()
        };
        let listed = list_cache(&root, exact, DiscoveryLimits::default(), None).unwrap();
        assert!(listed.transfers.is_empty());
        assert_eq!(listed.omitted_pending_transfer, Some(transfer));
        assert!(listed.pending_maintenance);
        assert_eq!(snapshot(&root), before);
    }
    #[test]
    fn completed_lost_response_is_an_observation_without_receipt_replay() {
        for phase in ["after-done-write", "after-done"] {
            let directory = private_directory();
            let root = directory.path().join("cache");
            drop(Receiver::open(&root, manifest(), Limits::default()).unwrap());
            let status = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "transfer::maintenance::discovery::tests::discovery_crash_worker",
                    "--ignored",
                    "--nocapture",
                ])
                .env("BIMV_DISCOVERY_WORKER_ROOT", &root)
                .env("BIMV_CACHE_MAINTENANCE_FAULT", phase)
                .status()
                .unwrap();
            assert_eq!(status.code(), Some(73));
            let before = snapshot(&root);
            let status =
                maintenance_status(&root, Limits::default(), DiscoveryLimits::default()).unwrap();
            assert!(!status.remaining_files_verified);
            assert!(status.unpublished.is_none());
            let published = status.published.unwrap();
            assert_eq!(published.phase, MaintenancePhase::Completed);
            assert_eq!(published.request, request());
            let listed =
                list_cache(&root, Limits::default(), DiscoveryLimits::default(), None).unwrap();
            assert!(!listed.pending_maintenance);
            assert!(listed.transfers.is_empty());
            assert!(listed.omitted_pending_transfer.is_none());
            assert_eq!(snapshot(&root), before);
            // No maintenance retry is made here: it would intentionally sync
            // the receipt. Reading the phase byte alone is not a durable ACK.
        }
    }
}
