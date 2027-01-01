// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::{
    DirectoryChange, DirectoryEntry, DirectoryTarget, InventoryPathLimits, ProjectArtifact,
    ProjectDirectory,
    native_rename_pack::read_retained_directory,
    native_snapshot_artifacts::{check_object, inventory_root},
};
use crate::{
    ContentId, Error, InventorySnapshot, ProjectId, Result, adapter::OperationContext,
    repository::OBJECTS,
};
use std::{collections::BTreeMap, mem::size_of};

#[derive(Debug, PartialEq, Eq)]
pub struct InventoryFileVersion {
    pub path: Vec<String>,
    pub name: String,
    pub identity: ContentId,
    pub descriptor: ContentId,
}

#[derive(Debug, PartialEq, Eq)]
pub struct InventoryChange {
    pub before: Option<InventoryFileVersion>,
    pub after: Option<InventoryFileVersion>,
}

impl InventoryChange {
    pub fn kind(&self) -> &'static str {
        match (&self.before, &self.after) {
            (None, Some(_)) => "added",
            (Some(_), None) => "removed",
            (Some(a), Some(b)) if a.path == b.path && a.name == b.name => "modified",
            (Some(a), Some(b)) if a.descriptor == b.descriptor => "moved",
            (Some(_), Some(_)) => "moved_modified",
            (None, None) => "invalid",
        }
    }

    fn key(&self) -> (&[String], bool) {
        let version = self
            .after
            .as_ref()
            .or(self.before.as_ref())
            .expect("nonempty change");
        (&version.path, self.after.is_some())
    }
}

struct Diff<'a, T> {
    objects: &'a T,
    project: ProjectId,
    limits: InventoryPathLimits,
    versions: BTreeMap<ContentId, [Vec<InventoryFileVersion>; 2]>,
    count: usize,
}

impl InventorySnapshot {
    /// Compare artifact metadata under two exact inventory roots. Equal subtrees
    /// are skipped. This neither opens payload trees nor verifies their closure.
    pub fn inventory_diff(
        &self,
        base: ContentId,
        head: ContentId,
        limits: InventoryPathLimits,
        context: &mut OperationContext<'_>,
    ) -> Result<Vec<InventoryChange>> {
        let baseline = context.work().staging_bytes;
        let result = (|| {
            let from = inventory_root(self, base, context)?;
            let to = inventory_root(self, head, context)?;
            let objects = self.backup_transaction().open_table(OBJECTS)?;
            let mut diff = Diff {
                objects: &objects,
                project: self.project(),
                limits,
                versions: BTreeMap::new(),
                count: 0,
            };
            diff.walk([Some(from), Some(to)], &mut Vec::new(), context)?;
            diff.finish(context)
        })();
        context.release_staging(context.work().staging_bytes.saturating_sub(baseline))?;
        result
    }
}

impl<T: redb::ReadableTable<&'static [u8], &'static [u8]>> Diff<'_, T> {
    fn walk(
        &mut self,
        roots: [Option<ContentId>; 2],
        path: &mut Vec<String>,
        context: &mut OperationContext<'_>,
    ) -> Result<()> {
        if roots[0] == roots[1] {
            return Ok(());
        }
        if path.len() >= self.limits.max_path_segments.min(64) {
            return Err(Error::Limit("inventory diff depth"));
        }
        let load = |id: Option<ContentId>, ctx: &mut OperationContext<'_>| match id {
            Some(id) => read_retained_directory(self.objects, id, self.limits.directory, ctx),
            None => Ok((
                ProjectDirectory {
                    entries: Vec::new(),
                },
                0,
            )),
        };
        let (old, old_bytes) = load(roots[0], context)?;
        let (new, new_bytes) = load(roots[1], context)?;
        context.charge_work(old.entries().len().saturating_add(new.entries().len()))?;
        for change in old.changes(&new) {
            let key = change.key();
            let entries = match change {
                DirectoryChange::Added(e) => [None, Some(e)],
                DirectoryChange::Removed(e) => [Some(e), None],
                DirectoryChange::Modified { before, after } => [Some(before), Some(after)],
            };
            path.push(key.to_owned());
            let mut children = [None; 2];
            for (side, entry) in entries.into_iter().enumerate() {
                let Some(entry) = entry else { continue };
                context.charge_edges(1)?;
                match entry.target() {
                    DirectoryTarget::Directory(id) => children[side] = Some(id),
                    DirectoryTarget::Artifact(id) => self.record(side, entry, id, path, context)?,
                }
            }
            if children[0] != children[1] {
                self.walk(children, path, context)?;
            }
            path.pop();
        }
        drop((old, new));
        context.release_staging(old_bytes)?;
        context.release_staging(new_bytes)
    }

    fn record(
        &mut self,
        side: usize,
        entry: &DirectoryEntry,
        id: ContentId,
        path: &[String],
        context: &mut OperationContext<'_>,
    ) -> Result<()> {
        if self.count >= context.limits().max_records {
            return Err(Error::Limit("inventory diff versions"));
        }
        let row = self
            .objects
            .get(id.as_bytes().as_slice())?
            .ok_or(Error::Missing(id))?;
        let bytes = row.value();
        check_object(bytes, id, context.remaining_metadata_bytes(), context)?;
        let identity =
            ProjectArtifact::decode_native_object(bytes, self.project, context)?.identity;
        let storage = path
            .iter()
            .try_fold(
                192 + size_of::<InventoryFileVersion>() + entry.name().len(),
                |total, part| {
                    total
                        .checked_add(size_of::<String>())?
                        .checked_add(part.len())
                },
            )
            .ok_or(Error::Limit("inventory diff path bytes"))?;
        context.reserve_staging(storage)?;
        context.charge_work(storage)?;
        let versions = &mut self.versions.entry(identity).or_default()[side];
        versions
            .try_reserve_exact(1)
            .map_err(|_| Error::Limit("inventory diff allocation"))?;
        versions.push(InventoryFileVersion {
            path: path.to_vec(),
            name: entry.name().into(),
            identity,
            descriptor: id,
        });
        self.count += 1;
        Ok(())
    }

    fn finish(self, context: &mut OperationContext<'_>) -> Result<Vec<InventoryChange>> {
        context.reserve_staging(self.count.saturating_mul(size_of::<InventoryChange>()))?;
        context.charge_work(self.count.saturating_mul(usize::BITS as usize))?;
        let mut changes = Vec::new();
        changes
            .try_reserve_exact(self.count)
            .map_err(|_| Error::Limit("inventory diff allocation"))?;
        for [mut old, mut new] in self.versions.into_values() {
            if old.len() == 1 && new.len() == 1 {
                changes.push(InventoryChange {
                    before: old.pop(),
                    after: new.pop(),
                });
            } else {
                // Multiple changed links to one identity have no unique pairing.
                changes.extend(old.into_iter().map(|v| InventoryChange {
                    before: Some(v),
                    after: None,
                }));
                changes.extend(new.into_iter().map(|v| InventoryChange {
                    before: None,
                    after: Some(v),
                }));
            }
        }
        changes.sort_unstable_by(|a, b| a.key().cmp(&b.key()));
        context.check()?;
        Ok(changes)
    }
}
