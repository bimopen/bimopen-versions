// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Versioned native-record snapshots. The native file format is evolving.
//! Unknown payloads remain exact bytes; this adapter never implies semantic
//! validation, permanent element identity, or compatibility with future codecs.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
pub mod adapter;
mod compare;
pub mod delta_merge;
pub mod impact;
pub mod merge;
mod msgpack;
mod msgpack_view;
#[cfg(all(feature = "native", not(target_family = "wasm")))]
pub mod rebase;
#[cfg(any(test, all(feature = "native", not(target_family = "wasm"))))]
mod rebase_decision;
#[cfg(all(feature = "native", not(target_family = "wasm")))]
mod rebase_driver;
#[cfg(all(feature = "native", not(target_family = "wasm")))]
pub mod rebase_edited;
#[cfg(any(test, all(feature = "native", not(target_family = "wasm"))))]
mod rebase_edited_decision;
pub mod reference_index;
pub mod references;
pub mod resolution;
pub mod scene_input;
mod validation;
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
    #[error("unsupported native 2027 table: {0:?}")]
    UnsupportedArchiveTable(String),
    #[error(
        "native archive requires database recovery before read-only import; close BIMopen and provide a clean, consistent copy"
    )]
    NativeArchiveNeedsRecovery,
    #[error("native storage: {0}")]
    Storage(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Core(#[from] bimv_core::Error),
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
        let mut validation = validation::RecordValidation::new(limits);
        for (key, value) in &self.records {
            validation.observe(key, value)?;
        }
        validation.finish().map(|_| ())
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
