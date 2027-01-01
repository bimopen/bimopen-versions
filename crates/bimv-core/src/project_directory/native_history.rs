// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later

use crate::{
    ContentId, Error, InventorySnapshot, Repository, Result, codec,
    merge_store::{project, revision_bytes},
    repository::{META, OBJECTS, TRANSACTIONS},
    revision::{
        ProjectInventoryRevision, StoredRevisionEnvelope, walk_experimental_project_history,
        walk_stored_project_history,
    },
    revision_graph::{GraphLimits, GraphResult, RevisionStore, merge_stored_inventory_bases},
};
use redb::ReadableTable;
use std::time::{Duration, Instant};

impl InventorySnapshot {
    /// Find all maximal common ancestors of two exact inventory revisions in
    /// this pinned snapshot. Ancestors may be legacy model revisions. The
    /// traversal follows revision parents only and never chooses a virtual
    /// merge base when several maximal ancestors exist.
    pub fn inventory_merge_bases(
        &self,
        ours: ContentId,
        theirs: ContentId,
        limits: GraphLimits,
    ) -> Result<GraphResult<Vec<ContentId>>> {
        let started = Instant::now();
        let tx = self.backup_transaction();
        let mut store = SnapshotRevisionStore {
            objects: tx.open_table(OBJECTS)?,
            transactions: tx.open_table(TRANSACTIONS)?,
            events: tx.open_table(crate::schema::REF_EVENTS)?,
            tips: [ours, theirs],
            started,
        };
        merge_stored_inventory_bases(&mut store, self.project(), ours, theirs, limits)
    }
}

type SnapshotTable = redb::ReadOnlyTable<&'static [u8], &'static [u8]>;

struct SnapshotRevisionStore {
    objects: SnapshotTable,
    transactions: SnapshotTable,
    events: SnapshotTable,
    tips: [ContentId; 2],
    started: Instant,
}

impl RevisionStore for SnapshotRevisionStore {
    fn read_revision(&mut self, id: ContentId, max_bytes: usize) -> Result<Vec<u8>> {
        let row = self
            .objects
            .get(id.as_bytes().as_slice())?
            .ok_or(Error::Missing(id))?;
        let bytes = row.value();
        if bytes.len() > max_bytes {
            return Err(Error::Limit("revision graph encoded bytes"));
        }
        let revision = StoredRevisionEnvelope::decode(bytes)?;
        if self.tips.contains(&id) && !matches!(&revision, StoredRevisionEnvelope::Inventory(_)) {
            return Err(Error::Invalid(
                "inventory merge requires inventory revision tips".into(),
            ));
        }

        let transaction = revision.transaction();
        let transaction = transaction.as_bytes().as_slice();
        if self.events.get(transaction)?.is_some() {
            return Err(Error::Integrity(
                "revision transaction belongs to a reference event".into(),
            ));
        }
        let receipt = self
            .transactions
            .get(transaction)?
            .ok_or_else(|| Error::Integrity("missing inventory history receipt".into()))?;
        let receipt = receipt.value();
        if receipt.len() != 64
            || receipt[..32] != revision.request().as_bytes()[..]
            || receipt[32..] != id.as_bytes()[..]
        {
            return Err(Error::Integrity(
                "inventory history receipt disagrees".into(),
            ));
        }
        Ok(bytes.to_vec())
    }

    fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }
}

impl Repository {
    /// Verify ancestry metadata starting at an experimental inventory head.
    /// The external loader must enforce its byte ceiling before copying and
    /// provides only experimental revision envelopes. Retained native bytes
    /// take precedence. This does not verify payloads or authorize intake.
    pub fn walk_experimental_inventory_history(
        &self,
        head: ContentId,
        limits: GraphLimits,
        load_experimental: impl FnMut(ContentId, usize) -> Result<Vec<u8>>,
    ) -> Result<GraphResult<Vec<ContentId>>> {
        self.walk_inventory_history(
            head,
            limits,
            HistoryEncoding::Experimental,
            load_experimental,
        )
    }

    /// Verify ancestry of a staged native inventory revision. Legacy retained
    /// model revisions remain readable. Native inventory envelopes in retained
    /// storage are refused until the repository profile supports them.
    /// The staged loader must enforce the byte ceiling before copying.
    pub fn walk_stored_inventory_history(
        &self,
        head: ContentId,
        limits: GraphLimits,
        load_staged: impl FnMut(ContentId, usize) -> Result<Vec<u8>>,
    ) -> Result<GraphResult<Vec<ContentId>>> {
        self.walk_inventory_history(head, limits, HistoryEncoding::Stored, load_staged)
    }

    fn walk_inventory_history(
        &self,
        head: ContentId,
        limits: GraphLimits,
        encoding: HistoryEncoding,
        load_external: impl FnMut(ContentId, usize) -> Result<Vec<u8>>,
    ) -> Result<GraphResult<Vec<ContentId>>> {
        let started = Instant::now();
        self.check_storage_health()?;
        let tx = self.db.begin_read()?;
        let profile = crate::schema::read_profile(&tx)?;
        project(&tx.open_table(META)?, self)?;
        let mut store = MixedHistoryStore {
            objects: tx.open_table(OBJECTS)?,
            dag: profile.has_dag(),
            started,
            max_duration: limits.max_duration,
            encoding,
            load_external,
        };
        let result = match encoding {
            HistoryEncoding::Experimental => {
                walk_experimental_project_history(&mut store, self.project(), head, limits)?
            }
            HistoryEncoding::Stored => {
                walk_stored_project_history(&mut store, self.project(), head, limits)?
            }
        };
        self.check_storage_health()?;
        store.check()?;
        Ok(result)
    }
}

#[derive(Clone, Copy)]
enum HistoryEncoding {
    Experimental,
    Stored,
}

struct MixedHistoryStore<T, F> {
    objects: T,
    dag: bool,
    started: Instant,
    max_duration: Duration,
    encoding: HistoryEncoding,
    load_external: F,
}

impl<T, F> RevisionStore for MixedHistoryStore<T, F>
where
    T: ReadableTable<&'static [u8], &'static [u8]>,
    F: FnMut(ContentId, usize) -> Result<Vec<u8>>,
{
    fn read_revision(&mut self, id: ContentId, max_bytes: usize) -> Result<Vec<u8>> {
        self.check()?;
        if let Some(retained) = self.objects.get(id.as_bytes().as_slice())? {
            if matches!(self.encoding, HistoryEncoding::Stored)
                && retained.value().get(3) == Some(&codec::PROJECT_REVISION)
            {
                return Err(Error::Integrity(
                    "retained inventory revision requires native inventory capability".into(),
                ));
            }
            return revision_bytes(&self.objects, id, self.dag, max_bytes);
        }
        let bytes = (self.load_external)(id, max_bytes)?;
        self.check()?;
        if bytes.len() > max_bytes {
            return Err(Error::Limit("revision graph encoded bytes"));
        }
        if matches!(self.encoding, HistoryEncoding::Experimental) {
            ProjectInventoryRevision::decode_experimental(&bytes)?;
        }
        Ok(bytes)
    }

    fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }

    fn check(&self) -> Result<()> {
        if self.elapsed() > self.max_duration {
            return Err(Error::Limit("revision graph duration"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Change, CommitRequest, ElementId, ProjectId, TransactionId};

    #[test]
    fn traverses_retained_legacy_parent_without_changing_refs() {
        let temp = tempfile::tempdir().unwrap();
        let project = ProjectId::from_bytes([1; 16]);
        let repo = Repository::create(temp.path().join("repo"), project).unwrap();
        let legacy = repo
            .commit(&CommitRequest {
                branch: "main".into(),
                expected_head: None,
                transaction: TransactionId::from_bytes([1; 16]),
                message: "Initial model".into(),
                changes: vec![Change {
                    element: ElementId::from_bytes([3; 16]),
                    expected: None,
                    value: Some(b"retained contents".to_vec()),
                }],
            })
            .unwrap()
            .revision;
        let before = repo.revision(legacy).unwrap();
        let experimental = ProjectInventoryRevision {
            project,
            transaction: TransactionId::from_bytes([2; 16]),
            parents: vec![legacy],
            directory_root: ContentId::hash(b"unloaded inventory root"),
            request: ContentId::hash(b"inventory request"),
            message: "First inventory".into(),
        }
        .encode_experimental()
        .unwrap();
        let head = ContentId::hash(&experimental);
        let mut external_reads = 0;
        let report = repo
            .walk_experimental_inventory_history(head, GraphLimits::default(), |id, cap| {
                assert_eq!(id, head);
                assert!(experimental.len() <= cap);
                external_reads += 1;
                Ok(experimental.clone())
            })
            .unwrap();
        assert_eq!(report.value, [head, legacy]);
        assert_eq!(external_reads, 1);
        assert_eq!(repo.head("main").unwrap(), Some(legacy));
        assert_eq!(repo.revision(legacy).unwrap(), before);
        assert!(matches!(repo.revision(head), Err(Error::Missing(id)) if id == head));

        let staged = ProjectInventoryRevision::decode_experimental(&experimental)
            .unwrap()
            .encode_stored()
            .unwrap();
        let stored_head = ContentId::hash(&staged);
        let report = repo
            .walk_stored_inventory_history(stored_head, GraphLimits::default(), |id, cap| {
                assert_eq!(id, stored_head);
                assert!(staged.len() <= cap);
                Ok(staged.clone())
            })
            .unwrap();
        assert_eq!(report.value, [stored_head, legacy]);
        assert_eq!(repo.head("main").unwrap(), Some(legacy));
        assert!(
            repo.walk_stored_inventory_history(head, GraphLimits::default(), |_, _| Ok(
                experimental.clone()
            ),)
                .is_err()
        );
        assert!(
            repo.walk_experimental_inventory_history(
                stored_head,
                GraphLimits::default(),
                |_, _| Ok(staged.clone()),
            )
            .is_err()
        );
    }
}
