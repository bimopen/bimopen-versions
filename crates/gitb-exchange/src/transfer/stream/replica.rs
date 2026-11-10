// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Fetch one operator-published complete checkpoint before any replica exists.

use super::{
    Download, check_magic, invalid, read_manifest, serve_chunks, with_remaining, write_manifest,
};
use crate::transfer::{Deadline, Limits, Manifest, Sender};
use gitb_core::{ContentId, ProjectId, Result};
use std::io::{Read, Write};

const REQUEST: [u8; 8] = *b"GBXREP01";

#[derive(Clone, Copy, Debug)]
pub struct ReplicaRequest {
    pub project: ProjectId,
    pub expected_snapshot: Option<ContentId>,
    pub expected_manifest: Option<ContentId>,
}

impl ReplicaRequest {
    fn read(input: &mut impl Read) -> Result<Self> {
        check_magic(input, REQUEST)?;
        let mut project = [0; 16];
        input.read_exact(&mut project)?;
        let mut flags = [0; 1];
        input.read_exact(&mut flags)?;
        let [flags] = flags;
        if flags > 3 {
            return Err(invalid("unknown replica stream request flags"));
        }
        let mut read_id = || -> Result<ContentId> {
            let mut bytes = [0; 32];
            input.read_exact(&mut bytes)?;
            Ok(ContentId::from_bytes(bytes))
        };
        Ok(Self {
            project: ProjectId::from_bytes(project),
            expected_snapshot: (flags & 1 != 0).then(&mut read_id).transpose()?,
            expected_manifest: (flags & 2 != 0).then(read_id).transpose()?,
        })
    }

    fn write(self, output: &mut impl Write) -> Result<()> {
        let snapshot = if self.expected_snapshot.is_some() {
            1
        } else {
            0
        };
        let manifest = if self.expected_manifest.is_some() {
            2
        } else {
            0
        };
        output.write_all(&REQUEST)?;
        output.write_all(self.project.as_bytes())?;
        output.write_all(&[snapshot | manifest])?;
        for id in self.expected_snapshot.iter().chain(&self.expected_manifest) {
            output.write_all(id.as_bytes())?;
        }
        output.flush()?;
        Ok(())
    }

    fn check(self, manifest: &Manifest, id: ContentId) -> Result<()> {
        if !manifest.is_replica() || self.project != manifest.project {
            return Err(invalid("replica stream project or payload mismatch"));
        }
        if self
            .expected_snapshot
            .is_some_and(|expected| expected != manifest.backup_snapshot)
            || self
                .expected_manifest
                .is_some_and(|expected| expected != id)
        {
            return Err(invalid("replica stream checkpoint differs from request"));
        }
        Ok(())
    }
}

/// Serve the fixed published snapshot. A client selects only its expected
/// identity and chunk indexes.
pub fn serve_replica(
    mut input: impl Read,
    mut output: impl Write,
    sender: Sender,
    limits: Limits,
) -> Result<()> {
    let deadline = Deadline::new(limits.max_duration);
    let request = ReplicaRequest::read(&mut input)?;
    request.check(sender.manifest(), sender.id())?;
    write_manifest(
        &mut output,
        sender.manifest(),
        with_remaining(limits, deadline)?,
    )?;
    output.flush()?;
    serve_chunks(input, output, sender, deadline)
}

impl<R: Read, W: Write> Download<R, W> {
    /// Pin a complete checkpoint on an authenticated caller-owned stream.
    pub fn connect_replica(
        mut input: R,
        mut output: W,
        request: ReplicaRequest,
        limits: Limits,
    ) -> Result<Self> {
        let deadline = Deadline::new(limits.max_duration);
        deadline.check()?;
        request.write(&mut output)?;
        let manifest = read_manifest(&mut input, limits, deadline)?;
        let id = manifest.id(with_remaining(limits, deadline)?)?;
        request.check(&manifest, id)?;
        Ok(Self {
            input,
            output,
            manifest,
            expected: id,
            limits,
            deadline,
        })
    }
}
