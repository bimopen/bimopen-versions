// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later

use crate::{
    ContentId, Error, ProjectId, Result,
    adapter::{
        AdapterDeclaration, OperationContext,
        codec::{decode_declaration, encode_declaration},
    },
    codec::{Reader, put_bytes, put_option},
};

const PREFIX: &[u8] = b"BIMV-PROJECT-ARTIFACT-EXPERIMENT\x01";

/// Standalone experimental artifact descriptor. The identity commitment is
/// supplied by the caller and is independent of the path and payload root.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProjectArtifact {
    pub identity: ContentId,
    pub declaration: AdapterDeclaration,
    pub record_root: Option<ContentId>,
}

impl ProjectArtifact {
    pub fn encode_experimental(&self, context: &mut OperationContext<'_>) -> Result<Vec<u8>> {
        self.encode_with_prefix(context, PREFIX)
    }

    pub(super) fn encode_with_prefix(
        &self,
        context: &mut OperationContext<'_>,
        prefix: &[u8],
    ) -> Result<Vec<u8>> {
        let declaration = encode_declaration(&self.declaration, context)?;
        let frame_bytes = prefix.len() + 32 + 1 + 8 + 32 * usize::from(self.record_root.is_some());
        context.charge_metadata(frame_bytes)?;
        context.charge_output(frame_bytes)?;
        context.charge_work(frame_bytes)?;
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(frame_bytes + declaration.len())
            .map_err(|_| Error::Limit("project artifact allocation"))?;
        bytes.extend_from_slice(prefix);
        bytes.extend_from_slice(self.identity.as_bytes());
        put_option(&mut bytes, self.record_root);
        put_bytes(&mut bytes, &declaration);
        Ok(bytes)
    }

    /// Check the exact project and declaration. The caller must still verify
    /// that the record root contains the declared adapter projection.
    pub fn decode_experimental(
        bytes: &[u8],
        expected_project: ProjectId,
        context: &mut OperationContext<'_>,
    ) -> Result<Self> {
        Self::decode_with_prefix(bytes, expected_project, context, PREFIX)
    }

    pub(super) fn decode_with_prefix(
        bytes: &[u8],
        expected_project: ProjectId,
        context: &mut OperationContext<'_>,
        prefix: &[u8],
    ) -> Result<Self> {
        let mut reader = Reader::with_prefix(bytes, prefix)?;
        let identity = ContentId::from_bytes(reader.array()?);
        let record_root = reader.option()?;
        let declaration = reader.bytes(context.limits().max_metadata_bytes)?;
        reader.finish()?;
        let frame_bytes = bytes.len() - declaration.len();
        context.charge_input(frame_bytes)?;
        context.charge_metadata(frame_bytes)?;
        context.charge_work(frame_bytes)?;
        let declaration = decode_declaration(declaration, context)?;
        if declaration.project != expected_project {
            return Err(Error::Integrity(
                "foreign project artifact declaration".into(),
            ));
        }
        Ok(Self {
            identity,
            declaration,
            record_root,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapter::{
        Clock, ModelAdapter, NeverCancelled, OperationLimits,
        opaque::{DEFAULT_CHUNK_BYTES, OpaqueAdapter},
    };
    use std::time::Duration;

    struct FixedClock;
    impl Clock for FixedClock {
        fn now(&self) -> Duration {
            Duration::ZERO
        }
    }

    #[test]
    fn binds_exact_declaration_and_root_independently_of_artifact_identity() {
        let project = ProjectId::from_bytes([1; 16]);
        let adapter = OpaqueAdapter::new(DEFAULT_CHUNK_BYTES).unwrap();
        let mut artifact = ProjectArtifact {
            identity: ContentId::hash(b"artifact birth"),
            declaration: AdapterDeclaration {
                project,
                lineage: Vec::new(),
                descriptor: adapter.descriptor().clone(),
            },
            record_root: Some(ContentId::hash(b"first root")),
        };
        let mut context =
            OperationContext::new(OperationLimits::default(), &FixedClock, &NeverCancelled)
                .unwrap();
        let first = artifact.encode_experimental(&mut context).unwrap();
        assert_eq!(
            ProjectArtifact::decode_experimental(&first, project, &mut context).unwrap(),
            artifact
        );
        assert!(
            ProjectArtifact::decode_experimental(
                &first,
                ProjectId::from_bytes([2; 16]),
                &mut context
            )
            .is_err()
        );
        assert!(
            ProjectArtifact::decode_experimental(&first[..first.len() - 1], project, &mut context)
                .is_err()
        );
        artifact.record_root = Some(ContentId::hash(b"second root"));
        let second = artifact.encode_experimental(&mut context).unwrap();
        assert_ne!(ContentId::hash(&first), ContentId::hash(&second));
        let changed = ProjectArtifact::decode_experimental(&second, project, &mut context).unwrap();
        assert_eq!(changed.identity, artifact.identity);
    }
}
