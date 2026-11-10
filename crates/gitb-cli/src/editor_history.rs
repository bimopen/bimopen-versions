// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Bounded metadata pages of one exact, verified revision graph.
use gitb_core::{
    ContentId, ElementId, Error, Repository, Result, TransactionId,
    record_history::{MAX_RECORD_HISTORY_ROWS, MAX_RECORD_HISTORY_SCAN, RecordHistoryScan},
    revision_graph::{GraphLimits, GraphReport, GraphResult},
};
use serde::Serialize;
use std::ops::Range;

pub(super) const PAGE_ROWS: u16 = 128;

#[derive(Default)]
pub(super) struct History {
    selected: Option<Selection>,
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
pub(super) struct RecordPage {
    tip: ContentId,
    element: ElementId,
    offset: usize,
    next_offset: Option<usize>,
    total_revisions: usize,
    #[serde(flatten)]
    scan: RecordHistoryScan,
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
    ) -> Result<(Selection, Range<usize>)> {
        let selected = match self.selected.take() {
            Some(selected) if selected.tip == tip => selected,
            _ => Selection {
                tip,
                graph: repo.topological_log(&[tip], GraphLimits::default())?,
            },
        };
        let total = selected.graph.value.len();
        if offset > total {
            self.selected = Some(selected);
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
        self.selected = Some(selected);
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
    ) -> Result<RecordPage> {
        if !(1..=MAX_RECORD_HISTORY_SCAN).contains(&scan_limit)
            || !(1..=MAX_RECORD_HISTORY_ROWS).contains(&limit)
        {
            return Err(Error::Limit("editor record history page size"));
        }
        let (selected, range) = self.select(repo, tip, offset, usize::from(scan_limit))?;
        let total = selected.graph.value.len();
        let scan = repo.scan_record_history(
            element,
            &selected.graph.value[range],
            limit,
            GraphLimits::default().max_duration,
        )?;
        let end = offset + scan.scanned;
        self.selected = Some(selected);
        Ok(RecordPage {
            tip,
            element,
            offset,
            next_offset: (end < total).then_some(end),
            total_revisions: total,
            scan,
        })
    }
}
