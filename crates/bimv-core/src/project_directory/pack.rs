// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later

use crate::{ContentId, Error, Result};
use std::io::{ErrorKind, Read, Write};

const MAGIC: &[u8; 8] = b"BIMVIPK\x01";
pub(crate) const HEADER_BYTES: u64 = 8 + 32 + 32 + 4;
pub(crate) const FRAME_BYTES: u64 = 32 + 8;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InventoryPackEndpoints {
    pub base: ContentId,
    pub head: ContentId,
}

#[derive(Clone, Copy, Debug)]
pub struct InventoryPackLimits {
    pub max_objects: u32,
    pub max_object_bytes: u64,
    /// Entire encoded pack, including the header and frame prefixes.
    pub max_total_bytes: u64,
}

/// Encode sorted, unique exact objects. Invalid input is rejected before the
/// first write. The caller must handle partial writes caused by I/O errors.
pub fn write_experimental_inventory_pack(
    mut writer: impl Write,
    endpoints: InventoryPackEndpoints,
    frames: &[(ContentId, &[u8])],
    limits: InventoryPackLimits,
) -> Result<()> {
    let count =
        u32::try_from(frames.len()).map_err(|_| Error::Limit("inventory pack object count"))?;
    check_header(count, limits)?;
    let mut total = HEADER_BYTES;
    let mut previous = None;
    for &(id, bytes) in frames {
        check_order(&mut previous, id)?;
        total = account_frame(total, bytes.len() as u64, limits)?;
        check_hash(id, bytes)?;
    }

    write_inventory_pack_header(&mut writer, endpoints, count)?;
    for &(id, bytes) in frames {
        write_inventory_pack_frame(&mut writer, id, bytes)?;
    }
    Ok(())
}

// Both encoders validate ordering, hashes and limits before writing.
pub(crate) fn write_inventory_pack_header(
    writer: &mut impl Write,
    endpoints: InventoryPackEndpoints,
    count: u32,
) -> Result<()> {
    writer.write_all(MAGIC)?;
    writer.write_all(endpoints.base.as_bytes())?;
    writer.write_all(endpoints.head.as_bytes())?;
    writer.write_all(&count.to_be_bytes())?;
    Ok(())
}

pub(crate) fn write_inventory_pack_frame(
    writer: &mut impl Write,
    id: ContentId,
    bytes: &[u8],
) -> Result<()> {
    writer.write_all(id.as_bytes())?;
    writer.write_all(&(bytes.len() as u64).to_be_bytes())?;
    writer.write_all(bytes)?;
    Ok(())
}

/// Read a pack through EOF, verifying exact endpoints and each encoded hash.
/// The callback receives provisional bytes. Its effects must be discarded on
/// any error and must not publish a revision. Verify the complete inventory
/// closure and authorization separately before admitting these objects.
pub fn read_experimental_inventory_pack(
    mut reader: impl Read,
    expected: InventoryPackEndpoints,
    limits: InventoryPackLimits,
    mut stage: impl FnMut(ContentId, &[u8]) -> Result<()>,
) -> Result<()> {
    if HEADER_BYTES > limits.max_total_bytes {
        return Err(Error::Limit("inventory pack total bytes"));
    }
    if read_array::<8>(&mut reader)? != *MAGIC {
        return Err(Error::Integrity(
            "unsupported experimental inventory pack".into(),
        ));
    }
    let base = ContentId::from_bytes(read_array(&mut reader)?);
    let head = ContentId::from_bytes(read_array(&mut reader)?);
    if (InventoryPackEndpoints { base, head }) != expected {
        return Err(Error::Integrity("inventory pack endpoints disagree".into()));
    }
    let count = u32::from_be_bytes(read_array(&mut reader)?);
    check_header(count, limits)?;
    let mut previous = None;
    let mut total = HEADER_BYTES;
    let mut buffer = Vec::new();
    for _ in 0..count {
        if total
            .checked_add(FRAME_BYTES)
            .is_none_or(|next| next > limits.max_total_bytes)
        {
            return Err(Error::Limit("inventory pack total bytes"));
        }
        let id = ContentId::from_bytes(read_array(&mut reader)?);
        check_order(&mut previous, id)?;
        let size = u64::from_be_bytes(read_array(&mut reader)?);
        total = account_frame(total, size, limits)?;
        let size =
            usize::try_from(size).map_err(|_| Error::Limit("inventory pack object bytes"))?;
        if size > buffer.len() {
            buffer
                .try_reserve_exact(size - buffer.len())
                .map_err(|_| Error::Limit("inventory pack object allocation"))?;
        }
        buffer.resize(size, 0);
        read_exact(&mut reader, &mut buffer)?;
        check_hash(id, &buffer)?;
        stage(id, &buffer)?;
    }
    match reader.read_exact(&mut [0]) {
        Ok(()) => Err(Error::Integrity("trailing inventory pack bytes".into())),
        Err(error) if error.kind() == ErrorKind::UnexpectedEof => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn check_header(count: u32, limits: InventoryPackLimits) -> Result<()> {
    if count > limits.max_objects {
        return Err(Error::Limit("inventory pack object count"));
    }
    if HEADER_BYTES + u64::from(count) * FRAME_BYTES > limits.max_total_bytes {
        return Err(Error::Limit("inventory pack total bytes"));
    }
    Ok(())
}

fn account_frame(total: u64, bytes: u64, limits: InventoryPackLimits) -> Result<u64> {
    if bytes > limits.max_object_bytes {
        return Err(Error::Limit("inventory pack object bytes"));
    }
    total
        .checked_add(FRAME_BYTES)
        .and_then(|total| total.checked_add(bytes))
        .filter(|&total| total <= limits.max_total_bytes)
        .ok_or(Error::Limit("inventory pack total bytes"))
}

fn check_order(previous: &mut Option<ContentId>, id: ContentId) -> Result<()> {
    if previous.is_some_and(|previous| previous >= id) {
        return Err(Error::Integrity(
            "unordered or duplicate inventory pack object".into(),
        ));
    }
    *previous = Some(id);
    Ok(())
}

fn check_hash(id: ContentId, bytes: &[u8]) -> Result<()> {
    if ContentId::hash(bytes) != id {
        return Err(Error::Integrity("inventory pack object ID mismatch".into()));
    }
    Ok(())
}

fn read_exact(reader: &mut impl Read, bytes: &mut [u8]) -> Result<()> {
    match reader.read_exact(bytes) {
        Err(error) if error.kind() == ErrorKind::UnexpectedEof => {
            Err(Error::Integrity("truncated inventory pack".into()))
        }
        result => result.map_err(Error::from),
    }
}

fn read_array<const N: usize>(reader: &mut impl Read) -> Result<[u8; N]> {
    let mut bytes = [0; N];
    read_exact(reader, &mut bytes)?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMITS: InventoryPackLimits = InventoryPackLimits {
        max_objects: 2,
        max_object_bytes: 32,
        max_total_bytes: 200,
    };

    #[test]
    fn checks_endpoints_objects_order_and_complete_framing() {
        let endpoints = InventoryPackEndpoints {
            base: ContentId::hash(b"base"),
            head: ContentId::hash(b"head"),
        };
        let mut frames = [
            (ContentId::hash(b"one"), b"one".as_slice()),
            (ContentId::hash(b"two"), b"two".as_slice()),
        ];
        frames.sort_unstable_by_key(|frame| frame.0);
        let mut bytes = Vec::new();
        write_experimental_inventory_pack(&mut bytes, endpoints, &frames, LIMITS).unwrap();
        let mut received = Vec::new();
        read_experimental_inventory_pack(bytes.as_slice(), endpoints, LIMITS, |id, bytes| {
            received.push((id, bytes.to_vec()));
            Ok(())
        })
        .unwrap();
        assert_eq!(received, frames.map(|(id, bytes)| (id, bytes.to_vec())));

        let refuse = |bytes: &[u8]| {
            assert!(
                read_experimental_inventory_pack(bytes, endpoints, LIMITS, |_, _| Ok(())).is_err()
            );
        };
        refuse(&bytes[..bytes.len() - 1]);
        let mut trailing = bytes.clone();
        trailing.push(0);
        refuse(&trailing);
        let mut corrupt = bytes.clone();
        *corrupt.last_mut().unwrap() ^= 1;
        refuse(&corrupt);
        let mut mismatch = bytes.clone();
        mismatch[8] ^= 1;
        refuse(&mismatch);
        let mut duplicate = bytes.clone();
        let second = (HEADER_BYTES + FRAME_BYTES + 3) as usize;
        duplicate[second..second + 32].copy_from_slice(frames[0].0.as_bytes());
        refuse(&duplicate);

        let tight = InventoryPackLimits {
            max_object_bytes: 2,
            ..LIMITS
        };
        assert!(
            read_experimental_inventory_pack(bytes.as_slice(), endpoints, tight, |_, _| panic!(
                "over-limit frame staged"
            ))
            .is_err()
        );
        let mut output = Vec::new();
        frames.reverse();
        assert!(
            write_experimental_inventory_pack(&mut output, endpoints, &frames, LIMITS).is_err()
        );
        assert!(output.is_empty());
    }
}
