// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Canonical streaming capture of typed native mutations.
//!
//! This codec is not a commit, independent floor, authorization or recovery
//! engine. Table existence and sequential preimage semantics are the native
//! recorder/recovery layer's responsibility, not this framing codec. Decoder callbacks receive provisional events: stage them privately
//! and apply nothing until the complete trailer and EOF have been verified.
use crate::{ContentId, Error, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};

const MAGIC: &[u8; 8] = b"GBDEL\x01\0\0";
const DOMAIN: &[u8] = b"gitb/storage-delta/v1\0";
const FOOTER_BYTES: u64 = 65; // tag, four u64 fields, SHA256 trailer
const MAX_TABLE_BYTES: usize = 128;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyEncoding {
    Utf8,
    Binary,
}
impl KeyEncoding {
    fn tag(self) -> u8 {
        match self {
            Self::Utf8 => 0,
            Self::Binary => 1,
        }
    }
    fn decode(tag: u8) -> Result<Self> {
        match tag {
            0 => Ok(Self::Utf8),
            1 => Ok(Self::Binary),
            _ => Err(Error::Integrity("unknown mutation key encoding".into())),
        }
    }
    fn validate(self, key: &[u8]) -> Result<()> {
        if self == Self::Utf8 && std::str::from_utf8(key).is_err() {
            return Err(Error::Integrity("mutation key is not UTF-8".into()));
        }
        Ok(())
    }
}
#[derive(Clone, Copy, Debug)]
pub struct MutationLimits {
    pub max_records: u64,
    pub max_key_bytes: usize,
    pub max_value_bytes: usize,
    /// Complete stream bytes, including framing, counters and checksum.
    pub max_bytes: u64,
}
impl Default for MutationLimits {
    fn default() -> Self {
        Self {
            max_records: 50_000_000,
            max_key_bytes: 4096,
            max_value_bytes: 16 * 1024 * 1024 + 4,
            max_bytes: 8 * 1024 * 1024 * 1024,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event<'a> {
    CreateTable {
        table: &'a str,
        key: KeyEncoding,
    },
    Set {
        table: &'a str,
        key_encoding: KeyEncoding,
        key: &'a [u8],
        before: Option<&'a [u8]>,
        after: Option<&'a [u8]>,
    },
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeltaReport {
    pub digest: ContentId,
    pub records: u64,
    pub bytes: u64,
    pub creates: u64,
    pub sets: u64,
}
fn valid_table(table: &str) -> Result<()> {
    if table.is_empty()
        || table.len() > MAX_TABLE_BYTES
        || !table
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-./".contains(&byte))
        || table
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Err(Error::Integrity(
            "invalid portable mutation table name".into(),
        ));
    }
    Ok(())
}
fn add(left: u64, right: u64) -> Result<u64> {
    left.checked_add(right)
        .ok_or(Error::Limit("mutation stream bytes"))
}
fn option_size(value: Option<&[u8]>, limits: MutationLimits) -> Result<u64> {
    if let Some(value) = value {
        if value.len() > limits.max_value_bytes {
            return Err(Error::Limit("mutation value bytes"));
        }
        add(9, value.len() as u64)
    } else {
        Ok(1)
    }
}
fn event_size(event: Event<'_>, limits: MutationLimits) -> Result<u64> {
    let (table, key_encoding) = match event {
        Event::CreateTable { table, key } => (table, key),
        Event::Set {
            table,
            key_encoding,
            ..
        } => (table, key_encoding),
    };
    valid_table(table)?;
    let mut bytes = add(4, table.len() as u64)?; // event, table length, encoding
    if let Event::Set {
        key, before, after, ..
    } = event
    {
        if key.len() > limits.max_key_bytes || u32::try_from(key.len()).is_err() {
            return Err(Error::Limit("mutation key bytes"));
        }
        key_encoding.validate(key)?;
        bytes = add(bytes, add(4, key.len() as u64)?)?;
        bytes = add(bytes, option_size(before, limits)?)?;
        bytes = add(bytes, option_size(after, limits)?)?;
    }
    Ok(bytes)
}

pub struct Encoder<W: Write> {
    writer: W,
    hash: Sha256,
    limits: MutationLimits,
    records: u64,
    creates: u64,
    sets: u64,
    bytes: u64,
    poisoned: bool,
}
impl<W: Write> Encoder<W> {
    pub fn new(mut writer: W, limits: MutationLimits) -> Result<Self> {
        if add(MAGIC.len() as u64, FOOTER_BYTES)? > limits.max_bytes {
            return Err(Error::Limit("mutation stream bytes"));
        }
        writer.write_all(MAGIC)?;
        let mut hash = Sha256::new();
        hash.update(DOMAIN);
        hash.update(MAGIC);
        Ok(Self {
            writer,
            hash,
            limits,
            records: 0,
            creates: 0,
            sets: 0,
            bytes: MAGIC.len() as u64,
            poisoned: false,
        })
    }
    pub fn is_poisoned(&self) -> bool {
        self.poisoned
    }
    fn write(&mut self, bytes: &[u8]) -> Result<()> {
        self.writer.write_all(bytes)?;
        self.hash.update(bytes);
        self.bytes += bytes.len() as u64; // Full frame size was checked first.
        Ok(())
    }
    fn option(&mut self, value: Option<&[u8]>) -> Result<()> {
        if let Some(value) = value {
            self.write(&[1])?;
            self.write(&(value.len() as u64).to_be_bytes())?;
            self.write(value)
        } else {
            self.write(&[0])
        }
    }
    pub fn append_create(&mut self, table: &str, key: KeyEncoding) -> Result<()> {
        self.append(&Event::CreateTable { table, key })
    }
    pub fn append_set(
        &mut self,
        table: &str,
        key_encoding: KeyEncoding,
        key: &[u8],
        before: Option<&[u8]>,
        after: Option<&[u8]>,
    ) -> Result<()> {
        self.append(&Event::Set {
            table,
            key_encoding,
            key,
            before,
            after,
        })
    }
    /// A failed append permanently poisons this encoder, even when validation
    /// prevented any output. Partial I/O can never be finished as a valid log.
    pub fn append(&mut self, event: &Event<'_>) -> Result<()> {
        if self.poisoned {
            return Err(Error::Integrity("mutation encoder is poisoned".into()));
        }
        let result = self.append_inner(*event);
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }
    fn append_inner(&mut self, event: Event<'_>) -> Result<()> {
        let frame_bytes = event_size(event, self.limits)?;
        let records = self
            .records
            .checked_add(1)
            .ok_or(Error::Limit("mutation records"))?;
        if records > self.limits.max_records {
            return Err(Error::Limit("mutation records"));
        }
        if add(add(self.bytes, frame_bytes)?, FOOTER_BYTES)? > self.limits.max_bytes {
            return Err(Error::Limit("mutation stream bytes"));
        }
        let (tag, table, encoding) = match event {
            Event::CreateTable { table, key } => (1, table, key),
            Event::Set {
                table,
                key_encoding,
                ..
            } => (2, table, key_encoding),
        };
        self.write(&[tag])?;
        self.write(&(table.len() as u16).to_be_bytes())?;
        self.write(table.as_bytes())?;
        self.write(&[encoding.tag()])?;
        if let Event::Set {
            key, before, after, ..
        } = event
        {
            self.write(&(key.len() as u32).to_be_bytes())?;
            self.write(key)?;
            self.option(before)?;
            self.option(after)?;
            self.sets += 1;
        } else {
            self.creates += 1;
        }
        self.records = records;
        Ok(())
    }
    /// Return the writer without flushing or syncing it. The owning native
    /// transaction controls spool durability and must not confuse this digest
    /// with an independently durable commit floor.
    pub fn finish(mut self) -> Result<(W, DeltaReport)> {
        if self.poisoned {
            return Err(Error::Integrity("mutation encoder is poisoned".into()));
        }
        let total = add(self.bytes, FOOTER_BYTES)?;
        self.write(&[0])?;
        for count in [self.records, self.creates, self.sets, total] {
            self.write(&count.to_be_bytes())?;
        }
        let digest = ContentId::from_bytes(self.hash.finalize().into());
        self.writer.write_all(digest.as_bytes())?;
        Ok((
            self.writer,
            DeltaReport {
                digest,
                records: self.records,
                bytes: total,
                creates: self.creates,
                sets: self.sets,
            },
        ))
    }
}

struct Decoder<R> {
    reader: R,
    hash: Sha256,
    limits: MutationLimits,
    bytes: u64,
}
impl<R: Read> Decoder<R> {
    fn budget(&self, count: u64, reserve: u64) -> Result<()> {
        if add(add(self.bytes, count)?, reserve)? > self.limits.max_bytes {
            return Err(Error::Limit("mutation stream bytes"));
        }
        Ok(())
    }
    fn hashed(&mut self, bytes: &mut [u8], reserve: u64) -> Result<()> {
        self.budget(bytes.len() as u64, reserve)?;
        self.reader.read_exact(bytes)?;
        self.hash.update(&*bytes);
        self.bytes += bytes.len() as u64;
        Ok(())
    }
    fn array<const N: usize>(&mut self, reserve: u64) -> Result<[u8; N]> {
        let mut bytes = [0; N];
        self.hashed(&mut bytes, reserve)?;
        Ok(bytes)
    }
    fn field(&mut self, length: u64, maximum: usize) -> Result<Vec<u8>> {
        if length > maximum as u64 {
            return Err(Error::Limit("mutation field bytes"));
        }
        self.budget(length, FOOTER_BYTES)?;
        let length =
            usize::try_from(length).map_err(|_| Error::Limit("mutation field address space"))?;
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(length)
            .map_err(|_| Error::Limit("mutation field allocation"))?;
        bytes.resize(length, 0);
        self.hashed(&mut bytes, FOOTER_BYTES)?;
        Ok(bytes)
    }
    fn option(&mut self) -> Result<Option<Vec<u8>>> {
        match self.array::<1>(FOOTER_BYTES)?[0] {
            0 => Ok(None),
            1 => {
                let length = u64::from_be_bytes(self.array(FOOTER_BYTES)?);
                self.field(length, self.limits.max_value_bytes).map(Some)
            }
            _ => Err(Error::Integrity("invalid mutation option tag".into())),
        }
    }
}
/// Events are provisional until this function returns a verified report. The
/// visitor must stage privately; a later checksum, EOF or read failure can
/// invalidate every earlier callback. One bounded key/before/after pair is held
/// at a time; this codec imposes no total process-memory or I/O deadline bound.
pub fn decode<R: Read>(
    reader: R,
    limits: MutationLimits,
    mut visitor: impl for<'a> FnMut(Event<'a>) -> Result<()>,
) -> Result<DeltaReport> {
    let mut hash = Sha256::new();
    hash.update(DOMAIN);
    let mut decoder = Decoder {
        reader,
        hash,
        limits,
        bytes: 0,
    };
    if decoder.array::<8>(FOOTER_BYTES)? != *MAGIC {
        return Err(Error::Integrity("unknown mutation stream profile".into()));
    }
    let (mut records, mut creates, mut sets) = (0u64, 0u64, 0u64);
    loop {
        let tag = decoder.array::<1>(FOOTER_BYTES - 1)?[0];
        if tag == 0 {
            let expected_records = u64::from_be_bytes(decoder.array::<8>(32)?);
            let expected_creates = u64::from_be_bytes(decoder.array::<8>(32)?);
            let expected_sets = u64::from_be_bytes(decoder.array::<8>(32)?);
            let expected_bytes = u64::from_be_bytes(decoder.array::<8>(32)?);
            let bytes = add(decoder.bytes, 32)?;
            if (
                expected_records,
                expected_creates,
                expected_sets,
                expected_bytes,
            ) != (records, creates, sets, bytes)
            {
                return Err(Error::Integrity(
                    "mutation trailer counters mismatch".into(),
                ));
            }
            decoder.budget(32, 0)?;
            let mut trailer = [0; 32];
            decoder.reader.read_exact(&mut trailer)?;
            let digest = ContentId::from_bytes(decoder.hash.finalize().into());
            if trailer != *digest.as_bytes() {
                return Err(Error::Integrity("mutation stream checksum mismatch".into()));
            }
            let mut extra = [0];
            if decoder.reader.read(&mut extra)? != 0 {
                return Err(Error::Integrity("trailing mutation stream bytes".into()));
            }
            return Ok(DeltaReport {
                digest,
                records,
                bytes,
                creates,
                sets,
            });
        }
        if tag != 1 && tag != 2 {
            return Err(Error::Integrity("unknown mutation record tag".into()));
        }
        records = records
            .checked_add(1)
            .ok_or(Error::Limit("mutation records"))?;
        if records > limits.max_records {
            return Err(Error::Limit("mutation records"));
        }
        let table_length = u16::from_be_bytes(decoder.array(FOOTER_BYTES)?) as usize;
        if table_length == 0 || table_length > MAX_TABLE_BYTES {
            return Err(Error::Integrity("invalid mutation table length".into()));
        }
        let mut table = [0; MAX_TABLE_BYTES];
        decoder.hashed(&mut table[..table_length], FOOTER_BYTES)?;
        let table = std::str::from_utf8(&table[..table_length])
            .map_err(|_| Error::Integrity("mutation table is not UTF-8".into()))?;
        valid_table(table)?;
        let key_encoding = KeyEncoding::decode(decoder.array::<1>(FOOTER_BYTES)?[0])?;
        if tag == 1 {
            creates += 1;
            visitor(Event::CreateTable {
                table,
                key: key_encoding,
            })?;
        } else {
            let key_length = u32::from_be_bytes(decoder.array(FOOTER_BYTES)?) as u64;
            let key = decoder.field(key_length, limits.max_key_bytes)?;
            key_encoding.validate(&key)?;
            let before = decoder.option()?;
            let after = decoder.option()?;
            sets += 1;
            visitor(Event::Set {
                table,
                key_encoding,
                key: &key,
                before: before.as_deref(),
                after: after.as_deref(),
            })?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        cell::Cell,
        io::{self, Cursor},
        rc::Rc,
    };

    fn vector() -> (Vec<u8>, DeltaReport) {
        let mut encoder = Encoder::new(Vec::new(), MutationLimits::default()).unwrap();
        encoder.append_create("t", KeyEncoding::Binary).unwrap();
        encoder
            .append_set("t", KeyEncoding::Binary, b"k", None, Some(b""))
            .unwrap();
        encoder.finish().unwrap()
    }
    fn rehash(bytes: &mut [u8]) {
        let end = bytes.len() - 32;
        let mut hash = Sha256::new();
        hash.update(DOMAIN);
        hash.update(&bytes[..end]);
        bytes[end..].copy_from_slice(&hash.finalize());
    }
    #[test]
    fn independent_known_answer_and_exact_byte_budget() {
        let (bytes, report) = vector();
        assert_eq!(report.bytes, 98);
        assert_eq!((report.records, report.creates, report.sets), (2, 1, 1));
        assert_eq!(
            report.digest.to_string(),
            "f00135ef5cea8cce70a4b91bcfc2e5c00364f232f26ed7754a60cd8239258aa7"
        );
        assert_eq!(
            hex::encode(&bytes[..bytes.len() - 32]),
            "474244454c01000001000174010200017401000000016b00010000000000000000000000000000000002000000000000000100000000000000010000000000000062"
        );
        let limits = MutationLimits {
            max_bytes: report.bytes,
            ..MutationLimits::default()
        };
        assert_eq!(
            decode(bytes.as_slice(), limits, |_| Ok(())).unwrap(),
            report
        );
        let mut encoder = Encoder::new(Vec::new(), limits).unwrap();
        encoder.append_create("t", KeyEncoding::Binary).unwrap();
        encoder
            .append_set("t", KeyEncoding::Binary, b"k", None, Some(b""))
            .unwrap();
        assert_eq!(encoder.finish().unwrap().0, bytes);
        let tighter = MutationLimits {
            max_bytes: report.bytes - 1,
            ..limits
        };
        assert!(decode(bytes.as_slice(), tighter, |_| Ok(())).is_err());
        let mut encoder = Encoder::new(Vec::new(), tighter).unwrap();
        encoder.append_create("t", KeyEncoding::Binary).unwrap();
        assert!(
            encoder
                .append_set("t", KeyEncoding::Binary, b"k", None, Some(b""))
                .is_err()
        );
        assert!(encoder.finish().is_err());
    }
    #[test]
    fn ordered_repeated_keys_preserve_absent_empty_and_raw_values() {
        let mut encoder = Encoder::new(Vec::new(), MutationLimits::default()).unwrap();
        encoder
            .append_create("future/table_7", KeyEncoding::Binary)
            .unwrap();
        encoder
            .append_set(
                "future/table_7",
                KeyEncoding::Binary,
                &[0xff],
                None,
                Some(b"first"),
            )
            .unwrap();
        encoder
            .append_set(
                "future/table_7",
                KeyEncoding::Binary,
                &[0xff],
                Some(b"first"),
                Some(b""),
            )
            .unwrap();
        encoder
            .append_set(
                "future/table_7",
                KeyEncoding::Binary,
                &[0xff],
                Some(b""),
                None,
            )
            .unwrap();
        encoder
            .append_set("future/table_7", KeyEncoding::Binary, &[0xff], None, None)
            .unwrap();
        encoder
            .append_create("metadata", KeyEncoding::Utf8)
            .unwrap();
        encoder
            .append_set(
                "metadata",
                KeyEncoding::Utf8,
                "é".as_bytes(),
                None,
                Some(&[0, 255]),
            )
            .unwrap();
        let (bytes, expected) = encoder.finish().unwrap();
        let mut sets = Vec::new();
        let mut creates = Vec::new();
        let actual = decode(Cursor::new(bytes), MutationLimits::default(), |event| {
            match event {
                Event::CreateTable { table, key } => creates.push((table.to_owned(), key)),
                Event::Set {
                    table,
                    key_encoding,
                    key,
                    before,
                    after,
                } => sets.push((
                    table.to_owned(),
                    key_encoding,
                    key.to_vec(),
                    before.map(<[u8]>::to_vec),
                    after.map(<[u8]>::to_vec),
                )),
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(actual, expected);
        assert_eq!(creates.len(), 2);
        assert_eq!(sets.len(), 5);
        assert_eq!(
            (sets[0].3.as_deref(), sets[0].4.as_deref()),
            (None, Some(b"first".as_slice()))
        );
        assert_eq!(
            (sets[1].3.as_deref(), sets[1].4.as_deref()),
            (Some(b"first".as_slice()), Some(b"".as_slice()))
        );
        assert_eq!(
            (sets[2].3.as_deref(), sets[2].4.as_deref()),
            (Some(b"".as_slice()), None)
        );
        assert_eq!((sets[3].3.as_deref(), sets[3].4.as_deref()), (None, None));
        assert_eq!(sets[4].2, "é".as_bytes());
        assert_eq!(sets[4].4.as_deref(), Some([0, 255].as_slice()));
    }
    #[test]
    fn empty_stream_is_canonical_and_zero_record_limit_is_meaningful() {
        let limits = MutationLimits {
            max_records: 0,
            max_bytes: 73,
            ..MutationLimits::default()
        };
        let (bytes, report) = Encoder::new(Vec::new(), limits).unwrap().finish().unwrap();
        assert_eq!(report.bytes, 73);
        assert_eq!(report.records, 0);
        assert_eq!(
            decode(bytes.as_slice(), limits, |_| panic!("empty stream")).unwrap(),
            report
        );
        assert!(
            Encoder::new(
                Vec::new(),
                MutationLimits {
                    max_bytes: 72,
                    ..limits
                }
            )
            .is_err()
        );
        let mut encoder = Encoder::new(Vec::new(), limits).unwrap();
        assert!(encoder.append_create("table", KeyEncoding::Binary).is_err());
        assert!(encoder.finish().is_err());
    }
    #[test]
    fn truncation_at_every_boundary_and_trailing_bytes_never_verify() {
        let (bytes, _) = vector();
        for length in 0..bytes.len() {
            assert!(
                decode(&bytes[..length], MutationLimits::default(), |_| Ok(())).is_err(),
                "length {length}"
            );
        }
        let mut extra = bytes.clone();
        extra.push(0);
        assert!(decode(extra.as_slice(), MutationLimits::default(), |_| Ok(())).is_err());
        let mut corrupted = bytes;
        corrupted[20] ^= 1;
        assert!(decode(corrupted.as_slice(), MutationLimits::default(), |_| Ok(())).is_err());
    }
    #[test]
    fn coherent_unknown_frames_bad_names_and_noncanonical_counters_fail() {
        let (bytes, _) = vector();
        let footer = bytes.len() - FOOTER_BYTES as usize;
        for offset in [
            5usize,
            8,
            10,
            11,
            12,
            23,
            footer,
            footer + 8,
            footer + 16,
            footer + 24,
            footer + 32,
        ] {
            let mut bad = bytes.clone();
            bad[offset] = match offset {
                5 => 2,
                8 => 9,
                10 => 0,
                11 => b' ',
                12 => 2,
                23 => 2,
                n if n == footer => 9,
                _ => bad[offset] ^ 1,
            };
            rehash(&mut bad);
            assert!(
                decode(bad.as_slice(), MutationLimits::default(), |_| Ok(())).is_err(),
                "offset {offset}"
            );
        }
        // A coherently hashed invalid UTF8 key cannot be treated as binary.
        let mut bad = bytes;
        bad[22] = 0xff;
        bad[17] = 0;
        rehash(&mut bad);
        assert!(decode(bad.as_slice(), MutationLimits::default(), |_| Ok(())).is_err());
    }
    struct CountWriter {
        count: Rc<Cell<usize>>,
    }
    impl Write for CountWriter {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.count.set(self.count.get() + bytes.len());
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    #[test]
    fn invalid_inputs_and_limits_are_checked_before_writing_any_event_bytes() {
        for mode in 0..7 {
            let count = Rc::new(Cell::new(0));
            let mut limits = MutationLimits::default();
            match mode {
                3 => limits.max_key_bytes = 1,
                4 | 5 => limits.max_value_bytes = 1,
                6 => limits.max_records = 0,
                _ => {}
            }
            let mut encoder = Encoder::new(
                CountWriter {
                    count: count.clone(),
                },
                limits,
            )
            .unwrap();
            let result = match mode {
                0 => encoder.append_create("", KeyEncoding::Binary),
                1 => encoder.append_create(&"x".repeat(129), KeyEncoding::Binary),
                2 => encoder.append_set("table", KeyEncoding::Utf8, &[0xff], None, None),
                3 => encoder.append_set("table", KeyEncoding::Binary, b"ab", None, None),
                4 => encoder.append_set("table", KeyEncoding::Binary, b"k", Some(b"ab"), None),
                5 => encoder.append_set("table", KeyEncoding::Binary, b"k", None, Some(b"ab")),
                _ => encoder.append_create("table", KeyEncoding::Binary),
            };
            assert!(result.is_err());
            assert_eq!(count.get(), 8);
            assert!(encoder.is_poisoned());
            assert!(encoder.finish().is_err());
        }
    }
    struct PartialWrite {
        remaining: usize,
    }
    impl Write for PartialWrite {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if self.remaining == 0 {
                return Err(io::Error::other("injected partial write"));
            }
            let count = bytes.len().min(self.remaining);
            self.remaining -= count;
            Ok(count)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    #[test]
    fn partial_write_poison_prevents_all_future_appends_and_finish() {
        let mut encoder =
            Encoder::new(PartialWrite { remaining: 11 }, MutationLimits::default()).unwrap();
        assert!(
            encoder
                .append_create("objects", KeyEncoding::Binary)
                .is_err()
        );
        assert!(encoder.is_poisoned());
        assert!(encoder.append_create("other", KeyEncoding::Binary).is_err());
        assert!(encoder.finish().is_err());
        assert!(Encoder::new(PartialWrite { remaining: 7 }, MutationLimits::default()).is_err());
    }
    struct Fragmented<'a> {
        source: &'a [u8],
        remaining: usize,
    }
    impl Read for Fragmented<'_> {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            if self.remaining == 0 {
                return Err(io::Error::other("injected read failure"));
            }
            let count = out.len().min(self.source.len()).min(self.remaining).min(1);
            out[..count].copy_from_slice(&self.source[..count]);
            self.source = &self.source[count..];
            self.remaining -= count;
            Ok(count)
        }
    }
    #[test]
    fn fragmented_reads_and_late_failure_demonstrate_provisional_callbacks() {
        let (bytes, expected) = vector();
        assert_eq!(
            decode(
                Fragmented {
                    source: &bytes,
                    remaining: usize::MAX
                },
                MutationLimits::default(),
                |_| Ok(())
            )
            .unwrap(),
            expected
        );
        let mut visited = 0;
        assert!(
            decode(
                Fragmented {
                    source: &bytes,
                    remaining: bytes.len() - 1
                },
                MutationLimits::default(),
                |_| {
                    visited += 1;
                    Ok(())
                }
            )
            .is_err()
        );
        assert_eq!(visited, 2); // Callbacks did not certify either event.
        let mut visited = 0;
        assert!(
            decode(bytes.as_slice(), MutationLimits::default(), |_| {
                visited += 1;
                Err(Error::Invalid("visitor rejected".into()))
            })
            .is_err()
        );
        assert_eq!(visited, 1);
    }
    #[test]
    fn hostile_value_lengths_fail_before_allocation_and_record_cap_is_enforced() {
        let mut bytes = MAGIC.to_vec();
        bytes.extend_from_slice(&[2, 0, 1, b't', 1]);
        bytes.extend_from_slice(&0u32.to_be_bytes());
        bytes.push(1);
        bytes.extend_from_slice(&u64::MAX.to_be_bytes());
        let limits = MutationLimits {
            max_bytes: u64::MAX,
            max_value_bytes: usize::MAX,
            ..MutationLimits::default()
        };
        assert!(decode(bytes.as_slice(), limits, |_| panic!("invalid row")).is_err());
        let (bytes, _) = vector();
        let limits = MutationLimits {
            max_records: 1,
            ..MutationLimits::default()
        };
        let mut callbacks = 0;
        assert!(
            decode(bytes.as_slice(), limits, |_| {
                callbacks += 1;
                Ok(())
            })
            .is_err()
        );
        assert_eq!(callbacks, 1);
    }
}
