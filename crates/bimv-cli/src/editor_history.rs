// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Bounded metadata pages of one exact, verified revision graph.
use bimv_core::{
    ContentId, ElementId, Error, Repository, Result, TransactionId,
    record_history_data::{MAX_RECORD_HISTORY_ROWS, MAX_RECORD_HISTORY_SCAN, RecordHistoryPage},
    revision_graph::{GraphLimits, GraphReport, GraphResult},
};
use serde::Serialize;
use std::{ops::Range, time::Instant};

pub(super) const PAGE_ROWS: u16 = 128;

#[derive(Default)]
pub(super) struct History {
    recent: [Option<Selection>; 2],
    limits: GraphLimits,
}

struct Selection {
    tip: ContentId,
    graph: GraphResult<Vec<ContentId>>,
}

#[derive(Serialize)]
pub(super) struct Page {
    tip: ContentId,
    offset: usize,
    next_offset: Option<usize>,
    total_revisions: usize,
    graph_report: GraphReport,
    revisions: Vec<Row>,
}

#[derive(Serialize)]
struct Row {
    revision: ContentId,
    parents: Vec<ContentId>,
    root: Option<ContentId>,
    transaction: TransactionId,
    message: String,
}

impl History {
    fn select(
        &mut self,
        repo: &Repository,
        tip: ContentId,
        offset: usize,
        count: usize,
    ) -> Result<(&Selection, Range<usize>)> {
        if self.recent[0].as_ref().is_none_or(|entry| entry.tip != tip) {
            if self.recent[1]
                .as_ref()
                .is_some_and(|entry| entry.tip == tip)
            {
                self.recent.swap(0, 1);
            } else {
                let selected = Selection {
                    tip,
                    graph: repo.topological_log(&[tip], self.limits)?,
                };
                self.recent[1] = self.recent[0].replace(selected);
            }
        }
        let selected = self.recent[0].as_ref().expect("selected history");
        let total = selected.graph.value.len();
        if offset > total {
            return Err(Error::Invalid(
                "editor history offset exceeds the revision count".into(),
            ));
        }
        let end = offset.saturating_add(count).min(total);
        Ok((selected, offset..end))
    }

    pub(super) fn page(
        &mut self,
        repo: &Repository,
        tip: ContentId,
        offset: usize,
        limit: u16,
    ) -> Result<Page> {
        if !(1..=PAGE_ROWS).contains(&limit) {
            return Err(Error::Limit("editor history page size"));
        }
        let (selected, range) = self.select(repo, tip, offset, usize::from(limit))?;
        let total = selected.graph.value.len();
        let end = range.end;
        let ids = &selected.graph.value[range];
        let envelopes = repo.bounded_revision_envelopes(ids, usize::from(limit))?;
        let revisions = ids
            .iter()
            .zip(envelopes)
            .map(|(&revision, envelope)| Row {
                revision,
                parents: envelope.parents().to_vec(),
                root: envelope.root(),
                transaction: envelope.transaction(),
                message: envelope.message().into(),
            })
            .collect();
        let page = Page {
            tip,
            offset,
            next_offset: (end < total).then_some(end),
            total_revisions: total,
            graph_report: selected.graph.report,
            revisions,
        };
        Ok(page)
    }

    pub(super) fn record_page(
        &mut self,
        repo: &Repository,
        tip: ContentId,
        element: ElementId,
        offset: usize,
        scan_limit: u16,
        limit: u16,
    ) -> Result<RecordHistoryPage> {
        if !(1..=MAX_RECORD_HISTORY_SCAN).contains(&scan_limit)
            || !(1..=MAX_RECORD_HISTORY_ROWS).contains(&limit)
        {
            return Err(Error::Limit("editor record history page size"));
        }
        let started = Instant::now();
        let budget = self.limits.max_duration;
        let (selected, range) = self.select(repo, tip, offset, usize::from(scan_limit))?;
        let total = selected.graph.value.len();
        let remaining = budget
            .checked_sub(started.elapsed())
            .filter(|duration| !duration.is_zero())
            .ok_or(Error::Limit("record history duration"))?;
        let scan =
            repo.scan_record_history(element, &selected.graph.value[range], limit, remaining)?;
        let end = offset + scan.scanned;
        Ok(RecordHistoryPage {
            tip,
            element,
            offset,
            next_offset: (end < total).then_some(end),
            total_revisions: total,
            scan,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bimv_core::ProjectId;
    use std::time::Duration;

    #[test]
    fn cached_history_selection_does_not_restart_the_record_page_budget() {
        let directory = tempfile::tempdir().unwrap();
        let repo = Repository::create(
            directory.path().join("repo"),
            ProjectId::from_bytes([1; 16]),
        )
        .unwrap();
        let tip = ContentId::hash(b"selected tip");
        let mut history = History {
            recent: [
                Some(Selection {
                    tip,
                    graph: GraphResult {
                        value: vec![tip],
                        report: GraphReport::default(),
                    },
                }),
                None,
            ],
            limits: GraphLimits {
                max_duration: Duration::ZERO,
                ..GraphLimits::default()
            },
        };
        assert!(matches!(
            history.record_page(&repo, tip, ElementId::from_bytes([1; 16]), 0, 1, 1),
            Err(Error::Limit("record history duration"))
        ));
    }
}
