// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! On-demand delta negotiation for one server-selected branch.

use super::{
    Completion, Download, DownloadReport, invalid, read_magic, read_manifest, serve_chunks,
    with_remaining, write_manifest,
};
use crate::{
    ExchangeLimits,
    transfer::{Deadline, Limits, Manifest, Sender, manifest::delta_manifest_from_file},
};
use gitb_core::{
    ContentId, DELTA_HEADER_BYTES, DeltaBaseOffer, DeltaSelection, Error,
    MAX_DELTA_BASE_CANDIDATES, ModelTransferScope, ProjectId, ReadOnlyDeltaRequest, Repository,
    Result, inspect_local_delta_header,
};
use std::{
    collections::BTreeSet,
    io::{self, BufWriter, Read, Write},
    path::Path,
};

pub(super) const REQUEST: [u8; 8] = *b"GBXDEL01";
const DAG: u8 = 1;
const HEAD: u8 = 2;
const PIN: u8 = 4;

#[derive(Debug)]
pub struct DeltaRequest {
    pub offer: DeltaBaseOffer,
    pub head: Option<ContentId>,
    pub expected_manifest: Option<ContentId>,
}

impl DeltaRequest {
    /// Check request shape before opening a connection or reading a payload.
    pub fn validate(&self) -> Result<()> {
        if self.offer.version != 1
            || !(1..=MAX_DELTA_BASE_CANDIDATES).contains(&self.offer.candidates.len())
            || self.expected_manifest.is_some()
                && (self.head.is_none() || self.offer.candidates.len() != 1)
        {
            return Err(invalid("invalid stream delta request"));
        }
        check_candidates(&self.offer.candidates)
    }

    pub(super) fn read_body(input: &mut impl Read) -> Result<Self> {
        let mut project = [0; 16];
        input.read_exact(&mut project)?;
        let mut flags = [0; 1];
        input.read_exact(&mut flags)?;
        let [flags] = flags;
        if flags & !(DAG | HEAD | PIN) != 0 {
            return Err(invalid("unknown stream delta request flags"));
        }
        let mut read_id = || -> Result<ContentId> {
            let mut bytes = [0; 32];
            input.read_exact(&mut bytes)?;
            Ok(ContentId::from_bytes(bytes))
        };
        let head = (flags & HEAD != 0).then(&mut read_id).transpose()?;
        let expected_manifest = (flags & PIN != 0).then(read_id).transpose()?;
        let candidates = read_candidates(input, MAX_DELTA_BASE_CANDIDATES)?;
        let request = Self {
            offer: DeltaBaseOffer {
                version: 1,
                project: ProjectId::from_bytes(project),
                dag: flags & DAG != 0,
                candidates,
            },
            head,
            expected_manifest,
        };
        request.validate()?;
        Ok(request)
    }

    fn write(&self, output: &mut impl Write) -> Result<()> {
        self.validate()?;
        let dag_flag = if self.offer.dag { DAG } else { 0 };
        let head_flag = if self.head.is_some() { HEAD } else { 0 };
        let pin_flag = if self.expected_manifest.is_some() {
            PIN
        } else {
            0
        };
        let flags = dag_flag | head_flag | pin_flag;
        output.write_all(&REQUEST)?;
        output.write_all(self.offer.project.as_bytes())?;
        output.write_all(&[flags])?;
        for id in self.head.iter().chain(&self.expected_manifest) {
            output.write_all(id.as_bytes())?;
        }
        write_candidates(output, &self.offer.candidates)?;
        output.flush()?;
        Ok(())
    }
}

fn check_candidates(candidates: &[ContentId]) -> Result<()> {
    if candidates.iter().copied().collect::<BTreeSet<_>>().len() != candidates.len() {
        return Err(invalid("duplicate stream delta offer revision"));
    }
    Ok(())
}

pub(super) fn read_candidates(input: &mut impl Read, maximum: usize) -> Result<Vec<ContentId>> {
    let mut count = [0; 2];
    input.read_exact(&mut count)?;
    let count = usize::from(u16::from_be_bytes(count));
    if !(1..=maximum).contains(&count) {
        return Err(Error::Limit("stream delta offer count"));
    }
    let mut candidates = Vec::with_capacity(count);
    for _ in 0..count {
        let mut bytes = [0; 32];
        input.read_exact(&mut bytes)?;
        candidates.push(ContentId::from_bytes(bytes));
    }
    check_candidates(&candidates)?;
    Ok(candidates)
}

pub(super) fn write_candidates(output: &mut impl Write, candidates: &[ContentId]) -> Result<()> {
    output.write_all(&(candidates.len() as u16).to_be_bytes())?;
    for id in candidates {
        output.write_all(id.as_bytes())?;
    }
    Ok(())
}

pub struct DeltaSource<'a> {
    pub path: &'a Path,
    pub branch: &'a str,
    pub scope: ModelTransferScope,
    pub staging: Option<&'a Path>,
}

struct BoundedSpool<W> {
    file: W,
    available: u64,
}
impl<W: Write> Write for BoundedSpool<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() as u64 > self.available {
            return Err(io::Error::other("delta stream staging byte limit"));
        }
        let written = self.file.write(bytes)?;
        self.available -= written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

/// Prepare and serve a model delta from one fixed branch. The pinned source
/// read ends before streaming; the temporary file is reclaimed on close.
pub fn serve_delta(
    mut input: impl Read,
    mut output: impl Write,
    source: DeltaSource<'_>,
    limits: Limits,
    exchange: ExchangeLimits,
) -> Result<()> {
    let deadline = Deadline::new(limits.max_duration.min(exchange.maintenance.max_duration));
    let magic = read_magic(&mut input)?;
    if magic == super::session::OPEN {
        return super::session::serve_session(input, output, &source, limits, exchange, deadline);
    }
    serve_round(
        &mut input,
        &mut output,
        &source,
        limits,
        exchange,
        deadline,
        magic,
    )
}

pub(super) fn serve_round(
    input: &mut impl Read,
    output: &mut impl Write,
    source: &DeltaSource<'_>,
    limits: Limits,
    mut exchange: ExchangeLimits,
    deadline: Deadline,
    magic: [u8; 8],
) -> Result<()> {
    let request = match magic {
        REQUEST => DeltaRequest::read_body(input)?,
        super::sync::REQUEST => {
            let Some(request) =
                super::sync::serve_offer(input, output, source, exchange, deadline)?
            else {
                return Ok(());
            };
            request
        }
        _ => return Err(invalid("unexpected transfer stream message or version")),
    };
    deadline.check()?;
    let mut artifact = match source.staging {
        Some(directory) => tempfile::tempfile_in(directory)?,
        None => tempfile::tempfile()?,
    };
    {
        let mut spool = BoundedSpool {
            file: BufWriter::with_capacity(64 * 1024, &mut artifact),
            available: limits.max_bundle_bytes.min(exchange.max_bundle_bytes),
        };
        let mut native = exchange.maintenance;
        native.max_duration = deadline.remaining()?;
        Repository::export_read_only_delta(
            source.path,
            ReadOnlyDeltaRequest {
                branch: source.branch,
                head: request.head,
                offer: &request.offer,
                scope: source.scope,
            },
            &mut spool,
            native,
        )?;
        spool.flush()?;
    }
    exchange.maintenance.max_duration = deadline.remaining()?;
    let (manifest, _) =
        delta_manifest_from_file(&mut artifact, with_remaining(limits, deadline)?, exchange)?;
    let mut sender = Sender::from_file(artifact, manifest, with_remaining(limits, deadline)?)?;
    if request
        .expected_manifest
        .is_some_and(|id| id != sender.id())
    {
        return Err(invalid(
            "regenerated delta manifest differs from resume identity",
        ));
    }
    let prefix = sender.read_chunk(0)?;
    write_manifest(output, sender.manifest(), with_remaining(limits, deadline)?)?;
    output.write_all(&prefix)?;
    output.flush()?;
    serve_chunks(input, output, sender, deadline)
}

/// Validate the committed prefix separately from transport and native intake.
pub(in crate::transfer) fn check_delta_prefix(
    manifest: &Manifest,
    prefix: &[u8; DELTA_HEADER_BYTES],
) -> Result<DeltaSelection> {
    if !manifest.is_delta()
        || manifest.chunks.first().is_none_or(|chunk| {
            chunk.length != DELTA_HEADER_BYTES as u64 || chunk.hash != ContentId::hash(prefix)
        })
    {
        return Err(invalid("delta selection prefix differs from manifest"));
    }
    let selection = inspect_local_delta_header(prefix)?;
    if selection.project != manifest.project
        || selection.head != manifest.backup_snapshot
        || selection.dag != (manifest.backup_profile == 2)
    {
        return Err(invalid("delta selection differs from manifest"));
    }
    Ok(selection)
}

#[derive(Debug, serde::Serialize)]
pub struct DeltaDownloadReport {
    pub selection: DeltaSelection,
    #[serde(flatten)]
    pub transfer: DownloadReport,
}

pub struct DeltaDownload<R, W> {
    transfer: Download<R, W>,
    selection: DeltaSelection,
    prefix: [u8; DELTA_HEADER_BYTES],
    completion: Completion,
}

impl<R: Read, W: Write> DeltaDownload<R, W> {
    pub fn connect(input: R, output: W, request: &DeltaRequest, limits: Limits) -> Result<Self> {
        Self::connect_inner(input, output, request, limits, Completion::Stream)
    }

    pub(super) fn connect_inner(
        mut input: R,
        mut output: W,
        request: &DeltaRequest,
        limits: Limits,
        completion: Completion,
    ) -> Result<Self> {
        let deadline = Deadline::new(limits.max_duration);
        deadline.check()?;
        request.write(&mut output)?;
        let manifest = read_manifest(&mut input, limits, deadline)?;
        let id = manifest.id(with_remaining(limits, deadline)?)?;
        if request
            .expected_manifest
            .is_some_and(|expected| expected != id)
        {
            return Err(invalid("unexpected remote delta manifest identity"));
        }
        let mut prefix = [0; DELTA_HEADER_BYTES];
        input.read_exact(&mut prefix)?;
        let selection = check_delta_prefix(&manifest, &prefix)?;
        if request.offer.project != selection.project
            || selection.dag && !request.offer.dag
            || request.head.is_some_and(|head| head != selection.head)
            || !request.offer.candidates.contains(&selection.base)
        {
            return Err(invalid("remote delta selection differs from request"));
        }
        deadline.check()?;
        Ok(Self {
            transfer: Download {
                input,
                output,
                manifest,
                expected: id,
                limits,
                deadline,
            },
            selection,
            prefix,
            completion,
        })
    }

    /// Retain the selected prefix before requesting the remaining payload.
    pub fn receive(self, cache: &Path, max_chunks: usize) -> Result<DeltaDownloadReport> {
        self.receive_checkpointed(cache, max_chunks, |_| {})
    }

    /// Observe the exact resumable identity after the selected prefix is
    /// durable and before any other payload is read. The callback is neither
    /// a native admission nor a report that transport is complete.
    pub fn receive_checkpointed(
        self,
        cache: &Path,
        max_chunks: usize,
        retained: impl FnOnce(ContentId),
    ) -> Result<DeltaDownloadReport> {
        Ok(DeltaDownloadReport {
            selection: self.selection,
            transfer: self.transfer.receive_seeded(
                cache,
                max_chunks,
                Some(&self.prefix),
                self.completion,
                retained,
            )?,
        })
    }
}
