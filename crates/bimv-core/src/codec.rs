// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use crate::{ContentId, Error, Result};

pub(crate) const MAGIC: &[u8; 3] = b"GB\x01";
pub(crate) const BLOB: u8 = 0;
pub(crate) const NODE: u8 = 1;
pub(crate) const REVISION: u8 = 2;
pub(crate) const MERGE_REVISION: u8 = 3;
pub(crate) const PROJECT_REVISION: u8 = 4;
pub(crate) const PROJECT_DIRECTORY: u8 = 5;
pub(crate) const PROJECT_ARTIFACT: u8 = 6;

pub(crate) fn header(kind: u8) -> Vec<u8> {
    [MAGIC.as_slice(), &[kind]].concat()
}

pub(crate) fn put_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&(bytes.len() as u64).to_be_bytes());
    out.extend_from_slice(bytes);
}

pub(crate) fn put_option(out: &mut Vec<u8>, value: Option<ContentId>) {
    out.push(u8::from(value.is_some()));
    if let Some(value) = value {
        out.extend_from_slice(value.as_bytes());
    }
}

pub(crate) struct Reader<'a> {
    bytes: &'a [u8],
    position: usize,
}
impl<'a> Reader<'a> {
    pub(crate) fn new(bytes: &'a [u8], kind: u8) -> Result<Self> {
        Self::with_prefix(bytes, &header(kind))
    }

    pub(crate) fn with_prefix(bytes: &'a [u8], prefix: &[u8]) -> Result<Self> {
        if !bytes.starts_with(prefix) {
            return Err(Error::Integrity(
                "unsupported object profile or kind".into(),
            ));
        }
        Ok(Self {
            bytes,
            position: prefix.len(),
        })
    }
    pub(crate) fn take(&mut self, count: usize) -> Result<&'a [u8]> {
        let end = self
            .position
            .checked_add(count)
            .ok_or_else(|| Error::Integrity("length overflow".into()))?;
        let value = self
            .bytes
            .get(self.position..end)
            .ok_or_else(|| Error::Integrity("truncated object".into()))?;
        self.position = end;
        Ok(value)
    }
    pub(crate) fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        Ok(self.take(N)?.try_into().expect("slice length was checked"))
    }
    pub(crate) fn option(&mut self) -> Result<Option<ContentId>> {
        match self.take(1)?[0] {
            0 => Ok(None),
            1 => Ok(Some(ContentId::from_bytes(self.array()?))),
            _ => Err(Error::Integrity("non-canonical optional value".into())),
        }
    }
    pub(crate) fn bytes(&mut self, max: usize) -> Result<&'a [u8]> {
        let count = u64::from_be_bytes(self.array()?);
        if count > max as u64 {
            return Err(Error::Limit("encoded field length"));
        }
        self.take(count as usize)
    }
    pub(crate) fn finish(self) -> Result<()> {
        if self.position != self.bytes.len() {
            return Err(Error::Integrity("trailing object data".into()));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn malformed_profiles_lengths_tags_and_trailing_bytes_are_rejected() {
        assert!(Reader::new(b"GB\x02\x01", NODE).is_err());
        assert!(Reader::new(b"GB\x01", NODE).is_err());
        let b = [header(NODE), vec![2]].concat();
        assert!(Reader::new(&b, NODE).unwrap().option().is_err());
        let b = header(NODE);
        assert!(Reader::new(&b, NODE).unwrap().array::<16>().is_err());
        let b = [header(NODE), vec![0]].concat();
        assert!(Reader::new(&b, NODE).unwrap().finish().is_err());
        let b = header(NODE);
        assert!(Reader::new(&b, NODE).unwrap().take(usize::MAX).is_err());
    }
    #[cfg(all(feature = "native-store", not(target_family = "wasm")))]
    #[test]
    fn oversized_field_length_is_rejected_before_read_or_allocation() {
        let b = [header(REVISION), u64::MAX.to_be_bytes().to_vec()].concat();
        assert!(matches!(
            Reader::new(&b, REVISION).unwrap().bytes(4096),
            Err(Error::Limit(_))
        ));
    }
}
