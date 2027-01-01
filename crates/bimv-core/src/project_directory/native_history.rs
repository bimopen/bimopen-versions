// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later

use crate::{
    ContentId, Error, Repository, Result,
    merge_store::{project, revision_bytes},
    repository::{META, OBJECTS},
    revision::{ProjectInventoryRevision, walk_experimental_project_history},
    revision_graph::{GraphLimits, GraphResult, RevisionStore},
};
use redb::ReadableTable;
use std::time::{Duration, Instant};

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
            load_experimental,
        };
        let result = walk_experimental_project_history(&mut store, self.project(), head, limits)?;
        self.check_storage_health()?;
        store.check()?;
        Ok(result)
    }
}

struct MixedHistoryStore<T, F> {
    objects: T,
    dag: bool,
    started: Instant,
    max_duration: Duration,
    load_experimental: F,
}

impl<T, F> RevisionStore for MixedHistoryStore<T, F>
where
    T: ReadableTable<&'static [u8], &'static [u8]>,
    F: FnMut(ContentId, usize) -> Result<Vec<u8>>,
{
    fn read_revision(&mut self, id: ContentId, max_bytes: usize) -> Result<Vec<u8>> {
        self.check()?;
        if self.objects.get(id.as_bytes().as_slice())?.is_some() {
            return revision_bytes(&self.objects, id, self.dag, max_bytes);
        }
        let bytes = (self.load_experimental)(id, max_bytes)?;
        self.check()?;
        if bytes.len() > max_bytes {
            return Err(Error::Limit("revision graph encoded bytes"));
        }
        ProjectInventoryRevision::decode_experimental(&bytes)?;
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
    }
}
