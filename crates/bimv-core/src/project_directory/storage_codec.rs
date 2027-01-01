// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::{DirectoryEncodingLimits, ProjectArtifact, ProjectDirectory};
use crate::{ProjectId, Result, adapter::OperationContext, codec};

impl ProjectDirectory {
    /// Encode a repository-framed directory object.
    pub fn encode_native_object(&self, limits: DirectoryEncodingLimits) -> Result<Vec<u8>> {
        self.encode_with_prefix(limits, &codec::header(codec::PROJECT_DIRECTORY))
    }

    /// Decode one directory object without opening any referenced children.
    pub fn decode_native_object(bytes: &[u8], limits: DirectoryEncodingLimits) -> Result<Self> {
        Self::decode_with_prefix(bytes, limits, &codec::header(codec::PROJECT_DIRECTORY))
    }
}

impl ProjectArtifact {
    /// Encode a repository-framed artifact descriptor.
    pub fn encode_native_object(&self, context: &mut OperationContext<'_>) -> Result<Vec<u8>> {
        self.encode_with_prefix(context, &codec::header(codec::PROJECT_ARTIFACT))
    }

    /// Decode one descriptor and check its project and adapter declaration.
    pub fn decode_native_object(
        bytes: &[u8],
        expected_project: ProjectId,
        context: &mut OperationContext<'_>,
    ) -> Result<Self> {
        Self::decode_with_prefix(
            bytes,
            expected_project,
            context,
            &codec::header(codec::PROJECT_ARTIFACT),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ContentId, Error,
        adapter::{
            AdapterDeclaration, Clock, ModelAdapter, NeverCancelled, OperationLimits,
            opaque::OpaqueAdapter,
        },
        project_directory::{DirectoryEntry, DirectoryTarget},
    };
    use std::time::Duration;

    struct FixedClock;
    impl Clock for FixedClock {
        fn now(&self) -> Duration {
            Duration::ZERO
        }
    }

    #[test]
    fn native_objects_have_distinct_kinds_and_keep_canonical_experimental_bodies() {
        let project = ProjectId::from_bytes([1; 16]);
        let adapter = OpaqueAdapter::default();
        let artifact = ProjectArtifact {
            identity: ContentId::hash(b"birth"),
            declaration: AdapterDeclaration {
                project,
                lineage: Vec::new(),
                descriptor: adapter.descriptor().clone(),
            },
            record_root: Some(ContentId::hash(b"payload")),
        };
        let mut context =
            OperationContext::new(OperationLimits::default(), &FixedClock, &NeverCancelled)
                .unwrap();
        let native_artifact = artifact.encode_native_object(&mut context).unwrap();
        let experimental_artifact = artifact.encode_experimental(&mut context).unwrap();
        let artifact_header = codec::header(codec::PROJECT_ARTIFACT);
        assert!(native_artifact.starts_with(&artifact_header));
        assert!(experimental_artifact.ends_with(&native_artifact[artifact_header.len()..]));
        assert_eq!(
            ProjectArtifact::decode_native_object(&native_artifact, project, &mut context).unwrap(),
            artifact
        );
        assert!(
            ProjectArtifact::decode_native_object(&experimental_artifact, project, &mut context)
                .is_err()
        );
        assert!(
            ProjectArtifact::decode_experimental(&native_artifact, project, &mut context).is_err()
        );

        let limits = DirectoryEncodingLimits {
            max_entries: 2,
            max_name_bytes: 64,
            max_encoded_bytes: 256,
        };
        let entry = DirectoryEntry::new(
            "name".into(),
            "name".into(),
            DirectoryTarget::Artifact(ContentId::hash(&native_artifact)),
        )
        .unwrap();
        let directory = ProjectDirectory::new(vec![entry], 2, 64).unwrap();
        let native_directory = directory.encode_native_object(limits).unwrap();
        let experimental_directory = directory.encode_experimental(limits).unwrap();
        let directory_header = codec::header(codec::PROJECT_DIRECTORY);
        assert!(native_directory.starts_with(&directory_header));
        assert!(experimental_directory.ends_with(&native_directory[directory_header.len()..]));
        assert_eq!(
            ProjectDirectory::decode_native_object(&native_directory, limits).unwrap(),
            directory
        );
        assert!(ProjectDirectory::decode_native_object(&experimental_directory, limits).is_err());
        assert!(ProjectDirectory::decode_experimental(&native_directory, limits).is_err());
        assert!(
            ProjectArtifact::decode_native_object(&native_directory, project, &mut context)
                .is_err()
        );
        assert!(matches!(
            ProjectDirectory::decode_native_object(
                &native_directory,
                DirectoryEncodingLimits {
                    max_encoded_bytes: native_directory.len() - 1,
                    ..limits
                }
            ),
            Err(Error::Limit(_))
        ));
    }
}
