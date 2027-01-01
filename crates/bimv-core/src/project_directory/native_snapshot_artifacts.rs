// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::{
    DirectoryEncodingLimits, DirectoryEntry, DirectoryTarget, ProjectArtifact, ProjectDirectory,
};
use crate::{
    ContentId, Error, InventorySnapshot, Repository, Result,
    adapter::{OperationContext, codec as adapter_codec},
    repository::OBJECTS,
    revision::RevisionContent,
    tree,
};
use redb::ReadableTable;

pub const MAX_INVENTORY_DIRECTORY_PAGE: usize = 256;

#[derive(Clone, Copy, Debug)]
pub struct InventoryPathLimits {
    pub max_path_segments: usize,
    pub directory: DirectoryEncodingLimits,
}

#[derive(Debug)]
pub struct InventoryDirectoryPage {
    pub revision: ContentId,
    pub directory: ContentId,
    pub entries: Vec<DirectoryEntry>,
    pub next_after: Option<String>,
}

#[derive(Debug)]
pub struct ResolvedInventoryArtifact {
    pub revision: ContentId,
    pub id: ContentId,
    pub descriptor: ProjectArtifact,
}

impl InventorySnapshot {
    /// List one directory at an exact revision using an exclusive key cursor.
    /// Keys come from the caller's portable name policy. Repeat the same
    /// revision and path on every page. An empty path selects the root.
    pub fn inventory_directory_page(
        &self,
        revision: ContentId,
        path_keys: &[&str],
        after: Option<&str>,
        page_size: usize,
        limits: InventoryPathLimits,
        context: &mut OperationContext<'_>,
    ) -> Result<Option<InventoryDirectoryPage>> {
        if !(1..=MAX_INVENTORY_DIRECTORY_PAGE).contains(&page_size) {
            return Err(Error::Limit("inventory directory page size"));
        }
        check_path(path_keys, limits, context)?;
        if let Some(after) = after {
            check_key(after, context)?;
        }
        let root = inventory_root(self, revision, context)?;
        let objects = self.backup_transaction().open_table(OBJECTS)?;
        let mut id = root;
        let mut directory = read_directory(&objects, id, limits.directory, context)?;
        for key in path_keys {
            context.charge_edges(1)?;
            let Some(DirectoryTarget::Directory(child)) =
                directory.get(key).map(DirectoryEntry::target)
            else {
                return Ok(None);
            };
            id = child;
            directory = read_directory(&objects, id, limits.directory, context)?;
        }
        Ok(Some(make_page(
            revision, id, &directory, after, page_size, context,
        )?))
    }

    /// Resolve an exact artifact descriptor and verify the declaration
    /// stored in its record tree. This does not read other payload records
    /// or certify the closure of the complete revision.
    pub fn inventory_artifact_at(
        &self,
        revision: ContentId,
        path_keys: &[&str],
        limits: InventoryPathLimits,
        context: &mut OperationContext<'_>,
    ) -> Result<Option<ResolvedInventoryArtifact>> {
        check_path(path_keys, limits, context)?;
        let root = inventory_root(self, revision, context)?;
        let objects = self.backup_transaction().open_table(OBJECTS)?;
        let directory = read_directory(&objects, root, limits.directory, context)?;
        let Some(id) = directory.resolve_artifact(path_keys, limits.max_path_segments, |id| {
            context.charge_edges(1)?;
            read_directory(&objects, id, limits.directory, context)
        })?
        else {
            return Ok(None);
        };
        context.charge_edges(1)?;
        let row = objects
            .get(id.as_bytes().as_slice())?
            .ok_or(Error::Missing(id))?;
        let bytes = row.value();
        check_object(bytes, id, context.remaining_metadata_bytes(), context)?;
        let descriptor = ProjectArtifact::decode_native_object(bytes, self.project(), context)?;
        drop(row);
        check_declaration(&objects, &descriptor, context)?;
        Ok(Some(ResolvedInventoryArtifact {
            revision,
            id,
            descriptor,
        }))
    }
}

pub(super) fn inventory_root(
    snapshot: &InventorySnapshot,
    revision: ContentId,
    context: &mut OperationContext<'_>,
) -> Result<ContentId> {
    context.charge_work(crate::revision::MAX_REVISION_BYTES + 128)?;
    match snapshot.revision(revision)?.content() {
        RevisionContent::Inventory(root) => Ok(root),
        RevisionContent::Records(_) => {
            Err(Error::Invalid("revision has no project inventory".into()))
        }
    }
}

pub(super) fn check_path(
    keys: &[&str],
    limits: InventoryPathLimits,
    context: &mut OperationContext<'_>,
) -> Result<()> {
    if keys.len() > limits.max_path_segments {
        return Err(Error::Limit("project artifact path segments"));
    }
    context.check()?;
    for key in keys {
        check_key(key, context)?;
    }
    Ok(())
}

pub(super) fn check_key(key: &str, context: &mut OperationContext<'_>) -> Result<()> {
    if key.len() > context.limits().max_key_bytes {
        return Err(Error::Limit("inventory directory key bytes"));
    }
    context.charge_work(key.len() + 1)?;
    if key.is_empty() || key == "." || key == ".." || key.contains(['/', '\\', '\0']) {
        return Err(Error::Invalid("invalid project directory segment".into()));
    }
    Ok(())
}

pub(super) fn read_directory(
    objects: &impl ReadableTable<&'static [u8], &'static [u8]>,
    id: ContentId,
    limits: DirectoryEncodingLimits,
    context: &mut OperationContext<'_>,
) -> Result<ProjectDirectory> {
    let row = objects
        .get(id.as_bytes().as_slice())?
        .ok_or(Error::Missing(id))?;
    let bytes = row.value();
    check_object(
        bytes,
        id,
        limits
            .max_encoded_bytes
            .min(context.remaining_metadata_bytes()),
        context,
    )?;
    context.charge_input(bytes.len())?;
    context.charge_metadata(bytes.len())?;
    let directory = ProjectDirectory::decode_native_object(bytes, limits)?;
    context.check()?;
    Ok(directory)
}

pub(super) fn check_object(
    bytes: &[u8],
    id: ContentId,
    cap: usize,
    context: &mut OperationContext<'_>,
) -> Result<()> {
    if bytes.len() > cap.min(context.remaining_input_bytes()) {
        return Err(Error::Limit("inventory snapshot object bytes"));
    }
    context.charge_work(bytes.len() + 1)?;
    if ContentId::hash(bytes) != id {
        return Err(Error::Integrity(
            "inventory snapshot object ID mismatch".into(),
        ));
    }
    Ok(())
}

fn check_declaration(
    objects: &impl ReadableTable<&'static [u8], &'static [u8]>,
    artifact: &ProjectArtifact,
    context: &mut OperationContext<'_>,
) -> Result<()> {
    let expected = adapter_codec::encode_declaration(&artifact.declaration, context)?;
    let actual = tree::get_with(artifact.record_root, adapter_codec::manifest_id(), |id| {
        super::native_payload::read_node(objects, id, context)
    })?;
    let id = Repository::blob_id(&expected);
    if actual != Some(id) {
        return Err(Error::Integrity(
            "project artifact declaration disagrees with record tree".into(),
        ));
    }
    let row = objects
        .get(id.as_bytes().as_slice())?
        .ok_or(Error::Missing(id))?;
    super::native_payload::check_blob(row.value(), id, expected.len(), context)?;
    context.charge_input(row.value().len() - 4)?;
    Ok(())
}

fn make_page(
    revision: ContentId,
    id: ContentId,
    directory: &ProjectDirectory,
    after: Option<&str>,
    page_size: usize,
    context: &mut OperationContext<'_>,
) -> Result<InventoryDirectoryPage> {
    let entries = directory.entries();
    let start = after.map_or(0, |key| entries.partition_point(|entry| entry.key() <= key));
    let end = start.saturating_add(page_size).min(entries.len());
    let page = &entries[start..end];
    let next = if end < entries.len() {
        page.last().map(DirectoryEntry::key)
    } else {
        None
    };
    for entry in page {
        context.charge_output(entry.key().len() + entry.name().len() + 33)?;
    }
    if let Some(next) = next {
        context.charge_output(next.len())?;
    }
    Ok(InventoryDirectoryPage {
        revision,
        directory: id,
        entries: page.to_vec(),
        next_after: next.map(str::to_owned),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapter::{Clock, NeverCancelled, OperationLimits};
    use std::time::Duration;

    struct FixedClock;
    impl Clock for FixedClock {
        fn now(&self) -> Duration {
            Duration::ZERO
        }
    }

    #[test]
    fn exclusive_directory_cursor_pages_in_portable_key_order() {
        let id = ContentId::hash(b"directory");
        let revision = ContentId::hash(b"revision");
        let target = DirectoryTarget::Artifact(ContentId::hash(b"artifact"));
        let directory = ProjectDirectory::new(
            ["c", "a", "b"]
                .into_iter()
                .map(|key| DirectoryEntry::new(key.into(), key.into(), target).unwrap())
                .collect(),
            3,
            64,
        )
        .unwrap();
        let mut context =
            OperationContext::new(OperationLimits::default(), &FixedClock, &NeverCancelled)
                .unwrap();
        let first = make_page(revision, id, &directory, None, 2, &mut context).unwrap();
        assert_eq!(
            first
                .entries
                .iter()
                .map(DirectoryEntry::key)
                .collect::<Vec<_>>(),
            ["a", "b"]
        );
        assert_eq!(first.next_after.as_deref(), Some("b"));
        let last = make_page(
            revision,
            id,
            &directory,
            first.next_after.as_deref(),
            2,
            &mut context,
        )
        .unwrap();
        assert_eq!(last.entries[0].key(), "c");
        assert!(last.next_after.is_none());
        let past = make_page(revision, id, &directory, Some("z"), 2, &mut context).unwrap();
        assert!(past.entries.is_empty() && past.next_after.is_none());
    }
}
