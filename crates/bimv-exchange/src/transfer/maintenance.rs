// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Explicit, checkpoint-guarded local transport cache retirement.
use super::receiver::cache::{self, CacheOwner};
use super::{Deadline, Limits, Manifest};
use bimv_core::{ContentId, Error, NodeId, ProjectId, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs,
    io::{Read, Seek, SeekFrom, Write},
    path::Path,
};
#[path = "discovery.rs"]
pub(super) mod discovery;
const MARKER: &str = ".bimv-cache-maintenance.json";
const PARTIAL: &str = ".bimv-cache-maintenance.partial";
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MaintenanceRequest {
    pub operation: ContentId,
    pub expected_previous: Option<ContentId>,
    pub action: MaintenanceAction,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MaintenanceAction {
    Retire {
        transfer: ContentId,
        collect_unreferenced: bool,
    },
    CollectUnreferenced,
    RetireReceivedDelta(ReceivedDeltaRetirement),
}

/// Cache selection committed by the watcher after native delta admission.
/// The caller must verify its receipt before starting or continuing removal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReceivedDeltaRetirement {
    pub transfer: ContentId,
    pub project: ProjectId,
    pub replica: NodeId,
    pub head: ContentId,
    pub checksum: ContentId,
}

impl MaintenanceAction {
    fn retired_transfer(&self) -> Option<ContentId> {
        match self {
            Self::Retire { transfer, .. } => Some(*transfer),
            Self::RetireReceivedDelta(selection) => Some(selection.transfer),
            Self::CollectUnreferenced => None,
        }
    }

    fn collects_chunks(&self) -> bool {
        !matches!(
            self,
            Self::Retire {
                collect_unreferenced: false,
                ..
            }
        )
    }
}

#[derive(Clone, Copy, Debug)]
pub struct MaintenanceLimits {
    pub max_plan_bytes: usize,
    pub max_removed_files: usize,
    pub max_removed_bytes: u64,
    pub max_scanned_files: usize,
    pub max_reference_edges: usize,
    pub max_hash_bytes: u64,
}
impl Default for MaintenanceLimits {
    fn default() -> Self {
        Self {
            max_plan_bytes: 16 << 20,
            max_removed_files: 100_000,
            max_removed_bytes: 512 << 20,
            max_scanned_files: 200_000,
            max_reference_edges: 1_000_000,
            max_hash_bytes: 2 << 30,
        }
    }
}
#[derive(Clone, Debug, Serialize)]
pub struct MaintenanceReport {
    pub operation: ContentId,
    pub checkpoint: ContentId,
    pub removed_files: usize,
    pub removed_bytes: u64,
    pub retired_transfer: Option<ContentId>,
    pub replayed: bool,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Guard {
    name: String,
    length: u64,
    hash: ContentId,
    remove: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    profile: u32,
    request: MaintenanceRequest,
    files: Vec<Guard>,
    transfers: Vec<String>,
    retire: Option<String>,
    requirements: [u64; 10],
    reference_edges: usize,
    removed_bytes: u64,
    removed_files: usize,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Checkpoint {
    plan: Plan,
    id: ContentId,
    done: u8,
}
fn invalid(s: &str) -> Error {
    Error::Invalid(s.into())
}
fn limit() -> Error {
    Error::Limit("cache maintenance work")
}
fn plan_id(plan: &Plan, deadline: Deadline) -> Result<ContentId> {
    deadline.check()?;
    let encoded = serde_json::to_vec(plan).map_err(|e| invalid(&e.to_string()))?;
    let mut hash = Sha256::new();
    for block in encoded.chunks(65536) {
        deadline.check()?;
        hash.update(block);
    }
    deadline.check()?;
    Ok(ContentId::from_bytes(hash.finalize().into()))
}
fn semantic(p: &Plan, deadline: Deadline) -> Result<()> {
    deadline.check()?;
    if p.files.windows(2).any(|w| w[0].name >= w[1].name)
        || p.transfers.windows(2).any(|w| w[0] >= w[1])
    {
        return Err(invalid("noncanonical maintenance inventory"));
    }
    let retired = p.request.action.retired_transfer().map(|id| id.to_string());
    if p.retire != retired {
        return Err(invalid("maintenance retirement context"));
    }
    let collect = p.request.action.collects_chunks();
    for n in &p.transfers {
        deadline.check()?;
        let id: ContentId = n.parse()?;
        if id.to_string() != *n {
            return Err(invalid("noncanonical transfer identifier"));
        }
    }
    let mut total = 0u64;
    let mut count = 0usize;
    for f in &p.files {
        deadline.check()?;
        let parts: Vec<_> = f.name.split('/').collect();
        let valid = match parts.as_slice() {
            ["chunks", id] => {
                id.parse::<ContentId>().is_ok_and(|v| v.to_string() == *id)
                    && (!f.remove || collect)
            }
            ["transfers", id, name] => {
                id.parse::<ContentId>().is_ok_and(|v| v.to_string() == *id)
                    && matches!(*name, "manifest.bin" | "assembled.bundle")
                    && p.transfers.binary_search_by(|s| s.as_str().cmp(id)).is_ok()
                    && f.remove == (p.retire.as_deref() == Some(*id))
            }
            _ => false,
        };
        if !valid {
            return Err(invalid("invalid maintenance guard path"));
        }
        if f.remove {
            count = count.checked_add(1).ok_or_else(limit)?;
            total = total.checked_add(f.length).ok_or_else(limit)?;
        }
    }
    if count != p.removed_files
        || total != p.removed_bytes
        || p.retire
            .as_ref()
            .is_some_and(|r| p.transfers.binary_search(r).is_err())
    {
        return Err(invalid("maintenance summary mismatch"));
    }
    Ok(())
}
fn read_checkpoint(path: &Path, maximum: usize, deadline: Deadline) -> Result<Checkpoint> {
    let bytes = cache::read_bounded(path, maximum, deadline)?;
    let c: Checkpoint = serde_json::from_slice(&bytes).map_err(|e| invalid(&e.to_string()))?;
    if c.done > 1 || serde_json::to_vec(&c).map_err(|e| invalid(&e.to_string()))? != bytes {
        return Err(invalid("noncanonical maintenance checkpoint"));
    }
    semantic(&c.plan, deadline)?;
    if c.plan.profile != 1 || plan_id(&c.plan, deadline)? != c.id {
        return Err(invalid("invalid maintenance checkpoint"));
    }
    deadline.check()?;
    Ok(c)
}
pub(super) fn normal_checkpoint(root: &Path, limits: Limits, deadline: Deadline) -> Result<()> {
    if fs::symlink_metadata(root.join(PARTIAL)).is_ok() {
        return Err(invalid(
            "interrupted cache maintenance requires explicit retry",
        ));
    }
    if cache::regular(&root.join(MARKER))?.is_some() {
        let c = read_checkpoint(&root.join(MARKER), limits.max_manifest_bytes, deadline)?;
        if c.done == 0 {
            return Err(invalid("cache maintenance is pending"));
        }
    }
    Ok(())
}
fn save(root: &Path, c: &Checkpoint, l: MaintenanceLimits, d: Deadline) -> Result<()> {
    d.check()?;
    let bytes = serde_json::to_vec(c).map_err(|e| invalid(&e.to_string()))?;
    if bytes.len() > l.max_plan_bytes {
        return Err(limit());
    }
    let path = root.join(PARTIAL);
    let mut f = cache::options(true).create_new(true).open(&path)?;
    for b in bytes.chunks(65536) {
        d.check()?;
        f.write_all(b)?;
    }
    f.sync_all()?;
    drop(f);
    fault("before-plan-rename");
    fs::rename(&path, root.join(MARKER))?;
    cache::sync_directory(root)?;
    d.check()
}
fn names(path: &Path, max: usize, check: impl Fn() -> Result<()>) -> Result<Vec<String>> {
    let mut n = Vec::new();
    for e in fs::read_dir(path)? {
        check()?;
        if n.len() >= max {
            return Err(limit());
        }
        let e = e?;
        n.push(
            e.file_name()
                .into_string()
                .map_err(|_| invalid("non-UTF8 cache name"))?,
        );
    }
    n.sort();
    Ok(n)
}
fn file_hash(path: &Path, length: u64, check: impl Fn() -> Result<()>) -> Result<ContentId> {
    if cache::regular(path)? != Some(length) {
        return Err(invalid("maintenance file changed"));
    }
    let mut f = cache::open_file(path, false)?;
    let mut h = Sha256::new();
    let mut left = length;
    let mut b = [0; 65536];
    while left > 0 {
        check()?;
        let n = usize::try_from(left.min(b.len() as u64)).map_err(|_| limit())?;
        f.read_exact(&mut b[..n])?;
        h.update(&b[..n]);
        left -= n as u64;
    }
    if f.read(&mut b[..1])? != 0 {
        return Err(invalid("maintenance file grew"));
    }
    Ok(ContentId::from_bytes(h.finalize().into()))
}
fn assembled(path: &Path, m: &Manifest, check: impl Fn() -> Result<()>) -> Result<()> {
    if cache::regular(path)? != Some(m.total_bytes) {
        return Err(invalid("maintenance assembly length"));
    }
    let mut f = cache::open_file(path, false)?;
    let mut b = [0; 65536];
    for c in &m.chunks {
        let mut left = c.length;
        let mut h = Sha256::new();
        while left > 0 {
            check()?;
            let n = usize::try_from(left.min(b.len() as u64)).map_err(|_| limit())?;
            f.read_exact(&mut b[..n])?;
            h.update(&b[..n]);
            left -= n as u64;
        }
        if ContentId::from_bytes(h.finalize().into()) != c.hash {
            return Err(invalid("maintenance assembly hash"));
        }
    }
    check()?;
    if f.read(&mut b[..1])? != 0 {
        return Err(invalid("maintenance assembly grew"));
    }
    Ok(())
}
struct Work {
    files: usize,
    edges: usize,
    bytes: u64,
}
impl Work {
    fn charge(&mut self, bytes: u64, l: MaintenanceLimits) -> Result<()> {
        self.files = self.files.checked_add(1).ok_or_else(limit)?;
        self.bytes = self.bytes.checked_add(bytes).ok_or_else(limit)?;
        if self.files > l.max_scanned_files || self.bytes > l.max_hash_bytes {
            return Err(limit());
        }
        Ok(())
    }
}
fn prepare(
    root: &Path,
    request: &MaintenanceRequest,
    t: Limits,
    l: MaintenanceLimits,
    d: Deadline,
) -> Result<Plan> {
    let rootnames = names(root, 5, || d.check())?;
    if rootnames.iter().any(|s| {
        !matches!(
            s.as_str(),
            "chunks" | "transfers" | ".bimv-transfer.lock" | MARKER
        )
    }) {
        return Err(invalid("unknown cache root entry"));
    }
    let retire = request.action.retired_transfer().map(|id| id.to_string());
    let collect = request.action.collects_chunks();
    let mut selected_chunks = match request.action {
        MaintenanceAction::RetireReceivedDelta(_) => Some(BTreeSet::new()),
        _ => None,
    };
    let transfers = names(&root.join("transfers"), t.max_transfers, || d.check())?;
    if retire.as_ref().is_some_and(|r| !transfers.contains(r)) {
        return Err(invalid("unknown transfer retirement"));
    }
    let mut requirements = [0u64; 10];
    requirements[9] = transfers.len() as u64;
    let mut files = Vec::new();
    let mut referenced = BTreeSet::new();
    let mut work = Work {
        files: 0,
        edges: 0,
        bytes: 0,
    };
    for name in &transfers {
        d.check()?;
        let id: ContentId = name.parse()?;
        let dir = root.join("transfers").join(name);
        cache::directory(&dir)?;
        let entries = names(&dir, 2, || d.check())?;
        if !entries.contains(&"manifest.bin".to_owned())
            || entries
                .iter()
                .any(|s| !matches!(s.as_str(), "manifest.bin" | "assembled.bundle"))
        {
            return Err(invalid("unknown or empty transfer directory"));
        }
        let path = dir.join("manifest.bin");
        let len = cache::regular(&path)?.ok_or_else(|| invalid("missing manifest"))?;
        work.charge(len.checked_mul(4).ok_or_else(limit)?, l)?;
        let bytes = cache::read_bounded(&path, t.max_manifest_bytes, d)?;
        let m = Manifest::decode(
            &bytes,
            Limits {
                max_duration: d.remaining()?,
                ..t
            },
        )?;
        if m.id(Limits {
            max_duration: d.remaining()?,
            ..t
        })? != id
        {
            return Err(invalid("transfer manifest identity"));
        }
        requirements[0] = requirements[0].max(m.total_bytes);
        requirements[1] = requirements[1].max(m.chunks.len() as u64);
        requirements[2] = requirements[2].max(m.chunks.iter().map(|c| c.length).max().unwrap_or(0));
        requirements[3] = requirements[3].max(len);
        requirements[4] = requirements[4].max(
            m.chunks
                .iter()
                .filter(|c| c.kind == super::ChunkKind::Object)
                .count() as u64,
        );
        requirements[5] = requirements[5].max(
            m.chunks
                .iter()
                .filter(|c| c.kind == super::ChunkKind::Reference)
                .count() as u64,
        );
        requirements[6] = requirements[6].max(
            m.chunks
                .iter()
                .filter(|c| {
                    matches!(
                        c.kind,
                        super::ChunkKind::Transaction | super::ChunkKind::RefEvent
                    )
                })
                .count() as u64,
        );
        work.edges = work
            .edges
            .checked_add(m.chunks.len().checked_mul(2).ok_or_else(limit)?)
            .ok_or_else(limit)?;
        if work.edges > l.max_reference_edges {
            return Err(limit());
        }
        if retire.as_ref() != Some(name) {
            for c in &m.chunks {
                referenced.insert(c.hash.to_string());
            }
        } else if let MaintenanceAction::RetireReceivedDelta(selection) = &request.action {
            if !m.is_delta()
                || m.project != selection.project
                || m.backup_snapshot != selection.head
                || m.checksum != selection.checksum
            {
                return Err(invalid("retirement does not match the received delta"));
            }
            selected_chunks
                .as_mut()
                .expect("selected retirement chunks")
                .extend(m.chunks.iter().map(|chunk| chunk.hash));
        }
        for file in entries {
            let path = dir.join(&file);
            let len = cache::regular(&path)?.ok_or_else(|| invalid("missing transfer file"))?;
            if file == "assembled.bundle" {
                work.charge(len.checked_mul(3).ok_or_else(limit)?, l)?;
                assembled(&path, &m, || d.check())?;
            }
            let hash = file_hash(&path, len, || d.check())?;
            files.push(Guard {
                name: format!("transfers/{name}/{file}"),
                length: len,
                hash,
                remove: retire.as_ref() == Some(name),
            });
        }
    }
    let mut chunkbytes = 0u64;
    for name in names(&root.join("chunks"), t.max_cache_entries, || d.check())? {
        let id: ContentId = name.parse()?;
        let path = root.join("chunks").join(&name);
        let len = cache::regular(&path)?.ok_or_else(|| invalid("missing chunk"))?;
        if len == 0 || len > t.max_chunk_bytes as u64 {
            return Err(limit());
        }
        requirements[2] = requirements[2].max(len);
        chunkbytes = chunkbytes.checked_add(len).ok_or_else(limit)?;
        if chunkbytes > t.max_cache_bytes {
            return Err(limit());
        }
        work.charge(len.checked_mul(2).ok_or_else(limit)?, l)?;
        let hash = file_hash(&path, len, || d.check())?;
        if hash != id {
            return Err(invalid("cache chunk hash"));
        }
        files.push(Guard {
            name: format!("chunks/{name}"),
            length: len,
            hash,
            remove: collect
                && !referenced.contains(&name)
                && selected_chunks
                    .as_ref()
                    .is_none_or(|selected| selected.contains(&id)),
        });
    }
    files.sort_by(|a, b| a.name.cmp(&b.name));
    let mut removed_bytes = 0u64;
    let mut removed_files = 0usize;
    for f in &files {
        if f.remove {
            removed_bytes = removed_bytes.checked_add(f.length).ok_or_else(limit)?;
            removed_files = removed_files.checked_add(1).ok_or_else(limit)?;
        }
    }
    if removed_files > l.max_removed_files || removed_bytes > l.max_removed_bytes {
        return Err(limit());
    }
    if work
        .files
        .checked_mul(3)
        .is_none_or(|n| n > l.max_scanned_files)
    {
        return Err(limit());
    }
    requirements[7] = chunkbytes;
    requirements[8] = files
        .iter()
        .filter(|f| f.name.starts_with("chunks/"))
        .count() as u64;
    let plan = Plan {
        profile: 1,
        request: request.clone(),
        files,
        transfers,
        retire,
        requirements,
        reference_edges: work.edges,
        removed_bytes,
        removed_files,
    };
    if serde_json::to_vec(&plan)
        .map_err(|e| invalid(&e.to_string()))?
        .len()
        .checked_add(256)
        .is_none_or(|n| n > l.max_plan_bytes)
    {
        return Err(limit());
    }
    Ok(plan)
}
fn validate_remaining(
    root: &Path,
    p: &Plan,
    t: Limits,
    l: MaintenanceLimits,
    d: Deadline,
) -> Result<()> {
    let caps = [
        t.max_bundle_bytes,
        t.max_chunks as u64,
        t.max_chunk_bytes as u64,
        t.max_manifest_bytes as u64,
        t.max_objects,
        t.max_branches,
        t.max_transactions,
        t.max_cache_bytes,
        t.max_cache_entries as u64,
        t.max_transfers as u64,
    ];
    if p.requirements.iter().zip(caps).any(|(n, cap)| *n > cap) {
        return Err(limit());
    }
    if p.files
        .len()
        .checked_mul(3)
        .is_none_or(|n| n > l.max_scanned_files)
        || p.reference_edges > l.max_reference_edges
        || p.removed_files > l.max_removed_files
        || p.removed_bytes > l.max_removed_bytes
    {
        return Err(limit());
    }
    let expectedroots = BTreeSet::from(["chunks", "transfers", ".bimv-transfer.lock", MARKER]);
    for n in names(root, 5, || d.check())? {
        if !expectedroots.contains(n.as_str()) {
            return Err(invalid("unknown cache root during maintenance"));
        }
    }
    let dirs = names(&root.join("transfers"), t.max_transfers, || d.check())?;
    for n in &dirs {
        d.check()?;
        if p.transfers.binary_search(n).is_err() {
            return Err(invalid("new transfer during maintenance"));
        }
        cache::directory(&root.join("transfers").join(n))?;
    }
    for n in &p.transfers {
        d.check()?;
        if dirs.binary_search(n).is_err() && p.retire.as_ref() != Some(n) {
            return Err(invalid("retained transfer disappeared"));
        }
    }
    let mut actual = BTreeSet::new();
    for n in names(&root.join("chunks"), t.max_cache_entries, || d.check())? {
        actual.insert(format!("chunks/{n}"));
    }
    for n in dirs {
        for f in names(&root.join("transfers").join(&n), 2, || d.check())? {
            actual.insert(format!("transfers/{n}/{f}"));
        }
    }
    let mut work = Work {
        files: 0,
        edges: 0,
        bytes: 0,
    };
    let mut referenced = BTreeSet::new();
    let mut edges = 0usize;
    for f in &p.files {
        d.check()?;
        if !f.remove && f.name.starts_with("transfers/") && f.name.ends_with("/manifest.bin") {
            work.charge(f.length, l)?;
            let bytes = cache::read_bounded(&root.join(&f.name), t.max_manifest_bytes, d)?;
            let manifest = Manifest::decode(
                &bytes,
                Limits {
                    max_duration: d.remaining()?,
                    ..t
                },
            )?;
            edges = edges.checked_add(manifest.chunks.len()).ok_or_else(limit)?;
            if edges > l.max_reference_edges {
                return Err(limit());
            }
            for chunk in manifest.chunks {
                d.check()?;
                referenced.insert(format!("chunks/{}", chunk.hash));
            }
        }
    }
    if p.files
        .iter()
        .any(|f| f.remove && referenced.contains(&f.name))
    {
        return Err(invalid("maintenance plan removes referenced chunk"));
    }
    for f in &p.files {
        d.check()?;
        if !f.name.starts_with("chunks/") && !f.name.starts_with("transfers/")
            || f.name
                .split('/')
                .any(|n| n == ".." || n == "." || n.is_empty())
        {
            return Err(invalid("invalid maintenance plan name"));
        }
        if actual.remove(&f.name) {
            work.charge(f.length, l)?;
            if file_hash(&root.join(&f.name), f.length, || d.check())? != f.hash {
                return Err(invalid("maintenance guarded file changed"));
            }
        } else if !f.remove {
            return Err(invalid("maintenance retained file disappeared"));
        }
    }
    if !actual.is_empty() {
        return Err(invalid("unknown maintenance file"));
    }
    Ok(())
}
fn report(c: &Checkpoint, replayed: bool) -> MaintenanceReport {
    MaintenanceReport {
        operation: c.plan.request.operation,
        checkpoint: c.id,
        removed_files: c.plan.removed_files,
        removed_bytes: c.plan.removed_bytes,
        retired_transfer: c.plan.retire.as_ref().and_then(|s| s.parse().ok()),
        replayed,
    }
}
/// Explicit retirement/collection only; transport cache state is not project history.
pub fn maintenance(
    root: &Path,
    request: &MaintenanceRequest,
    t: Limits,
    l: MaintenanceLimits,
) -> Result<MaintenanceReport> {
    let l = MaintenanceLimits {
        max_plan_bytes: l.max_plan_bytes.min(t.max_manifest_bytes),
        ..l
    };
    let d = Deadline::new(t.max_duration);
    let owner = CacheOwner::maintenance_open(root, t, d)?;
    let root = &owner.root;
    let marker = root.join(MARKER);
    let partial = root.join(PARTIAL);
    if cache::regular(&partial)?.is_some() {
        let candidate = read_checkpoint(&partial, l.max_plan_bytes, d)?;
        if candidate.plan.request != *request {
            return Err(invalid("unrelated maintenance temporary"));
        }
        if cache::regular(&marker)?.is_some() {
            let previous = read_checkpoint(&marker, l.max_plan_bytes, d)?;
            if previous.id != candidate.id
                && (previous.done == 0
                    || candidate.plan.request.expected_previous != Some(previous.id))
            {
                return Err(invalid("maintenance temporary predecessor"));
            }
        } else if candidate.plan.request.expected_previous.is_some() {
            return Err(invalid("missing maintenance predecessor"));
        }
        fs::rename(&partial, &marker)?;
        cache::sync_directory(root)?;
    }
    let previous = if cache::regular(&marker)?.is_some() {
        Some(read_checkpoint(&marker, l.max_plan_bytes, d)?)
    } else {
        None
    };
    let mut c = if let Some(c) = previous {
        if c.plan.request.operation == request.operation {
            if c.plan.request != *request {
                return Err(invalid("maintenance operation reused"));
            }
            if c.done == 1 {
                // The prior response may have been lost after the phase byte
                // was written but before synchronization completed. Re-ACK
                // only after making the retained receipt durable; never rerun
                // its removals against subsequently recreated cache state.
                d.check()?;
                cache::open_file(&marker, true)?.sync_all()?;
                d.check()?;
                cache::sync_directory(root)?;
                d.check()?;
                fault("after-replay-sync");
                return Ok(report(&c, true));
            }
            c
        } else {
            if c.done == 0 || request.expected_previous != Some(c.id) {
                return Err(invalid("maintenance checkpoint changed"));
            }
            let plan = prepare(root, request, t, l, d)?;
            let c = Checkpoint {
                id: plan_id(&plan, d)?,
                plan,
                done: 0,
            };
            save(root, &c, l, d)?;
            c
        }
    } else {
        if request.expected_previous.is_some() {
            return Err(invalid("missing maintenance checkpoint"));
        }
        let plan = prepare(root, request, t, l, d)?;
        let c = Checkpoint {
            id: plan_id(&plan, d)?,
            plan,
            done: 0,
        };
        save(root, &c, l, d)?;
        c
    };
    fault("after-plan");
    validate_remaining(root, &c.plan, t, l, d)?;
    for f in &c.plan.files {
        if f.remove {
            d.check()?;
            let path = root.join(&f.name);
            if cache::regular(&path)?.is_some() {
                fs::remove_file(&path)?;
                cache::sync_directory(path.parent().ok_or_else(|| invalid("maintenance parent"))?)?;
                fault("after-removal");
            }
        }
    }
    if let Some(n) = &c.plan.retire {
        let dir = root.join("transfers").join(n);
        match fs::remove_dir(&dir) {
            Ok(()) => cache::sync_directory(&root.join("transfers"))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    fault("after-directory");
    d.check()?;
    let mut file = cache::open_file(&marker, true)?;
    file.seek(SeekFrom::End(-2))?;
    fault("before-done-byte");
    file.write_all(b"1")?;
    fault("after-done-write");
    file.sync_all()?;
    cache::sync_directory(root)?;
    c.done = 1;
    fault("after-done");
    Ok(report(&c, false))
}

#[cfg(test)]
fn fault(phase: &str) {
    if std::env::var("BIMV_CACHE_MAINTENANCE_FAULT").is_ok_and(|v| v == phase) {
        std::process::exit(73);
    }
}
#[cfg(not(test))]
fn fault(_: &str) {}

#[cfg(test)]
mod tests {
    use super::super::{Chunk, ChunkKind, Receiver, quiescent_cache};
    use super::*;
    use std::process::Command;
    // There is no intentional live owner in these private fixtures. Retrying
    // only opener Busy cannot mask expected plan/guard/metadata refusals, and
    // persistent contention panics rather than counting as a negative result.
    fn maintenance(
        root: &Path,
        request: &MaintenanceRequest,
        t: Limits,
        l: MaintenanceLimits,
    ) -> Result<MaintenanceReport> {
        quiescent_cache(|| super::maintenance(root, request, t, l))
    }
    fn open_receiver(root: &Path, manifest: Manifest, t: Limits) -> Result<Receiver> {
        quiescent_cache(|| Receiver::open(root, manifest.clone(), t))
    }
    fn reopen_receiver(root: &Path, id: ContentId, t: Limits) -> Result<Receiver> {
        quiescent_cache(|| Receiver::open_existing(root, id, t))
    }
    fn request() -> MaintenanceRequest {
        MaintenanceRequest {
            operation: ContentId::hash(b"crash-maintenance-operation"),
            expected_previous: None,
            action: MaintenanceAction::Retire {
                transfer: manifest().id(Limits::default()).unwrap(),
                collect_unreferenced: false,
            },
        }
    }
    fn manifest() -> Manifest {
        Manifest {
            project: bimv_core::ProjectId::from_bytes([191; 16]),
            exchange_profile: 1,
            backup_profile: 1,
            checksum: ContentId::hash(b"fixture-checksum"),
            backup_snapshot: ContentId::hash(b"fixture-snapshot"),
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
    #[test]
    #[ignore = "subprocess worker invoked only with an explicit private test root"]
    fn crash_worker() {
        let Some(root) = std::env::var_os("BIMV_CACHE_MAINTENANCE_ROOT") else {
            return;
        };
        maintenance(
            Path::new(&root),
            &request(),
            Limits::default(),
            MaintenanceLimits::default(),
        )
        .unwrap();
    }
    #[test]
    fn durable_plan_resumes_after_process_death_and_preserves_unknown_files() {
        for phase in [
            "after-plan",
            "after-removal",
            "after-directory",
            "before-done-byte",
            "after-done-write",
            "after-done",
        ] {
            let directory = tempfile::tempdir().unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o700)).unwrap();
            }
            let root = directory.path().join("cache");
            let receiver = open_receiver(&root, manifest(), Limits::default()).unwrap();
            let transfer = receiver.id();
            drop(receiver);
            let status = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "transfer::maintenance::tests::crash_worker",
                    "--ignored",
                    "--nocapture",
                ])
                .env("BIMV_CACHE_MAINTENANCE_ROOT", &root)
                .env("BIMV_CACHE_MAINTENANCE_FAULT", phase)
                .status()
                .unwrap();
            assert_eq!(status.code(), Some(73));
            let checkpoint = read_checkpoint(
                &root.join(MARKER),
                MaintenanceLimits::default().max_plan_bytes,
                Deadline::new(Limits::default().max_duration),
            )
            .unwrap();
            let complete = matches!(phase, "after-done-write" | "after-done");
            assert_eq!(checkpoint.done, u8::from(complete));
            if !complete {
                assert!(reopen_receiver(&root, transfer, Limits::default()).is_err());
                let unknown = root.join("unknown-preserved");
                fs::write(&unknown, b"unrelated").unwrap();
                let marker = fs::read(root.join(MARKER)).unwrap();
                assert!(
                    maintenance(
                        &root,
                        &request(),
                        Limits::default(),
                        MaintenanceLimits::default()
                    )
                    .is_err()
                );
                assert_eq!(fs::read(&unknown).unwrap(), b"unrelated");
                assert_eq!(fs::read(root.join(MARKER)).unwrap(), marker);
                fs::remove_file(unknown).unwrap();
            }
            let report = maintenance(
                &root,
                &request(),
                Limits::default(),
                MaintenanceLimits::default(),
            )
            .unwrap();
            assert_eq!(report.replayed, complete);
            assert_eq!(report.checkpoint, checkpoint.id);
            assert!(!root.join("transfers").join(transfer.to_string()).exists());
            let replay = maintenance(
                &root,
                &request(),
                Limits::default(),
                MaintenanceLimits::default(),
            )
            .unwrap();
            assert!(replay.replayed);
            assert_eq!(report.checkpoint, replay.checkpoint);
        }
    }
    #[test]
    fn completed_retry_resynchronizes_without_retiring_recreated_transfer() {
        let directory = private_directory();
        let root = directory.path().join("cache");
        let receiver = open_receiver(&root, manifest(), Limits::default()).unwrap();
        let transfer = receiver.id();
        drop(receiver);
        let first = maintenance(
            &root,
            &request(),
            Limits::default(),
            MaintenanceLimits::default(),
        )
        .unwrap();
        assert!(!first.replayed);
        assert!(!root.join("transfers").join(transfer.to_string()).exists());

        // A later owner may recreate the same immutable transfer. The old
        // completed request remains a historical receipt, not fresh eviction.
        let mut receiver = open_receiver(&root, manifest(), Limits::default()).unwrap();
        receiver.receive_chunk(0, &[1; 16]).unwrap();
        receiver.receive_chunk(1, &[2; 64]).unwrap();
        let assembled = receiver.reconstruct().unwrap();
        drop(receiver);
        let mut retained = vec![
            root.join(MARKER),
            root.join("transfers")
                .join(transfer.to_string())
                .join("manifest.bin"),
            assembled,
        ];
        retained.extend(
            manifest()
                .chunks
                .iter()
                .map(|chunk| root.join("chunks").join(chunk.hash.to_string())),
        );
        let before: Vec<_> = retained
            .into_iter()
            .map(|path| {
                let bytes = fs::read(&path).unwrap();
                (path, bytes)
            })
            .collect();

        // This real child exits only after the completed-retry branch has
        // synchronized both the retained marker and its directory. It models
        // a lost retry response, not physical power-loss durability.
        let status = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "transfer::maintenance::tests::crash_worker",
                "--ignored",
                "--nocapture",
            ])
            .env("BIMV_CACHE_MAINTENANCE_ROOT", &root)
            .env("BIMV_CACHE_MAINTENANCE_FAULT", "after-replay-sync")
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(73));
        for (path, bytes) in &before {
            assert_eq!(&fs::read(path).unwrap(), bytes);
        }
        let replay = maintenance(
            &root,
            &request(),
            Limits::default(),
            MaintenanceLimits::default(),
        )
        .unwrap();
        assert!(replay.replayed);
        assert_eq!(replay.checkpoint, first.checkpoint);
        assert_eq!(replay.removed_files, first.removed_files);
        assert_eq!(replay.removed_bytes, first.removed_bytes);
        for (path, bytes) in &before {
            assert_eq!(&fs::read(path).unwrap(), bytes);
        }
        let receiver = reopen_receiver(&root, transfer, Limits::default()).unwrap();
        assert!(receiver.missing().unwrap().is_empty());
    }

    #[test]
    fn resumed_manifest_read_and_guard_hash_share_one_content_byte_budget() {
        let directory = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o700)).unwrap();
        }
        let root = directory.path().join("cache");
        let receiver = open_receiver(&root, manifest(), Limits::default()).unwrap();
        let transfer = receiver.id();
        drop(receiver);
        let request = MaintenanceRequest {
            action: MaintenanceAction::CollectUnreferenced,
            ..request()
        };
        let limits = Limits::default();
        let d = Deadline::new(limits.max_duration);
        let owner = quiescent_cache(|| CacheOwner::maintenance_open(&root, limits, d)).unwrap();
        let plan = prepare(
            &owner.root,
            &request,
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
        let manifest_path = root
            .join("transfers")
            .join(transfer.to_string())
            .join("manifest.bin");
        let manifest_bytes = fs::read(&manifest_path).unwrap();
        let pending = fs::read(root.join(MARKER)).unwrap();
        let exact = (manifest_bytes.len() as u64).checked_mul(2).unwrap();
        let narrow = MaintenanceLimits {
            max_hash_bytes: exact - 1,
            ..Default::default()
        };
        assert!(maintenance(&root, &request, limits, narrow).is_err());
        assert_eq!(fs::read(&manifest_path).unwrap(), manifest_bytes);
        assert_eq!(fs::read(root.join(MARKER)).unwrap(), pending);
        let positive = MaintenanceLimits {
            max_hash_bytes: exact,
            ..Default::default()
        };
        let report = maintenance(&root, &request, limits, positive).unwrap();
        assert_eq!(report.removed_files, 0);
        assert_eq!(report.checkpoint, checkpoint.id);
        assert_eq!(fs::read(manifest_path).unwrap(), manifest_bytes);
    }
    #[test]
    fn fresh_scan_work_reserves_preparation_and_both_manifest_validation_visits() {
        let builder = tempfile::Builder::new();
        #[cfg(unix)]
        let mut builder = builder;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(fs::Permissions::from_mode(0o700));
        }
        let directory = builder.tempdir().unwrap();
        let root = directory.path().join("cache");
        let receiver = open_receiver(&root, manifest(), Limits::default()).unwrap();
        let transfer = receiver.id();
        drop(receiver);
        let request = MaintenanceRequest {
            action: MaintenanceAction::CollectUnreferenced,
            ..request()
        };
        let path = root
            .join("transfers")
            .join(transfer.to_string())
            .join("manifest.bin");
        let before = fs::read(&path).unwrap();
        let narrow = MaintenanceLimits {
            max_scanned_files: 2,
            ..Default::default()
        };
        assert!(maintenance(&root, &request, Limits::default(), narrow).is_err());
        assert!(!root.join(MARKER).exists());
        assert!(!root.join(PARTIAL).exists());
        assert_eq!(fs::read(&path).unwrap(), before);
        let exact = MaintenanceLimits {
            max_scanned_files: 3,
            ..Default::default()
        };
        let report = maintenance(&root, &request, Limits::default(), exact).unwrap();
        assert_eq!(report.removed_files, 0);
        assert_eq!(fs::read(path).unwrap(), before);
    }

    fn private_directory() -> tempfile::TempDir {
        let builder = tempfile::Builder::new();
        #[cfg(unix)]
        let mut builder = builder;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(fs::Permissions::from_mode(0o700));
        }
        builder.tempdir().unwrap()
    }
    #[test]
    fn complete_private_plan_before_rename_requires_exact_explicit_retry() {
        let directory = private_directory();
        let root = directory.path().join("cache");
        let receiver = open_receiver(&root, manifest(), Limits::default()).unwrap();
        let transfer = receiver.id();
        drop(receiver);
        let path = root
            .join("transfers")
            .join(transfer.to_string())
            .join("manifest.bin");
        let manifest_bytes = fs::read(&path).unwrap();
        let status = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "transfer::maintenance::tests::crash_worker",
                "--ignored",
                "--nocapture",
            ])
            .env("BIMV_CACHE_MAINTENANCE_ROOT", &root)
            .env("BIMV_CACHE_MAINTENANCE_FAULT", "before-plan-rename")
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(73));
        assert!(!root.join(MARKER).exists());
        let partial = fs::read(root.join(PARTIAL)).unwrap();
        let checkpoint = read_checkpoint(
            &root.join(PARTIAL),
            MaintenanceLimits::default().max_plan_bytes,
            Deadline::new(Limits::default().max_duration),
        )
        .unwrap();
        assert_eq!(checkpoint.done, 0);
        assert_eq!(checkpoint.plan.request, request());
        assert!(reopen_receiver(&root, transfer, Limits::default()).is_err());
        let wrong = MaintenanceRequest {
            operation: ContentId::hash(b"unrelated-private-plan-retry"),
            ..request()
        };
        assert!(
            maintenance(
                &root,
                &wrong,
                Limits::default(),
                MaintenanceLimits::default()
            )
            .is_err()
        );
        assert_eq!(fs::read(root.join(PARTIAL)).unwrap(), partial);
        assert_eq!(fs::read(&path).unwrap(), manifest_bytes);
        assert!(!root.join(MARKER).exists());
        let report = maintenance(
            &root,
            &request(),
            Limits::default(),
            MaintenanceLimits::default(),
        )
        .unwrap();
        assert!(!report.replayed);
        assert_eq!(report.checkpoint, checkpoint.id);
        assert!(!root.join(PARTIAL).exists());
        assert!(!path.exists());
        assert_eq!(
            read_checkpoint(
                &root.join(MARKER),
                MaintenanceLimits::default().max_plan_bytes,
                Deadline::new(Limits::default().max_duration)
            )
            .unwrap()
            .done,
            1
        );
        let replay = maintenance(
            &root,
            &request(),
            Limits::default(),
            MaintenanceLimits::default(),
        )
        .unwrap();
        assert!(replay.replayed);
        assert_eq!(replay.checkpoint, report.checkpoint);
    }
    #[test]
    fn truncated_successor_plan_refuses_without_discarding_prior_checkpoint() {
        let directory = private_directory();
        let root = directory.path().join("cache");
        let receiver = open_receiver(&root, manifest(), Limits::default()).unwrap();
        let transfer = receiver.id();
        drop(receiver);
        let first_request = MaintenanceRequest {
            action: MaintenanceAction::CollectUnreferenced,
            ..request()
        };
        let first = maintenance(
            &root,
            &first_request,
            Limits::default(),
            MaintenanceLimits::default(),
        )
        .unwrap();
        assert_eq!(first.removed_files, 0);
        let previous = fs::read(root.join(MARKER)).unwrap();
        let path = root
            .join("transfers")
            .join(transfer.to_string())
            .join("manifest.bin");
        let manifest_bytes = fs::read(&path).unwrap();
        let next = MaintenanceRequest {
            operation: ContentId::hash(b"genuine-successor-plan"),
            expected_previous: Some(first.checkpoint),
            ..request()
        };
        let d = Deadline::new(Limits::default().max_duration);
        let owner =
            quiescent_cache(|| CacheOwner::maintenance_open(&root, Limits::default(), d)).unwrap();
        let plan = prepare(
            &owner.root,
            &next,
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
        let encoded = serde_json::to_vec(&c).unwrap();
        let partial = &encoded[..encoded.len() / 2];
        let mut file = cache::options(true)
            .create_new(true)
            .open(root.join(PARTIAL))
            .unwrap();
        file.write_all(partial).unwrap();
        file.sync_all().unwrap();
        drop(file);
        drop(owner);
        assert!(
            read_checkpoint(
                &root.join(PARTIAL),
                MaintenanceLimits::default().max_plan_bytes,
                Deadline::new(Limits::default().max_duration)
            )
            .is_err()
        );
        assert!(reopen_receiver(&root, transfer, Limits::default()).is_err());
        assert!(
            maintenance(
                &root,
                &next,
                Limits::default(),
                MaintenanceLimits::default()
            )
            .is_err()
        );
        let unrelated = MaintenanceRequest {
            operation: ContentId::hash(b"unknown-operation"),
            ..next
        };
        assert!(
            maintenance(
                &root,
                &unrelated,
                Limits::default(),
                MaintenanceLimits::default()
            )
            .is_err()
        );
        assert_eq!(fs::read(root.join(PARTIAL)).unwrap(), partial);
        assert_eq!(fs::read(root.join(MARKER)).unwrap(), previous);
        assert_eq!(fs::read(path).unwrap(), manifest_bytes);
    }
}
