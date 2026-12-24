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
use serde::Serialize;
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

pub const MAX_RECORD_HISTORY_SCAN: u16 = 1024;
pub const MAX_RECORD_HISTORY_ROWS: u16 = 128;
const NODE_CACHE_SLOTS: usize = 4096;
const MAX_TREE_STEPS: usize = 1_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordHistoryChange {
    Added,
    Modified,
    Removed,
    Unchanged,
}

#[derive(Debug, Serialize)]
pub struct RecordHistoryEdge {
    pub parent: Option<ContentId>,
    pub before: Option<ContentId>,
    pub change: RecordHistoryChange,
}

#[derive(Debug, Serialize)]
pub struct RecordHistoryRow {
    pub revision: ContentId,
    pub value: Option<ContentId>,
    pub edges: Vec<RecordHistoryEdge>,
}

#[derive(Debug, Default, Serialize)]
pub struct RecordHistoryScan {
    pub rows: Vec<RecordHistoryRow>,
    pub scanned: usize,
    pub revision_reads: usize,
    pub node_reads: usize,
    pub tree_steps: usize,
}

struct RevisionRecord {
    value: Option<ContentId>,
    parents: Vec<ContentId>,
}

struct Scanner {
    table: ReadOnlyTable<&'static [u8], &'static [u8]>,
    project: ProjectId,
    dag: bool,
    element: ElementId,
    started: Instant,
    duration: Duration,
    nodes: BTreeMap<ContentId, Node>,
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
        if self.report.tree_steps == MAX_TREE_STEPS {
            return Err(Error::Limit("record history tree steps"));
        }
        self.report.tree_steps += 1;
        if let Some(node) = self.nodes.get(&id) {
            return Ok(node.clone());
        }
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
        if self.nodes.len() < NODE_CACHE_SLOTS {
            self.nodes.insert(id, node.clone());
        }
        Ok(node)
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
            let value = tree::get_with(revision.root(), self.element, |node| self.node(node))?;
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
        let change = match (before, value) {
            (None, Some(_)) => RecordHistoryChange::Added,
            (Some(_), None) => RecordHistoryChange::Removed,
            (Some(left), Some(right)) if left != right => RecordHistoryChange::Modified,
            _ => RecordHistoryChange::Unchanged,
        };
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
            nodes: BTreeMap::new(),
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
