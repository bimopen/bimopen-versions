// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! One immutable descriptor owner and one pinned regular source file.
//! Path validation assumes a trusted local directory; it is not a portable
//! race-free no-follow primitive or authentication of a remote sender.
use super::{Deadline, Limits, Manifest};
use bimv_core::{ContentId, Error, Result};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{Read, Seek, SeekFrom},
    path::Path,
};

pub struct Sender {
    file: File,
    manifest: Manifest,
    id: ContentId,
    limits: Limits,
    deadline: Deadline,
}
/// Refuse FIFO/device/directory/symlink paths before a possibly blocking open,
/// then check the actual opened descriptor. Concurrent hostile path replacement
/// still requires a platform-specific no-follow boundary outside this contract.
pub(super) fn open_regular(path: &Path) -> Result<File> {
    let before = fs::symlink_metadata(path)?;
    if !before.is_file() || before.file_type().is_symlink() {
        return Err(Error::Invalid(
            "transfer source must be a regular nonsymlink file".into(),
        ));
    }
    let file = File::open(path)?;
    if !file.metadata()?.is_file() {
        return Err(Error::Invalid(
            "opened transfer source is not regular".into(),
        ));
    }
    Ok(file)
}
impl Sender {
    pub fn open(bundle: &Path, manifest: Manifest, limits: Limits) -> Result<Self> {
        Self::from_file(open_regular(bundle)?, manifest, limits)
    }
    pub(super) fn from_file(file: File, manifest: Manifest, limits: Limits) -> Result<Self> {
        let deadline = Deadline::new(limits.max_duration);
        let id = manifest.validated_id(limits, deadline)?;
        if !file.metadata()?.is_file() || file.metadata()?.len() != manifest.total_bytes {
            return Err(Error::Integrity("transfer source length changed".into()));
        }
        deadline.check()?;
        Ok(Self {
            file,
            manifest,
            id,
            limits,
            deadline,
        })
    }
    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }
    pub fn id(&self) -> ContentId {
        self.id
    }
    /// Read exactly one admitted range. No full inventory walk, source path
    /// reopen or new owner clock occurs here. Unread ranges are not rehashed.
    pub fn read_chunk(&mut self, index: usize) -> Result<Vec<u8>> {
        self.deadline.check()?;
        if self.file.metadata()?.len() != self.manifest.total_bytes {
            return Err(Error::Integrity("transfer source length changed".into()));
        }
        let chunk = self
            .manifest
            .chunks
            .get(index)
            .ok_or_else(|| Error::Invalid("chunk index out of range".into()))?;
        let length = usize::try_from(chunk.length)
            .map_err(|_| Error::Limit("transfer chunk address space"))?;
        if length > self.limits.max_chunk_bytes {
            return Err(Error::Limit("transfer chunk bytes"));
        }
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(length)
            .map_err(|_| Error::Limit("transfer chunk allocation"))?;
        bytes.resize(length, 0);
        self.file.seek(SeekFrom::Start(chunk.offset))?;
        let mut hash = Sha256::new();
        for part in bytes.chunks_mut(64 * 1024) {
            self.deadline.check()?;
            self.file.read_exact(part)?;
            hash.update(part);
        }
        if self.file.metadata()?.len() != self.manifest.total_bytes {
            return Err(Error::Integrity("transfer source length changed".into()));
        }
        if ContentId::from_bytes(hash.finalize().into()) != chunk.hash {
            return Err(Error::Integrity("transfer source chunk changed".into()));
        }
        self.deadline.check()?;
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transfer::{Chunk, ChunkKind, manifest::VALIDATED_ROWS};
    use bimv_core::ProjectId;
    use std::{fs::OpenOptions, io::Write};

    // A range-reader fixture, not an asserted valid native exchange archive.
    fn fixture() -> (tempfile::TempDir, std::path::PathBuf, Vec<u8>, Manifest) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bundle");
        let mut bytes = vec![0x11; 16];
        let mut chunks = vec![Chunk {
            kind: ChunkKind::Prefix,
            offset: 0,
            length: 16,
            hash: ContentId::hash(&bytes),
            object: None,
        }];
        for value in 0u8..32 {
            let payload = [0x47, 0x42, 0x01, value];
            let id = ContentId::hash(&payload);
            let offset = bytes.len() as u64;
            let mut row = id.as_bytes().to_vec();
            row.extend_from_slice(&4u64.to_be_bytes());
            row.extend_from_slice(&payload);
            chunks.push(Chunk {
                kind: ChunkKind::Object,
                offset,
                length: row.len() as u64,
                hash: ContentId::hash(&row),
                object: Some(id),
            });
            bytes.extend_from_slice(&row);
        }
        let offset = bytes.len() as u64;
        let trailer = [0x22; 64];
        chunks.push(Chunk {
            kind: ChunkKind::Trailer,
            offset,
            length: 64,
            hash: ContentId::hash(&trailer),
            object: None,
        });
        bytes.extend_from_slice(&trailer);
        fs::write(&path, &bytes).unwrap();
        let manifest = Manifest {
            project: ProjectId::from_bytes([9; 16]),
            exchange_profile: 1,
            backup_profile: 1,
            checksum: ContentId::hash(&bytes),
            backup_snapshot: ContentId::from_bytes([8; 32]),
            total_bytes: bytes.len() as u64,
            chunks,
        };
        (dir, path, bytes, manifest)
    }
    #[test]
    fn manifest_rows_are_validated_once_for_all_indexed_chunk_reads() {
        let (_dir, path, bytes, manifest) = fixture();
        let count = manifest.chunks.len();
        let expected = manifest.id(Limits::default()).unwrap();
        VALIDATED_ROWS.with(|c| c.set(0));
        let mut sender = Sender::open(&path, manifest, Limits::default()).unwrap();
        assert_eq!(VALIDATED_ROWS.with(|c| c.get()), count);
        assert_eq!(sender.id(), expected);
        for index in (0..count).rev() {
            let descriptor = &sender.manifest().chunks[index];
            let expected = bytes
                [descriptor.offset as usize..(descriptor.offset + descriptor.length) as usize]
                .to_vec();
            assert_eq!(sender.read_chunk(index).unwrap(), expected);
        }
        assert!(sender.read_chunk(count).is_err());
        assert_eq!(
            VALIDATED_ROWS.with(|c| c.get()),
            count,
            "reads must not rescan the manifest"
        );
    }
    #[test]
    fn pinned_source_modified_bytes_growth_and_truncation_are_refused() {
        for mode in 0..3 {
            let (_dir, path, bytes, manifest) = fixture();
            let mut sender = Sender::open(&path, manifest.clone(), Limits::default()).unwrap();
            let mut file = OpenOptions::new().write(true).open(path).unwrap();
            match mode {
                0 => {
                    file.seek(SeekFrom::Start(manifest.chunks[1].offset + 40))
                        .unwrap();
                    file.write_all(&[255]).unwrap();
                }
                1 => file.set_len(bytes.len() as u64 + 1).unwrap(),
                _ => file.set_len(bytes.len() as u64 - 1).unwrap(),
            }
            file.sync_all().unwrap();
            assert!(sender.read_chunk(1).is_err(), "mode{mode}");
        }
    }
    #[cfg(unix)]
    #[test]
    fn path_replacement_does_not_replace_the_open_source_or_reopen_a_symlink() {
        let (dir, path, bytes, manifest) = fixture();
        let mut sender = Sender::open(&path, manifest.clone(), Limits::default()).unwrap();
        fs::rename(&path, dir.path().join("original")).unwrap();
        fs::write(&path, vec![0u8; bytes.len()]).unwrap();
        assert_eq!(sender.read_chunk(0).unwrap(), bytes[..16]);
        let mut changed = Sender::open(&path, manifest.clone(), Limits::default()).unwrap();
        assert!(changed.read_chunk(0).is_err());
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(dir.path().join("original"), &link).unwrap();
        assert!(Sender::open(&link, manifest, Limits::default()).is_err());
    }
    #[test]
    fn owner_deadline_is_reused_instead_of_restarted_for_each_chunk() {
        let (dir, path, _bytes, manifest) = fixture();
        assert!(Sender::open(dir.path(), manifest.clone(), Limits::default()).is_err());
        let mut sender = Sender::open(&path, manifest, Limits::default()).unwrap();
        sender.deadline = Deadline::new(std::time::Duration::ZERO);
        assert!(matches!(
            sender.read_chunk(0),
            Err(Error::Limit("transfer duration"))
        ));
    }
}
