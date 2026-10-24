// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Exclusive, private cache ownership. Locks serialize cooperating owners;
//! trusted private ancestors remain required against hostile local mutation.
use super::super::{Deadline, Limits, Manifest};
use gitb_core::{ContentId, Error, Result};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io::Read,
    path::{Path, PathBuf},
};

pub(in crate::transfer) const LOCK: &str = ".gitb-transfer.lock";
const BLOCK: usize = 64 * 1024;

pub(in crate::transfer) struct CacheOwner {
    pub(in crate::transfer) root: PathBuf,
    pub(in crate::transfer) deadline: Deadline,
    pub(in crate::transfer) limits: Limits,
    pub(in crate::transfer) entries: usize,
    pub(in crate::transfer) bytes: u64,
    pub(in crate::transfer) transfers: usize,
    // Never cloned, replaced or explicitly unlinked; closing releases the OS lock.
    _lock: File,
}

fn invalid(message: &str) -> Error {
    Error::Invalid(message.into())
}
fn private_metadata(metadata: &fs::Metadata, directory: bool) -> Result<()> {
    if metadata.file_type().is_symlink()
        || if directory {
            !metadata.is_dir()
        } else {
            !metadata.is_file()
        }
    {
        return Err(invalid(
            "transfer cache requires real directories and regular files",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.uid() != rustix::process::getuid().as_raw()
            || metadata.mode() & 0o777 != if directory { 0o700 } else { 0o600 }
            || (!directory && metadata.nlink() != 1)
        {
            return Err(invalid(
                "transfer cache has unsafe owner, permissions, or hard links",
            ));
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return Err(invalid("transfer cache reparse points are unsupported"));
        }
    }
    Ok(())
}
fn ancestors(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        for parent in path.ancestors() {
            let meta = fs::symlink_metadata(parent)?;
            let trusted = meta.uid() == 0 || meta.uid() == rustix::process::getuid().as_raw();
            let sticky_root = meta.uid() == 0 && meta.mode() & 0o1000 != 0;
            if !meta.is_dir()
                || meta.file_type().is_symlink()
                || !trusted
                || (meta.mode() & 0o022 != 0 && !sticky_root)
            {
                return Err(Error::Invalid(format!(
                    "transfer cache ancestor {} permits replacement by another account (owner {}, mode {:o}, current {})",
                    parent.display(),
                    meta.uid(),
                    meta.mode() & 0o7777,
                    rustix::process::getuid().as_raw(),
                )));
            }
        }
    }
    #[cfg(not(unix))]
    for parent in path.ancestors() {
        let meta = fs::symlink_metadata(parent)?;
        if !meta.is_dir() || meta.file_type().is_symlink() {
            return Err(invalid("transfer cache ancestor is not a real directory"));
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if meta.file_attributes() & 0x400 != 0 {
                return Err(invalid("transfer cache ancestor reparse point"));
            }
        }
    }
    Ok(())
}
pub(in crate::transfer) fn directory(path: &Path) -> Result<()> {
    private_metadata(&fs::symlink_metadata(path)?, true)
}
pub(in crate::transfer) fn regular(path: &Path) -> Result<Option<u64>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            private_metadata(&meta, false)?;
            Ok(Some(meta.len()))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}
pub(in crate::transfer) fn sync_directory(path: &Path) -> Result<()> {
    #[cfg(unix)]
    File::open(path)?.sync_all()?;
    // Other platforms require an account-private parent. Directory durability
    // is not promoted to a portable power-loss guarantee by this cache API.
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}
pub(in crate::transfer) fn ensure_directory(path: &Path) -> Result<bool> {
    let builder = fs::DirBuilder::new();
    #[cfg(unix)]
    let mut builder = builder;
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    match builder.create(path) {
        Ok(()) => {
            directory(path)?;
            sync_directory(
                path.parent()
                    .ok_or_else(|| invalid("missing cache parent"))?,
            )?;
            Ok(true)
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            directory(path)?;
            Ok(false)
        }
        Err(error) => Err(error.into()),
    }
}
pub(in crate::transfer) fn options(write: bool) -> OpenOptions {
    let mut options = OpenOptions::new();
    options.read(true).write(write);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    }
    options
}
pub(in crate::transfer) fn open_file(path: &Path, write: bool) -> Result<File> {
    regular(path)?.ok_or_else(|| invalid("transfer cache file disappeared"))?;
    let file = options(write).open(path)?;
    private_metadata(&file.metadata()?, false)?;
    Ok(file)
}
pub(in crate::transfer) fn hash_file(
    path: &Path,
    expected_len: u64,
    expected_hash: ContentId,
    deadline: Deadline,
) -> Result<()> {
    deadline.check()?;
    if regular(path)? != Some(expected_len) {
        return Err(Error::Integrity("cached chunk length mismatch".into()));
    }
    let mut file = open_file(path, false)?;
    let mut left = expected_len;
    let mut bytes = [0u8; BLOCK];
    let mut hash = Sha256::new();
    while left > 0 {
        deadline.check()?;
        let count = usize::try_from(left.min(BLOCK as u64)).expect("bounded read");
        file.read_exact(&mut bytes[..count])?;
        hash.update(&bytes[..count]);
        left -= count as u64;
    }
    let mut extra = [0];
    if file.read(&mut extra)? != 0 || ContentId::from_bytes(hash.finalize().into()) != expected_hash
    {
        return Err(Error::Integrity("cached chunk hash mismatch".into()));
    }
    deadline.check()
}
fn read_open_file(mut file: File, size: u64, max: usize, deadline: Deadline) -> Result<Vec<u8>> {
    deadline.check()?;
    let size =
        usize::try_from(size).map_err(|_| Error::Limit("retained transfer address space"))?;
    if size > max {
        return Err(Error::Limit("retained transfer file bytes"));
    }
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(size)
        .map_err(|_| Error::Limit("retained transfer allocation"))?;
    let mut left = size;
    let mut buffer = [0; BLOCK];
    while left > 0 {
        deadline.check()?;
        let count = left.min(BLOCK);
        file.read_exact(&mut buffer[..count])?;
        bytes.extend_from_slice(&buffer[..count]);
        left -= count;
    }
    let mut extra = [0];
    if file.read(&mut extra)? != 0 {
        return Err(Error::Integrity("retained transfer grew".into()));
    }
    deadline.check()?;
    Ok(bytes)
}
pub(in crate::transfer) fn read_bounded(
    path: &Path,
    max: usize,
    deadline: Deadline,
) -> Result<Vec<u8>> {
    deadline.check()?;
    let size = regular(path)?.ok_or_else(|| invalid("missing retained transfer file"))?;
    read_open_file(open_file(path, false)?, size, max, deadline)
}
// Only explicit mutating resume may inspect this exact interrupted no-clobber
// publication window. Identity still must decode and match before any cleanup.
fn read_resume_checkpoint(transfer: &Path, max: usize, deadline: Deadline) -> Result<Vec<u8>> {
    deadline.check()?;
    let path = transfer.join("manifest.bin");
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let metadata = fs::symlink_metadata(&path)?;
        if metadata.nlink() == 2 {
            let partial_path = transfer.join(".manifest.partial");
            let matches_pair = |actual: &fs::Metadata, partial: &fs::Metadata| {
                actual.is_file()
                    && partial.is_file()
                    && !actual.file_type().is_symlink()
                    && !partial.file_type().is_symlink()
                    && actual.uid() == rustix::process::getuid().as_raw()
                    && partial.uid() == actual.uid()
                    && actual.mode() & 0o777 == 0o600
                    && partial.mode() & 0o777 == 0o600
                    && actual.nlink() == 2
                    && partial.nlink() == 2
                    && actual.dev() == partial.dev()
                    && actual.ino() == partial.ino()
                    && actual.len() == partial.len()
                    && actual.len() <= max as u64
            };
            let partial = fs::symlink_metadata(&partial_path)?;
            if !matches_pair(&metadata, &partial) {
                return Err(invalid("unsafe interrupted manifest pair"));
            }
            let file = options(false).open(&path)?;
            let opened = file.metadata()?;
            let partial = fs::symlink_metadata(&partial_path)?;
            if !matches_pair(&opened, &partial)
                || opened.dev() != metadata.dev()
                || opened.ino() != metadata.ino()
            {
                return Err(invalid("interrupted manifest pair changed during opening"));
            }
            return read_open_file(file, opened.len(), max, deadline);
        }
    }
    read_bounded(&path, max, deadline)
}

impl CacheOwner {
    pub(in crate::transfer) fn open(
        root: &Path,
        initialize: bool,
        limits: Limits,
        deadline: Deadline,
        resume: Option<ContentId>,
    ) -> Result<Self> {
        Self::open_inner(root, initialize, limits, deadline, resume, false)
    }
    pub(in crate::transfer) fn maintenance_open(
        root: &Path,
        limits: Limits,
        deadline: Deadline,
    ) -> Result<Self> {
        Self::open_inner(root, false, limits, deadline, None, true)
    }
    fn open_inner(
        root: &Path,
        initialize: bool,
        limits: Limits,
        deadline: Deadline,
        resume: Option<ContentId>,
        maintenance: bool,
    ) -> Result<Self> {
        deadline.check()?;
        if root.as_os_str().len() > 32 * 1024 || root.components().count() > 256 {
            return Err(Error::Limit("transfer cache path"));
        }
        let absolute = if root.is_absolute() {
            root.to_owned()
        } else {
            std::env::current_dir()?.join(root)
        };
        if initialize
            && fs::symlink_metadata(&absolute)
                .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
        {
            let parent = fs::canonicalize(
                absolute
                    .parent()
                    .ok_or_else(|| invalid("missing cache parent"))?,
            )?;
            ancestors(&parent)?;
            let name = absolute
                .file_name()
                .ok_or_else(|| invalid("invalid cache directory name"))?;
            ensure_directory(&parent.join(name))?;
        }
        directory(&absolute)?;
        let root = fs::canonicalize(&absolute)?;
        ancestors(&root)?;
        directory(&root)?;
        let lock_path = root.join(LOCK);
        let lock = if initialize {
            match options(true).create_new(true).open(&lock_path) {
                Ok(file) => {
                    private_metadata(&file.metadata()?, false)?;
                    file.sync_all()?;
                    sync_directory(&root)?;
                    file
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    open_file(&lock_path, true)?
                }
                Err(error) => return Err(error.into()),
            }
        } else {
            open_file(&lock_path, true)?
        };
        if lock.metadata()?.len() != 0 {
            return Err(invalid("transfer cache lock file is not empty"));
        }
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Err(invalid("transfer cache is busy")),
            Err(TryLockError::Error(error)) => return Err(error.into()),
        }
        deadline.check()?;
        for name in ["chunks", "transfers"] {
            if initialize {
                ensure_directory(&root.join(name))?;
            } else {
                directory(&root.join(name))?;
            }
        }
        let mut owner = Self {
            root,
            deadline,
            limits,
            entries: 0,
            bytes: 0,
            transfers: 0,
            _lock: lock,
        };
        if maintenance {
            return Ok(owner);
        }
        super::super::maintenance::normal_checkpoint(&owner.root, limits, deadline)?;
        if let Some(id) = resume {
            // An explicit mutating resume cannot invent a transfer or repair a
            // missing/mismatched checkpoint. Prove its exact identity first.
            let transfer = owner.transfer_path(id);
            directory(&transfer)?;
            let bytes = read_resume_checkpoint(&transfer, limits.max_manifest_bytes, deadline)?;
            let manifest = Manifest::decode(&bytes, owner.remaining_limits()?)?;
            if manifest.id(owner.remaining_limits()?)? != id {
                return Err(Error::Integrity(
                    "retained transfer identity mismatch".into(),
                ));
            }
        }
        if initialize || resume.is_some() {
            owner.cleanup_interrupted()?;
        }
        owner.inventory()?;
        Ok(owner)
    }
    pub(in crate::transfer) fn remaining_limits(&self) -> Result<Limits> {
        Ok(Limits {
            max_duration: self.deadline.remaining()?,
            ..self.limits
        })
    }
    fn cleanup_temporary(&self, temporary: &Path, final_path: &Path, maximum: u64) -> Result<()> {
        self.deadline.check()?;
        let metadata = fs::symlink_metadata(temporary)?;
        if metadata.len() > maximum {
            return Err(Error::Limit("interrupted transfer temporary bytes"));
        }
        // persist_noclobber may die between a no-clobber hard link and removal
        // of its private temporary name. Only that exact same-inode pair may
        // temporarily have two links; arbitrary external hard links refuse.
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if metadata.nlink() == 2 {
                let final_meta = fs::symlink_metadata(final_path)?;
                if !metadata.is_file()
                    || metadata.file_type().is_symlink()
                    || metadata.uid() != rustix::process::getuid().as_raw()
                    || metadata.mode() & 0o777 != 0o600
                    || metadata.dev() != final_meta.dev()
                    || metadata.ino() != final_meta.ino()
                    || final_meta.file_type().is_symlink()
                {
                    return Err(invalid("unsafe interrupted transfer hard-link pair"));
                }
            } else {
                private_metadata(&metadata, false)?;
            }
        }
        #[cfg(not(unix))]
        {
            let _ = final_path;
            private_metadata(&metadata, false)?;
        }
        fs::remove_file(temporary)?;
        sync_directory(
            temporary
                .parent()
                .ok_or_else(|| invalid("missing temporary parent"))?,
        )?;
        self.deadline.check()
    }
    fn cleanup_interrupted(&self) -> Result<()> {
        let mut entries = 0usize;
        for entry in fs::read_dir(self.root.join("chunks"))? {
            self.deadline.check()?;
            entries = entries
                .checked_add(1)
                .ok_or(Error::Limit("cache entries"))?;
            if entries > self.limits.max_cache_entries.saturating_add(1) {
                return Err(Error::Limit("cache entries and interrupted temporary"));
            }
            let entry = entry?;
            if let Some(hash) = entry
                .file_name()
                .to_str()
                .and_then(|name| name.strip_prefix(".chunk-"))
                .and_then(|name| name.strip_suffix(".partial"))
            {
                let id: ContentId = hash.parse()?;
                self.cleanup_temporary(
                    &entry.path(),
                    &self.root.join("chunks").join(id.to_string()),
                    self.limits.max_chunk_bytes as u64,
                )?;
            }
        }
        let mut count = 0usize;
        for entry in fs::read_dir(self.root.join("transfers"))? {
            self.deadline.check()?;
            count = count.checked_add(1).ok_or(Error::Limit("transfer count"))?;
            if count > self.limits.max_transfers {
                return Err(Error::Limit("transfer count"));
            }
            let entry = entry?;
            let _: ContentId = entry
                .file_name()
                .to_str()
                .ok_or_else(|| invalid("noncanonical transfer directory"))?
                .parse()?;
            directory(&entry.path())?;
            for (temporary, final_name, maximum) in [
                (
                    ".manifest.partial",
                    "manifest.bin",
                    self.limits.max_manifest_bytes as u64,
                ),
                (
                    ".assembled.partial",
                    "assembled.bundle",
                    self.limits.max_bundle_bytes,
                ),
            ] {
                let path = entry.path().join(temporary);
                match fs::symlink_metadata(&path) {
                    Ok(_) => {
                        self.cleanup_temporary(&path, &entry.path().join(final_name), maximum)?
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error.into()),
                }
            }
        }
        Ok(())
    }
    fn inventory(&mut self) -> Result<()> {
        let mut roots = 0usize;
        for entry in fs::read_dir(&self.root)? {
            self.deadline.check()?;
            roots += 1;
            if roots > 4 {
                return Err(invalid("unexpected transfer cache root entry"));
            }
            let entry = entry?;
            if !matches!(
                entry.file_name().to_str(),
                Some(LOCK | "chunks" | "transfers" | ".gitb-cache-maintenance.json")
            ) {
                return Err(invalid("unexpected transfer cache root entry"));
            }
        }
        for entry in fs::read_dir(self.root.join("chunks"))? {
            self.deadline.check()?;
            let entry = entry?;
            let name = entry.file_name();
            let hash: ContentId = name
                .to_str()
                .ok_or_else(|| invalid("noncanonical cache chunk name"))?
                .parse()?;
            let length =
                regular(&entry.path())?.ok_or_else(|| invalid("cache chunk disappeared"))?;
            if length == 0 || length > self.limits.max_chunk_bytes as u64 {
                return Err(Error::Limit("cache chunk bytes"));
            }
            self.reserve_chunk(length)?;
            hash_file(&entry.path(), length, hash, self.deadline)?;
        }
        for entry in fs::read_dir(self.root.join("transfers"))? {
            self.deadline.check()?;
            let entry = entry?;
            let id: ContentId = entry
                .file_name()
                .to_str()
                .ok_or_else(|| invalid("noncanonical transfer directory"))?
                .parse()?;
            directory(&entry.path())?;
            self.transfers = self
                .transfers
                .checked_add(1)
                .ok_or(Error::Limit("transfer count"))?;
            if self.transfers > self.limits.max_transfers {
                return Err(Error::Limit("transfer count"));
            }
            let mut count = 0usize;
            for file in fs::read_dir(entry.path())? {
                self.deadline.check()?;
                count += 1;
                if count > 2 {
                    return Err(invalid("unexpected transfer staging entry"));
                }
                let file = file?;
                let bound = match file.file_name().to_str() {
                    Some("manifest.bin") => self.limits.max_manifest_bytes as u64,
                    Some("assembled.bundle") => self.limits.max_bundle_bytes,
                    _ => {
                        return Err(invalid(
                            "unknown or interrupted transfer temporary requires explicit cleanup",
                        ));
                    }
                };
                let length =
                    regular(&file.path())?.ok_or_else(|| invalid("transfer file disappeared"))?;
                if length > bound {
                    return Err(Error::Limit("retained transfer file bytes"));
                }
            }
            let checkpoint = entry.path().join("manifest.bin");
            if regular(&checkpoint)?.is_some() {
                let bytes =
                    read_bounded(&checkpoint, self.limits.max_manifest_bytes, self.deadline)?;
                let manifest = Manifest::decode(&bytes, self.remaining_limits()?)?;
                if manifest.id(self.remaining_limits()?)? != id {
                    return Err(Error::Integrity(
                        "retained transfer identity mismatch".into(),
                    ));
                }
            } else if regular(&entry.path().join("assembled.bundle"))?.is_some() {
                return Err(Error::Integrity(
                    "assembled transfer has no manifest".into(),
                ));
            }
        }
        self.deadline.check()
    }
    pub(in crate::transfer) fn reserve_chunk(&mut self, length: u64) -> Result<()> {
        self.deadline.check()?;
        let entries = self
            .entries
            .checked_add(1)
            .ok_or(Error::Limit("cache entries"))?;
        let bytes = self
            .bytes
            .checked_add(length)
            .ok_or(Error::Limit("cache bytes"))?;
        if entries > self.limits.max_cache_entries || bytes > self.limits.max_cache_bytes {
            return Err(Error::Limit("shared receiver cache"));
        }
        self.entries = entries;
        self.bytes = bytes;
        Ok(())
    }
    pub(in crate::transfer) fn release_chunk(&mut self, length: u64) {
        self.entries -= 1;
        self.bytes -= length;
    }
    pub(in crate::transfer) fn transfer_path(&self, id: ContentId) -> PathBuf {
        self.root.join("transfers").join(id.to_string())
    }
    pub(in crate::transfer) fn initialize_transfer(&mut self, id: ContentId) -> Result<PathBuf> {
        self.deadline.check()?;
        let path = self.transfer_path(id);
        match fs::symlink_metadata(&path) {
            Ok(_) => directory(&path)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let count = self
                    .transfers
                    .checked_add(1)
                    .ok_or(Error::Limit("transfer count"))?;
                if count > self.limits.max_transfers {
                    return Err(Error::Limit("transfer count"));
                }
                ensure_directory(&path)?;
                self.transfers = count;
            }
            Err(error) => return Err(error.into()),
        }
        Ok(path)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::super::Receiver;
    use super::*;
    use crate::transfer::{Chunk, ChunkKind};
    use gitb_core::ProjectId;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    // Parallel process-worker tests may briefly inherit this thread's flock
    // descriptor before exec closes its CLOEXEC copy. Production remains
    // nonblocking; only a quiescent test reopen retries that precise error.
    fn quiescent_reopen<T>(mut reopen: impl FnMut() -> Result<T>) -> Result<T> {
        let started = std::time::Instant::now();
        loop {
            match reopen() {
                Err(Error::Invalid(message)) if message == "transfer cache is busy" => {
                    assert!(
                        started.elapsed() < std::time::Duration::from_secs(2),
                        "quiescent cache reopen remained busy"
                    );
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                result => return result,
            }
        }
    }

    #[test]
    fn id_only_resume_verifies_exact_interrupted_manifest_pair_before_cleanup() {
        // These are real filesystem hard links, the state between no-clobber
        // publication and private temporary unlink; no native history proof is
        // claimed from this transport-only descriptor fixture.
        for fault in 0..3 {
            let parent = tempfile::Builder::new()
                .permissions(fs::Permissions::from_mode(0o700))
                .tempdir()
                .unwrap();
            let root = parent.path().join("cache");
            let limits = Limits::default();
            let mut manifest = Manifest {
                project: ProjectId::from_bytes([187; 16]),
                exchange_profile: 1,
                backup_profile: 1,
                checksum: ContentId::from_bytes([2; 32]),
                backup_snapshot: ContentId::from_bytes([3; 32]),
                total_bytes: 80,
                chunks: vec![
                    Chunk {
                        kind: ChunkKind::Prefix,
                        offset: 0,
                        length: 16,
                        hash: ContentId::from_bytes([4; 32]),
                        object: None,
                    },
                    Chunk {
                        kind: ChunkKind::Trailer,
                        offset: 16,
                        length: 64,
                        hash: ContentId::from_bytes([5; 32]),
                        object: None,
                    },
                ],
            };
            let receiver = Receiver::open(&root, manifest.clone(), limits).unwrap();
            let id = receiver.id();
            drop(receiver);
            let transfer = root.join("transfers").join(id.to_string());
            let checkpoint = transfer.join("manifest.bin");
            let partial = transfer.join(".manifest.partial");
            if fault == 2 {
                manifest.project = ProjectId::from_bytes([188; 16]);
                fs::write(&checkpoint, manifest.encode(limits).unwrap()).unwrap();
            }
            fs::hard_link(&checkpoint, &partial).unwrap();
            let extra = parent.path().join("unexpected-third-link");
            if fault == 1 {
                fs::hard_link(&checkpoint, &extra).unwrap();
            }
            let before = fs::read(&checkpoint).unwrap();
            let refused = quiescent_reopen(|| Receiver::open_existing(&root, id, limits))
                .err()
                .expect("read-only opener must refuse the hard-link window");
            assert!(matches!(
                refused,
                Error::Invalid(message)
                    if message == "transfer cache has unsafe owner, permissions, or hard links"
            ));
            assert!(partial.exists());
            assert_eq!(fs::read(&checkpoint).unwrap(), before);
            if fault == 0 {
                let resumed =
                    quiescent_reopen(|| Receiver::resume_existing(&root, id, limits)).unwrap();
                assert_eq!(resumed.id(), id);
                assert_eq!(resumed.manifest(), &manifest);
                assert!(!partial.exists());
                assert_eq!(fs::metadata(&checkpoint).unwrap().nlink(), 1);
                assert_eq!(fs::read(&checkpoint).unwrap(), before);
                drop(resumed);
                assert!(quiescent_reopen(|| Receiver::open_existing(&root, id, limits)).is_ok());
            } else {
                let refused = quiescent_reopen(|| Receiver::resume_existing(&root, id, limits))
                    .err()
                    .expect("mutating resume must refuse unsafe or mismatched evidence");
                match (fault, refused) {
                    (1, Error::Invalid(message)) => assert_eq!(
                        message,
                        "transfer cache has unsafe owner, permissions, or hard links"
                    ),
                    (2, Error::Integrity(message)) => {
                        assert_eq!(message, "retained transfer identity mismatch")
                    }
                    (_, error) => panic!("unexpected resume refusal: {error}"),
                }
                assert!(partial.exists());
                assert_eq!(fs::read(&checkpoint).unwrap(), before);
                assert_eq!(fs::read(&partial).unwrap(), before);
                if fault == 1 {
                    assert_eq!(fs::read(&extra).unwrap(), before);
                }
            }
        }
    }
}
