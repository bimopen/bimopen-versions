// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use bimv_core::{Error, Result};
use std::{
    fs::{self, File},
    io::Read,
    path::Path,
};

pub(crate) fn check_private_directory(path: &Path, label: &str) -> Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_dir() {
        return Err(Error::Invalid(format!(
            "{label} must be a non-symlink directory"
        )));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(Error::Invalid(format!(
                "{label} permissions must be private"
            )));
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return Err(Error::Invalid(format!(
                "{label} reparse points are unsupported"
            )));
        }
    }
    Ok(())
}

pub(crate) fn read_regular(
    path: &Path,
    maximum: usize,
    label: &str,
    size_error: &'static str,
) -> Result<Vec<u8>> {
    let (mut file, count) = open_regular(path, maximum, label, size_error)?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(count)
        .map_err(|_| Error::Limit("regular input allocation"))?;
    bytes.resize(count, 0);
    file.read_exact(&mut bytes)?;
    if file.read(&mut [0u8; 1])? != 0 {
        return Err(Error::Invalid(format!(
            "{label} input changed while reading"
        )));
    }
    Ok(bytes)
}

pub(crate) fn open_regular(
    path: &Path,
    maximum: usize,
    label: &str,
    size_error: &'static str,
) -> Result<(File, usize)> {
    // Refuse known special files before opening: a FIFO must not block input
    // preparation. A later filesystem replacement is not a freshness guarantee.
    let before = fs::symlink_metadata(path)?;
    if !before.file_type().is_file() {
        return Err(Error::Invalid(format!(
            "{label} input must be a regular non-symlink file"
        )));
    }
    if before.len() > maximum as u64 {
        return Err(Error::Limit(size_error));
    }
    let file = File::open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() != before.len() {
        return Err(Error::Invalid(format!(
            "{label} input changed while opening"
        )));
    }
    let count =
        usize::try_from(metadata.len()).map_err(|_| Error::Limit("regular input address space"))?;
    if count > maximum {
        return Err(Error::Limit(size_error));
    }
    Ok((file, count))
}
