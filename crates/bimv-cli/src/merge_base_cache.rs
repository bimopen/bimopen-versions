// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Retain one immutable merge-base observation for the owning repository session.
use bimv_core::{
    ContentId, Error, Repository, Result,
    revision_graph::{GraphLimits, MAX_MERGE_BASE_PAGE, MergeBaseObservation, MergeBasePage},
};

// At most 128 KiB of allocated candidate IDs per repository session.
const MAX_RETAINED_CANDIDATES: usize = 4096;

#[derive(Default)]
pub(crate) struct MergeBaseCache {
    observation: Option<MergeBaseObservation>,
    limits: GraphLimits,
}

impl MergeBaseCache {
    pub(crate) fn new(limits: GraphLimits) -> Self {
        Self {
            observation: None,
            limits,
        }
    }

    pub(crate) fn page(
        &mut self,
        repo: &Repository,
        endpoints: [ContentId; 2],
        after: Option<ContentId>,
        limit: u16,
    ) -> Result<MergeBasePage> {
        if !(1..=MAX_MERGE_BASE_PAGE).contains(&limit) {
            return Err(Error::Limit("merge base page size"));
        }
        if let Some(selected) = &self.observation
            && selected.endpoints() == endpoints
        {
            return selected.page(after, limit);
        }
        self.observation = None;
        let [left, right] = endpoints;
        let selected = repo.observe_merge_bases(left, right, self.limits)?;
        let page = selected.page(after, limit)?;
        if selected.retained_candidate_capacity() <= MAX_RETAINED_CANDIDATES {
            self.observation = Some(selected);
        }
        Ok(page)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bimv_core::{Change, CommitRequest, ElementId, ProjectId, TransactionId};

    #[test]
    fn retaining_an_exact_pair_reuses_its_graph_and_switching_requires_a_new_audit() {
        let dir = tempfile::tempdir().unwrap();
        let repo =
            Repository::create(dir.path().join("repo"), ProjectId::from_bytes([61; 16])).unwrap();
        let root = repo
            .commit(&CommitRequest {
                branch: "main".into(),
                transaction: TransactionId::from_bytes([62; 16]),
                expected_head: None,
                changes: vec![Change {
                    element: ElementId::from_bytes([62; 16]),
                    expected: None,
                    value: Some(vec![62]),
                }],
                message: "Graph root".into(),
            })
            .unwrap()
            .revision;
        let another = repo
            .commit(&CommitRequest {
                branch: "main".into(),
                transaction: TransactionId::from_bytes([63; 16]),
                expected_head: Some(root),
                changes: vec![Change {
                    element: ElementId::from_bytes([63; 16]),
                    expected: None,
                    value: Some(vec![63]),
                }],
                message: "Graph child".into(),
            })
            .unwrap()
            .revision;
        let mut cache = MergeBaseCache::default();
        let limits = cache.limits;
        let first = cache.page(&repo, [root, root], None, 1).unwrap();
        assert_eq!(first.bases, [root]);
        cache.limits = GraphLimits {
            max_revisions: 0,
            ..limits
        };
        assert_eq!(cache.page(&repo, [root, root], None, 1).unwrap(), first);
        assert!(cache.page(&repo, [another, root], None, 1).is_err());
        cache.limits = limits;
        assert_eq!(
            cache.page(&repo, [another, root], None, 1).unwrap().bases,
            [root]
        );
        cache.limits.max_revisions = 0;
        assert!(cache.page(&repo, [root, root], None, 1).is_err());
    }
}
