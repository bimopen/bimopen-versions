// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::{InventoryPackEndpoints, InventoryPackLimits, read_experimental_inventory_pack};
use crate::{ContentId, Error, Result};
use redb::{Database, Durability, ReadableDatabase, TableDefinition};
use std::io::Read;

const FRAMES: TableDefinition<&[u8], &[u8]> = TableDefinition::new("inventory_pack_frames");
const CACHE_BYTES: usize = 4 * 1024 * 1024;

/// Private staging for a fully parsed experimental inventory pack.
/// This records frame integrity only. Its database is disposable, and no
/// repository reference or closure is verified by staging the frames.
/// Pack limits bound logical input bytes. Database pages use additional
/// temporary space.
pub struct StagedInventoryPack {
    db: Database,
    endpoints: InventoryPackEndpoints,
}

impl StagedInventoryPack {
    /// Stage verified frames into an anonymous temporary file. The temporary
    /// transaction commits only after the parser accepts the complete stream.
    pub fn stage(
        reader: impl Read,
        endpoints: InventoryPackEndpoints,
        limits: InventoryPackLimits,
    ) -> Result<Self> {
        let file = tempfile::tempfile()?;
        let db = Database::builder()
            .set_cache_size(CACHE_BYTES)
            .create_file(file)?;
        let mut write = db.begin_write()?;
        write.set_durability(Durability::None)?;
        {
            let mut frames = write.open_table(FRAMES)?;
            read_experimental_inventory_pack(reader, endpoints, limits, |id, bytes| {
                frames.insert(id.as_bytes().as_slice(), bytes)?;
                Ok(())
            })?;
        }
        write.commit()?;
        Ok(Self { db, endpoints })
    }

    pub(crate) fn begin_read(&self) -> Result<redb::ReadTransaction> {
        Ok(self.db.begin_read()?)
    }

    pub(crate) fn open_frames(
        read: &redb::ReadTransaction,
    ) -> Result<redb::ReadOnlyTable<&'static [u8], &'static [u8]>> {
        Ok(read.open_table(FRAMES)?)
    }

    pub fn endpoints(&self) -> InventoryPackEndpoints {
        self.endpoints
    }

    /// Check the byte ceiling before copying the object. Returned bytes are
    /// checked against the exact object ID again.
    pub fn read_object(&self, id: ContentId, max_bytes: usize) -> Result<Vec<u8>> {
        let read = self.db.begin_read()?;
        let frames = read.open_table(FRAMES)?;
        let row = frames
            .get(id.as_bytes().as_slice())?
            .ok_or(Error::Missing(id))?;
        let bytes = row.value();
        if bytes.len() > max_bytes {
            return Err(Error::Limit("staged inventory object bytes"));
        }
        if ContentId::hash(bytes) != id {
            return Err(Error::Integrity(
                "staged inventory object ID mismatch".into(),
            ));
        }
        let mut object = Vec::new();
        object
            .try_reserve_exact(bytes.len())
            .map_err(|_| Error::Limit("staged inventory object allocation"))?;
        object.extend_from_slice(bytes);
        Ok(object)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project_directory::write_experimental_inventory_pack;
    use std::io::{Error as IoError, ErrorKind};

    const LIMITS: InventoryPackLimits = InventoryPackLimits {
        max_objects: 4,
        max_object_bytes: 256,
        max_total_bytes: 1024,
    };

    #[test]
    fn stages_only_a_complete_pack_and_bounds_exact_object_reads() {
        let endpoints = InventoryPackEndpoints {
            base: ContentId::hash(b"base"),
            head: ContentId::hash(b"head"),
        };
        let object = b"example metadata object";
        let id = ContentId::hash(object);
        let mut wire = Vec::new();
        write_experimental_inventory_pack(&mut wire, endpoints, &[(id, object)], LIMITS).unwrap();
        let staged = StagedInventoryPack::stage(wire.as_slice(), endpoints, LIMITS).unwrap();
        assert_eq!(staged.endpoints(), endpoints);
        assert_eq!(
            staged.read_object(id, object.len()).unwrap(),
            object.as_slice()
        );
        assert!(matches!(
            staged.read_object(id, object.len() - 1),
            Err(Error::Limit("staged inventory object bytes"))
        ));
        assert!(matches!(
            staged.read_object(endpoints.head, 256),
            Err(Error::Missing(missing)) if missing == endpoints.head
        ));
        assert!(StagedInventoryPack::stage(&wire[..wire.len() - 1], endpoints, LIMITS).is_err());
        let unavailable = wire.as_slice().chain(Unavailable);
        assert!(matches!(
            StagedInventoryPack::stage(unavailable, endpoints, LIMITS),
            Err(Error::Io(error)) if error.kind() == ErrorKind::ConnectionReset
        ));
    }

    struct Unavailable;

    impl Read for Unavailable {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            Err(IoError::from(ErrorKind::ConnectionReset))
        }
    }
}
