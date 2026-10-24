// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Explicit-profile archive inventory. Content commitments do not authenticate peers.
use super::{Chunk, ChunkKind, Deadline, Limits, Manifest, Sender, bounded_exchange};
use crate::{BundleReport, ExchangeLimits, stage_bundle};
use gitb_core::{ContentId, Error, ProjectId, Result};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
};

const MAGIC: &[u8; 8] = b"GBTMAN01";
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
        _ => return Err(invalid("unsupported chunk kind")),
    })
}
impl Manifest {
    pub fn validate(&self, limits: Limits) -> Result<()> {
        self.validated_id(limits, Deadline::new(limits.max_duration))
            .map(|_| ())
    }
    pub(super) fn validated_id(&self, limits: Limits, start: Deadline) -> Result<ContentId> {
        start.check()?;
        if !matches!(
            (self.exchange_profile, self.backup_profile),
            (1, 1) | (2, 5) | (3, 6)
        ) {
            return Err(invalid("unsupported transfer archive profile"));
        }
        if self.total_bytes > limits.max_bundle_bytes
            || self.chunks.len() < 2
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
        hash.update(MAGIC);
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
        let mut end = 0;
        let mut last = 0;
        let mut counts = [0u64; 3];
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
            if tag < last
                || (index == 0) != (chunk.kind == ChunkKind::Prefix)
                || (index == self.chunks.len() - 1) != (chunk.kind == ChunkKind::Trailer)
                || chunk.offset != end
                || chunk.length == 0
                || chunk.length > limits.max_chunk_bytes as u64
                || (chunk.kind == ChunkKind::Object) != chunk.object.is_some()
            {
                return Err(invalid("noncanonical transfer chunk coverage"));
            }
            match chunk.kind {
                ChunkKind::Object => {
                    counts[0] += 1;
                    if chunk.length < 40 {
                        return Err(invalid("short object chunk"));
                    }
                }
                ChunkKind::Reference => {
                    counts[1] += 1;
                    if chunk.length < 10 {
                        return Err(invalid("short reference chunk"));
                    }
                }
                ChunkKind::Transaction => {
                    counts[2] += 1;
                    if chunk.length != 80 {
                        return Err(invalid("transaction chunk length"));
                    }
                }
                ChunkKind::RefEvent => {
                    counts[2] += 1;
                    if self.backup_profile != 6 || chunk.length < 24 {
                        return Err(invalid("reference event chunk profile"));
                    }
                }
                ChunkKind::Trailer if chunk.length != 64 => {
                    return Err(invalid("transfer trailer length"));
                }
                _ => {}
            }
            end = plus(end, chunk.length)?;
            if end > self.total_bytes {
                return Err(invalid("transfer coverage exceeds file"));
            }
            last = tag;
        }
        if end != self.total_bytes {
            return Err(invalid("incomplete transfer coverage"));
        }
        if counts[0] > limits.max_objects
            || counts[1] > limits.max_branches
            || counts[2] > limits.max_transactions
        {
            return Err(Error::Limit("transfer row count"));
        }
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
        bytes.extend_from_slice(MAGIC);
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
        if bytes.len() < HEADER || bytes.len() > limits.max_manifest_bytes || &bytes[..8] != MAGIC {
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
        if !matches!((exchange_profile, backup_profile), (1, 1) | (2, 5) | (3, 6))
            || total_bytes > limits.max_bundle_bytes
        {
            return Err(invalid("transfer manifest profile or bytes"));
        }
        let rows_start = cursor.offset;
        let mut end = 0;
        let mut previous = 0;
        let mut counts = [0u64; 3];
        for index in 0..count {
            start.check()?;
            let chunk = decode_row(&mut cursor)?;
            let tag = kind_tag(chunk.kind);
            if tag < previous
                || (index == 0) != (chunk.kind == ChunkKind::Prefix)
                || (index + 1 == count) != (chunk.kind == ChunkKind::Trailer)
                || chunk.offset != end
                || chunk.length == 0
                || chunk.length > limits.max_chunk_bytes as u64
                || (chunk.kind == ChunkKind::Object) != chunk.object.is_some()
            {
                return Err(invalid("noncanonical transfer chunk coverage"));
            }
            match chunk.kind {
                ChunkKind::Object => {
                    counts[0] += 1;
                    if chunk.length < 40 {
                        return Err(invalid("short object chunk"));
                    }
                }
                ChunkKind::Reference => {
                    counts[1] += 1;
                    if chunk.length < 10 {
                        return Err(invalid("short reference chunk"));
                    }
                }
                ChunkKind::Transaction => {
                    counts[2] += 1;
                    if chunk.length != 80 {
                        return Err(invalid("transaction chunk length"));
                    }
                }
                ChunkKind::RefEvent => {
                    counts[2] += 1;
                    if backup_profile != 6 || chunk.length < 24 {
                        return Err(invalid("reference event chunk profile"));
                    }
                }
                ChunkKind::Trailer if chunk.length != 64 => {
                    return Err(invalid("transfer trailer length"));
                }
                _ => {}
            }
            end = plus(end, chunk.length)?;
            if end > total_bytes {
                return Err(invalid("transfer coverage exceeds file"));
            }
            previous = tag;
        }
        if count < 2 || end != total_bytes {
            return Err(invalid("incomplete transfer coverage"));
        }
        if counts[0] > limits.max_objects
            || counts[1] > limits.max_branches
            || counts[2] > limits.max_transactions
        {
            return Err(Error::Limit("transfer row count"));
        }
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
        b"GBBACK\x01\0" => 1,
        b"GBBACK\x05\0" => 5,
        b"GBBACK\x06\0" => 6,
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
        b"GBBACK\x01\0" => 1,
        b"GBBACK\x05\0" => 5,
        b"GBBACK\x06\0" => 6,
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
