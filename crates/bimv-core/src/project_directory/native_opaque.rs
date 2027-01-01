// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::{
    ProjectArtifact,
    native_payload::{check_blob, read_node},
};
use crate::{
    ContentId, Error, Repository, Result,
    adapter::{
        ByteSink, FileAdapter, ModelAdapter, OperationContext, ReconstructionReport,
        RecordAddressRef, RecordSink, RecordSource, codec as adapter_codec, opaque::OpaqueAdapter,
    },
    repository::{META, OBJECTS},
    tree,
};
use redb::ReadableTable;

pub(super) struct ArtifactRecords<T> {
    objects: T,
    root: ContentId,
    declaration_blob: ContentId,
}

impl<T: ReadableTable<&'static [u8], &'static [u8]>> ArtifactRecords<T> {
    pub(super) fn new(objects: T, root: ContentId, declaration_blob: ContentId) -> Self {
        Self {
            objects,
            root,
            declaration_blob,
        }
    }

    fn deliver(
        &self,
        key: crate::ElementId,
        id: ContentId,
        expected: Option<RecordAddressRef<'_>>,
        out: &mut dyn RecordSink,
        context: &mut OperationContext<'_>,
    ) -> Result<()> {
        let row = self
            .objects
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
        if expected.is_some_and(|address| record.address != address) {
            return Err(Error::Integrity(
                "opaque artifact record address mismatch".into(),
            ));
        }
        let scope = context.scope();
        out.record(record, context)?;
        if !context.same_scope(&scope) {
            return Err(Error::Invalid(
                "opaque artifact callback changed accounting scope".into(),
            ));
        }
        context.check()
    }
}

impl<T: ReadableTable<&'static [u8], &'static [u8]>> RecordSource for ArtifactRecords<T> {
    fn visit(&self, out: &mut dyn RecordSink, context: &mut OperationContext<'_>) -> Result<()> {
        context.check()?;
        let max_records = context.remaining_records().saturating_add(1);
        tree::visit_in_order_report_with(
            &mut (out, context),
            Some(self.root),
            max_records,
            |(_, context), id| read_node(&self.objects, id, context),
            |(out, context), key, id| {
                if key == adapter_codec::manifest_id() {
                    if id != self.declaration_blob {
                        return Err(Error::Integrity(
                            "opaque artifact declaration changed".into(),
                        ));
                    }
                    return Ok(());
                }
                self.deliver(key, id, None, *out, context)
            },
        )?;
        Ok(())
    }

    fn read(
        &self,
        address: RecordAddressRef<'_>,
        out: &mut dyn RecordSink,
        context: &mut OperationContext<'_>,
    ) -> Result<bool> {
        let key = adapter_codec::record_id(address, context)?;
        let Some(id) = tree::get_with(Some(self.root), key, |id| {
            read_node(&self.objects, id, context)
        })?
        else {
            return Ok(false);
        };
        self.deliver(key, id, Some(address), out, context)?;
        Ok(true)
    }
}

impl Repository {
    /// Reconstruct the exact bytes of an experimental opaque artifact.
    ///
    /// The caller selects the descriptor from its verified inventory and owns
    /// the bounded sink. Output may be partial on error. Keep it private and
    /// publish it only after successful reconstruction. No paths are opened
    /// and no complete file is buffered. All reads use one native snapshot.
    pub fn reconstruct_experimental_opaque_artifact(
        &self,
        artifact: &ProjectArtifact,
        output: &mut dyn ByteSink,
        context: &mut OperationContext<'_>,
    ) -> Result<ReconstructionReport> {
        let adapter = OpaqueAdapter::default();
        if &artifact.declaration.descriptor != adapter.descriptor() {
            return Err(Error::Invalid(
                "project artifact requires a compatible opaque adapter".into(),
            ));
        }
        self.with_experimental_artifact_records(artifact, context, |source, context| {
            adapter.recompose(source, output, context)
        })
    }

    pub(super) fn with_experimental_artifact_records<T>(
        &self,
        artifact: &ProjectArtifact,
        context: &mut OperationContext<'_>,
        read: impl FnOnce(&dyn RecordSource, &mut OperationContext<'_>) -> Result<T>,
    ) -> Result<T> {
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
        let declaration_blob = tree::get_with(Some(root), adapter_codec::manifest_id(), |id| {
            read_node(&objects, id, context)
        })?
        .ok_or_else(|| Error::Integrity("missing project artifact declaration".into()))?;
        {
            let row = objects
                .get(declaration_blob.as_bytes().as_slice())?
                .ok_or(Error::Missing(declaration_blob))?;
            let bytes = row.value();
            check_blob(
                bytes,
                declaration_blob,
                context.remaining_metadata_bytes(),
                context,
            )?;
            let retained = adapter_codec::decode_declaration(&bytes[4..], context)?;
            if retained != artifact.declaration {
                return Err(Error::Integrity(
                    "project artifact declaration disagrees with record tree".into(),
                ));
            }
        }
        let source = ArtifactRecords::new(objects, root, declaration_blob);
        let report = read(&source, context)?;
        context.check()?;
        self.check_storage_health()?;
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ProjectId, TransactionId,
        adapter::{
            AdapterDeclaration, ByteSource, Clock, NeverCancelled, OperationLimits,
            native::{FileImportOptions, ImportModel, import_file_model},
        },
    };
    use std::time::Duration;

    struct FixedClock;
    impl Clock for FixedClock {
        fn now(&self) -> Duration {
            Duration::ZERO
        }
    }

    struct Bytes<'a>(&'a [u8]);
    impl ByteSource for Bytes<'_> {
        fn read(&mut self, buffer: &mut [u8], context: &mut OperationContext<'_>) -> Result<usize> {
            let count = buffer.len().min(self.0.len());
            context.charge_input(count)?;
            buffer[..count].copy_from_slice(&self.0[..count]);
            self.0 = &self.0[count..];
            Ok(count)
        }
    }

    #[derive(Default)]
    struct Output(Vec<u8>);
    impl ByteSink for Output {
        fn write(&mut self, bytes: &[u8], context: &mut OperationContext<'_>) -> Result<()> {
            context.charge_output(bytes.len())?;
            self.0.extend_from_slice(bytes);
            Ok(())
        }
    }

    #[test]
    fn reconstructs_chunks_and_refuses_incompatible_descriptor_before_output() {
        let temp = tempfile::tempdir().unwrap();
        let project = ProjectId::from_bytes([1; 16]);
        let repository = Repository::create(temp.path().join("repo"), project).unwrap();
        let adapter = OpaqueAdapter::new(3).unwrap();
        let declaration = AdapterDeclaration {
            project,
            lineage: Vec::new(),
            descriptor: adapter.descriptor().clone(),
        };
        let mut context =
            OperationContext::new(OperationLimits::default(), &FixedClock, &NeverCancelled)
                .unwrap();
        let original = b"\x00report\n\xff";
        let (receipt, _) = import_file_model(
            &repository,
            &adapter,
            &mut Bytes(original),
            FileImportOptions {
                scratch_directory: temp.path(),
                max_spool_bytes: 4096,
                max_records: 16,
            },
            &ImportModel {
                branch: "main",
                transaction: TransactionId::from_bytes([2; 16]),
                declaration: &declaration,
                message: "Opaque artifact fixture",
            },
            &mut context,
        )
        .unwrap();
        let mut artifact = ProjectArtifact {
            identity: ContentId::hash(b"report birth"),
            record_root: repository.revision(receipt.revision).unwrap().root,
            declaration,
        };
        let mut output = Output::default();
        repository
            .reconstruct_experimental_opaque_artifact(&artifact, &mut output, &mut context)
            .unwrap();
        assert_eq!(output.0, original);
        artifact.declaration.descriptor.payload_read_version += 1;
        let mut output = Output::default();
        assert!(
            repository
                .reconstruct_experimental_opaque_artifact(&artifact, &mut output, &mut context)
                .is_err()
        );
        assert!(output.0.is_empty());
    }
}
