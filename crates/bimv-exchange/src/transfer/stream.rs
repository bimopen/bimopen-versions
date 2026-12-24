// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Ordered, bounded download of one pinned transfer over a duplex stream.
//! The caller owns peer authentication, encryption and interruption of blocked I/O.

use super::{Deadline, Limits, Manifest, Receiver, Sender};
use bimv_core::{ContentId, Error, ProjectId, Result};
use std::{
    io::{Read, Write},
    path::Path,
};

mod delta;
mod replica;
mod session;
pub use session::{DeltaSession, MAX_SESSION_ROUNDS};
mod sync;
pub(super) use delta::check_delta_prefix;
pub use delta::{DeltaDownload, DeltaDownloadReport, DeltaRequest, DeltaSource, serve_delta};
pub use replica::{ReplicaRequest, serve_replica};
pub use sync::DeltaSync;

const REQUEST: [u8; 8] = *b"GBXGET01";
const COMPLETE: [u8; 8] = *b"GBXDONE1";
const MAX_BATCH: usize = 1024;

fn invalid(message: &str) -> Error {
    Error::Invalid(message.into())
}

fn read_magic(input: &mut impl Read) -> Result<[u8; 8]> {
    let mut magic = [0; 8];
    input.read_exact(&mut magic)?;
    Ok(magic)
}

fn check_magic(input: &mut impl Read, expected: [u8; 8]) -> Result<()> {
    if read_magic(input)? != expected {
        return Err(invalid("unexpected transfer stream message or version"));
    }
    Ok(())
}

fn with_remaining(limits: Limits, deadline: Deadline) -> Result<Limits> {
    Ok(Limits {
        max_duration: deadline.remaining()?,
        ..limits
    })
}

/// Serve only the locally selected artifact. The request supplies a manifest
/// identity and chunk indexes, never file paths or repository actions.
pub fn serve(
    mut input: impl Read,
    mut output: impl Write,
    sender: Sender,
    limits: Limits,
) -> Result<()> {
    let deadline = Deadline::new(limits.max_duration);
    check_magic(&mut input, REQUEST)?;
    let mut expected = [0; 32];
    input.read_exact(&mut expected)?;
    if sender.id() != ContentId::from_bytes(expected) {
        return Err(invalid("unexpected requested transfer manifest identity"));
    }
    write_manifest(
        &mut output,
        sender.manifest(),
        with_remaining(limits, deadline)?,
    )?;
    output.flush()?;
    serve_chunks(input, output, sender, deadline)
}

fn write_manifest(output: &mut impl Write, manifest: &Manifest, limits: Limits) -> Result<()> {
    let encoded = manifest.encode(limits)?;
    let length =
        u32::try_from(encoded.len()).map_err(|_| Error::Limit("stream transfer manifest bytes"))?;
    output.write_all(&length.to_be_bytes())?;
    output.write_all(&encoded)?;
    Ok(())
}

fn read_manifest(input: &mut impl Read, limits: Limits, deadline: Deadline) -> Result<Manifest> {
    let mut length = [0; 4];
    input.read_exact(&mut length)?;
    let length = u32::from_be_bytes(length) as usize;
    if length > limits.max_manifest_bytes {
        return Err(Error::Limit("stream transfer manifest bytes"));
    }
    let mut encoded = Vec::new();
    encoded
        .try_reserve_exact(length)
        .map_err(|_| Error::Limit("stream transfer manifest allocation"))?;
    encoded.resize(length, 0);
    input.read_exact(&mut encoded)?;
    Manifest::decode(&encoded, with_remaining(limits, deadline)?)
}

fn complete_output(output: &mut impl Write) -> Result<()> {
    output.write_all(&COMPLETE)?;
    output.flush()?;
    Ok(())
}

#[derive(Clone, Copy)]
enum Completion {
    Stream,
    Round,
}

impl Completion {
    fn read(self, input: &mut impl Read) -> Result<()> {
        check_magic(input, COMPLETE)?;
        if matches!(self, Self::Stream) && input.read(&mut [0])? != 0 {
            return Err(invalid("trailing bytes after transfer stream completion"));
        }
        Ok(())
    }
}

fn serve_chunks(
    mut input: impl Read,
    mut output: impl Write,
    mut sender: Sender,
    deadline: Deadline,
) -> Result<()> {
    let mut previous = None;
    let mut header = [0; 2];
    let mut indexes = [0; MAX_BATCH * 4];
    loop {
        deadline.check()?;
        input.read_exact(&mut header)?;
        let count = usize::from(u16::from_be_bytes(header));
        if count == 0 {
            deadline.check()?;
            return complete_output(&mut output);
        }
        if count > MAX_BATCH {
            return Err(Error::Limit("stream transfer batch indexes"));
        }
        let requested = &mut indexes[..count * 4];
        input.read_exact(requested)?;
        let requested = requested
            .as_chunks::<4>()
            .0
            .iter()
            .map(|index| u32::from_be_bytes(*index) as usize);
        for index in requested.clone() {
            if previous.is_some_and(|last| last >= index) || index >= sender.manifest().chunks.len()
            {
                return Err(invalid("invalid or out-of-order stream chunk index"));
            }
            previous = Some(index);
        }
        for index in requested {
            deadline.check()?;
            output.write_all(&sender.read_chunk(index)?)?;
        }
        output.flush()?;
    }
}

#[derive(Debug, serde::Serialize)]
pub struct DownloadReport {
    pub transfer_id: ContentId,
    pub project: ProjectId,
    pub bundle_checksum: ContentId,
    pub received_chunks: usize,
    pub missing_chunks: usize,
    pub total_chunks: usize,
    pub transport_complete: bool,
    pub native_verification_required: bool,
}

/// A download pins the remote manifest before it can open local cache state.
pub struct Download<R, W> {
    input: R,
    output: W,
    manifest: Manifest,
    expected: ContentId,
    limits: Limits,
    deadline: Deadline,
}

impl<R: Read, W: Write> Download<R, W> {
    pub fn connect(
        mut input: R,
        mut output: W,
        expected: ContentId,
        limits: Limits,
    ) -> Result<Self> {
        let deadline = Deadline::new(limits.max_duration);
        deadline.check()?;
        output.write_all(&REQUEST)?;
        output.write_all(expected.as_bytes())?;
        output.flush()?;
        let manifest = read_manifest(&mut input, limits, deadline)?;
        if manifest.id(with_remaining(limits, deadline)?)? != expected {
            return Err(invalid("unexpected remote transfer manifest identity"));
        }
        Ok(Self {
            input,
            output,
            manifest,
            expected,
            limits,
            deadline,
        })
    }

    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    /// The cache root must already exist with the usual private permissions.
    /// Completed chunks survive both protocol errors and lost acknowledgments.
    pub fn receive(self, cache: &Path, max_chunks: usize) -> Result<DownloadReport> {
        self.receive_seeded(cache, max_chunks, None, Completion::Stream, |_| {})
    }

    fn receive_seeded(
        mut self,
        cache: &Path,
        max_chunks: usize,
        prefix: Option<&[u8]>,
        completion: Completion,
        retained: impl FnOnce(ContentId),
    ) -> Result<DownloadReport> {
        let mut receiver = Receiver::open(
            cache,
            self.manifest,
            with_remaining(self.limits, self.deadline)?,
        )?;
        let mut received_chunks = if let Some(prefix) = prefix {
            usize::from(receiver.receive_chunk(0, prefix)?)
        } else {
            0
        };
        retained(receiver.id());
        let missing = receiver.missing_page(None, max_chunks)?.indices;
        let mut header = [0; 2 + MAX_BATCH * 4];
        let mut payload = Vec::new();
        for batch in missing.chunks(MAX_BATCH) {
            self.deadline.check()?;
            header[..2].copy_from_slice(&(batch.len() as u16).to_be_bytes());
            let (slots, _) = header[2..].as_chunks_mut::<4>();
            for (index, slot) in batch.iter().zip(slots) {
                let index = u32::try_from(*index)
                    .map_err(|_| Error::Limit("stream transfer chunk index"))?;
                slot.copy_from_slice(&index.to_be_bytes());
            }
            self.output.write_all(&header[..2 + batch.len() * 4])?;
            self.output.flush()?;
            for &index in batch {
                self.deadline.check()?;
                let length = usize::try_from(receiver.manifest().chunks[index].length)
                    .map_err(|_| Error::Limit("stream transfer chunk address space"))?;
                payload
                    .try_reserve_exact(length.saturating_sub(payload.len()))
                    .map_err(|_| Error::Limit("stream transfer chunk allocation"))?;
                payload.resize(length, 0);
                self.input.read_exact(&mut payload)?;
                if receiver.receive_chunk(index, &payload)? {
                    received_chunks += 1;
                }
            }
        }
        self.output.write_all(&0u16.to_be_bytes())?;
        self.output.flush()?;
        drop(self.output);
        completion.read(&mut self.input)?;
        let missing_chunks = receiver.missing_page(None, 0)?.total_missing;
        self.deadline.check()?;
        Ok(DownloadReport {
            transfer_id: self.expected,
            project: receiver.manifest().project,
            bundle_checksum: receiver.manifest().checksum,
            received_chunks,
            missing_chunks,
            total_chunks: receiver.manifest().chunks.len(),
            transport_complete: missing_chunks == 0,
            native_verification_required: true,
        })
    }
}
