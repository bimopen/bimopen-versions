// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::ProjectArtifact;
use crate::{
    ContentId, Error, Repository, Result,
    adapter::{OperationContext, RecordSink},
    codec::{self, Reader},
    tree,
};
use redb::ReadableTable;

pub(super) fn read_node(
    objects: &impl ReadableTable<&'static [u8], &'static [u8]>,
    id: ContentId,
    context: &mut OperationContext<'_>,
) -> Result<tree::Node> {
    context.check()?;
    let row = objects
        .get(id.as_bytes().as_slice())?
        .ok_or(Error::Missing(id))?;
    let bytes = row.value();
    if bytes.len() > tree::MAX_NODE_BYTES {
        return Err(Error::Integrity(
            "oversized project artifact tree node".into(),
        ));
    }
    context.charge_work(bytes.len() + 1)?;
    if ContentId::hash(bytes) != id {
        return Err(Error::Integrity(
            "project artifact tree node ID mismatch".into(),
        ));
    }
    tree::Node::decode(bytes)
}

pub(super) fn check_blob(
    bytes: &[u8],
    id: ContentId,
    cap: usize,
    context: &mut OperationContext<'_>,
) -> Result<()> {
    Reader::new(bytes, codec::BLOB)?;
    if bytes.len() - 4 > cap.min(context.remaining_input_bytes()) {
        return Err(Error::Limit("project artifact record bytes"));
    }
    context.charge_work(bytes.len())?;
    if ContentId::hash(bytes) != id {
        return Err(Error::Integrity(
            "project artifact value ID mismatch".into(),
        ));
    }
    Ok(())
}

impl Repository {
    /// Stream one exact experimental artifact from a pinned native read.
    ///
    /// The caller supplies the descriptor selected from its verified inventory.
    /// The exact declaration is checked before invoking the sink. Staged sink
    /// output may only be published after the complete walk succeeds.
    pub fn stream_experimental_artifact_records(
        &self,
        artifact: &ProjectArtifact,
        sink: &mut dyn RecordSink,
        context: &mut OperationContext<'_>,
    ) -> Result<()> {
        self.with_experimental_artifact_records(artifact, context, |source, context| {
            source.visit(sink, context)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Change, CommitRequest, ProjectId, TransactionId,
        adapter::{
            AdapterDeclaration, Clock, ModelAdapter, NeverCancelled, OperationLimits,
            RecordAddressRef, RecordRef, codec as adapter_codec,
            opaque::{DEFAULT_CHUNK_BYTES, OpaqueAdapter},
        },
    };
    use std::time::Duration;

    struct FixedClock;
    impl Clock for FixedClock {
        fn now(&self) -> Duration {
            Duration::ZERO
        }
    }

    struct EmptySink;
    impl RecordSink for EmptySink {
        fn record(&mut self, _: RecordRef<'_>, _: &mut OperationContext<'_>) -> Result<()> {
            panic!("the manifest row must not reach the record sink")
        }
    }

    #[derive(Default)]
    struct RecordingSink(Vec<Vec<u8>>);
    impl RecordSink for RecordingSink {
        fn record(&mut self, record: RecordRef<'_>, _: &mut OperationContext<'_>) -> Result<()> {
            assert_eq!(record.address.namespace, b"example");
            assert_eq!(record.address.key, b"record");
            self.0.push(record.value.to_vec());
            Ok(())
        }
    }

    #[test]
    fn streams_exact_projection_and_rejects_mismatched_declaration() {
        let temp = tempfile::tempdir().unwrap();
        let project = ProjectId::from_bytes([1; 16]);
        let repository = Repository::create(temp.path().join("repo"), project).unwrap();
        let adapter = OpaqueAdapter::new(DEFAULT_CHUNK_BYTES).unwrap();
        let declaration = AdapterDeclaration {
            project,
            lineage: Vec::new(),
            descriptor: adapter.descriptor().clone(),
        };
        let mut context =
            OperationContext::new(OperationLimits::default(), &FixedClock, &NeverCancelled)
                .unwrap();
        let bytes = adapter_codec::encode_declaration(&declaration, &mut context).unwrap();
        let record = RecordRef {
            address: RecordAddressRef {
                namespace: b"example",
                key: b"record",
            },
            value: b"stored payload",
        };
        let record_id = adapter_codec::record_id(record.address, &mut context).unwrap();
        let record_bytes = adapter_codec::encode_record(record, &mut context).unwrap();
        let receipt = repository
            .commit(&CommitRequest {
                branch: "main".into(),
                expected_head: None,
                transaction: TransactionId::from_bytes([2; 16]),
                message: "Artifact declaration fixture".into(),
                changes: vec![
                    Change {
                        element: adapter_codec::manifest_id(),
                        expected: None,
                        value: Some(bytes),
                    },
                    Change {
                        element: record_id,
                        expected: None,
                        value: Some(record_bytes),
                    },
                ],
            })
            .unwrap();
        let mut artifact = ProjectArtifact {
            identity: ContentId::hash(b"artifact birth"),
            record_root: repository.revision(receipt.revision).unwrap().root,
            declaration,
        };
        let mut sink = RecordingSink::default();
        repository
            .stream_experimental_artifact_records(&artifact, &mut sink, &mut context)
            .unwrap();
        assert_eq!(sink.0, [b"stored payload".to_vec()]);
        artifact
            .declaration
            .descriptor
            .implementation_version
            .push_str(".different");
        assert!(matches!(
            repository.stream_experimental_artifact_records(&artifact, &mut EmptySink, &mut context),
            Err(Error::Integrity(message)) if message.contains("declaration disagrees")
        ));
    }
}
