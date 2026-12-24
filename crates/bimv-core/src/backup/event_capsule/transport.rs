// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Canonical wire framing for complete and thin event artifacts.
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RefEventArtifactKind {
    Complete,
    Thin,
}

#[derive(Clone, Debug, Serialize)]
pub struct RefEventArtifact {
    pub kind: RefEventArtifactKind,
    pub project: ProjectId,
    pub checksum: ContentId,
    pub event: ContentId,
    pub bytes: u64,
    pub objects: u64,
    pub receipts: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefEventFrameKind {
    Prefix,
    Object(ContentId),
    Receipt,
    Event,
    Trailer,
}

#[derive(Clone, Copy, Debug)]
pub struct RefEventFrame {
    pub kind: RefEventFrameKind,
    pub offset: u64,
    pub length: u64,
    pub hash: ContentId,
}

fn frame(kind: RefEventFrameKind, offset: u64, parts: &[&[u8]]) -> RefEventFrame {
    let mut hash = Sha256::new();
    let mut length = 0;
    for part in parts {
        length += part.len() as u64;
        hash.update(part);
    }
    RefEventFrame {
        kind,
        offset,
        length,
        hash: ContentId::from_bytes(hash.finalize().into()),
    }
}

fn ordered<const N: usize>(previous: &mut Option<[u8; N]>, key: [u8; N]) -> Result<()> {
    if previous.is_some_and(|old| old >= key) {
        return Err(invalid("event artifact rows are not strictly ordered"));
    }
    *previous = Some(key);
    Ok(())
}

/// Inspect the exact wire artifact without opening a repository. Frames are
/// provisional until the checksum succeeds. Native publication still verifies
/// typed event correspondence and the complete selected dependency closure.
pub fn inspect_ref_event_artifact(
    input: &mut impl Read,
    limits: MaintenanceLimits,
    max_frame_bytes: usize,
    mut visit: impl FnMut(RefEventFrame) -> Result<()>,
) -> Result<RefEventArtifact> {
    let start = Instant::now();
    limits.deadline(start)?;
    let mut magic = [0; 8];
    input.read_exact(&mut magic)?;
    let mut input = Decoder {
        inner: magic.as_slice().chain(input),
        hash: Sha256::new(),
        bytes: 0,
        limits,
        start,
    };
    let (kind, project, objects, receipts, expected_event) = match &magic {
        MAGIC_V6 => {
            let (profile, project, counts) = read_header(&mut input)?;
            require_scope(profile)?;
            if counts.base[1] != 0 || counts.ref_events != 1 {
                return Err(invalid("event artifact requires one event and no branches"));
            }
            (
                RefEventArtifactKind::Complete,
                project,
                counts.base[0],
                counts.base[2],
                None,
            )
        }
        thin::SINGLE_MAGIC | thin::MULTIPLE_MAGIC => {
            let header = thin::Header::read(&mut input)?;
            (
                RefEventArtifactKind::Thin,
                header.project,
                header.objects,
                header.receipts,
                Some(header.event),
            )
        }
        _ => return Err(invalid("unsupported reference event artifact format")),
    };
    limits.counts(
        objects,
        0,
        receipts
            .checked_add(1)
            .ok_or(Error::Limit("event artifact transactions"))?,
    )?;
    visit(RefEventFrame {
        kind: RefEventFrameKind::Prefix,
        offset: 0,
        length: input.bytes,
        hash: ContentId::from_bytes(input.hash.clone().finalize().into()),
    })?;
    let mut previous = None;
    for _ in 0..objects {
        let offset = input.bytes;
        let key = input.array::<32>()?;
        ordered(&mut previous, key)?;
        let bytes = input.field(
            limits
                .max_object_bytes
                .min(max_frame_bytes.saturating_sub(40) as u64),
        )?;
        let id = ContentId::from_bytes(key);
        if !matches!(
            bytes.get(3).copied(),
            Some(codec::BLOB | codec::NODE | codec::REVISION | codec::MERGE_REVISION)
        ) || ContentId::hash(&bytes) != id
        {
            return Err(invalid("event artifact object identity mismatch"));
        }
        visit(frame(
            RefEventFrameKind::Object(id),
            offset,
            &[&key, &(bytes.len() as u64).to_be_bytes(), &bytes],
        ))?;
    }
    let mut previous = None;
    for _ in 0..receipts {
        let offset = input.bytes;
        let key = input.array::<16>()?;
        ordered(&mut previous, key)?;
        let value = input.array::<64>()?;
        visit(frame(RefEventFrameKind::Receipt, offset, &[&key, &value]))?;
    }
    let offset = input.bytes;
    let key = input.array::<16>()?;
    let bytes = input.field(
        limits
            .max_object_bytes
            .min(MAX_REF_UPDATE_EVENT_BYTES as u64)
            .min(max_frame_bytes.saturating_sub(24) as u64),
    )?;
    let event = RefUpdateEvent::decode(&bytes)?;
    let event_id = event.id()?;
    if event.request.project != project
        || event.request.transaction.as_bytes() != &key
        || expected_event.is_some_and(|id| id != event_id)
        || event.canonical_bytes()? != bytes
    {
        return Err(invalid(
            "event artifact key, identity or canonical bytes disagree",
        ));
    }
    visit(frame(
        RefEventFrameKind::Event,
        offset,
        &[&key, &(bytes.len() as u64).to_be_bytes(), &bytes],
    ))?;
    let offset = input.bytes;
    let (checksum, bytes) = input.finish()?;
    visit(frame(
        RefEventFrameKind::Trailer,
        offset,
        &[checksum.as_bytes()],
    ))?;
    limits.deadline(start)?;
    Ok(RefEventArtifact {
        kind,
        project,
        checksum,
        event: event_id,
        bytes,
        objects,
        receipts,
    })
}
