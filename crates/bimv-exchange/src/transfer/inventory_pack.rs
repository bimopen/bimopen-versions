// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::{Chunk, ChunkKind, Deadline, Limits, Manifest, manifest::block_inventory, sender};
use bimv_core::{
    ContentId, Error, ProjectId, Result,
    project_directory::{
        InventoryPackEndpoints, InventoryPackLimits, read_experimental_inventory_pack,
    },
};
use sha2::{Digest, Sha256};
use std::io::{self, BufReader, Read};
use std::path::Path;

/// Reserved experimental transport profile. It does not negotiate native admission.
pub(super) const INVENTORY_PACK_PROFILE: u8 = 6;

struct PackBlocks<R> {
    input: R,
    deadline: Deadline,
    total: u64,
    consumed: u64,
    pending: usize,
    hash: Sha256,
    chunks: Vec<Chunk>,
}

impl<R> PackBlocks<R> {
    fn new(
        input: R,
        total: u64,
        pack: InventoryPackLimits,
        limits: Limits,
        deadline: Deadline,
    ) -> Result<Self> {
        let chunks = block_inventory(
            total,
            pack.max_total_bytes.min(limits.max_bundle_bytes),
            limits,
        )?;
        Ok(Self {
            input,
            deadline,
            total,
            consumed: 0,
            pending: 0,
            hash: Sha256::new(),
            chunks,
        })
    }

    fn flush_block(&mut self) {
        let length = self.pending as u64;
        self.chunks.push(Chunk {
            kind: ChunkKind::Block,
            offset: self.consumed - length,
            length,
            hash: ContentId::from_bytes(self.hash.finalize_reset().into()),
            object: None,
        });
        self.pending = 0;
    }

    fn finish(mut self) -> Result<Vec<Chunk>> {
        self.deadline.check()?;
        if self.consumed != self.total {
            return Err(Error::Integrity(
                "inventory pack carrier length differs".into(),
            ));
        }
        if self.pending != 0 {
            self.flush_block();
        }
        Ok(self.chunks)
    }
}

impl<R: Read> Read for PackBlocks<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        self.deadline
            .check()
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "transfer duration"))?;
        if out.is_empty() {
            return Ok(0);
        }
        if self.consumed == self.total {
            if self.input.read(&mut out[..1])? == 0 {
                return Ok(0);
            }
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "inventory pack carrier has extra bytes",
            ));
        }
        let cap = (self.total - self.consumed).min(out.len() as u64) as usize;
        let count = self.input.read(&mut out[..cap])?;
        let mut bytes = &out[..count];
        while !bytes.is_empty() {
            let piece = bytes.len().min(super::REPLICA_BLOCK_BYTES - self.pending);
            self.hash.update(&bytes[..piece]);
            bytes = &bytes[piece..];
            self.pending += piece;
            self.consumed += piece as u64;
            if self.pending == super::REPLICA_BLOCK_BYTES {
                self.flush_block();
            }
        }
        Ok(count)
    }
}

fn bounded_pack(mut pack: InventoryPackLimits, limits: Limits) -> InventoryPackLimits {
    pack.max_total_bytes = pack.max_total_bytes.min(limits.max_bundle_bytes);
    pack.max_objects = u64::from(pack.max_objects).min(limits.max_objects) as u32;
    pack
}

fn endpoint_commitment(endpoints: InventoryPackEndpoints) -> ContentId {
    let mut digest = Sha256::new();
    digest.update(b"BIMV experimental inventory pack endpoints v1\0");
    digest.update(endpoints.base.as_bytes());
    digest.update(endpoints.head.as_bytes());
    ContentId::from_bytes(digest.finalize().into())
}

/// Check exact pack framing and build its experimental transport manifest in
/// one pass. Both manifest commitments bind the exact base and head. Fixed
/// blocks independently commit their byte ranges.
pub fn build_inventory_pack_manifest(
    carrier: &Path,
    project: ProjectId,
    endpoints: InventoryPackEndpoints,
    pack: InventoryPackLimits,
    limits: Limits,
) -> Result<Manifest> {
    let deadline = Deadline::new(limits.max_duration);
    let file = sender::open_regular(carrier)?;
    let total_bytes = file.metadata()?.len();
    let pack = bounded_pack(pack, limits);
    let mut blocks = PackBlocks::new(BufReader::new(file), total_bytes, pack, limits, deadline)?;
    read_experimental_inventory_pack(&mut blocks, endpoints, pack, |_, _| deadline.check())?;
    if blocks.input.get_ref().metadata()?.len() != total_bytes {
        return Err(Error::Integrity(
            "inventory pack carrier length changed".into(),
        ));
    }
    let commitment = endpoint_commitment(endpoints);
    let manifest = Manifest {
        project,
        exchange_profile: INVENTORY_PACK_PROFILE,
        backup_profile: 0,
        checksum: commitment,
        backup_snapshot: commitment,
        total_bytes,
        chunks: blocks.finish()?,
    };
    manifest.validated_id(limits, deadline)?;
    Ok(manifest)
}

fn check_binding(
    manifest: &Manifest,
    project: ProjectId,
    endpoints: InventoryPackEndpoints,
    limits: Limits,
    deadline: Deadline,
) -> Result<()> {
    let commitment = endpoint_commitment(endpoints);
    if !manifest.is_inventory_pack()
        || manifest.project != project
        || manifest.checksum != commitment
        || manifest.backup_snapshot != commitment
    {
        return Err(Error::Integrity(
            "inventory pack transfer binding disagrees".into(),
        ));
    }
    manifest.validated_id(limits, deadline)?;
    Ok(())
}

impl Manifest {
    /// Check the exact project and endpoint commitments before opening a cache.
    pub fn check_inventory_binding(
        &self,
        project: ProjectId,
        endpoints: InventoryPackEndpoints,
        limits: Limits,
    ) -> Result<()> {
        check_binding(
            self,
            project,
            endpoints,
            limits,
            Deadline::new(limits.max_duration),
        )
    }
}

impl super::Receiver {
    /// Stage an exact retained transfer without modifying repository state.
    /// Cached blocks are checked as they are read. The caller must still
    /// verify the referenced closure before publishing a revision.
    pub fn stage_inventory_pack(
        &self,
        project: ProjectId,
        endpoints: InventoryPackEndpoints,
        pack: InventoryPackLimits,
        limits: Limits,
    ) -> Result<bimv_core::project_directory::StagedInventoryPack> {
        let deadline = Deadline::new(limits.max_duration);
        let manifest = self.manifest();
        check_binding(manifest, project, endpoints, limits, deadline)?;
        let pack = bounded_pack(pack, limits);
        let mut blocks = PackBlocks::new(
            self.inventory_pack_blocks()?,
            manifest.total_bytes,
            pack,
            limits,
            deadline,
        )?;
        let staged =
            bimv_core::project_directory::StagedInventoryPack::stage(&mut blocks, endpoints, pack)?;
        if blocks.finish()? != manifest.chunks {
            return Err(Error::Integrity(
                "inventory pack transfer block commitments differ".into(),
            ));
        }
        deadline.check()?;
        Ok(staged)
    }
}

/// Verify an experimental carrier from a reader, for example retained blocks.
/// Frames remain provisional until this function succeeds. This checks only
/// carrier commitments and pack framing, not the referenced inventory closure.
pub fn read_inventory_pack_carrier(
    reader: impl Read,
    manifest: &Manifest,
    project: ProjectId,
    endpoints: InventoryPackEndpoints,
    pack: InventoryPackLimits,
    limits: Limits,
    mut stage: impl FnMut(ContentId, &[u8]) -> Result<()>,
) -> Result<()> {
    let deadline = Deadline::new(limits.max_duration);
    check_binding(manifest, project, endpoints, limits, deadline)?;
    let pack = bounded_pack(pack, limits);
    let mut blocks = PackBlocks::new(reader, manifest.total_bytes, pack, limits, deadline)?;
    read_experimental_inventory_pack(&mut blocks, endpoints, pack, |id, bytes| {
        deadline.check()?;
        stage(id, bytes)
    })?;
    if blocks.finish()? != manifest.chunks {
        return Err(Error::Integrity(
            "inventory pack transfer block commitments differ".into(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ExchangeLimits, transfer::Receiver};
    use bimv_core::project_directory::{StagedInventoryPack, write_experimental_inventory_pack};

    #[test]
    fn binds_exact_endpoints_and_validates_frames_across_block_boundaries() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("pack");
        let project = ProjectId::from_bytes([1; 16]);
        let endpoints = InventoryPackEndpoints {
            base: ContentId::hash(b"base"),
            head: ContentId::hash(b"head"),
        };
        let pack = InventoryPackLimits {
            max_objects: 1,
            max_object_bytes: 2 << 20,
            max_total_bytes: 3 << 20,
        };
        let limits = Limits::default();
        let payload = vec![42; super::super::REPLICA_BLOCK_BYTES];
        let id = ContentId::hash(&payload);
        let mut bytes = Vec::new();
        write_experimental_inventory_pack(&mut bytes, endpoints, &[(id, &payload)], pack).unwrap();
        std::fs::write(&path, &bytes).unwrap();
        let manifest =
            build_inventory_pack_manifest(&path, project, endpoints, pack, limits).unwrap();
        assert_eq!(manifest.chunks.len(), 2);
        assert_eq!(
            manifest.chunks[0].hash,
            ContentId::hash(&bytes[..super::super::REPLICA_BLOCK_BYTES])
        );
        let mut frames = 0;
        read_inventory_pack_carrier(
            bytes.as_slice(),
            &manifest,
            project,
            endpoints,
            pack,
            limits,
            |actual, frame| {
                assert_eq!(actual, id);
                assert_eq!(frame, payload);
                frames += 1;
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(frames, 1);

        let cache_builder = tempfile::Builder::new();
        #[cfg(unix)]
        let mut cache_builder = cache_builder;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            cache_builder.permissions(std::fs::Permissions::from_mode(0o700));
        }
        let cache = cache_builder.tempdir().unwrap();
        let mut receiver = Receiver::open(cache.path(), manifest.clone(), limits).unwrap();
        let transfer = receiver.id();
        receiver
            .receive_chunk(0, &bytes[..super::super::REPLICA_BLOCK_BYTES])
            .unwrap();
        drop(receiver);
        let mut receiver = Receiver::resume_existing(cache.path(), transfer, limits).unwrap();
        assert_eq!(receiver.missing().unwrap(), vec![1]);
        receiver
            .receive_chunk(1, &bytes[super::super::REPLICA_BLOCK_BYTES..])
            .unwrap();
        let staged =
            StagedInventoryPack::stage(receiver.inventory_pack_blocks().unwrap(), endpoints, pack)
                .unwrap();
        assert_eq!(staged.read_object(id, payload.len()).unwrap(), payload);
        let staging = tempfile::tempdir().unwrap();
        assert!(
            receiver
                .verify(staging.path(), ExchangeLimits::default())
                .is_err()
        );

        let other_head = InventoryPackEndpoints {
            head: endpoints.base,
            ..endpoints
        };
        assert!(build_inventory_pack_manifest(&path, project, other_head, pack, limits).is_err());
        let mut wrong_block = manifest;
        wrong_block.chunks[0].hash = id;
        assert!(
            read_inventory_pack_carrier(
                bytes.as_slice(),
                &wrong_block,
                project,
                endpoints,
                pack,
                limits,
                |_, _| Ok(())
            )
            .is_err()
        );
    }
}
