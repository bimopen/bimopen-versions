// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::{DirectoryEntry, DirectoryTarget, ProjectDirectory};
use crate::{
    ContentId, Error, Result,
    codec::{Reader, put_bytes},
};

const EXPERIMENTAL_PREFIX: &[u8] = b"BIMV-PROJECT-DIRECTORY-EXPERIMENT\x01";
const ENTRY_OVERHEAD: usize = 8 + 8 + 1 + 32;

/// Resource limits for one experimental encoded directory.
#[derive(Clone, Copy, Debug)]
pub struct DirectoryEncodingLimits {
    pub max_entries: usize,
    pub max_name_bytes: usize,
    pub max_encoded_bytes: usize,
}

impl ProjectDirectory {
    /// Encode a standalone experimental directory object. The repository
    /// does not accept this encoding as a persisted revision object.
    pub fn encode_experimental(&self, limits: DirectoryEncodingLimits) -> Result<Vec<u8>> {
        self.encode_with_prefix(limits, EXPERIMENTAL_PREFIX)
    }

    pub(super) fn encode_with_prefix(
        &self,
        limits: DirectoryEncodingLimits,
        prefix: &[u8],
    ) -> Result<Vec<u8>> {
        let count = u32::try_from(self.entries.len())
            .ok()
            .filter(|&count| count as usize <= limits.max_entries)
            .ok_or(Error::Limit("project directory entries"))?;
        let mut size = prefix.len() + 4;
        let mut name_bytes = 0usize;
        for entry in &self.entries {
            name_bytes = add_name_bytes(name_bytes, entry.name.len(), entry.key.len(), limits)?;
            size = size
                .checked_add(ENTRY_OVERHEAD)
                .and_then(|size| size.checked_add(entry.name.len()))
                .and_then(|size| size.checked_add(entry.key.len()))
                .ok_or(Error::Limit("project directory encoded bytes"))?;
        }
        if size > limits.max_encoded_bytes {
            return Err(Error::Limit("project directory encoded bytes"));
        }
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(size)
            .map_err(|_| Error::Limit("project directory encoded allocation"))?;
        bytes.extend_from_slice(prefix);
        bytes.extend_from_slice(&count.to_be_bytes());
        for entry in &self.entries {
            put_bytes(&mut bytes, entry.name.as_bytes());
            put_bytes(&mut bytes, entry.key.as_bytes());
            let (kind, id) = match entry.target {
                DirectoryTarget::Directory(id) => (0, id),
                DirectoryTarget::Artifact(id) => (1, id),
            };
            bytes.push(kind);
            bytes.extend_from_slice(id.as_bytes());
        }
        Ok(bytes)
    }

    /// Decode an experimental object with strictly increasing keys and no
    /// trailing bytes. The caller still validates the portable name policy.
    pub fn decode_experimental(bytes: &[u8], limits: DirectoryEncodingLimits) -> Result<Self> {
        Self::decode_with_prefix(bytes, limits, EXPERIMENTAL_PREFIX)
    }

    pub(super) fn decode_with_prefix(
        bytes: &[u8],
        limits: DirectoryEncodingLimits,
        prefix: &[u8],
    ) -> Result<Self> {
        if bytes.len() > limits.max_encoded_bytes {
            return Err(Error::Limit("project directory encoded bytes"));
        }
        let mut reader = Reader::with_prefix(bytes, prefix)?;
        let count = u32::from_be_bytes(reader.array()?) as usize;
        if count > limits.max_entries {
            return Err(Error::Limit("project directory entries"));
        }
        if count > (bytes.len() - prefix.len() - 4) / ENTRY_OVERHEAD {
            return Err(Error::Integrity("truncated project directory".into()));
        }
        let mut entries: Vec<DirectoryEntry> = Vec::new();
        entries
            .try_reserve_exact(count)
            .map_err(|_| Error::Limit("project directory entry allocation"))?;
        let mut name_bytes = 0;
        for _ in 0..count {
            let name = text(reader.bytes(limits.max_name_bytes - name_bytes)?)?;
            let key = text(reader.bytes(limits.max_name_bytes - name_bytes - name.len())?)?;
            name_bytes = add_name_bytes(name_bytes, name.len(), key.len(), limits)?;
            if entries.last().is_some_and(|entry| entry.key() >= key) {
                return Err(Error::Integrity(
                    "unordered or duplicate project directory key".into(),
                ));
            }
            let kind = reader.array::<1>()?[0];
            let id = ContentId::from_bytes(reader.array()?);
            let target = match kind {
                0 => DirectoryTarget::Directory(id),
                1 => DirectoryTarget::Artifact(id),
                _ => {
                    return Err(Error::Integrity(
                        "unknown project directory target kind".into(),
                    ));
                }
            };
            entries.push(DirectoryEntry::new(name.into(), key.into(), target)?);
        }
        reader.finish()?;
        Ok(Self { entries })
    }
}

fn add_name_bytes(
    total: usize,
    name: usize,
    key: usize,
    limits: DirectoryEncodingLimits,
) -> Result<usize> {
    total
        .checked_add(name)
        .and_then(|total| total.checked_add(key))
        .filter(|&total| total <= limits.max_name_bytes)
        .ok_or(Error::Limit("project directory name bytes"))
}

fn text(bytes: &[u8]) -> Result<&str> {
    std::str::from_utf8(bytes)
        .map_err(|_| Error::Integrity("project directory names require UTF-8".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_order_kinds_size_and_exact_round_trip() {
        let limits = DirectoryEncodingLimits {
            max_entries: 2,
            max_name_bytes: 64,
            max_encoded_bytes: 256,
        };
        let id = ContentId::from_bytes([7; 32]);
        let entry =
            |key: &str, target| DirectoryEntry::new(key.into(), key.into(), target).unwrap();
        let directory = ProjectDirectory::new(
            vec![
                entry("b", DirectoryTarget::Artifact(id)),
                entry("a", DirectoryTarget::Directory(id)),
            ],
            2,
            64,
        )
        .unwrap();
        let encoded = directory.encode_experimental(limits).unwrap();
        assert_eq!(
            ProjectDirectory::decode_experimental(&encoded, limits).unwrap(),
            directory
        );
        let prefix = EXPERIMENTAL_PREFIX.len() + 4;
        let width = ENTRY_OVERHEAD + 2;
        let mut corrupted = encoded.clone();
        corrupted[prefix..prefix + width].copy_from_slice(&encoded[prefix + width..]);
        assert!(ProjectDirectory::decode_experimental(&corrupted, limits).is_err());
        let mut corrupted = encoded.clone();
        corrupted[prefix + 18] = 2;
        assert!(ProjectDirectory::decode_experimental(&corrupted, limits).is_err());
        assert!(
            ProjectDirectory::decode_experimental(&encoded[..encoded.len() - 1], limits).is_err()
        );
        let tight = DirectoryEncodingLimits {
            max_encoded_bytes: encoded.len() - 1,
            ..limits
        };
        assert!(ProjectDirectory::decode_experimental(&encoded, tight).is_err());
        assert!(directory.encode_experimental(tight).is_err());
    }
}
