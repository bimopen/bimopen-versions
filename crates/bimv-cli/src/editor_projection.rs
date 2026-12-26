// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Export one exact structured revision for consumption by the local host.
use super::{ProcessClock, invalid};
use bimv_core::{
    ContentId, Error, Repository, Result,
    adapter::{
        Cancellation, NeverCancelled, OperationContext, OperationLimits, ReconstructionKind, codec,
        native::{read_revision_declaration, stream_encoded_revision_records},
        projection::{MAGIC, MAX_ENVELOPE_BYTES},
    },
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{BufWriter, Read, Seek, Write},
    path::{Path, PathBuf},
    time::Instant,
};

#[derive(Clone)]
pub(super) struct Outbox(PathBuf);

#[derive(Serialize)]
pub(super) struct Exported {
    revision: ContentId,
    declaration: ContentId,
    file: String,
    checksum: ContentId,
    bytes: usize,
    records: u64,
    semantically_validated: bool,
}

impl Outbox {
    pub(super) fn open(repository: &Path, path: &Path) -> Result<Self> {
        private_directory(path)?;
        let directory = path.canonicalize()?;
        let repository = repository.canonicalize()?;
        if directory.starts_with(&repository) || repository.starts_with(&directory) {
            return Err(invalid("projection outbox and repository must be separate"));
        }
        Ok(Self(directory))
    }

    pub(super) fn export(
        &self,
        repo: &Repository,
        revision: ContentId,
        declaration: ContentId,
        limits: OperationLimits,
    ) -> Result<Exported> {
        self.export_cancellable(repo, revision, declaration, limits, &NeverCancelled, |_| {})
    }

    pub(super) fn export_cancellable(
        &self,
        repo: &Repository,
        revision: ContentId,
        declaration: ContentId,
        limits: OperationLimits,
        cancellation: &dyn Cancellation,
        mut progress: impl FnMut(usize),
    ) -> Result<Exported> {
        private_directory(&self.0)?;
        let clock = ProcessClock(Instant::now());
        let mut cx = OperationContext::new(limits, &clock, cancellation)?;
        let (actual, adapter) = read_revision_declaration(repo, revision, &mut cx)?
            .ok_or_else(|| invalid("missing generic adapter declaration"))?;
        if actual != declaration {
            return Err(invalid("projection adapter declaration mismatch"));
        }
        if adapter.descriptor.reconstruction != ReconstructionKind::ExactRecords {
            return Err(invalid(
                "projection export requires exact record reconstruction",
            ));
        }
        let encoded = codec::encode_declaration(&adapter, &mut cx)?;
        if ContentId::hash(&encoded) != declaration {
            return Err(Error::Integrity(
                "noncanonical projection declaration".into(),
            ));
        }

        let mut temporary = tempfile::NamedTempFile::new_in(&self.0)?;
        let mut output = BufWriter::with_capacity(64 << 10, temporary.as_file_mut());
        cx.charge_output(MAGIC.len() + 8)?;
        output.write_all(MAGIC)?;
        write_envelope(&mut output, &encoded, &mut cx)?;
        let count_offset = output.stream_position()?;
        output.write_all(&[0; 8])?;
        let mut records = 0usize;
        stream_encoded_revision_records(
            repo,
            revision,
            &adapter.descriptor,
            &mut cx,
            |_, bytes, cx| {
                cx.charge_output(bytes.len())?;
                write_envelope(&mut output, bytes, cx)?;
                records += 1;
                if records.is_multiple_of(1024) {
                    progress(records);
                }
                Ok(())
            },
        )?;
        progress(records);
        let records = records as u64;
        output.seek(std::io::SeekFrom::Start(count_offset))?;
        output.write_all(&records.to_be_bytes())?;
        output.flush()?;
        drop(output);

        let file = format!("{revision}.bimvprj");
        let bytes = cx.work().output_bytes;
        let checksum = file_hash(temporary.as_file_mut(), bytes, &cx)?;
        temporary.as_file().sync_all()?;
        cx.check()?;
        let destination = self.0.join(&file);
        if let Err(failure) = temporary.persist_noclobber(&destination) {
            if failure.error.kind() != std::io::ErrorKind::AlreadyExists {
                return Err(failure.error.into());
            }
            let (mut existing, size) = crate::input::open_regular(
                &destination,
                bytes,
                "existing projection",
                "projection output bytes",
            )?;
            if size != bytes || file_hash(&mut existing, size, &cx)? != checksum {
                return Err(invalid(
                    "existing projection does not match the selected revision",
                ));
            }
        }
        Ok(Exported {
            revision,
            declaration,
            file,
            checksum,
            bytes,
            records,
            semantically_validated: false,
        })
    }
}

fn write_envelope(
    output: &mut impl Write,
    bytes: &[u8],
    cx: &mut OperationContext<'_>,
) -> Result<()> {
    if bytes.len() > MAX_ENVELOPE_BYTES {
        return Err(Error::Limit("projection envelope bytes"));
    }
    cx.charge_output(4)?;
    output.write_all(&(bytes.len() as u32).to_be_bytes())?;
    output.write_all(bytes)?;
    Ok(())
}

fn file_hash(file: &mut File, bytes: usize, cx: &OperationContext<'_>) -> Result<ContentId> {
    file.rewind()?;
    let mut hash = Sha256::new();
    let mut buffer = [0; 64 << 10];
    let mut remaining = bytes;
    while remaining > 0 {
        cx.check()?;
        let count = remaining.min(buffer.len());
        file.read_exact(&mut buffer[..count])?;
        hash.update(&buffer[..count]);
        remaining -= count;
    }
    if file.read(&mut buffer[..1])? != 0 {
        return Err(invalid("projection length changed while reading"));
    }
    cx.check()?;
    Ok(ContentId::from_bytes(hash.finalize().into()))
}

fn private_directory(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_dir() {
        return Err(invalid("projection outbox must be a non-symlink directory"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(invalid("projection outbox permissions must be private"));
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return Err(invalid("projection outbox reparse points are unsupported"));
        }
    }
    Ok(())
}
