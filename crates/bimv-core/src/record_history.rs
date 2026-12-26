// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Exact record identity changes along selected revision edges.
use crate::{
    ContentId, ElementId, Error, ProjectId, Repository, Result, codec, merge_store,
    repository::{META, OBJECTS},
    schema,
    tree::{self, Node},
};
use redb::ReadOnlyTable;
use std::{
    cmp::Ordering,
    collections::BTreeMap,
    time::{Duration, Instant},
};

pub use crate::record_history_data::{
    MAX_RECORD_HISTORY_ROWS, MAX_RECORD_HISTORY_SCAN, RecordHistoryChange, RecordHistoryEdge,
    RecordHistoryRow, RecordHistoryScan,
};
const NODE_CACHE_SLOTS: usize = 4096;
const MAX_TREE_STEPS: usize = 1_000_000;

struct RevisionRecord {
    value: Option<ContentId>,
    parents: Vec<ContentId>,
}

#[derive(Clone, Copy)]
struct SearchSuffix {
    value: Option<ContentId>,
    steps: usize,
}

struct Scanner {
    table: ReadOnlyTable<&'static [u8], &'static [u8]>,
    project: ProjectId,
    dag: bool,
    element: ElementId,
    started: Instant,
    duration: Duration,
    suffixes: BTreeMap<ContentId, SearchSuffix>,
    path: Vec<ContentId>,
    revisions: BTreeMap<ContentId, RevisionRecord>,
    report: RecordHistoryScan,
}

impl Scanner {
    fn check_time(&self) -> Result<()> {
        if self.started.elapsed() >= self.duration {
            return Err(Error::Limit("record history duration"));
        }
        Ok(())
    }

    fn node(&mut self, id: ContentId) -> Result<Node> {
        self.check_time()?;
        let row = self
            .table
            .get(id.as_bytes().as_slice())?
            .ok_or(Error::Missing(id))?;
        let bytes = row.value();
        if bytes.len() > tree::MAX_NODE_BYTES
            || bytes.get(..3) != Some(codec::MAGIC.as_slice())
            || bytes.get(3) != Some(&codec::NODE)
            || ContentId::hash(bytes) != id
        {
            return Err(Error::Integrity("invalid record history tree node".into()));
        }
        let node = Node::decode(bytes)?;
        self.report.node_reads += 1;
        Ok(node)
    }

    fn charge_steps(&mut self, steps: usize) -> Result<()> {
        if steps > MAX_TREE_STEPS - self.report.tree_steps {
            return Err(Error::Limit("record history tree steps"));
        }
        self.report.tree_steps += steps;
        Ok(())
    }

    fn lookup(&mut self, mut root: Option<ContentId>) -> Result<Option<ContentId>> {
        self.path.clear();
        let suffix = loop {
            let Some(id) = root else {
                break SearchSuffix {
                    value: None,
                    steps: 0,
                };
            };
            let remaining = (tree::MAX_DEPTH + 1) - self.path.len();
            if remaining == 0 {
                return Err(Error::Limit("persistent tree depth"));
            }
            if let Some(&suffix) = self.suffixes.get(&id) {
                if suffix.steps > remaining {
                    return Err(Error::Limit("persistent tree depth"));
                }
                self.charge_steps(suffix.steps)?;
                break suffix;
            }
            self.charge_steps(1)?;
            let node = self.node(id)?;
            self.path.push(id);
            match self.element.cmp(&node.key) {
                Ordering::Equal => {
                    break SearchSuffix {
                        value: Some(node.value),
                        steps: 0,
                    };
                }
                Ordering::Less => root = node.left,
                Ordering::Greater => root = node.right,
            }
        };
        // One element and one pinned read make a previously verified suffix
        // reusable. Keep its logical depth and work charges on every hit.
        let steps = self.path.len() + suffix.steps;
        let available = NODE_CACHE_SLOTS - self.suffixes.len();
        for (index, &id) in self.path.iter().take(available).enumerate() {
            self.suffixes.insert(
                id,
                SearchSuffix {
                    value: suffix.value,
                    steps: steps - index,
                },
            );
        }
        Ok(suffix.value)
    }

    fn revision(&mut self, id: ContentId) -> Result<&RevisionRecord> {
        self.check_time()?;
        if !self.revisions.contains_key(&id) {
            let revision = merge_store::envelope(&self.table, id, self.dag)?;
            if revision.project() != self.project || revision.parents().contains(&id) {
                return Err(Error::Integrity(
                    "invalid record history revision context".into(),
                ));
            }
            let value = self.lookup(revision.root())?;
            self.report.revision_reads += 1;
            self.revisions.insert(
                id,
                RevisionRecord {
                    value,
                    parents: revision.parents().to_vec(),
                },
            );
        }
        Ok(&self.revisions[&id])
    }

    fn compare(
        &mut self,
        parent: Option<ContentId>,
        value: Option<ContentId>,
    ) -> Result<RecordHistoryEdge> {
        let before = match parent {
            Some(id) => self.revision(id)?.value,
            None => None,
        };
        let change = RecordHistoryChange::between(before, value);
        Ok(RecordHistoryEdge {
            parent,
            before,
            change,
        })
    }

    fn visit(&mut self, revision: ContentId) -> Result<()> {
        let current = self.revision(revision)?;
        let value = current.value;
        let parents = current.parents.clone();
        let mut edges = Vec::with_capacity(parents.len().max(1));
        if parents.is_empty() {
            edges.push(self.compare(None, value)?);
        } else {
            for parent in parents {
                edges.push(self.compare(Some(parent), value)?);
            }
        }
        if edges
            .iter()
            .any(|edge| edge.change != RecordHistoryChange::Unchanged)
        {
            self.report.rows.push(RecordHistoryRow {
                revision,
                value,
                edges,
            });
        }
        self.report.scanned += 1;
        Ok(())
    }
}

impl Repository {
    /// Inspect one record's identities along the direct parents of each supplied
    /// revision, in caller order. All edge comparisons share one native read.
    /// The scan stops after `limit` changed rows. Continue at the scanned count,
    /// which includes unchanged revisions. No model payload or full tree is read.
    pub fn scan_record_history(
        &self,
        element: ElementId,
        revisions: &[ContentId],
        limit: u16,
        duration: Duration,
    ) -> Result<RecordHistoryScan> {
        if revisions.len() > usize::from(MAX_RECORD_HISTORY_SCAN)
            || !(1..=MAX_RECORD_HISTORY_ROWS).contains(&limit)
        {
            return Err(Error::Limit("record history page size"));
        }
        let started = Instant::now();
        let tx = self.db.begin_read()?;
        merge_store::project(&tx.open_table(META)?, self)?;
        let mut scan = Scanner {
            table: tx.open_table(OBJECTS)?,
            project: self.project(),
            dag: schema::read_profile(&tx)?.has_dag(),
            element,
            started,
            duration,
            suffixes: BTreeMap::new(),
            path: Vec::new(),
            revisions: BTreeMap::new(),
            report: RecordHistoryScan::default(),
        };
        for &id in revisions {
            scan.visit(id)?;
            if scan.report.rows.len() == usize::from(limit) {
                break;
            }
        }
        scan.check_time()?;
        Ok(scan.report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use redb::{Database, ReadableDatabase};

    #[test]
    fn retained_suffix_preserves_logical_steps_and_depth_limits() {
        let directory = tempfile::tempdir().unwrap();
        let db = Database::create(directory.path().join("suffix.redb")).unwrap();
        let element = ElementId::from_bytes([0; 16]);
        let value = ContentId::hash(b"record");
        let write = db.begin_write().unwrap();
        let mut roots = Vec::new();
        {
            let mut table = write.open_table(OBJECTS).unwrap();
            let mut left = None;
            for step in 0..=tree::MAX_DEPTH + 1 {
                let key = ElementId::from_bytes((step as u128).to_be_bytes());
                let bytes = Node {
                    key,
                    value,
                    left,
                    right: None,
                }
                .encode();
                let id = ContentId::hash(&bytes);
                table.insert(id.as_bytes().as_slice(), &*bytes).unwrap();
                left = Some(id);
                roots.push(id);
            }
        }
        write.commit().unwrap();
        let mut scanner = Scanner {
            table: db.begin_read().unwrap().open_table(OBJECTS).unwrap(),
            project: ProjectId::from_bytes([1; 16]),
            dag: false,
            element,
            started: Instant::now(),
            duration: Duration::from_secs(30),
            suffixes: BTreeMap::new(),
            path: Vec::new(),
            revisions: BTreeMap::new(),
            report: RecordHistoryScan::default(),
        };

        assert_eq!(
            scanner.lookup(Some(roots[tree::MAX_DEPTH - 1])).unwrap(),
            Some(value)
        );
        assert_eq!(scanner.report.node_reads, tree::MAX_DEPTH);
        assert_eq!(
            scanner.lookup(Some(roots[tree::MAX_DEPTH])).unwrap(),
            Some(value)
        );
        assert_eq!(scanner.report.node_reads, tree::MAX_DEPTH + 1);
        assert_eq!(scanner.report.tree_steps, 2 * tree::MAX_DEPTH + 1);
        assert!(matches!(
            scanner.lookup(Some(roots[tree::MAX_DEPTH + 1])),
            Err(Error::Limit("persistent tree depth"))
        ));

        scanner.report.tree_steps = MAX_TREE_STEPS - tree::MAX_DEPTH;
        assert!(matches!(
            scanner.lookup(Some(roots[tree::MAX_DEPTH])),
            Err(Error::Limit("record history tree steps"))
        ));
    }
}
