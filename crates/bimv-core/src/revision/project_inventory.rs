// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::{
    MAX_MERGE_PARENTS, MAX_REVISION_MESSAGE_BYTES, RevisionContent, message, validate_parents,
};
use crate::{
    ContentId, Error, ProjectId, Result, TransactionId,
    adapter::OperationContext,
    codec::{self, Reader, put_bytes},
    project_directory::{DirectoryEncodingLimits, ProjectArtifact, ProjectDirectory},
};

const PREFIX: &[u8] = b"BIMV-PROJECT-REVISION-EXPERIMENT\x01";

const STORED_SCHEMA: u16 = 1;
pub(crate) const MAX_STORED_PROJECT_REVISION_BYTES: usize =
    4 + 2 + 16 + 16 + 1 + MAX_MERGE_PARENTS * 32 + 32 + 32 + 8 + MAX_REVISION_MESSAGE_BYTES;

/// Experimental project revision. The directory root is a content edge.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProjectInventoryRevision {
    pub project: ProjectId,
    pub transaction: TransactionId,
    pub parents: Vec<ContentId>,
    pub directory_root: ContentId,
    pub request: ContentId,
    pub message: String,
}

impl ProjectInventoryRevision {
    pub fn content(&self) -> RevisionContent {
        RevisionContent::Inventory(self.directory_root)
    }

    /// Verify the directory and artifact descriptor closure. The object
    /// loader must check the supplied byte ceiling before copying bytes.
    /// The record verifier checks the payload against the exact declaration.
    /// Parent ancestry is checked separately.
    pub fn verify_experimental_content(
        &self,
        directory_limits: DirectoryEncodingLimits,
        max_depth: usize,
        context: &mut OperationContext<'_>,
        load_object: impl Fn(ContentId, usize) -> Result<Vec<u8>>,
        mut verify_records: impl FnMut(&ProjectArtifact, &mut OperationContext<'_>) -> Result<()>,
    ) -> Result<()> {
        let load_directory = |id, context: &mut OperationContext<'_>| {
            let bytes = checked_object(
                id,
                directory_limits.max_encoded_bytes,
                &load_object,
                context,
            )?;
            context.charge_input(bytes.len())?;
            ProjectDirectory::decode_experimental(&bytes, directory_limits)
        };
        let root = load_directory(self.directory_root, context)?;
        root.visit_artifacts(max_depth, context, load_directory, |id, context| {
            let bytes = checked_object(
                id,
                context.limits().max_metadata_bytes,
                &load_object,
                context,
            )?;
            let artifact = ProjectArtifact::decode_experimental(&bytes, self.project, context)?;
            verify_records(&artifact, context)
        })
    }

    /// Encode a standalone experimental envelope for qualification fixtures.
    pub fn encode_experimental(&self) -> Result<Vec<u8>> {
        self.encode_body(PREFIX.to_vec())
    }

    /// Encode the canonical native object. The caller must enforce the
    /// repository profile before storing or publishing this revision.
    pub(crate) fn encode_stored(&self) -> Result<Vec<u8>> {
        let mut bytes = codec::header(codec::PROJECT_REVISION);
        bytes.extend_from_slice(&STORED_SCHEMA.to_be_bytes());
        self.encode_body(bytes)
    }

    fn encode_body(&self, mut bytes: Vec<u8>) -> Result<Vec<u8>> {
        if self.parents.len() > 1 {
            validate_parents(&self.parents)?;
        }
        if self.message.len() > MAX_REVISION_MESSAGE_BYTES {
            return Err(Error::Integrity(
                "oversized project revision message".into(),
            ));
        }
        bytes.extend_from_slice(self.project.as_bytes());
        bytes.extend_from_slice(self.transaction.as_bytes());
        bytes.push(self.parents.len() as u8);
        for parent in &self.parents {
            bytes.extend_from_slice(parent.as_bytes());
        }
        bytes.extend_from_slice(self.directory_root.as_bytes());
        bytes.extend_from_slice(self.request.as_bytes());
        put_bytes(&mut bytes, self.message.as_bytes());
        Ok(bytes)
    }

    /// Parse the experimental envelope. A storage reader must separately
    /// verify the exact project, parents and referenced directory closure.
    pub fn decode_experimental(bytes: &[u8]) -> Result<Self> {
        Self::decode_body(Reader::with_prefix(bytes, PREFIX)?)
    }

    /// Decode only the versioned native object. Profile and closure checks
    /// remain the responsibility of the repository reader.
    pub(crate) fn decode_stored(bytes: &[u8]) -> Result<Self> {
        if bytes.len() > MAX_STORED_PROJECT_REVISION_BYTES {
            return Err(Error::Integrity("oversized stored project revision".into()));
        }
        let mut reader = Reader::new(bytes, codec::PROJECT_REVISION)?;
        if u16::from_be_bytes(reader.array()?) != STORED_SCHEMA {
            return Err(Error::Integrity(
                "unsupported stored project revision schema".into(),
            ));
        }
        Self::decode_body(reader)
    }

    fn decode_body(mut reader: Reader<'_>) -> Result<Self> {
        let project = ProjectId::from_bytes(reader.array()?);
        let transaction = TransactionId::from_bytes(reader.array()?);
        let parent_count = usize::from(reader.array::<1>()?[0]);
        if parent_count > MAX_MERGE_PARENTS {
            return Err(Error::Integrity(
                "invalid project revision parent count".into(),
            ));
        }
        let parents = (0..parent_count)
            .map(|_| reader.array().map(ContentId::from_bytes))
            .collect::<Result<Vec<_>>>()?;
        if parent_count > 1 {
            validate_parents(&parents)?;
        }
        let directory_root = ContentId::from_bytes(reader.array()?);
        let request = ContentId::from_bytes(reader.array()?);
        let message = message(&mut reader)?.to_owned();
        reader.finish()?;
        Ok(Self {
            project,
            transaction,
            parents,
            directory_root,
            request,
            message,
        })
    }
}

fn checked_object(
    id: ContentId,
    max_bytes: usize,
    load: &impl Fn(ContentId, usize) -> Result<Vec<u8>>,
    context: &mut OperationContext<'_>,
) -> Result<Vec<u8>> {
    context.check()?;
    let bytes = load(id, max_bytes)?;
    if bytes.len() > max_bytes {
        return Err(Error::Limit("project inventory object bytes"));
    }
    context.charge_work(bytes.len())?;
    if ContentId::hash(&bytes) != id {
        return Err(Error::Integrity(
            "project inventory object ID mismatch".into(),
        ));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::revision::{Revision, RevisionEnvelope};

    #[test]
    fn stored_envelope_binds_kind_schema_and_canonical_parent_order() {
        let mut revision = ProjectInventoryRevision {
            project: ProjectId::from_bytes([1; 16]),
            transaction: TransactionId::from_bytes([2; 16]),
            parents: vec![
                ContentId::from_bytes([9; 32]),
                ContentId::from_bytes([4; 32]),
                ContentId::from_bytes([5; 32]),
            ],
            directory_root: ContentId::from_bytes([6; 32]),
            request: ContentId::from_bytes([7; 32]),
            message: "Stored inventory".into(),
        };
        let experimental = revision.encode_experimental().unwrap();
        let stored = revision.encode_stored().unwrap();
        let mut prefix = codec::header(codec::PROJECT_REVISION);
        prefix.extend_from_slice(&STORED_SCHEMA.to_be_bytes());
        assert_eq!(&stored[..prefix.len()], prefix.as_slice());
        assert_eq!(&stored[prefix.len()..], &experimental[PREFIX.len()..]);
        assert_eq!(
            ProjectInventoryRevision::decode_stored(&stored).unwrap(),
            revision
        );
        assert!(ProjectInventoryRevision::decode_stored(&experimental).is_err());
        assert!(ProjectInventoryRevision::decode_experimental(&stored).is_err());
        assert!(ProjectInventoryRevision::decode_stored(&stored[..stored.len() - 1]).is_err());
        let mut unsupported = stored;
        unsupported[prefix.len() - 1] = 2;
        assert!(ProjectInventoryRevision::decode_stored(&unsupported).is_err());

        revision.parents.swap(1, 2);
        assert!(revision.encode_stored().is_err());
        revision.parents.swap(1, 2);
        revision.message = "x".repeat(MAX_REVISION_MESSAGE_BYTES + 1);
        assert!(revision.encode_stored().is_err());
    }

    #[test]
    fn legacy_parent_keeps_exact_bytes_and_id() {
        let project = ProjectId::from_bytes([1; 16]);
        let request = ContentId::from_bytes([3; 32]);
        let legacy = RevisionEnvelope::Linear(Revision {
            project,
            transaction: TransactionId::from_bytes([1; 16]),
            parent: None,
            root: None,
            request,
            message: "Legacy model".into(),
        });
        let legacy_bytes = legacy.encode().unwrap();
        let parent = ContentId::hash(&legacy_bytes);
        let mut transition = ProjectInventoryRevision {
            project,
            transaction: TransactionId::from_bytes([2; 16]),
            parents: vec![parent],
            directory_root: ContentId::from_bytes([9; 32]),
            request,
            message: "Enable project inventory".into(),
        };
        let encoded = transition.encode_experimental().unwrap();
        let reopened = ProjectInventoryRevision::decode_experimental(&encoded).unwrap();
        assert_eq!(reopened, transition);
        assert_eq!(reopened.parents, [parent]);
        assert_eq!(
            reopened.content(),
            RevisionContent::Inventory(reopened.directory_root)
        );
        assert_ne!(reopened.directory_root, parent);
        let old = RevisionEnvelope::decode(&legacy_bytes).unwrap();
        assert_eq!(old.content(), RevisionContent::Records(None));
        assert_eq!(old.encode().unwrap(), legacy_bytes);
        assert_eq!(ContentId::hash(&old.encode().unwrap()), parent);
        assert!(RevisionEnvelope::decode(&encoded).is_err());
        assert!(ProjectInventoryRevision::decode_experimental(&legacy_bytes).is_err());
        assert!(
            ProjectInventoryRevision::decode_experimental(&encoded[..encoded.len() - 1]).is_err()
        );
        transition.parents.push(parent);
        assert!(transition.encode_experimental().is_err());
    }
}
