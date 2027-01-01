// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Explicit-profile archive inventory. Content commitments do not authenticate peers.
use super::{
    Chunk, ChunkKind, Deadline, Limits, Manifest, Sender, bounded_exchange, check_cancelled,
};
use crate::{BundleReport, ExchangeLimits, stage_bundle};
use bimv_core::adapter::{Cancellation, NeverCancelled};
use bimv_core::{
    ContentId, DeltaExport, Error, MaintenanceLimits, ProjectId, Result,
    inspect_draft_backup_header, inspect_local_delta,
};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, BufReader, Read, Seek, SeekFrom},
    path::Path,
};

const MAGIC: &[u8; 8] = b"GBTMAN01";
const DELTA_MAGIC: &[u8; 8] = b"GBDTMAN1";
const EVENT_MAGIC: &[u8; 8] = b"GBETMAN1";
const REPLICA_MAGIC: &[u8; 8] = b"GBRPMAN1";
const SCENE_SET_MAGIC: &[u8; 8] = b"GBSCMAN1";
const INVENTORY_PACK_MAGIC: &[u8; 8] = b"GBIPMAN1";
pub const REPLICA_BLOCK_BYTES: usize = 1 << 20;
const HEADER: usize = 106;
const ROW: usize = 82;
fn invalid(message: &str) -> Error {
    Error::Integrity(message.into())
}
fn plus(a: u64, b: u64) -> Result<u64> {
    a.checked_add(b).ok_or(Error::Limit("transfer offset"))
}
fn kind_tag(kind: ChunkKind) -> u8 {
    match kind {
        ChunkKind::Prefix => 0,
        ChunkKind::Object => 1,
        ChunkKind::Reference => 2,
        ChunkKind::Transaction => 3,
        ChunkKind::RefEvent => 4,
        ChunkKind::Trailer => 5,
        ChunkKind::Block => 6,
    }
}
fn kind(tag: u8) -> Result<ChunkKind> {
    Ok(match tag {
        0 => ChunkKind::Prefix,
        1 => ChunkKind::Object,
        2 => ChunkKind::Reference,
        3 => ChunkKind::Transaction,
        4 => ChunkKind::RefEvent,
        5 => ChunkKind::Trailer,
        6 => ChunkKind::Block,
        _ => return Err(invalid("unsupported chunk kind")),
    })
}
#[derive(Clone, Copy)]
enum Payload {
    Archive { backup_profile: u8 },
    Delta,
    Event { thin: bool },
    Replica,
    SceneSet,
    InventoryPack,
}
impl Payload {
    fn from_profiles(exchange_profile: u8, backup_profile: u8) -> Result<Self> {
        match (exchange_profile, backup_profile) {
            (1, 1) | (2, 5) | (3, 6) => Ok(Self::Archive { backup_profile }),
            (0, 1 | 2) => Ok(Self::Delta),
            (0, 3) => Ok(Self::Event { thin: false }),
            (0, 4) => Ok(Self::Event { thin: true }),
            (4, 0) => Ok(Self::Replica),
            (5, 0) => Ok(Self::SceneSet),
            (super::inventory_pack::INVENTORY_PACK_PROFILE, 0) => Ok(Self::InventoryPack),
            _ => Err(invalid("unsupported transfer payload profile")),
        }
    }

    fn block_framed(self) -> bool {
        matches!(self, Self::Replica | Self::SceneSet | Self::InventoryPack)
    }

    fn minimum_chunks(self) -> usize {
        if self.block_framed() { 1 } else { 2 }
    }

    fn magic(self) -> &'static [u8; 8] {
        match self {
            Self::Archive { .. } => MAGIC,
            Self::Delta => DELTA_MAGIC,
            Self::Event { .. } => EVENT_MAGIC,
            Self::Replica => REPLICA_MAGIC,
            Self::SceneSet => SCENE_SET_MAGIC,
            Self::InventoryPack => INVENTORY_PACK_MAGIC,
        }
    }
}

#[derive(Default)]
struct Coverage {
    end: u64,
    last: u8,
    counts: [u64; 3],
    previous_object: Option<ContentId>,
    event_seen: bool,
}
impl Coverage {
    fn observe(
        &mut self,
        payload: Payload,
        index: usize,
        count: usize,
        chunk: &Chunk,
        total_bytes: u64,
        limits: Limits,
    ) -> Result<()> {
        if payload.block_framed() {
            let left = total_bytes
                .checked_sub(self.end)
                .ok_or_else(|| invalid("transfer block offset"))?;
            if chunk.kind != ChunkKind::Block
                || chunk.object.is_some()
                || chunk.offset != self.end
                || left == 0
                || chunk.length != left.min(REPLICA_BLOCK_BYTES as u64)
                || chunk.length > limits.max_chunk_bytes as u64
            {
                return Err(invalid("noncanonical transfer block coverage"));
            }
            self.end = plus(self.end, chunk.length)?;
            return Ok(());
        }
        let tag = kind_tag(chunk.kind);
        if tag < self.last
            || (index == 0) != (chunk.kind == ChunkKind::Prefix)
            || (index + 1 == count) != (chunk.kind == ChunkKind::Trailer)
            || chunk.offset != self.end
            || chunk.length == 0
            || chunk.length > limits.max_chunk_bytes as u64
            || (chunk.kind == ChunkKind::Object) != chunk.object.is_some()
        {
            return Err(invalid("noncanonical transfer chunk coverage"));
        }
        match (payload, chunk.kind) {
            (Payload::Delta, ChunkKind::Prefix) if chunk.length == 89 => {}
            (Payload::Delta, ChunkKind::Trailer) if chunk.length == 33 => {}
            (Payload::Delta, ChunkKind::Object)
                if chunk.length >= 45 && self.previous_object < chunk.object =>
            {
                self.counts[0] += 1;
                self.previous_object = chunk.object;
            }
            (Payload::Delta, _) => return Err(invalid("invalid delta transfer frame")),
            (Payload::Event { thin: false }, ChunkKind::Prefix) if chunk.length == 57 => {}
            (Payload::Event { thin: true }, ChunkKind::Prefix)
                if chunk.length == 136
                    || (170..=106 + 32 * bimv_core::MAX_DELTA_BASE_CANDIDATES as u64)
                        .contains(&chunk.length)
                        && (chunk.length - 106).is_multiple_of(32) => {}
            (Payload::Event { .. }, ChunkKind::Object)
                if chunk.length >= 44 && self.previous_object < chunk.object =>
            {
                self.counts[0] += 1;
                self.previous_object = chunk.object;
            }
            (Payload::Event { .. }, ChunkKind::Transaction) if chunk.length == 80 => {
                self.counts[2] += 1;
            }
            (Payload::Event { .. }, ChunkKind::RefEvent)
                if !self.event_seen
                    && (24..=24 + bimv_core::ref_event::MAX_REF_UPDATE_EVENT_BYTES as u64)
                        .contains(&chunk.length) =>
            {
                self.counts[2] += 1;
                self.event_seen = true;
            }
            (Payload::Event { .. }, ChunkKind::Trailer)
                if chunk.length == 32 && self.event_seen => {}
            (Payload::Event { .. }, _) => {
                return Err(invalid("invalid reference event transfer frame"));
            }
            (Payload::Archive { .. }, ChunkKind::Object) if chunk.length >= 40 => {
                self.counts[0] += 1;
            }
            (Payload::Archive { .. }, ChunkKind::Reference) if chunk.length >= 10 => {
                self.counts[1] += 1;
            }
            (Payload::Archive { .. }, ChunkKind::Transaction) if chunk.length == 80 => {
                self.counts[2] += 1;
            }
            (Payload::Archive { backup_profile: 6 }, ChunkKind::RefEvent) if chunk.length >= 24 => {
                self.counts[2] += 1;
            }
            (Payload::Archive { .. }, ChunkKind::Prefix) => {}
            (Payload::Archive { .. }, ChunkKind::Trailer) if chunk.length == 64 => {}
            (Payload::Archive { .. }, _) => return Err(invalid("invalid archive transfer frame")),
            (Payload::Replica | Payload::SceneSet | Payload::InventoryPack, _) => {
                unreachable!("fixed-block coverage is handled above")
            }
        }
        self.end = plus(self.end, chunk.length)?;
        if self.end > total_bytes {
            return Err(invalid("transfer coverage exceeds file"));
        }
        self.last = tag;
        Ok(())
    }

    fn finish(
        self,
        payload: Payload,
        count: usize,
        total_bytes: u64,
        limits: Limits,
    ) -> Result<()> {
        if count < payload.minimum_chunks() || self.end != total_bytes {
            return Err(invalid("incomplete transfer coverage"));
        }
        if self.counts[0] > limits.max_objects
            || self.counts[1] > limits.max_branches
            || self.counts[2] > limits.max_transactions
        {
            return Err(Error::Limit("transfer row count"));
        }
        Ok(())
    }
}

impl Manifest {
    /// Whether this inventory carries one complete or thin reference event.
    pub fn is_event(&self) -> bool {
        matches!((self.exchange_profile, self.backup_profile), (0, 3 | 4))
    }

    /// Whether the payload is a selected native closure difference.
    pub fn is_delta(&self) -> bool {
        matches!((self.exchange_profile, self.backup_profile), (0, 1 | 2))
    }

    pub fn is_replica(&self) -> bool {
        (self.exchange_profile, self.backup_profile) == (4, 0)
    }

    /// Whether this inventory carries a separately published revision scene set.
    pub fn is_scene_set(&self) -> bool {
        (self.exchange_profile, self.backup_profile) == (5, 0)
    }

    /// Whether this manifest carries an experimental inventory pack.
    pub fn is_inventory_pack(&self) -> bool {
        (self.exchange_profile, self.backup_profile)
            == (super::inventory_pack::INVENTORY_PACK_PROFILE, 0)
    }

    pub fn validate(&self, limits: Limits) -> Result<()> {
        self.validated_id(limits, Deadline::new(limits.max_duration))
            .map(|_| ())
    }
    pub(super) fn validated_id(&self, limits: Limits, start: Deadline) -> Result<ContentId> {
        start.check()?;
        let payload = Payload::from_profiles(self.exchange_profile, self.backup_profile)?;
        if payload.block_framed() && self.checksum != self.backup_snapshot {
            return Err(invalid(
                "transfer checksum differs from the payload commitment",
            ));
        }
        if self.total_bytes > limits.max_bundle_bytes
            || self.chunks.len() < payload.minimum_chunks()
            || self.chunks.len() > limits.max_chunks
        {
            return Err(Error::Limit("transfer inventory count or bytes"));
        }
        let size = self
            .chunks
            .len()
            .checked_mul(ROW)
            .and_then(|n| n.checked_add(HEADER))
            .ok_or(Error::Limit("transfer manifest bytes"))?;
        if size > limits.max_manifest_bytes {
            return Err(Error::Limit("transfer manifest bytes"));
        }
        let mut hash = Sha256::new();
        hash.update(payload.magic());
        hash.update(self.project.as_bytes());
        hash.update([self.exchange_profile, self.backup_profile]);
        hash.update(self.checksum.as_bytes());
        hash.update(self.backup_snapshot.as_bytes());
        hash.update(self.total_bytes.to_be_bytes());
        hash.update(
            u64::try_from(self.chunks.len())
                .map_err(|_| Error::Limit("transfer chunk count"))?
                .to_be_bytes(),
        );
        let mut coverage = Coverage::default();
        for (index, chunk) in self.chunks.iter().enumerate() {
            start.check()?;
            #[cfg(test)]
            VALIDATED_ROWS.with(|count| count.set(count.get() + 1));
            let tag = kind_tag(chunk.kind);
            hash.update([tag]);
            hash.update(chunk.offset.to_be_bytes());
            hash.update(chunk.length.to_be_bytes());
            hash.update(chunk.hash.as_bytes());
            hash.update([u8::from(chunk.object.is_some())]);
            hash.update(
                chunk
                    .object
                    .as_ref()
                    .map(|id| id.as_bytes())
                    .unwrap_or(&[0; 32]),
            );
            coverage.observe(
                payload,
                index,
                self.chunks.len(),
                chunk,
                self.total_bytes,
                limits,
            )?;
        }
        coverage.finish(payload, self.chunks.len(), self.total_bytes, limits)?;
        start.check()?;
        Ok(ContentId::from_bytes(hash.finalize().into()))
    }
    pub fn encode(&self, limits: Limits) -> Result<Vec<u8>> {
        let start = Deadline::new(limits.max_duration);
        self.validated_id(limits, start)?;
        let size = HEADER + ROW * self.chunks.len();
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(size)
            .map_err(|_| Error::Limit("transfer manifest allocation"))?;
        bytes.extend_from_slice(
            Payload::from_profiles(self.exchange_profile, self.backup_profile)?.magic(),
        );
        bytes.extend_from_slice(self.project.as_bytes());
        bytes.push(self.exchange_profile);
        bytes.push(self.backup_profile);
        bytes.extend_from_slice(self.checksum.as_bytes());
        bytes.extend_from_slice(self.backup_snapshot.as_bytes());
        bytes.extend_from_slice(&self.total_bytes.to_be_bytes());
        bytes.extend_from_slice(&(self.chunks.len() as u64).to_be_bytes());
        for chunk in &self.chunks {
            start.check()?;
            bytes.push(kind_tag(chunk.kind));
            bytes.extend_from_slice(&chunk.offset.to_be_bytes());
            bytes.extend_from_slice(&chunk.length.to_be_bytes());
            bytes.extend_from_slice(chunk.hash.as_bytes());
            bytes.push(u8::from(chunk.object.is_some()));
            bytes.extend_from_slice(
                chunk
                    .object
                    .map(|id| *id.as_bytes())
                    .as_ref()
                    .unwrap_or(&[0; 32]),
            );
        }
        start.check()?;
        Ok(bytes)
    }
    pub fn decode(bytes: &[u8], limits: Limits) -> Result<Self> {
        let start = Deadline::new(limits.max_duration);
        if bytes.len() < HEADER || bytes.len() > limits.max_manifest_bytes {
            return Err(invalid("unsupported or oversized transfer manifest"));
        }
        let mut cursor = Slice { bytes, offset: 8 };
        let project = ProjectId::from_bytes(cursor.array()?);
        let exchange_profile = cursor.array::<1>()?[0];
        let backup_profile = cursor.array::<1>()?[0];
        let checksum = ContentId::from_bytes(cursor.array()?);
        let backup_snapshot = ContentId::from_bytes(cursor.array()?);
        let total_bytes = cursor.number()?;
        let count = usize::try_from(cursor.number()?)
            .map_err(|_| Error::Limit("transfer manifest address space"))?;
        let size = count
            .checked_mul(ROW)
            .and_then(|n| n.checked_add(HEADER))
            .ok_or(Error::Limit("transfer manifest bytes"))?;
        if count > limits.max_chunks || size != bytes.len() {
            return Err(invalid("transfer manifest count or trailing bytes"));
        }
        // Full framing preflight precedes the sole variable allocation.
        let payload = Payload::from_profiles(exchange_profile, backup_profile)?;
        if &bytes[..8] != payload.magic() || total_bytes > limits.max_bundle_bytes {
            return Err(invalid("transfer manifest profile or bytes"));
        }
        let rows_start = cursor.offset;
        let mut coverage = Coverage::default();
        for index in 0..count {
            start.check()?;
            let chunk = decode_row(&mut cursor)?;
            coverage.observe(payload, index, count, &chunk, total_bytes, limits)?;
        }
        coverage.finish(payload, count, total_bytes, limits)?;
        cursor.offset = rows_start;
        let mut chunks = Vec::new();
        chunks
            .try_reserve_exact(count)
            .map_err(|_| Error::Limit("transfer inventory allocation"))?;
        for _ in 0..count {
            start.check()?;
            chunks.push(decode_row(&mut cursor)?);
        }
        let result = Self {
            project,
            exchange_profile,
            backup_profile,
            checksum,
            backup_snapshot,
            total_bytes,
            chunks,
        };
        result.validated_id(limits, start)?;
        Ok(result)
    }
    pub fn id(&self, limits: Limits) -> Result<ContentId> {
        self.validated_id(limits, Deadline::new(limits.max_duration))
    }
}
pub(super) fn delta_wire_limits(
    exchange: ExchangeLimits,
    limits: Limits,
) -> Result<MaintenanceLimits> {
    let mut wire = exchange.maintenance;
    let rows = limits
        .max_chunks
        .min(limits.max_manifest_bytes.saturating_sub(HEADER) / ROW);
    if rows < 2 || limits.max_chunk_bytes < 89 {
        return Err(Error::Limit("delta transfer framing"));
    }
    wire.max_objects = wire
        .max_objects
        .min(limits.max_objects)
        .min((rows - 2) as u64);
    wire.max_object_bytes = wire
        .max_object_bytes
        .min((limits.max_chunk_bytes - 41) as u64);
    wire.max_transactions = wire.max_transactions.min(limits.max_transactions);
    wire.max_bytes = wire
        .max_bytes
        .min(exchange.max_bundle_bytes)
        .min(limits.max_bundle_bytes);
    wire.max_duration = wire.max_duration.min(limits.max_duration);
    Ok(wire)
}

/// Build an exact transport inventory for a canonical portable delta. This
/// verifies the artifact framing and checksum; the receiver still verifies
/// the selected base and head closure against its own repository.
pub fn build_delta_manifest(
    delta: &Path,
    limits: Limits,
    exchange: ExchangeLimits,
) -> Result<(Manifest, DeltaExport)> {
    let mut file = super::sender::open_regular(delta)?;
    delta_manifest_from_file(&mut file, limits, exchange)
}

struct DeltaInventoryReader<'a> {
    input: BufReader<&'a mut File>,
    cancellation: &'a dyn Cancellation,
}

impl Read for DeltaInventoryReader<'_> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        if self.cancellation.is_cancelled() {
            // read_exact retries Interrupted errors, so stop with a
            // non-retryable I/O error at this Read boundary.
            return Err(io::Error::other("delta inventory cancelled"));
        }
        let count = bytes.len().min(64 << 10);
        self.input.read(&mut bytes[..count])
    }
}

pub(super) fn delta_manifest_from_file(
    file: &mut std::fs::File,
    limits: Limits,
    exchange: ExchangeLimits,
) -> Result<(Manifest, DeltaExport)> {
    delta_manifest_from_file_cancellable(file, limits, exchange, &NeverCancelled)
}

pub(super) fn delta_manifest_from_file_cancellable(
    file: &mut std::fs::File,
    limits: Limits,
    exchange: ExchangeLimits,
    cancellation: &dyn Cancellation,
) -> Result<(Manifest, DeltaExport)> {
    use std::io::{Seek, SeekFrom};
    let deadline = Deadline::new(limits.max_duration.min(exchange.maintenance.max_duration));
    file.seek(SeekFrom::Start(0))?;
    let total_bytes = file.metadata()?.len();
    let mut wire = delta_wire_limits(exchange, limits)?;
    if total_bytes > wire.max_bytes {
        return Err(Error::Limit("delta bundle bytes"));
    }
    wire.max_duration = deadline.remaining()?;
    let mut input = DeltaInventoryReader {
        input: BufReader::new(file),
        cancellation,
    };
    let mut chunks = Vec::new();
    let report = inspect_local_delta(&mut input, wire, |frame| {
        check_cancelled(cancellation)?;
        deadline.check()?;
        let kind = if frame.object.is_some() {
            ChunkKind::Object
        } else if frame.offset == 0 {
            ChunkKind::Prefix
        } else {
            ChunkKind::Trailer
        };
        chunks
            .try_reserve(1)
            .map_err(|_| Error::Limit("delta transfer inventory allocation"))?;
        chunks.push(Chunk {
            kind,
            offset: frame.offset,
            length: frame.length,
            hash: frame.hash,
            object: frame.object,
        });
        Ok(())
    })?;
    if report.bundle_bytes != total_bytes || input.input.get_ref().metadata()?.len() != total_bytes
    {
        return Err(invalid("delta transfer source length changed"));
    }
    let manifest = Manifest {
        project: report.selection.project,
        exchange_profile: 0,
        backup_profile: if report.selection.dag { 2 } else { 1 },
        checksum: report.checksum,
        backup_snapshot: report.selection.head,
        total_bytes,
        chunks,
    };
    manifest.validated_id(limits, deadline)?;
    check_cancelled(cancellation)?;
    Ok((manifest, report))
}

/// Inventory one event artifact. Full typed verification takes place during
/// native import after the receiver has the bytes and any required bases.
pub fn build_event_manifest(
    artifact: &Path,
    limits: Limits,
    exchange: ExchangeLimits,
) -> Result<(Manifest, bimv_core::RefEventArtifact)> {
    use bimv_core::{RefEventArtifactKind, RefEventFrameKind, inspect_ref_event_artifact};

    let deadline = Deadline::new(limits.max_duration.min(exchange.maintenance.max_duration));
    let file = super::sender::open_regular(artifact)?;
    let total_bytes = file.metadata()?.len();
    let rows = limits
        .max_chunks
        .min(limits.max_manifest_bytes.saturating_sub(HEADER) / ROW);
    if rows < 3 || limits.max_chunk_bytes < 57 {
        return Err(Error::Limit("event transfer framing"));
    }
    let mut wire = exchange.maintenance;
    wire.max_bytes = wire
        .max_bytes
        .min(exchange.max_bundle_bytes)
        .min(limits.max_bundle_bytes);
    wire.max_objects = wire
        .max_objects
        .min(limits.max_objects)
        .min((rows - 3) as u64);
    wire.max_transactions = wire
        .max_transactions
        .min(limits.max_transactions)
        .min((rows - 2) as u64);
    if total_bytes > wire.max_bytes {
        return Err(Error::Limit("event transfer bytes"));
    }
    wire.max_duration = deadline.remaining()?;
    let mut input = BufReader::new(file);
    let mut chunks = Vec::new();
    let report = inspect_ref_event_artifact(&mut input, wire, limits.max_chunk_bytes, |frame| {
        deadline.check()?;
        if chunks.len() >= rows || frame.length > limits.max_chunk_bytes as u64 {
            return Err(Error::Limit(
                "event transfer inventory count or chunk bytes",
            ));
        }
        let (kind, object) = match frame.kind {
            RefEventFrameKind::Prefix => (ChunkKind::Prefix, None),
            RefEventFrameKind::Object(id) => (ChunkKind::Object, Some(id)),
            RefEventFrameKind::Receipt => (ChunkKind::Transaction, None),
            RefEventFrameKind::Event => (ChunkKind::RefEvent, None),
            RefEventFrameKind::Trailer => (ChunkKind::Trailer, None),
        };
        chunks
            .try_reserve(1)
            .map_err(|_| Error::Limit("event transfer inventory allocation"))?;
        chunks.push(Chunk {
            kind,
            offset: frame.offset,
            length: frame.length,
            hash: frame.hash,
            object,
        });
        Ok(())
    })?;
    if report.bytes != total_bytes || input.get_ref().metadata()?.len() != total_bytes {
        return Err(invalid("event transfer source length changed"));
    }
    let manifest = Manifest {
        project: report.project,
        exchange_profile: 0,
        backup_profile: match report.kind {
            RefEventArtifactKind::Complete => 3,
            RefEventArtifactKind::Thin => 4,
        },
        checksum: report.checksum,
        backup_snapshot: report.event,
        total_bytes,
        chunks,
    };
    manifest.validated_id(limits, deadline)?;
    Ok((manifest, report))
}

struct Slice<'a> {
    bytes: &'a [u8],
    offset: usize,
}
impl Slice<'_> {
    fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        let end = self
            .offset
            .checked_add(N)
            .ok_or(Error::Limit("manifest offset"))?;
        let value = self
            .bytes
            .get(self.offset..end)
            .ok_or_else(|| invalid("truncated manifest"))?;
        self.offset = end;
        Ok(value.try_into().expect("fixed slice"))
    }
    fn number(&mut self) -> Result<u64> {
        Ok(u64::from_be_bytes(self.array()?))
    }
}
fn decode_row(cursor: &mut Slice<'_>) -> Result<Chunk> {
    let kind = kind(cursor.array::<1>()?[0])?;
    let offset = cursor.number()?;
    let length = cursor.number()?;
    let hash = ContentId::from_bytes(cursor.array()?);
    let present = cursor.array::<1>()?[0];
    let raw = cursor.array::<32>()?;
    let object = match present {
        0 if raw == [0; 32] => None,
        1 => Some(ContentId::from_bytes(raw)),
        _ => return Err(invalid("noncanonical object commitment")),
    };
    Ok(Chunk {
        kind,
        offset,
        length,
        hash,
        object,
    })
}
fn range(
    file: &mut File,
    offset: u64,
    length: u64,
    total: u64,
    limits: Limits,
    deadline: Deadline,
) -> Result<Vec<u8>> {
    deadline.check()?;
    if length > limits.max_chunk_bytes as u64 || plus(offset, length)? > total {
        return Err(Error::Limit("transfer chunk bytes"));
    }
    let length =
        usize::try_from(length).map_err(|_| Error::Limit("transfer chunk address space"))?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(length)
        .map_err(|_| Error::Limit("transfer chunk allocation"))?;
    bytes.resize(length, 0);
    file.seek(SeekFrom::Start(offset))?;
    for part in bytes.chunks_mut(64 * 1024) {
        deadline.check()?;
        file.read_exact(part)?;
    }
    deadline.check()?;
    Ok(bytes)
}
/// One-off convenience. Repeated reads should reuse a single pinned Sender.
pub fn read_chunk(
    bundle: &Path,
    manifest: &Manifest,
    index: usize,
    limits: Limits,
) -> Result<Vec<u8>> {
    // Admit the full cloned metadata allocation before cloning caller data,
    // carrying its elapsed validation and copy work into the Sender owner.
    let deadline = Deadline::new(limits.max_duration);
    manifest.validated_id(limits, deadline)?;
    let manifest = manifest.clone();
    let limits = Limits {
        max_duration: deadline.remaining()?,
        ..limits
    };
    Sender::open(bundle, manifest, limits)?.read_chunk(index)
}

fn header_preflight(file: &mut File, limits: Limits, start: Deadline) -> Result<()> {
    start.check()?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(invalid("transfer source must be a regular file"));
    }
    let total = metadata.len();
    if total > limits.max_bundle_bytes {
        return Err(Error::Limit("transfer bundle bytes"));
    }
    let prefix = range(file, 0, 16, total, limits, start)?;
    let outer = match &prefix[..8] {
        b"GBEXCH\x01\0" => 1,
        b"GBEXCH\x02\0" => 2,
        b"GBEXCH\x03\0" => 3,
        _ => return Err(invalid("unsupported exchange profile")),
    };
    let metadata_bytes = u64::from_be_bytes(prefix[8..16].try_into().expect("fixed prefix"));
    if metadata_bytes > limits.max_metadata_bytes as u64 {
        return Err(Error::Limit("transfer metadata bytes"));
    }
    let payload = plus(16, metadata_bytes)?;
    let magic = range(file, payload, 8, total, limits, start)?;
    let backup = match magic.as_slice() {
        b"BVBACK\x01\0" => 1,
        b"BVBACK\x05\0" => 5,
        b"BVBACK\x06\0" => 6,
        _ => return Err(invalid("unsupported transfer backup profile")),
    };
    if !matches!((outer, backup), (1, 1) | (2, 5) | (3, 6)) {
        return Err(invalid("transfer archive profile mismatch"));
    }
    let header_len = 48 + u64::from(backup != 1) + if backup == 6 { 8 } else { 0 };
    let prefix_len = plus(payload, header_len)?;
    if prefix_len > limits.max_chunk_bytes as u64 || plus(prefix_len, 64)? > total {
        return Err(Error::Limit("transfer prefix bytes"));
    }
    let header = range(file, payload, header_len, total, limits, start)?;
    let mut cursor = Slice {
        bytes: &header,
        offset: 8,
    };
    if backup != 1 && cursor.array::<1>()?[0] != 1 {
        return Err(invalid("transfer requires draft archive"));
    }
    // Fixed-width project framing only; canonical outer/inner equality remains
    // the subsequent native stage's responsibility.
    let _project = ProjectId::from_bytes(cursor.array()?);
    let objects = cursor.number()?;
    let branches = cursor.number()?;
    let transactions = cursor.number()?;
    let events = if backup == 6 { cursor.number()? } else { 0 };
    if objects > limits.max_objects
        || branches > limits.max_branches
        || plus(transactions, events)? > limits.max_transactions
    {
        return Err(Error::Limit("transfer row count"));
    }
    let count = plus(
        plus(plus(objects, branches)?, plus(transactions, events)?)?,
        2,
    )?;
    let count =
        usize::try_from(count).map_err(|_| Error::Limit("transfer inventory address space"))?;
    if count > limits.max_chunks
        || count
            .checked_mul(ROW)
            .and_then(|n| n.checked_add(HEADER))
            .is_none_or(|n| n > limits.max_manifest_bytes)
    {
        return Err(Error::Limit("transfer inventory bytes"));
    }
    start.check()
}
pub(super) fn replica_native_limits(
    exchange: ExchangeLimits,
    limits: Limits,
    elapsed: std::time::Duration,
) -> Result<MaintenanceLimits> {
    let mut native = crate::bundle::remaining_after(exchange, elapsed)?;
    native.max_duration = native.max_duration.min(limits.max_duration);
    native.rebase_audit.max_duration = native.rebase_audit.max_duration.min(native.max_duration);
    native.max_bytes = native
        .max_bytes
        .min(limits.max_bundle_bytes)
        .min(exchange.max_bundle_bytes);
    native.max_objects = native.max_objects.min(limits.max_objects);
    native.max_branches = native.max_branches.min(limits.max_branches);
    native.max_transactions = native.max_transactions.min(limits.max_transactions);
    Ok(native)
}

pub(super) fn block_inventory(total: u64, maximum: u64, limits: Limits) -> Result<Vec<Chunk>> {
    let count = usize::try_from(total.div_ceil(REPLICA_BLOCK_BYTES as u64))
        .map_err(|_| Error::Limit("transfer block count"))?;
    if total == 0
        || total > maximum
        || count > limits.max_chunks
        || count
            .checked_mul(ROW)
            .and_then(|n| n.checked_add(HEADER))
            .is_none_or(|bytes| bytes > limits.max_manifest_bytes)
        || total.min(REPLICA_BLOCK_BYTES as u64) > limits.max_chunk_bytes as u64
    {
        return Err(Error::Limit("fixed-block transfer size"));
    }
    let mut chunks = Vec::new();
    chunks
        .try_reserve_exact(count)
        .map_err(|_| Error::Limit("transfer block inventory allocation"))?;
    Ok(chunks)
}

/// Inventory a locally prepared scene carrier in fixed-size blocks.
/// The manifest pins the supplied index and each carrier range. The caller
/// independently verifies the scene index and archive before using them.
pub fn build_scene_set_manifest(
    carrier: &Path,
    project: ProjectId,
    index: ContentId,
    limits: Limits,
) -> Result<Manifest> {
    let start = Deadline::new(limits.max_duration);
    let mut file = super::sender::open_regular(carrier)?;
    let total = file.metadata()?.len();
    let mut chunks = block_inventory(total, limits.max_bundle_bytes, limits)?;
    let mut block = vec![0; total.min(REPLICA_BLOCK_BYTES as u64) as usize];
    let mut offset = 0;
    while offset < total {
        start.check()?;
        let length = (total - offset).min(REPLICA_BLOCK_BYTES as u64);
        let bytes = &mut block[..length as usize];
        file.read_exact(bytes)?;
        chunks.push(Chunk {
            kind: ChunkKind::Block,
            offset,
            length,
            hash: ContentId::hash(bytes),
            object: None,
        });
        offset += length;
    }
    if file.read(&mut [0])? != 0 || file.metadata()?.len() != total {
        return Err(invalid("scene carrier length changed"));
    }
    let manifest = Manifest {
        project,
        exchange_profile: 5,
        backup_profile: 0,
        checksum: index,
        backup_snapshot: index,
        total_bytes: total,
        chunks,
    };
    manifest.validated_id(limits, start)?;
    Ok(manifest)
}

/// Inventory a canonical LocalDraft backup by fixed-size blocks. This
/// checks the backup checksum; native restore independently verifies rows.
pub fn build_replica_manifest(
    backup: &Path,
    limits: Limits,
    exchange: ExchangeLimits,
) -> Result<Manifest> {
    let start = Deadline::new(limits.max_duration.min(exchange.maintenance.max_duration));
    let mut file = super::sender::open_regular(backup)?;
    let total = file.metadata()?.len();
    let maximum = limits
        .max_bundle_bytes
        .min(exchange.max_bundle_bytes)
        .min(exchange.maintenance.max_bytes);
    let body = total
        .checked_sub(32)
        .filter(|body| *body != 0)
        .ok_or_else(|| invalid("truncated replica backup"))?;
    let mut chunks = block_inventory(total, maximum, limits)?;
    let mut block = vec![0; total.min(REPLICA_BLOCK_BYTES as u64) as usize];
    file.read_exact(&mut block)?;
    let header = inspect_draft_backup_header(
        &mut block.as_slice(),
        replica_native_limits(exchange, limits, start.elapsed())?,
    )?;
    let mut hash = Sha256::new();
    let mut trailer = [0; 32];
    let mut offset = 0;
    while offset < total {
        start.check()?;
        let length = (total - offset).min(REPLICA_BLOCK_BYTES as u64);
        let bytes = &mut block[..length as usize];
        if offset != 0 {
            file.read_exact(bytes)?;
        }
        let body_length = body.saturating_sub(offset).min(length) as usize;
        hash.update(&bytes[..body_length]);
        let tail = &bytes[body_length..];
        if !tail.is_empty() {
            let start = (offset + body_length as u64 - body) as usize;
            trailer[start..start + tail.len()].copy_from_slice(tail);
        }
        chunks.push(Chunk {
            kind: ChunkKind::Block,
            offset,
            length,
            hash: ContentId::hash(bytes),
            object: None,
        });
        offset += length;
    }
    let snapshot = ContentId::from_bytes(hash.finalize().into());
    if file.read(&mut [0])? != 0
        || file.metadata()?.len() != total
        || trailer != *snapshot.as_bytes()
    {
        return Err(invalid("replica backup checksum mismatch"));
    }
    let manifest = Manifest {
        project: header.project,
        exchange_profile: 4,
        backup_profile: 0,
        checksum: snapshot,
        backup_snapshot: snapshot,
        total_bytes: total,
        chunks,
    };
    manifest.validated_id(limits, start)?;
    Ok(manifest)
}

pub fn build_manifest(
    bundle: &Path,
    staging: &Path,
    limits: Limits,
    exchange: ExchangeLimits,
) -> Result<Manifest> {
    Ok(build_manifest_report(bundle, staging, limits, exchange)?.0)
}

/// Native report and canonical byte inventory from one complete staging pass.
pub(crate) fn build_manifest_report(
    bundle: &Path,
    staging: &Path,
    limits: Limits,
    exchange: ExchangeLimits,
) -> Result<(Manifest, BundleReport)> {
    let start = Deadline::new(limits.max_duration);
    // Untrusted fixed-header preflight rejects work outside our own budgets;
    // it establishes neither canonical validity nor admission authority.
    let mut file = super::sender::open_regular(bundle)?;
    header_preflight(&mut file, limits, start)?;
    let exchange = bounded_exchange(exchange, limits, start.elapsed())?;
    let staged = stage_bundle(bundle, staging, exchange)?;
    start.check()?;
    let report = staged.report();
    if report.bytes > limits.max_bundle_bytes {
        return Err(Error::Limit("transfer bundle bytes"));
    }
    if !file.metadata()?.is_file() || file.metadata()?.len() != report.bytes {
        return Err(invalid("transfer source changed after verification"));
    }
    let prefix = range(&mut file, 0, 16, report.bytes, limits, start)?;
    let exchange_profile = match &prefix[..8] {
        b"GBEXCH\x01\0" => 1,
        b"GBEXCH\x02\0" => 2,
        b"GBEXCH\x03\0" => 3,
        _ => return Err(invalid("unsupported exchange profile")),
    };
    let metadata = u64::from_be_bytes(prefix[8..16].try_into().expect("fixed prefix"));
    if metadata > limits.max_metadata_bytes as u64 {
        return Err(Error::Limit("transfer metadata bytes"));
    }
    let payload = plus(16, metadata)?;
    if plus(plus(payload, report.payload_bytes)?, 32)? != report.bytes {
        return Err(invalid("transfer source framing changed"));
    }
    let backup_magic = range(&mut file, payload, 8, report.bytes, limits, start)?;
    let backup_profile = match backup_magic.as_slice() {
        b"BVBACK\x01\0" => 1,
        b"BVBACK\x05\0" => 5,
        b"BVBACK\x06\0" => 6,
        _ => return Err(invalid("unsupported transfer backup profile")),
    };
    let header_len = 48 + u64::from(backup_profile != 1) + if backup_profile == 6 { 8 } else { 0 };
    let header = range(&mut file, payload, header_len, report.bytes, limits, start)?;
    let mut cursor = Slice {
        bytes: &header,
        offset: 8,
    };
    if backup_profile != 1 && cursor.array::<1>()?[0] != 1 {
        return Err(invalid("transfer requires draft archive"));
    }
    if ProjectId::from_bytes(cursor.array()?) != report.project {
        return Err(invalid("transfer backup project changed"));
    }
    let objects = cursor.number()?;
    let references = cursor.number()?;
    let transactions = cursor.number()?;
    let events = if backup_profile == 6 {
        cursor.number()?
    } else {
        0
    };
    if objects > limits.max_objects
        || references > limits.max_branches
        || plus(transactions, events)? > limits.max_transactions
    {
        return Err(Error::Limit("transfer row count"));
    }
    let count = plus(
        plus(plus(objects, references)?, plus(transactions, events)?)?,
        2,
    )?;
    let count =
        usize::try_from(count).map_err(|_| Error::Limit("transfer inventory address space"))?;
    if count > limits.max_chunks
        || count
            .checked_mul(ROW)
            .and_then(|n| n.checked_add(HEADER))
            .is_none_or(|n| n > limits.max_manifest_bytes)
    {
        return Err(Error::Limit("transfer inventory bytes"));
    }
    let mut chunks = Vec::new();
    chunks
        .try_reserve_exact(count)
        .map_err(|_| Error::Limit("transfer inventory allocation"))?;
    let mut hash = Sha256::new();
    let mut offset = plus(payload, header_len)?;
    let mut append = |file: &mut File,
                      offset: u64,
                      length: u64,
                      kind: ChunkKind,
                      object: Option<ContentId>|
     -> Result<()> {
        start.check()?;
        let bytes = range(file, offset, length, report.bytes, limits, start)?;
        if let Some(id) = object
            && (bytes.len() < 40
                || bytes[..32] != *id.as_bytes()
                || ContentId::hash(&bytes[40..]) != id)
        {
            return Err(invalid("transfer object commitment changed"));
        }
        if kind == ChunkKind::Trailer {
            hash.update(&bytes[..32]);
        } else {
            hash.update(&bytes);
        }
        chunks.push(Chunk {
            kind,
            offset,
            length,
            hash: ContentId::hash(&bytes),
            object,
        });
        Ok(())
    };
    append(&mut file, 0, offset, ChunkKind::Prefix, None)?;
    for _ in 0..objects {
        let row = range(&mut file, offset, 40, report.bytes, limits, start)?;
        let id = ContentId::from_bytes(row[..32].try_into().expect("fixed object id"));
        let length = plus(
            40,
            u64::from_be_bytes(row[32..].try_into().expect("fixed length")),
        )?;
        append(&mut file, offset, length, ChunkKind::Object, Some(id))?;
        offset = plus(offset, length)?;
    }
    for _ in 0..references {
        let row = range(&mut file, offset, 8, report.bytes, limits, start)?;
        let name = u64::from_be_bytes(row.try_into().expect("fixed length"));
        if name == 0 || name > 128 {
            return Err(invalid("invalid transfer reference length"));
        }
        let tag = range(
            &mut file,
            plus(offset, plus(8, name)?)?,
            1,
            report.bytes,
            limits,
            start,
        )?[0];
        let length = plus(
            plus(9, name)?,
            match tag {
                0 => 0,
                1 => 32,
                _ => return Err(invalid("invalid transfer reference tag")),
            },
        )?;
        append(&mut file, offset, length, ChunkKind::Reference, None)?;
        offset = plus(offset, length)?;
    }
    for _ in 0..transactions {
        append(&mut file, offset, 80, ChunkKind::Transaction, None)?;
        offset = plus(offset, 80)?;
    }
    for _ in 0..events {
        let row = range(&mut file, offset, 24, report.bytes, limits, start)?;
        let length = plus(
            24,
            u64::from_be_bytes(row[16..].try_into().expect("fixed event length")),
        )?;
        append(&mut file, offset, length, ChunkKind::RefEvent, None)?;
        offset = plus(offset, length)?;
    }
    if plus(offset, 64)? != report.bytes {
        return Err(invalid("transfer rows do not cover verified archive"));
    }
    let trailer = range(&mut file, offset, 64, report.bytes, limits, start)?;
    if trailer[..32] != *report.backup_snapshot.as_bytes()
        || trailer[32..] != *report.checksum.as_bytes()
    {
        return Err(invalid("transfer verified trailers changed"));
    }
    append(&mut file, offset, 64, ChunkKind::Trailer, None)?;
    if ContentId::from_bytes(hash.finalize().into()) != report.checksum {
        return Err(invalid("transfer source differs from verified archive"));
    }
    let manifest = Manifest {
        project: report.project,
        exchange_profile,
        backup_profile,
        checksum: report.checksum,
        backup_snapshot: report.backup_snapshot,
        total_bytes: report.bytes,
        chunks,
    };
    manifest.validated_id(limits, start)?;
    start.check()?;
    Ok((manifest, report.clone()))
}

#[cfg(test)]
thread_local! {
    pub(super) static VALIDATED_ROWS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
#[path = "manifest_tests.rs"]
mod tests;
