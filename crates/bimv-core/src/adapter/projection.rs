// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Portable streaming reader for the editor projection format.
use super::{AdapterDeclaration, OperationContext, OperationScope, RecordSink, codec};
use crate::{ContentId, Error, ProjectId, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::{self, Read};

pub const MAGIC: &[u8; 8] = b"BIMVPRJ1";
/// Maximum canonical envelope, allowing a 64 MiB adapter payload and framing.
pub const MAX_ENVELOPE_BYTES: usize = (64 << 20) + (8 << 10);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProjectionLimits {
    pub records: usize,
    pub bytes: usize,
    pub envelope_bytes: usize,
}

/// Identity and size returned by a successful export. The host obtains these
/// from the supervising service and checks them while staging the projection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProjectionExpectation {
    pub declaration: ContentId,
    pub checksum: ContentId,
    pub bytes: usize,
    pub records: u64,
}

/// A complete canonical record projection in the configured local outbox.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct ExportedProjection {
    pub revision: ContentId,
    pub declaration: ContentId,
    pub file: String,
    pub checksum: ContentId,
    pub bytes: usize,
    pub records: u64,
    pub semantically_validated: bool,
}

impl ExportedProjection {
    /// Provide the receipt fields required for portable stream verification.
    pub fn expectation(&self) -> ProjectionExpectation {
        ProjectionExpectation {
            declaration: self.declaration,
            checksum: self.checksum,
            bytes: self.bytes,
            records: self.records,
        }
    }
}

struct Input<R> {
    reader: R,
    remaining: usize,
    max_envelope_bytes: usize,
    hash: Option<Sha256>,
}

impl<R: Read> Input<R> {
    fn read(&mut self, bytes: &mut [u8], cx: &mut OperationContext<'_>) -> Result<()> {
        cx.check()?;
        if bytes.len() > self.remaining {
            return Err(Error::Limit("projection stream bytes"));
        }
        self.reader.read_exact(bytes).map_err(|error| {
            if error.kind() == io::ErrorKind::UnexpectedEof {
                Error::Invalid("truncated projection stream".into())
            } else {
                Error::Io(error)
            }
        })?;
        if let Some(hash) = &mut self.hash {
            cx.charge_work(bytes.len())?;
            hash.update(&*bytes);
        }
        self.remaining -= bytes.len();
        Ok(())
    }

    fn field<T>(
        &mut self,
        cx: &mut OperationContext<'_>,
        decode: impl FnOnce(&[u8], &mut OperationContext<'_>) -> Result<T>,
    ) -> Result<T> {
        cx.check()?;
        let mut length = [0; 4];
        self.read(&mut length, cx)?;
        let length = u32::from_be_bytes(length) as usize;
        if length > self.max_envelope_bytes || length > self.remaining {
            return Err(Error::Limit("projection envelope bytes"));
        }
        cx.reserve_staging(length)?;
        let result = (|| {
            let mut bytes = Vec::new();
            bytes
                .try_reserve_exact(length)
                .map_err(|_| Error::Limit("projection envelope allocation"))?;
            bytes.resize(length, 0);
            self.read(&mut bytes, cx)?;
            decode(&bytes, cx)
        })();
        cx.release_staging(length)?;
        result
    }

    fn require_eof(&mut self, cx: &OperationContext<'_>) -> Result<()> {
        let mut byte = [0];
        loop {
            cx.check()?;
            match self.reader.read(&mut byte) {
                Ok(0) => return Ok(()),
                Ok(_) => return Err(Error::Invalid("trailing projection stream bytes".into())),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error.into()),
            }
        }
    }
}

/// Read a bounded projection. Records delivered to the sink are provisional
/// until `visit` succeeds. The sink owns staging and address uniqueness;
/// this reader does not apply or validate BIM semantics.
pub struct ProjectionReader<R> {
    input: Input<R>,
    declaration: AdapterDeclaration,
    records: usize,
    expected: Option<ProjectionExpectation>,
    scope: OperationScope,
}

impl<R: Read> ProjectionReader<R> {
    pub fn open(
        reader: R,
        project: ProjectId,
        max_records: usize,
        max_bytes: usize,
        expected: Option<ProjectionExpectation>,
        cx: &mut OperationContext<'_>,
    ) -> Result<Self> {
        Self::open_with_limits(
            reader,
            project,
            ProjectionLimits {
                records: max_records,
                bytes: max_bytes,
                envelope_bytes: MAX_ENVELOPE_BYTES,
            },
            expected,
            cx,
        )
    }

    pub fn open_with_limits(
        reader: R,
        project: ProjectId,
        limits: ProjectionLimits,
        expected: Option<ProjectionExpectation>,
        cx: &mut OperationContext<'_>,
    ) -> Result<Self> {
        if expected.is_some_and(|expected| expected.bytes > limits.bytes) {
            return Err(Error::Limit("projection stream bytes"));
        }
        let maximum_bytes = expected.map_or(limits.bytes, |expected| expected.bytes);
        let mut input = Input {
            reader,
            remaining: maximum_bytes,
            max_envelope_bytes: limits.envelope_bytes.min(MAX_ENVELOPE_BYTES),
            hash: expected.map(|_| Sha256::new()),
        };
        let mut magic = [0; 8];
        input.read(&mut magic, cx)?;
        if &magic != MAGIC {
            return Err(Error::Invalid(
                "unsupported projection stream version".into(),
            ));
        }
        let declaration = input.field(cx, |bytes, cx| {
            if expected.is_some_and(|expected| ContentId::hash(bytes) != expected.declaration) {
                return Err(Error::Invalid(
                    "projection declaration identity mismatch".into(),
                ));
            }
            codec::decode_declaration(bytes, cx)
        })?;
        if declaration.project != project {
            return Err(Error::Invalid(
                "adapter declaration belongs to another project".into(),
            ));
        }
        let mut count = [0; 8];
        input.read(&mut count, cx)?;
        let records = u64::from_be_bytes(count);
        if expected.is_some_and(|expected| records != expected.records) {
            return Err(Error::Invalid("projection record count mismatch".into()));
        }
        let records = usize::try_from(records)
            .ok()
            .filter(|&count| count <= limits.records)
            .ok_or(Error::Limit("projection records"))?;
        Ok(Self {
            input,
            declaration,
            records,
            expected,
            scope: cx.scope(),
        })
    }

    pub fn declaration(&self) -> &AdapterDeclaration {
        &self.declaration
    }

    pub fn records(&self) -> usize {
        self.records
    }

    /// Verify the remaining envelopes and EOF. With an expectation, checks the
    /// exact byte count and checksum before returning the verified declaration.
    pub fn visit(
        mut self,
        sink: &mut dyn RecordSink,
        cx: &mut OperationContext<'_>,
    ) -> Result<AdapterDeclaration> {
        if !cx.same_scope(&self.scope) {
            return Err(Error::Invalid(
                "projection operation context changed".into(),
            ));
        }
        for _ in 0..self.records {
            self.input.field(cx, |bytes, cx| {
                let (_, record) = codec::decode_record_envelope(bytes, cx)?;
                sink.record(record, cx)
            })?;
        }
        self.input.require_eof(cx)?;
        if let (Some(expected), Some(hash)) = (self.expected, self.input.hash) {
            let checksum = ContentId::from_bytes(hash.finalize().into());
            if self.input.remaining != 0 || checksum != expected.checksum {
                return Err(Error::Invalid(
                    "projection stream checksum or byte count mismatch".into(),
                ));
            }
        }
        Ok(self.declaration)
    }
}
