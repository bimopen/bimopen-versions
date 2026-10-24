// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Borrowed MessagePack navigation for explicit native reference rules.
//!
//! Exact parsing checks complete framing and UTF-8 without building an owned
//! value tree. Every subsequent walk is charged again to the same budget.
//! `field` rejects duplicate occurrences of the requested string field only;
//! it does not certify uniqueness of unknown keys or assign them semantics.
use crate::{Error, Result};
use serde::Serialize;

const HARD_MAX_DEPTH: usize = 64;

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub max_nodes: u64,
    /// Accepted encoded bytes, including repeated navigation reads.
    pub max_bytes: u64,
    pub max_depth: usize,
    /// Value/header tasks and examined UTF-8/comparison bytes.
    pub max_work: u64,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            max_nodes: 10_000_000,
            max_bytes: 1 << 30,
            max_depth: HARD_MAX_DEPTH,
            max_work: 50_000_000,
        }
    }
}
#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct Work {
    pub nodes: u64,
    pub bytes: u64,
    pub max_depth: usize,
    pub work: u64,
}
/// One inspection owns this ledger across all records and navigation calls.
/// Failed operations retain charges already accepted; no per-record reset or
/// hidden allocation, cache, or caller-input memory guarantee is provided.
pub(crate) struct Budget {
    limits: Limits,
    work: Work,
}
impl Budget {
    pub(crate) fn new(limits: Limits) -> Self {
        Self {
            limits,
            work: Work::default(),
        }
    }
    pub(crate) fn work(&self) -> Work {
        self.work
    }
    fn node(&mut self, depth: usize) -> Result<()> {
        if depth > self.limits.max_depth.min(HARD_MAX_DEPTH) {
            return Err(Error::Limit("MessagePack navigation depth"));
        }
        let nodes = self
            .work
            .nodes
            .checked_add(1)
            .ok_or(Error::Limit("MessagePack navigation nodes"))?;
        let work = self
            .work
            .work
            .checked_add(1)
            .ok_or(Error::Limit("MessagePack navigation work"))?;
        if nodes > self.limits.max_nodes {
            return Err(Error::Limit("MessagePack navigation nodes"));
        }
        if work > self.limits.max_work {
            return Err(Error::Limit("MessagePack navigation work"));
        }
        self.work.nodes = nodes;
        self.work.work = work;
        self.work.max_depth = self.work.max_depth.max(depth);
        Ok(())
    }
    fn ensure_bytes(&self, bytes: usize) -> Result<()> {
        let next = self
            .work
            .bytes
            .checked_add(
                u64::try_from(bytes).map_err(|_| Error::Limit("MessagePack navigation bytes"))?,
            )
            .ok_or(Error::Limit("MessagePack navigation bytes"))?;
        if next > self.limits.max_bytes {
            return Err(Error::Limit("MessagePack navigation bytes"));
        }
        Ok(())
    }
    fn read(&mut self, bytes: usize) -> Result<()> {
        self.ensure_bytes(bytes)?;
        self.task(1)?;
        self.work.bytes += bytes as u64;
        Ok(())
    }
    fn task(&mut self, count: u64) -> Result<()> {
        let next = self
            .work
            .work
            .checked_add(count)
            .ok_or(Error::Limit("MessagePack navigation work"))?;
        if next > self.limits.max_work {
            return Err(Error::Limit("MessagePack navigation work"));
        }
        self.work.work = next;
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Nil,
    Bool,
    Integer,
    Float,
    String,
    Binary,
    Array,
    Map,
    Extension,
}
/// A private-minted exact encoded span, borrowing the original record bytes.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Value<'a> {
    bytes: &'a [u8],
    depth: usize,
    kind: Kind,
}
impl<'a> Value<'a> {
    #[cfg(test)]
    pub(crate) fn raw(self) -> &'a [u8] {
        self.bytes
    }
    pub(crate) fn kind(self) -> Kind {
        self.kind
    }
    pub(crate) fn is_nil(self) -> bool {
        self.kind == Kind::Nil
    }
    fn recheck(self, budget: &mut Budget) -> Result<()> {
        let mut reader = Reader::new(self.bytes, budget);
        reader.value(self.depth)?;
        reader.finish()
    }
    pub(crate) fn unsigned(self, budget: &mut Budget) -> Result<u64> {
        if self.kind != Kind::Integer {
            return Err(Error::Invalid("MessagePack unsigned integer"));
        }
        self.recheck(budget)?;
        let payload = &self.bytes[1..];
        Ok(match self.bytes[0] {
            tag @ 0x00..=0x7f => u64::from(tag),
            0xcc => u64::from(payload[0]),
            0xcd => u64::from(u16::from_be_bytes(
                payload.try_into().expect("validated integer"),
            )),
            0xce => u64::from(u32::from_be_bytes(
                payload.try_into().expect("validated integer"),
            )),
            0xcf => u64::from_be_bytes(payload.try_into().expect("validated integer")),
            0xd0 => u64::try_from(i8::from_be_bytes(
                payload.try_into().expect("validated integer"),
            ))
            .map_err(|_| Error::Invalid("negative MessagePack reference"))?,
            0xd1 => u64::try_from(i16::from_be_bytes(
                payload.try_into().expect("validated integer"),
            ))
            .map_err(|_| Error::Invalid("negative MessagePack reference"))?,
            0xd2 => u64::try_from(i32::from_be_bytes(
                payload.try_into().expect("validated integer"),
            ))
            .map_err(|_| Error::Invalid("negative MessagePack reference"))?,
            0xd3 => u64::try_from(i64::from_be_bytes(
                payload.try_into().expect("validated integer"),
            ))
            .map_err(|_| Error::Invalid("negative MessagePack reference"))?,
            _ => return Err(Error::Invalid("negative MessagePack reference")),
        })
    }
    pub(crate) fn string(self, budget: &mut Budget) -> Result<&'a str> {
        if self.kind != Kind::String {
            return Err(Error::Invalid("MessagePack string"));
        }
        let mut reader = Reader::new(self.bytes, budget);
        reader.budget.node(self.depth)?;
        let count = match reader.byte()? {
            tag @ 0xa0..=0xbf => usize::from(tag & 31),
            0xd9 => reader.length(1)?,
            0xda => reader.length(2)?,
            0xdb => reader.length(4)?,
            _ => unreachable!("private validated string span"),
        };
        let span = reader.take(count)?;
        reader.budget.task(
            u64::try_from(span.len()).map_err(|_| Error::Limit("MessagePack navigation work"))?,
        )?;
        let string = std::str::from_utf8(span).map_err(|_| Error::Invalid("MessagePack UTF-8"))?;
        reader.finish()?;
        Ok(string)
    }
    pub(crate) fn array(self, budget: &mut Budget) -> Result<Array<'a>> {
        if self.kind != Kind::Array {
            return Err(Error::Invalid("MessagePack array"));
        }
        let (position, remaining) = self.container(budget)?;
        Ok(Array {
            bytes: self.bytes,
            position,
            remaining,
            depth: self.depth,
        })
    }
    pub(crate) fn map(self, budget: &mut Budget) -> Result<Map<'a>> {
        if self.kind != Kind::Map {
            return Err(Error::Invalid("MessagePack map"));
        }
        let (position, remaining) = self.container(budget)?;
        Ok(Map {
            bytes: self.bytes,
            position,
            remaining,
            depth: self.depth,
        })
    }
    fn container(self, budget: &mut Budget) -> Result<(usize, usize)> {
        let mut reader = Reader::new(self.bytes, budget);
        reader.budget.node(self.depth)?;
        let tag = reader.byte()?;
        let count = match tag {
            0x80..=0x9f => usize::from(tag & 15),
            0xdc | 0xde => reader.length(2)?,
            0xdd | 0xdf => reader.length(4)?,
            _ => unreachable!("private validated container span"),
        };
        Ok((reader.position, count))
    }
    /// Exact requested-field lookup. Other string names and non-string keys
    /// remain uninterpreted; callers must not infer complete schema coverage.
    pub(crate) fn field(self, name: &str, budget: &mut Budget) -> Result<Option<Value<'a>>> {
        let mut map = self.map(budget)?;
        let mut found = None;
        while let Some((key, value)) = map.next(budget)? {
            if key.kind != Kind::String {
                continue;
            }
            let field = key.string(budget)?;
            budget.task(
                u64::try_from(field.len().min(name.len()))
                    .map_err(|_| Error::Limit("MessagePack navigation work"))?
                    .saturating_add(1),
            )?;
            if field == name {
                if found.is_some() {
                    return Err(Error::Invalid("duplicate requested MessagePack field"));
                }
                found = Some(value);
            }
        }
        Ok(found)
    }
    pub(crate) fn index(self, index: usize, budget: &mut Budget) -> Result<Option<Value<'a>>> {
        let mut array = self.array(budget)?;
        if index >= array.len() {
            return Ok(None);
        }
        for position in 0..=index {
            let value = array.next(budget)?;
            if position == index {
                return Ok(value);
            }
        }
        unreachable!("bounded array position")
    }
}

pub(crate) struct Array<'a> {
    bytes: &'a [u8],
    position: usize,
    remaining: usize,
    depth: usize,
}
impl<'a> Array<'a> {
    pub(crate) fn len(&self) -> usize {
        self.remaining
    }
    pub(crate) fn next(&mut self, budget: &mut Budget) -> Result<Option<Value<'a>>> {
        if self.remaining == 0 {
            return Ok(None);
        }
        let mut reader = Reader {
            bytes: self.bytes,
            position: self.position,
            budget,
        };
        let value = reader.value(self.depth + 1)?;
        self.position = reader.position;
        self.remaining -= 1;
        Ok(Some(value))
    }
}
pub(crate) struct Map<'a> {
    bytes: &'a [u8],
    position: usize,
    remaining: usize,
    depth: usize,
}
impl<'a> Map<'a> {
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.remaining
    }
    pub(crate) fn next(&mut self, budget: &mut Budget) -> Result<Option<(Value<'a>, Value<'a>)>> {
        if self.remaining == 0 {
            return Ok(None);
        }
        let mut reader = Reader {
            bytes: self.bytes,
            position: self.position,
            budget,
        };
        let key = reader.value(self.depth + 1)?;
        let value = reader.value(self.depth + 1)?;
        self.position = reader.position;
        self.remaining -= 1;
        Ok(Some((key, value)))
    }
}

/// One complete framing traversal. No reference semantics are assigned here.
pub(crate) fn parse_exact<'a>(bytes: &'a [u8], budget: &mut Budget) -> Result<Value<'a>> {
    budget.ensure_bytes(bytes.len())?;
    let mut reader = Reader::new(bytes, budget);
    let value = reader.value(0)?;
    reader.finish()?;
    Ok(value)
}
struct Reader<'a, 'b> {
    bytes: &'a [u8],
    position: usize,
    budget: &'b mut Budget,
}
impl<'a, 'b> Reader<'a, 'b> {
    fn new(bytes: &'a [u8], budget: &'b mut Budget) -> Self {
        Self {
            bytes,
            position: 0,
            budget,
        }
    }
    fn finish(&self) -> Result<()> {
        if self.position != self.bytes.len() {
            return Err(Error::Invalid("trailing MessagePack bytes"));
        }
        Ok(())
    }
    fn take(&mut self, count: usize) -> Result<&'a [u8]> {
        let end = self
            .position
            .checked_add(count)
            .ok_or(Error::Invalid("MessagePack length"))?;
        let span = self
            .bytes
            .get(self.position..end)
            .ok_or(Error::Invalid("truncated MessagePack"))?;
        self.budget.read(count)?;
        self.position = end;
        Ok(span)
    }
    fn byte(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn number(&mut self, count: usize) -> Result<u64> {
        let mut number = 0u64;
        for byte in self.take(count)? {
            number = number * 256 + u64::from(*byte);
        }
        Ok(number)
    }
    fn length(&mut self, count: usize) -> Result<usize> {
        usize::try_from(self.number(count)?).map_err(|_| Error::Limit("MessagePack length"))
    }
    fn text(&mut self, count: usize) -> Result<()> {
        let span = self.take(count)?;
        self.budget.task(
            u64::try_from(span.len()).map_err(|_| Error::Limit("MessagePack navigation work"))?,
        )?;
        std::str::from_utf8(span).map_err(|_| Error::Invalid("MessagePack UTF-8"))?;
        Ok(())
    }
    fn children(&mut self, count: usize, depth: usize) -> Result<()> {
        // Each child consumes at least one encoded byte, before any iteration.
        if count > self.bytes.len() - self.position {
            return Err(Error::Invalid("MessagePack container length"));
        }
        for _ in 0..count {
            self.value(depth + 1)?;
        }
        Ok(())
    }
    fn value(&mut self, depth: usize) -> Result<Value<'a>> {
        self.budget.node(depth)?;
        let start = self.position;
        let tag = self.byte()?;
        let kind = match tag {
            0xc0 => Kind::Nil,
            0xc2 | 0xc3 => Kind::Bool,
            0x00..=0x7f | 0xe0..=0xff => Kind::Integer,
            0xa0..=0xbf => {
                self.text(usize::from(tag & 31))?;
                Kind::String
            }
            0x90..=0x9f => {
                self.children(usize::from(tag & 15), depth)?;
                Kind::Array
            }
            0x80..=0x8f => {
                self.children(usize::from(tag & 15) * 2, depth)?;
                Kind::Map
            }
            0xc4..=0xc6 => {
                let count = self.length(match tag {
                    0xc4 => 1,
                    0xc5 => 2,
                    _ => 4,
                })?;
                self.take(count)?;
                Kind::Binary
            }
            0xd9..=0xdb => {
                let count = self.length(match tag {
                    0xd9 => 1,
                    0xda => 2,
                    _ => 4,
                })?;
                self.text(count)?;
                Kind::String
            }
            0xc7..=0xc9 => {
                let count = self.length(match tag {
                    0xc7 => 1,
                    0xc8 => 2,
                    _ => 4,
                })?;
                self.take(1)?;
                self.take(count)?;
                Kind::Extension
            }
            0xca => {
                self.take(4)?;
                Kind::Float
            }
            0xcb => {
                self.take(8)?;
                Kind::Float
            }
            0xcc | 0xd0 => {
                self.take(1)?;
                Kind::Integer
            }
            0xcd | 0xd1 => {
                self.take(2)?;
                Kind::Integer
            }
            0xce | 0xd2 => {
                self.take(4)?;
                Kind::Integer
            }
            0xcf | 0xd3 => {
                self.take(8)?;
                Kind::Integer
            }
            0xd4..=0xd8 => {
                self.take(1)?;
                self.take(1usize << (tag - 0xd4))?;
                Kind::Extension
            }
            0xdc | 0xdd => {
                let count = self.length(if tag == 0xdc { 2 } else { 4 })?;
                self.children(count, depth)?;
                Kind::Array
            }
            0xde | 0xdf => {
                let count = self.length(if tag == 0xde { 2 } else { 4 })?;
                self.children(
                    count
                        .checked_mul(2)
                        .ok_or(Error::Limit("MessagePack map length"))?,
                    depth,
                )?;
                Kind::Map
            }
            _ => return Err(Error::Invalid("reserved MessagePack tag")),
        };
        Ok(Value {
            bytes: &self.bytes[start..self.position],
            depth,
            kind,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn budget() -> Budget {
        Budget::new(Limits::default())
    }

    #[test]
    fn exact_borrowed_enum_tuple_paths_preserve_spans_and_high_unsigned_ids() {
        // {"link":{"ElementId":[u64::MAX,nil]},"label":"é"}
        let mut bytes = vec![0x82, 0xa4, b'l', b'i', b'n', b'k', 0x81, 0xa9];
        bytes.extend(b"ElementId");
        bytes.extend([0x92, 0xcf]);
        bytes.extend(u64::MAX.to_be_bytes());
        bytes.push(0xc0);
        bytes.extend([0xa5, b'l', b'a', b'b', b'e', b'l', 0xa2, 0xc3, 0xa9]);
        let mut budget = budget();
        let root = parse_exact(&bytes, &mut budget).unwrap();
        assert!(std::ptr::eq(root.raw().as_ptr(), bytes.as_ptr()));
        let tuple = root
            .field("link", &mut budget)
            .unwrap()
            .unwrap()
            .field("ElementId", &mut budget)
            .unwrap()
            .unwrap();
        let id = tuple.index(0, &mut budget).unwrap().unwrap();
        assert_eq!(id.unsigned(&mut budget).unwrap(), u64::MAX);
        assert_eq!(id.raw(), &[0xcf, 255, 255, 255, 255, 255, 255, 255, 255]);
        assert!(tuple.index(1, &mut budget).unwrap().unwrap().is_nil());
        assert!(tuple.index(2, &mut budget).unwrap().is_none());
        assert_eq!(
            root.field("label", &mut budget)
                .unwrap()
                .unwrap()
                .string(&mut budget)
                .unwrap(),
            "é"
        );
        let mut entries = root.map(&mut budget).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(
            entries
                .next(&mut budget)
                .unwrap()
                .unwrap()
                .0
                .string(&mut budget)
                .unwrap(),
            "link"
        );
        assert_eq!(entries.len(), 1);
        assert_eq!(
            entries
                .next(&mut budget)
                .unwrap()
                .unwrap()
                .0
                .string(&mut budget)
                .unwrap(),
            "label"
        );
        assert!(entries.next(&mut budget).unwrap().is_none());
    }
    #[test]
    fn all_integer_forms_are_exact_and_never_infer_other_scalar_references() {
        for bytes in [
            vec![127],
            vec![0xcc, 127],
            vec![0xcd, 0, 127],
            vec![0xce, 0, 0, 0, 127],
            vec![0xcf, 0, 0, 0, 0, 0, 0, 0, 127],
            vec![0xd0, 127],
            vec![0xd1, 0, 127],
            vec![0xd2, 0, 0, 0, 127],
            vec![0xd3, 0, 0, 0, 0, 0, 0, 0, 127],
        ] {
            let mut b = budget();
            assert_eq!(
                parse_exact(&bytes, &mut b)
                    .unwrap()
                    .unsigned(&mut b)
                    .unwrap(),
                127
            );
        }
        for bytes in [
            vec![0xff],
            vec![0xd0, 0xff],
            vec![0xd1, 0xff, 0xff],
            vec![0xd2, 255, 255, 255, 255],
            vec![0xd3, 255, 255, 255, 255, 255, 255, 255, 255],
            vec![0xc0],
            vec![0xc3],
            vec![0xa1, b'1'],
            vec![0xc4, 1, 1],
            vec![0xca, 0, 0, 0, 0],
        ] {
            let mut b = budget();
            assert!(
                parse_exact(&bytes, &mut b)
                    .unwrap()
                    .unsigned(&mut b)
                    .is_err()
            );
        }
    }
    #[test]
    fn requested_duplicates_refuse_without_claiming_unknown_map_uniqueness() {
        let bytes = [0x82, 0xa1, b'x', 1, 0xa1, b'x', 2];
        let mut b = budget();
        let value = parse_exact(&bytes, &mut b).unwrap();
        assert!(value.field("x", &mut b).is_err());
        assert!(value.field("unknown", &mut b).unwrap().is_none());
        // Generic non-string keys are framed, not guessed to be field names.
        let bytes = [0x82, 1, 2, 0xa1, b'x', 3];
        let mut b = budget();
        let value = parse_exact(&bytes, &mut b).unwrap();
        assert_eq!(
            value
                .field("x", &mut b)
                .unwrap()
                .unwrap()
                .unsigned(&mut b)
                .unwrap(),
            3
        );
    }
    #[test]
    fn malformed_lengths_utf8_reserved_tags_and_all_truncations_refuse() {
        let valid = [0x92, 0xa2, 0xc3, 0xa9, 0xc7, 2, 5, 0, 255];
        for cut in 0..valid.len() {
            assert!(parse_exact(&valid[..cut], &mut budget()).is_err());
        }
        parse_exact(&valid, &mut budget()).unwrap();
        for bytes in [
            vec![0xc1],
            vec![0xa1, 255],
            vec![0x91, 0xa1, 255],
            vec![0xc0, 0],
            vec![0xdb, 255, 255, 255, 255],
            vec![0xdd, 255, 255, 255, 255],
            vec![0xdf, 255, 255, 255, 255],
        ] {
            assert!(parse_exact(&bytes, &mut budget()).is_err());
        }
    }
    #[test]
    fn fixed_and_variable_container_binary_extension_and_float_frames_are_lossless() {
        for bytes in [
            vec![0xc4, 0],
            vec![0xc5, 0, 1, 255],
            vec![0xc6, 0, 0, 0, 1, 255],
            vec![0xd9, 1, b'x'],
            vec![0xda, 0, 1, b'x'],
            vec![0xdb, 0, 0, 0, 1, b'x'],
            vec![0xdc, 0, 1, 0xc0],
            vec![0xdd, 0, 0, 0, 1, 0xc0],
            vec![0xde, 0, 1, 0xc0, 0xc0],
            vec![0xdf, 0, 0, 0, 1, 0xc0, 0xc0],
            vec![0xc8, 0, 1, 7, 255],
            vec![0xc9, 0, 0, 0, 1, 7, 255],
            vec![0xd4, 7, 255],
            vec![0xd5, 7, 0, 255],
            vec![0xca, 0, 0, 0, 0],
            vec![0xcb, 0, 0, 0, 0, 0, 0, 0, 0],
        ] {
            assert_eq!(parse_exact(&bytes, &mut budget()).unwrap().raw(), bytes);
        }
    }
    #[test]
    fn cumulative_exact_budgets_charge_navigation_and_do_not_reset_between_records() {
        let limits = Limits {
            max_nodes: 3,
            max_bytes: 3,
            max_depth: 1,
            max_work: 6,
        };
        let mut b = Budget::new(limits);
        let value = parse_exact(&[0x92, 1, 2], &mut b).unwrap();
        let work = b.work();
        assert_eq!(
            (work.nodes, work.bytes, work.max_depth, work.work),
            (3, 3, 1, 6)
        );
        assert!(value.index(0, &mut b).is_err());
        assert!(parse_exact(&[0xc0], &mut b).is_err());
        for which in 0..4 {
            let mut below = limits;
            match which {
                0 => below.max_nodes -= 1,
                1 => below.max_bytes -= 1,
                2 => below.max_depth -= 1,
                _ => below.max_work -= 1,
            }
            assert!(parse_exact(&[0x92, 1, 2], &mut Budget::new(below)).is_err());
        }
        let mut b = budget();
        parse_exact(&[0xc0], &mut b).unwrap();
        parse_exact(&[0xc0], &mut b).unwrap();
        assert_eq!((b.work().nodes, b.work().bytes, b.work().work), (2, 2, 4));
    }
    #[test]
    fn root_depth_zero_and_hard_nesting_boundary_survive_partial_walks() {
        let mut b = budget();
        parse_exact(&[0xc0], &mut b).unwrap();
        assert_eq!(b.work().max_depth, 0);
        let mut exact = vec![0x91; 64];
        exact.push(0xc0);
        let mut b = budget();
        parse_exact(&exact, &mut b).unwrap();
        assert_eq!(b.work().max_depth, 64);
        exact.insert(0, 0x91);
        assert!(matches!(
            parse_exact(&exact, &mut budget()),
            Err(Error::Limit("MessagePack navigation depth"))
        ));
    }
}
