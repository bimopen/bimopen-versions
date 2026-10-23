// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Shared complete native-envelope validation without retaining payloads.
//!
//! Observations are provisional until finish. Callers provide unique canonical
//! keys: NativeSnapshot uses a map; repository traversal additionally checks
//! projection identities and strict core tree-key uniqueness.
use crate::{AdapterLimits, Error, RecordKey, Result, check_element, msgpack};
use std::collections::BTreeSet;

/// Private clean-state observation from complete validation or exact transitions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct CleanState {
    journal_records: usize,
    journal_headers: usize,
}
impl CleanState {
    #[cfg(all(feature = "native", not(target_family = "wasm")))]
    pub fn is_clean(self) -> bool {
        self.journal_records == 0 && self.journal_headers == 0
    }
    pub fn transition(&mut self, key: &RecordKey, before: bool, after: bool) -> Result<()> {
        let count = match key {
            RecordKey::Journal(_) => &mut self.journal_records,
            RecordKey::Meta(name) if name == "journal_header" => &mut self.journal_headers,
            _ => return Ok(()),
        };
        if before {
            *count = count
                .checked_sub(1)
                .ok_or(Error::Invalid("native clean-state underflow"))?;
        }
        if after {
            *count = count
                .checked_add(1)
                .ok_or(Error::Limit("native clean-state count"))?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ValidatedCounts {
    pub records: usize,
    pub bytes: usize,
    pub max_key_bytes: usize,
    pub max_record_bytes: usize,
    pub clean: CleanState,
}

pub(crate) struct RecordValidation {
    limits: AdapterLimits,
    counts: ValidatedCounts,
    saved_ids: BTreeSet<u64>,
    format: Option<bool>,
    version: Option<Result<u32>>,
    header: Option<Result<()>>,
    payload_failure: Option<Error>,
}
impl RecordValidation {
    pub fn new(limits: AdapterLimits) -> Self {
        Self {
            limits,
            counts: ValidatedCounts::default(),
            saved_ids: BTreeSet::new(),
            format: None,
            version: None,
            header: None,
            payload_failure: None,
        }
    }
    fn next_counts(&self, key_bytes: usize, value_bytes: usize) -> Result<ValidatedCounts> {
        let records = self
            .counts
            .records
            .checked_add(1)
            .ok_or(Error::Limit("native record count"))?;
        if records > self.limits.max_records {
            return Err(Error::Limit("native record count"));
        }
        if key_bytes > self.limits.max_key_bytes {
            return Err(Error::Limit("native record key bytes"));
        }
        if value_bytes > self.limits.max_record_bytes {
            return Err(Error::Limit("native record bytes"));
        }
        let bytes = self
            .counts
            .bytes
            .checked_add(key_bytes)
            .and_then(|n| n.checked_add(value_bytes))
            .ok_or(Error::Limit("native total bytes"))?;
        if bytes > self.limits.max_total_bytes {
            return Err(Error::Limit("native total bytes"));
        }
        Ok(ValidatedCounts {
            records,
            bytes,
            max_key_bytes: self.counts.max_key_bytes.max(key_bytes),
            max_record_bytes: self.counts.max_record_bytes.max(value_bytes),
            clean: self.counts.clean,
        })
    }
    /// Native traversal checks raw lengths before key decoding/copying. This
    /// preflight does not advance provisional counts or validate a key/payload.
    #[cfg(all(feature = "native", not(target_family = "wasm")))]
    pub fn preflight(&self, key_bytes: usize, value_bytes: usize) -> Result<()> {
        self.next_counts(key_bytes, value_bytes).map(|_| ())
    }
    /// Check raw quotas before parsing or retaining any identity. Retain only
    /// the first payload error so format/version/header diagnostics take their
    /// established precedence even in unrelated content-ID traversal order.
    pub fn observe(&mut self, key: &RecordKey, value: &[u8]) -> Result<()> {
        self.counts = self.next_counts(key.key_len(), value.len())?;
        self.counts.clean.transition(key, false, true)?;
        match key {
            RecordKey::Meta(name) if name == "format" => {
                if self.format.replace(value == b"bimopen").is_some() {
                    return Err(Error::Invalid("duplicate native metadata"));
                }
            }
            RecordKey::Meta(name) if name == "version" => {
                let version = value
                    .try_into()
                    .map(u32::from_le_bytes)
                    .map_err(|_| Error::Invalid("native version encoding"));
                if self.version.replace(version).is_some() {
                    return Err(Error::Invalid("duplicate native metadata"));
                }
            }
            RecordKey::Meta(name) if name == "header" => {
                if self.header.replace(msgpack::validate_map(value)).is_some() {
                    return Err(Error::Invalid("duplicate native metadata"));
                }
            }
            _ if self.payload_failure.is_none() => {
                let result = match key {
                    RecordKey::Element(id) | RecordKey::Type(id) | RecordKey::View(id) => {
                        if !self.saved_ids.insert(*id) {
                            Err(Error::Invalid("duplicate native element identity"))
                        } else {
                            check_element(value, *id).map(|_| ())
                        }
                    }
                    RecordKey::Journal(id) if !value.is_empty() => {
                        check_element(value, *id).map(|_| ())
                    }
                    RecordKey::Meta(name) if name == "journal_header" => {
                        msgpack::validate_map(value)
                    }
                    _ => Ok(()),
                };
                self.payload_failure = result.err();
            }
            _ => {}
        }
        Ok(())
    }
    /// Complete traversal must succeed before calling this. No public summary
    /// or record prefix can substitute for the caller's complete validation.
    pub fn finish(self) -> Result<ValidatedCounts> {
        if self.format != Some(true) {
            return Err(Error::Invalid("native format marker"));
        }
        let version = self
            .version
            .ok_or(Error::Invalid("missing native version"))??;
        if version != 2 {
            return Err(Error::UnsupportedVersion(version));
        }
        self.header
            .ok_or(Error::Invalid("missing native header"))??;
        if let Some(error) = self.payload_failure {
            return Err(error);
        }
        Ok(self.counts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn element(id: u64) -> Vec<u8> {
        let mut bytes = vec![1, 0x81, 0xa2, b'i', b'd', 0xcf];
        bytes.extend(id.to_be_bytes());
        bytes
    }
    fn fixture() -> Vec<(RecordKey, Vec<u8>)> {
        vec![
            (RecordKey::Meta("format".into()), b"bimopen".to_vec()),
            (
                RecordKey::Meta("version".into()),
                2u32.to_le_bytes().to_vec(),
            ),
            (RecordKey::Meta("header".into()), vec![0x80]),
            (RecordKey::Meta("journal_header".into()), vec![0x80]),
            (RecordKey::Meta(String::new()), vec![255, 0xc1]),
            (RecordKey::Element(1), element(1)),
            (RecordKey::Type(2), element(2)),
            (RecordKey::View(u64::MAX), element(u64::MAX)),
            (RecordKey::Journal(1), vec![]),
            (RecordKey::Journal(2), element(2)),
            (RecordKey::Blob(vec![]), vec![]),
            (RecordKey::Family(1), vec![255, 0xc1]),
        ]
    }
    fn shuffled_order(round: u64, length: usize) -> Vec<usize> {
        let mut state = round + 1;
        let mut order: Vec<_> = (0..length).collect();
        for i in (1..length).rev() {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
            order.swap(i, (state % (i + 1) as u64) as usize);
        }
        order
    }
    fn run(rows: &[(RecordKey, Vec<u8>)], round: u64) -> Result<ValidatedCounts> {
        let mut validation = RecordValidation::new(AdapterLimits::default());
        for i in shuffled_order(round, rows.len()) {
            validation.observe(&rows[i].0, &rows[i].1)?;
        }
        validation.finish()
    }
    #[test]
    fn complete_summary_is_independent_of_record_order_and_keeps_empty_opaque_rows() {
        let rows = fixture();
        let expected = ValidatedCounts {
            records: rows.len(),
            bytes: rows
                .iter()
                .map(|(key, value)| key.key_len() + value.len())
                .sum(),
            max_key_bytes: rows.iter().map(|(key, _)| key.key_len()).max().unwrap(),
            max_record_bytes: rows.iter().map(|(_, value)| value.len()).max().unwrap(),
            clean: CleanState {
                journal_records: 2,
                journal_headers: 1,
            },
        };
        for round in 0..64 {
            assert_eq!(run(&rows, round).unwrap(), expected);
        }
    }
    #[test]
    fn unsupported_version_precedes_bad_header_and_payload_in_every_order() {
        let mut rows = fixture();
        rows[1].1 = 3u32.to_le_bytes().to_vec();
        rows[2].1 = vec![0xc1];
        rows[5].1 = vec![0xff];
        for round in 0..64 {
            assert!(matches!(
                run(&rows, round),
                Err(Error::UnsupportedVersion(3))
            ));
        }
        rows[0].1 = b"foreign".to_vec();
        for round in 0..64 {
            assert!(matches!(
                run(&rows, round),
                Err(Error::Invalid("native format marker"))
            ));
        }
    }
    #[test]
    fn quota_failure_precedes_deferred_native_errors_without_a_summary() {
        let mut rows = fixture();
        rows[5].1 = vec![0xff];
        let limits = AdapterLimits {
            max_records: rows.len() - 1,
            ..AdapterLimits::default()
        };
        for round in 0..64 {
            let mut validation = RecordValidation::new(limits);
            let result = shuffled_order(round, rows.len())
                .into_iter()
                .try_for_each(|i| validation.observe(&rows[i].0, &rows[i].1));
            assert!(matches!(result, Err(Error::Limit("native record count"))));
        }
    }
}
