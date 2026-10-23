// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Versioned native-record snapshots. The native file format is evolving.
//! Unknown payloads remain exact bytes; this adapter never implies semantic
//! validation, permanent element identity, or compatibility with future codecs.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
mod compare;
pub mod merge;
mod msgpack;
#[cfg(all(feature = "native", not(target_family = "wasm")))]
pub mod workflow;
pub use compare::*;
#[cfg(all(feature = "native", not(target_family = "wasm")))]
pub mod native;
#[cfg(all(feature = "native", not(target_family = "wasm")))]
pub mod repository;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid adapter input: {0}")]
    Invalid(&'static str),
    #[error("adapter limit exceeded: {0}")]
    Limit(&'static str),
    #[error("unsupported native format version: {0}")]
    UnsupportedVersion(u32),
    #[error("native storage: {0}")]
    Storage(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Core(#[from] gitb_core::Error),
}
pub type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, Copy, Debug)]
pub struct AdapterLimits {
    pub max_records: usize,
    pub max_record_bytes: usize,
    pub max_total_bytes: usize,
    pub max_key_bytes: usize,
    pub max_file_bytes: u64,
}
impl Default for AdapterLimits {
    fn default() -> Self {
        Self {
            max_records: 1_000_000,
            max_record_bytes: 64 << 20,
            max_total_bytes: 512 << 20,
            max_key_bytes: 4096,
            max_file_bytes: 8 << 30,
        }
    }
}

/// Exact native namespace/key. Numeric element identifiers are local to a
/// document lineage and may be reused; they are not global object identities.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordKey {
    Meta(String),
    Element(#[serde(with = "decimal_id")] u64),
    Type(#[serde(with = "decimal_id")] u64),
    View(#[serde(with = "decimal_id")] u64),
    Blob(Vec<u8>),
    Family(#[serde(with = "decimal_id")] u64),
    Journal(#[serde(with = "decimal_id")] u64),
}
mod decimal_id {
    use serde::{Deserialize, Deserializer, Serializer};
    pub fn serialize<S: Serializer>(
        value: &u64,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&value.to_string())
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<u64, D::Error> {
        let value = String::deserialize(deserializer)?;
        value.parse().map_err(serde::de::Error::custom)
    }
}
impl RecordKey {
    #[cfg(all(feature = "native", not(target_family = "wasm")))]
    pub(crate) fn encode(&self) -> Vec<u8> {
        let (tag, bytes) = match self {
            Self::Meta(v) => (0, v.as_bytes().to_vec()),
            Self::Element(v) => (1, v.to_be_bytes().to_vec()),
            Self::Type(v) => (2, v.to_be_bytes().to_vec()),
            Self::View(v) => (3, v.to_be_bytes().to_vec()),
            Self::Blob(v) => (4, v.clone()),
            Self::Family(v) => (5, v.to_be_bytes().to_vec()),
            Self::Journal(v) => (6, v.to_be_bytes().to_vec()),
        };
        let mut key = vec![tag];
        key.extend(bytes);
        key
    }
    #[cfg(all(feature = "native", not(target_family = "wasm")))]
    pub(crate) fn decode(bytes: &[u8]) -> Result<Self> {
        let (&tag, payload) = bytes.split_first().ok_or(Error::Invalid("record key"))?;
        if tag == 0 {
            return Ok(Self::Meta(
                std::str::from_utf8(payload)
                    .map_err(|_| Error::Invalid("metadata key UTF-8"))?
                    .to_owned(),
            ));
        }
        if tag == 4 {
            return Ok(Self::Blob(payload.to_vec()));
        }
        let id = u64::from_be_bytes(
            payload
                .try_into()
                .map_err(|_| Error::Invalid("numeric record key"))?,
        );
        match tag {
            1 => Ok(Self::Element(id)),
            2 => Ok(Self::Type(id)),
            3 => Ok(Self::View(id)),
            5 => Ok(Self::Family(id)),
            6 => Ok(Self::Journal(id)),
            _ => Err(Error::Invalid("record key namespace")),
        }
    }
    pub(crate) fn key_len(&self) -> usize {
        match self {
            Self::Meta(v) => v.len(),
            Self::Blob(v) => v.len(),
            _ => 8,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NativeSnapshot {
    pub records: BTreeMap<RecordKey, Vec<u8>>,
}
impl NativeSnapshot {
    /// Check bounded envelope structure and preserve all raw fields. This does
    /// not validate model constraints, references, or editor behavior.
    pub fn validate(&self, limits: AdapterLimits) -> Result<()> {
        if self.records.len() > limits.max_records {
            return Err(Error::Limit("native record count"));
        }
        let mut total = 0usize;
        for (key, value) in &self.records {
            if key.key_len() > limits.max_key_bytes {
                return Err(Error::Limit("native record key bytes"));
            }
            if value.len() > limits.max_record_bytes {
                return Err(Error::Limit("native record bytes"));
            }
            total = total
                .checked_add(key.key_len())
                .and_then(|n| n.checked_add(value.len()))
                .ok_or(Error::Limit("native total bytes"))?;
            if total > limits.max_total_bytes {
                return Err(Error::Limit("native total bytes"));
            }
        }
        if self
            .records
            .get(&RecordKey::Meta("format".into()))
            .map(Vec::as_slice)
            != Some(b"bimopen")
        {
            return Err(Error::Invalid("native format marker"));
        }
        let version = self
            .records
            .get(&RecordKey::Meta("version".into()))
            .ok_or(Error::Invalid("missing native version"))?;
        let version = u32::from_le_bytes(
            version
                .as_slice()
                .try_into()
                .map_err(|_| Error::Invalid("native version encoding"))?,
        );
        if version != 2 {
            return Err(Error::UnsupportedVersion(version));
        }
        let header = self
            .records
            .get(&RecordKey::Meta("header".into()))
            .ok_or(Error::Invalid("missing native header"))?;
        msgpack::validate_map(header)?;
        let mut ids = BTreeSet::new();
        for (key, value) in &self.records {
            match key {
                RecordKey::Element(id) | RecordKey::Type(id) | RecordKey::View(id) => {
                    if !ids.insert(id) {
                        return Err(Error::Invalid("duplicate native element identity"));
                    }
                    check_element(value, *id)?;
                }
                RecordKey::Journal(id) if !value.is_empty() => {
                    check_element(value, *id)?;
                }
                RecordKey::Meta(name) if name == "journal_header" => {
                    msgpack::validate_map(value)?;
                }
                _ => {}
            }
        }
        Ok(())
    }
}
fn check_element(bytes: &[u8], expected: u64) -> Result<msgpack::Fields<'_>> {
    if bytes.first() != Some(&1) {
        return Err(Error::Invalid("native element schema"));
    }
    let fields = msgpack::inspect_map(&bytes[1..])?;
    if fields.id != Some(expected) {
        return Err(Error::Invalid("native element id disagrees with table key"));
    }
    Ok(fields)
}
