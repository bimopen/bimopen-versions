// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::ProjectArtifact;
use crate::{
    ContentId, Error, Repository, Result,
    adapter::{OperationContext, RecordSink, codec as adapter_codec},
    codec::{self, Reader},
    repository::{META, OBJECTS},
    tree,
};
use redb::ReadableTable;

fn read_node(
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

fn check_blob(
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
        context.check()?;
        self.check_storage_health()?;
        if artifact.declaration.project != self.project() {
            return Err(Error::Integrity(
                "foreign project artifact declaration".into(),
            ));
        }
        let root = artifact
            .record_root
            .ok_or_else(|| Error::Integrity("project artifact has no record tree".into()))?;
        let tx = self.db.begin_read()?;
        crate::schema::read_profile(&tx)?;
        if tx
            .open_table(META)?
            .get("project")?
            .is_none_or(|row| row.value() != self.project().as_bytes())
        {
            return Err(Error::Integrity(
                "repository project identity changed".into(),
            ));
        }
        let objects = tx.open_table(OBJECTS)?;
        let manifest_key = adapter_codec::manifest_id();
        let manifest = tree::get_with(Some(root), manifest_key, |id| {
            read_node(&objects, id, context)
        })?
        .ok_or_else(|| Error::Integrity("missing project artifact declaration".into()))?;
        {
            let row = objects
                .get(manifest.as_bytes().as_slice())?
                .ok_or(Error::Missing(manifest))?;
            let bytes = row.value();
            check_blob(bytes, manifest, context.remaining_metadata_bytes(), context)?;
            let retained = adapter_codec::decode_declaration(&bytes[4..], context)?;
            if retained != artifact.declaration {
                return Err(Error::Integrity(
                    "project artifact declaration disagrees with record tree".into(),
                ));
            }
        }

        let scope = context.scope();
        let max_records = context.remaining_records().saturating_add(1);
        let mut state = (&objects, context);
        tree::visit_in_order_report_with(
            &mut state,
            Some(root),
            max_records,
            |(objects, context), id| read_node(*objects, id, context),
            |(objects, context), key, id| {
                context.check()?;
                if key == manifest_key {
                    if id != manifest {
                        return Err(Error::Integrity(
                            "project artifact declaration changed".into(),
                        ));
                    }
                    return Ok(());
                }
                let row = objects
                    .get(id.as_bytes().as_slice())?
                    .ok_or(Error::Missing(id))?;
                let bytes = row.value();
                let limits = context.limits();
                let record_cap = limits
                    .max_namespace_bytes
                    .saturating_add(limits.max_key_bytes)
                    .saturating_add(limits.max_value_bytes)
                    .min(context.remaining_record_bytes())
                    .saturating_add(6 + 3 * 8);
                check_blob(bytes, id, record_cap, context)?;
                let record = adapter_codec::decode_record(key, &bytes[4..], context)?;
                sink.record(record, context)?;
                if !context.same_scope(&scope) {
                    return Err(Error::Invalid(
                        "project artifact record accounting scope changed".into(),
                    ));
                }
                Ok(())
            },
        )?;
        state.1.check()?;
        self.check_storage_health()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Change, CommitRequest, ProjectId, TransactionId,
        adapter::{
            AdapterDeclaration, Clock, ModelAdapter, NeverCancelled, OperationLimits, RecordRef,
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

    #[test]
    fn streams_exact_empty_projection_and_rejects_mismatched_declaration() {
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
        let receipt = repository
            .commit(&CommitRequest {
                branch: "main".into(),
                expected_head: None,
                transaction: TransactionId::from_bytes([2; 16]),
                message: "Artifact declaration fixture".into(),
                changes: vec![Change {
                    element: adapter_codec::manifest_id(),
                    expected: None,
                    value: Some(bytes),
                }],
            })
            .unwrap();
        let mut artifact = ProjectArtifact {
            identity: ContentId::hash(b"artifact birth"),
            record_root: repository.revision(receipt.revision).unwrap().root,
            declaration,
        };
        repository
            .stream_experimental_artifact_records(&artifact, &mut EmptySink, &mut context)
            .unwrap();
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
