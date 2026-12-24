// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Allocation-free bounded MessagePack framing; no native-model deserialization.
use crate::{Error, Result};

#[derive(Default)]
pub(crate) struct Fields<'a> {
    pub id: Option<u64>,
    pub kind: Option<&'a str>,
}
struct Reader<'a> {
    input: &'a [u8],
    pos: usize,
}
impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or(Error::Invalid("MessagePack length"))?;
        let bytes = self
            .input
            .get(self.pos..end)
            .ok_or(Error::Invalid("truncated MessagePack"))?;
        self.pos = end;
        Ok(bytes)
    }
    fn byte(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn number(&mut self, n: usize) -> Result<u64> {
        let mut value = 0u64;
        for byte in self.take(n)? {
            value = (value << 8) | u64::from(*byte);
        }
        Ok(value)
    }
    fn length(&mut self, n: usize) -> Result<usize> {
        usize::try_from(self.number(n)?).map_err(|_| Error::Limit("MessagePack length"))
    }
    fn string(&mut self) -> Result<&'a str> {
        let tag = self.byte()?;
        let n = match tag {
            0xa0..=0xbf => usize::from(tag & 31),
            0xd9 => self.length(1)?,
            0xda => self.length(2)?,
            0xdb => self.length(4)?,
            _ => return Err(Error::Invalid("MessagePack map key/string")),
        };
        std::str::from_utf8(self.take(n)?).map_err(|_| Error::Invalid("MessagePack UTF-8"))
    }
    fn unsigned(&mut self) -> Result<u64> {
        match self.byte()? {
            tag @ 0..=0x7f => Ok(u64::from(tag)),
            0xcc => self.number(1),
            0xcd => self.number(2),
            0xce => self.number(4),
            0xcf => self.number(8),
            0xd0 => {
                let v = self.number(1)? as i8;
                u64::try_from(v).map_err(|_| Error::Invalid("negative element id"))
            }
            0xd1 => {
                let v = self.number(2)? as i16;
                u64::try_from(v).map_err(|_| Error::Invalid("negative element id"))
            }
            0xd2 => {
                let v = self.number(4)? as i32;
                u64::try_from(v).map_err(|_| Error::Invalid("negative element id"))
            }
            0xd3 => {
                let v = self.number(8)? as i64;
                u64::try_from(v).map_err(|_| Error::Invalid("negative element id"))
            }
            _ => Err(Error::Invalid("element id integer")),
        }
    }
    fn map_len(&mut self) -> Result<usize> {
        match self.byte()? {
            tag @ 0x80..=0x8f => Ok(usize::from(tag & 15)),
            0xde => self.length(2),
            0xdf => self.length(4),
            _ => Err(Error::Invalid("MessagePack map")),
        }
    }
    fn children(&mut self, count: usize, depth: usize) -> Result<()> {
        if count > self.input.len() - self.pos {
            return Err(Error::Invalid("MessagePack container length"));
        }
        for _ in 0..count {
            self.skip(depth + 1)?;
        }
        Ok(())
    }
    fn skip(&mut self, depth: usize) -> Result<()> {
        if depth > 64 {
            return Err(Error::Limit("MessagePack nesting depth"));
        }
        let tag = self.byte()?;
        match tag {
            0x00..=0x7f | 0xc0 | 0xc2 | 0xc3 | 0xe0..=0xff => {}
            0xa0..=0xbf => {
                let n = usize::from(tag & 31);
                std::str::from_utf8(self.take(n)?)
                    .map_err(|_| Error::Invalid("MessagePack UTF-8"))?;
            }
            0x90..=0x9f => self.children(usize::from(tag & 15), depth)?,
            0x80..=0x8f => self.children(usize::from(tag & 15) * 2, depth)?,
            0xc4..=0xc6 | 0xd9..=0xdb => {
                let n = self.length(match tag {
                    0xc4 | 0xd9 => 1,
                    0xc5 | 0xda => 2,
                    _ => 4,
                })?;
                let bytes = self.take(n)?;
                if tag >= 0xd9 {
                    std::str::from_utf8(bytes).map_err(|_| Error::Invalid("MessagePack UTF-8"))?;
                }
            }
            0xc7..=0xc9 => {
                let n = self.length(match tag {
                    0xc7 => 1,
                    0xc8 => 2,
                    _ => 4,
                })?;
                self.take(1)?;
                self.take(n)?;
            }
            0xca => {
                self.take(4)?;
            }
            0xcb => {
                self.take(8)?;
            }
            0xcc | 0xd0 => {
                self.take(1)?;
            }
            0xcd | 0xd1 => {
                self.take(2)?;
            }
            0xce | 0xd2 => {
                self.take(4)?;
            }
            0xcf | 0xd3 => {
                self.take(8)?;
            }
            0xd4..=0xd8 => {
                let n = 1usize << (tag - 0xd4);
                self.take(n + 1)?;
            }
            0xdc | 0xdd => {
                let n = self.length(if tag == 0xdc { 2 } else { 4 })?;
                self.children(n, depth)?;
            }
            0xde | 0xdf => {
                let n = self.length(if tag == 0xde { 2 } else { 4 })?;
                self.children(
                    n.checked_mul(2)
                        .ok_or(Error::Limit("MessagePack map length"))?,
                    depth,
                )?;
            }
            _ => return Err(Error::Invalid("reserved MessagePack tag")),
        }
        Ok(())
    }
}
pub(crate) fn inspect_map(bytes: &[u8]) -> Result<Fields<'_>> {
    map(bytes, true)
}
pub(crate) fn validate_map(bytes: &[u8]) -> Result<()> {
    map(bytes, false).map(|_| ())
}
fn map(bytes: &[u8], element_fields: bool) -> Result<Fields<'_>> {
    let mut reader = Reader {
        input: bytes,
        pos: 0,
    };
    let n = reader.map_len()?;
    if n > bytes.len() / 2 {
        return Err(Error::Invalid("MessagePack map length"));
    }
    let mut fields = Fields::default();
    for _ in 0..n {
        let name = reader.string()?;
        if !element_fields {
            reader.skip(1)?;
            continue;
        }
        match name {
            "id" => {
                if fields.id.is_some() {
                    return Err(Error::Invalid("duplicate element id field"));
                }
                fields.id = Some(reader.unsigned()?);
            }
            "element" => {
                if fields.kind.is_some() {
                    return Err(Error::Invalid("duplicate element kind field"));
                }
                fields.kind = Some(reader.string()?);
            }
            _ => reader.skip(1)?,
        }
    }
    if reader.pos != bytes.len() {
        return Err(Error::Invalid("trailing MessagePack bytes"));
    }
    Ok(fields)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unknown_binary_extension_and_nested_fields_are_retained() {
        let bytes = [
            0x83, 0xa2, b'i', b'd', 0xcf, 0, 0, 0, 0, 0, 0, 0, 9, 0xa1, b'x', 0xc4, 2, 0xff, 0,
            0xa1, b'y', 0x92, 0xd4, 7, 0xff, 0x81, 0xa1, b'z', 0xc0,
        ];
        assert_eq!(inspect_map(&bytes).unwrap().id, Some(9));
        for length in 0..bytes.len() {
            assert!(inspect_map(&bytes[..length]).is_err());
        }
    }
    #[test]
    fn hostile_lengths_depth_duplicates_and_trailing_bytes_fail() {
        for bytes in [
            vec![0xdf, 255, 255, 255, 255],
            vec![0x81, 0xa1, b'x', 0xdd, 255, 255, 255, 255],
            vec![0x82, 0xa2, b'i', b'd', 1, 0xa2, b'i', b'd', 2],
            vec![0x80, 0],
            vec![0x81, 0xa1, b'x', 0xc1],
            vec![0x81, 0xa1, b'x', 0xd9, 1, 255],
            vec![0x81, 0xa2, b'i', b'd', 0xff],
        ] {
            assert!(inspect_map(&bytes).is_err());
        }
        let mut deep = vec![0x81, 0xa1, b'x'];
        deep.extend([0x91; 65]);
        deep.push(0);
        assert!(matches!(inspect_map(&deep), Err(Error::Limit(_))));
    }
}
