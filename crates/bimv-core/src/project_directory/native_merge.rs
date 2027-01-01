// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::{
    DirectoryChoice, DirectoryTreeMerge, DirectoryTreeMergeLimits, ProjectArtifact,
    merge_tree::{Encoding, merge_trees},
};
use crate::{
    ContentId, Error, InventorySnapshot, Result, repository::OBJECTS, revision::RevisionContent,
    revision_graph::GraphLimits,
};

use crate::adapter::{Clock, NeverCancelled, OperationContext, OperationLimits};
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

struct MergeClock(Instant);
impl Clock for MergeClock {
    fn now(&self) -> Duration {
        self.0.elapsed()
    }
}

impl InventorySnapshot {
    /// Resolve a unique maximal common ancestor on the pinned snapshot.
    /// The candidate is structural and requires verification before publication.
    pub fn plan_inventory_merge(
        &self,
        ours: ContentId,
        theirs: ContentId,
        graph: GraphLimits,
        limits: DirectoryTreeMergeLimits,
    ) -> Result<(ContentId, DirectoryTreeMerge)> {
        self.resolve_inventory_merge(ours, theirs, graph, limits, &BTreeMap::new())
    }

    /// Apply exact path choices to a structural merge of two pinned tips.
    /// A choice selects the complete entry of one side, including absence.
    pub fn resolve_inventory_merge(
        &self,
        ours: ContentId,
        theirs: ContentId,
        graph: GraphLimits,
        limits: DirectoryTreeMergeLimits,
        choices: &BTreeMap<Vec<String>, DirectoryChoice>,
    ) -> Result<(ContentId, DirectoryTreeMerge)> {
        let bases = self.inventory_merge_bases(ours, theirs, graph)?.value;
        let [base] = bases.as_slice() else {
            return Err(Error::Invalid(format!(
                "expected one inventory merge base, found {}",
                bases.len()
            )));
        };
        if *base == ours || *base == theirs {
            return Err(Error::Invalid("inventory tips must have diverged".into()));
        }
        let root = |id| match self.revision(id)?.content() {
            RevisionContent::Inventory(root) => Ok(root),
            RevisionContent::Records(_) => {
                Err(Error::Invalid("merge requires inventory revisions".into()))
            }
        };
        let objects = self.backup_transaction().open_table(OBJECTS)?;
        let clock = MergeClock(Instant::now());
        let identity = |bytes: &[u8]| {
            let mut context =
                OperationContext::new(OperationLimits::default(), &clock, &NeverCancelled)?;
            Ok(
                ProjectArtifact::decode_native_object(bytes, self.project(), &mut context)?
                    .identity,
            )
        };
        let result = merge_trees(
            root(*base)?,
            root(ours)?,
            root(theirs)?,
            limits,
            Encoding::Native(Some(&identity)),
            choices,
            |id, cap| {
                let row = objects
                    .get(id.as_bytes().as_slice())?
                    .ok_or(Error::Missing(id))?;
                if row.value().len() > cap {
                    return Err(Error::Limit("inventory merge object bytes"));
                }
                Ok(row.value().to_vec())
            },
        )?;
        Ok((*base, result))
    }
}
