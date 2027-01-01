// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::{InventoryPathLimits, ResolvedInventoryArtifact, native_opaque::ArtifactRecords};
use crate::{
    ContentId, Error, InventorySnapshot, Repository, Result,
    adapter::{
        ByteSink, FileAdapter, ModelAdapter, OperationContext, ReconstructionReport, RecordSource,
        codec as adapter_codec, opaque::OpaqueAdapter,
    },
    repository::OBJECTS,
};

impl InventorySnapshot {
    /// Resolve an artifact by caller-supplied path keys at one exact revision
    /// and provide bounded access to its records from the same pinned read.
    ///
    /// The callback owns any sink and must keep its output private until this
    /// method succeeds. A missing artifact returns `None` without invoking
    /// the callback. The adapter declaration is available on the resolved
    /// descriptor. Operation accounting remains cumulative in the caller's
    /// context.
    pub fn with_inventory_artifact_records<T>(
        &self,
        revision: ContentId,
        path_keys: &[&str],
        limits: InventoryPathLimits,
        context: &mut OperationContext<'_>,
        read: impl FnOnce(
            &ResolvedInventoryArtifact,
            &dyn RecordSource,
            &mut OperationContext<'_>,
        ) -> Result<T>,
    ) -> Result<Option<T>> {
        let Some(resolved) = self.inventory_artifact_at(revision, path_keys, limits, context)?
        else {
            return Ok(None);
        };
        let root = resolved
            .descriptor
            .record_root
            .ok_or_else(|| Error::Integrity("project artifact has no record tree".into()))?;
        // Resolution checked this exact declaration against the retained
        // manifest. Encoding it binds the source to that same blob ID.
        let declaration =
            adapter_codec::encode_declaration(&resolved.descriptor.declaration, context)?;
        let declaration_blob = Repository::blob_id(&declaration);
        let objects = self.backup_transaction().open_table(OBJECTS)?;
        let source = ArtifactRecords::new(objects, root, declaration_blob);
        let scope = context.scope();
        let result = read(&resolved, &source, context)?;
        if !context.same_scope(&scope) {
            return Err(Error::Invalid(
                "inventory artifact callback changed accounting scope".into(),
            ));
        }
        context.check()?;
        Ok(Some(result))
    }

    /// Reconstruct the exact bytes of an opaque artifact. The caller must
    /// stage sink output and publish it only after this method succeeds.
    /// No filesystem paths are opened and no complete file is buffered.
    pub fn reconstruct_inventory_opaque_artifact(
        &self,
        revision: ContentId,
        path_keys: &[&str],
        limits: InventoryPathLimits,
        output: &mut dyn ByteSink,
        context: &mut OperationContext<'_>,
    ) -> Result<Option<(ContentId, ContentId, ReconstructionReport)>> {
        self.with_inventory_artifact_records(
            revision,
            path_keys,
            limits,
            context,
            |resolved, source, context| {
                let adapter = OpaqueAdapter::default();
                if &resolved.descriptor.declaration.descriptor != adapter.descriptor() {
                    return Err(Error::Invalid(
                        "project artifact requires a compatible opaque adapter".into(),
                    ));
                }
                let report = adapter.recompose(source, output, context)?;
                Ok((resolved.id, resolved.descriptor.identity, report))
            },
        )
    }
}
