// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Exact, project-bound local format expectations; never model or authority proofs.
use crate::{Error, ProjectId, Repository, Result, schema::Profile};

/// An observed complete native format family for local-session retirement.
/// Private fields prevent construction/deserialization outside this crate. This
/// copyable expectation binds a project and format, not physical ownership,
/// model validity, identity, authority or immutable closure. A different handle
/// for the same project may use it only as the same format expectation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalDraftCapabilities {
    pub(crate) project: ProjectId,
    pub(crate) profile: Profile,
}
impl LocalDraftCapabilities {
    pub(crate) fn check(self, project: ProjectId, profile: Profile) -> Result<()> {
        if self.project != project {
            return Err(Error::Invalid(
                "local draft capabilities belong to another project".into(),
            ));
        }
        if self.profile != profile || profile.base() != Profile::Draft {
            return Err(Error::Invalid(
                "native repository capability changed; reopening required".into(),
            ));
        }
        Ok(())
    }
}
impl Repository {
    /// Observe project and exact operational format in one healthy pinned read.
    pub fn local_draft_capabilities(&self) -> Result<LocalDraftCapabilities> {
        let tx = self.db.begin_read()?;
        let profile = crate::schema::read_profile(&tx)?;
        if profile.base() != Profile::Draft {
            return Err(Error::Invalid(
                "operation requires local draft repository profile".into(),
            ));
        }
        let metadata = tx.open_table(crate::repository::META)?;
        if metadata
            .get("project")?
            .is_none_or(|row| row.value() != self.project.as_bytes())
        {
            return Err(Error::Integrity(
                "repository project identity changed".into(),
            ));
        }
        Ok(LocalDraftCapabilities {
            project: self.project,
            profile,
        })
    }
    /// Read-only expectation check. Guarded receipt/writer methods repeat it in
    /// their own transaction; this method alone cannot protect a later write.
    pub fn check_local_draft_capabilities(&self, expected: LocalDraftCapabilities) -> Result<()> {
        let current = self.local_draft_capabilities()?;
        expected.check(current.project, current.profile)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Change, CommitRequest, ContentId, ElementId, MaintenanceLimits, TransactionId};

    fn request(mark: u8, parent: Option<ContentId>, old: Option<u8>) -> CommitRequest {
        CommitRequest {
            branch: "main".into(),
            transaction: TransactionId::from_bytes([mark; 16]),
            expected_head: parent,
            changes: vec![Change {
                element: ElementId::from_bytes([9; 16]),
                expected: old.map(|value| Repository::blob_id(&[value])),
                value: Some(vec![mark]),
            }],
            message: "Exact format expectation".into(),
        }
    }
    fn snapshot(repo: &Repository, path: &std::path::Path) -> (Vec<u8>, Vec<u8>) {
        let mut archive = Vec::new();
        repo.write_backup(&mut archive, MaintenanceLimits::default())
            .unwrap();
        let witness = std::fs::read(path.join(".gitb-storage/witness.json")).unwrap();
        (archive, witness)
    }
    #[test]
    fn expectations_bind_project_but_are_not_physical_owner_certificates() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let c = tempfile::tempdir().unwrap();
        let first =
            Repository::create(a.path().join("repo"), ProjectId::from_bytes([1; 16])).unwrap();
        let other =
            Repository::create(b.path().join("repo"), ProjectId::from_bytes([2; 16])).unwrap();
        let same_project = Repository::create(c.path().join("repo"), first.project()).unwrap();
        let expected = first.local_draft_capabilities().unwrap();
        let before = snapshot(&other, &b.path().join("repo"));
        assert!(other.check_local_draft_capabilities(expected).is_err());
        assert!(
            other
                .retained_draft_receipt_capabilities(&request(1, None, None), expected)
                .is_err()
        );
        assert!(
            other
                .commit_in_local_draft_capabilities(&request(1, None, None), expected)
                .is_err()
        );
        assert_eq!(snapshot(&other, &b.path().join("repo")), before);
        // The public guard is deliberately a format expectation, not a baseline
        // or physical-owner proof. Session/private operation association is separate.
        same_project
            .check_local_draft_capabilities(expected)
            .unwrap();
        assert!(
            !same_project
                .commit_in_local_draft_capabilities(&request(1, None, None), expected)
                .unwrap()
                .replayed
        );
        assert_eq!(first.head("main").unwrap(), None);
    }
    #[test]
    fn exact_format_guards_cover_absent_and_retained_reads_and_fresh_and_replayed_writes() {
        let dir = tempfile::tempdir().unwrap();
        let repo =
            Repository::create(dir.path().join("repo"), ProjectId::from_bytes([3; 16])).unwrap();
        let linear = repo.local_draft_capabilities().unwrap();
        let initial = repo
            .commit_in_local_draft_capabilities(&request(1, None, None), linear)
            .unwrap()
            .revision;
        let child = request(2, Some(initial), Some(1));
        assert!(
            repo.retained_draft_receipt_capabilities(&child, linear)
                .unwrap()
                .is_none()
        );
        repo.upgrade_merge_dag(MaintenanceLimits::default())
            .unwrap();
        let dag = repo.local_draft_capabilities().unwrap();
        let upgraded = snapshot(&repo, &dir.path().join("repo"));
        assert!(repo.check_local_draft_capabilities(linear).is_err());
        assert!(
            repo.retained_draft_receipt_capabilities(&child, linear)
                .is_err()
        );
        assert!(
            repo.commit_in_local_draft_capabilities(&child, linear)
                .is_err()
        );
        assert_eq!(snapshot(&repo, &dir.path().join("repo")), upgraded);
        let acknowledged = repo
            .commit_in_local_draft_capabilities(&child, dag)
            .unwrap();
        assert!(!acknowledged.replayed);
        repo.commit_in_local_draft_capabilities(
            &request(3, Some(acknowledged.revision), Some(2)),
            dag,
        )
        .unwrap();
        let advanced = snapshot(&repo, &dir.path().join("repo"));
        assert!(
            repo.retained_draft_receipt_capabilities(&child, linear)
                .is_err()
        );
        assert!(
            repo.commit_in_local_draft_capabilities(&child, linear)
                .is_err()
        );
        assert_eq!(
            repo.retained_draft_receipt_capabilities(&child, dag)
                .unwrap()
                .unwrap()
                .revision,
            acknowledged.revision
        );
        let retried = repo
            .commit_in_local_draft_capabilities(&child, dag)
            .unwrap();
        assert!(retried.replayed);
        assert_eq!(retried.revision, acknowledged.revision);
        assert!(repo.retained_draft_receipt(&child).unwrap().is_some());
        assert!(
            repo.retained_draft_receipt_capability(&child, true)
                .unwrap()
                .is_some()
        );
        assert!(
            repo.retained_draft_receipt_capability(&child, false)
                .is_err()
        );
        assert_eq!(snapshot(&repo, &dir.path().join("repo")), advanced);
    }
    #[test]
    fn equal_dag_boolean_cannot_substitute_for_exact_format_expectation() {
        let dir = tempfile::tempdir().unwrap();
        let repo =
            Repository::create(dir.path().join("repo"), ProjectId::from_bytes([4; 16])).unwrap();
        repo.upgrade_merge_dag(MaintenanceLimits::default())
            .unwrap();
        let current = repo.local_draft_capabilities().unwrap();
        // The staged v6 family is not operational. This crate-private expectation
        // tests exact comparison without enabling a migration or forging data.
        let staged = LocalDraftCapabilities {
            project: repo.project(),
            profile: Profile::RefDraft,
        };
        assert_eq!(current.profile.base(), staged.profile.base());
        assert_eq!(current.profile.has_dag(), staged.profile.has_dag());
        let edit = request(1, None, None);
        let before = snapshot(&repo, &dir.path().join("repo"));
        assert!(repo.check_local_draft_capabilities(staged).is_err());
        assert!(
            repo.retained_draft_receipt_capabilities(&edit, staged)
                .is_err()
        );
        assert!(
            repo.commit_in_local_draft_capabilities(&edit, staged)
                .is_err()
        );
        assert_eq!(snapshot(&repo, &dir.path().join("repo")), before);
        let actual = repo.commit_in_local_draft_capability(&edit, true).unwrap();
        let after = snapshot(&repo, &dir.path().join("repo"));
        assert!(
            repo.retained_draft_receipt_capabilities(&edit, staged)
                .is_err()
        );
        assert!(
            repo.commit_in_local_draft_capabilities(&edit, staged)
                .is_err()
        );
        assert_eq!(
            repo.retained_draft_receipt_capabilities(&edit, current)
                .unwrap()
                .unwrap()
                .revision,
            actual.revision
        );
        assert_eq!(snapshot(&repo, &dir.path().join("repo")), after);
    }

    #[test]
    fn branch_and_pair_guards_precede_callback_and_cover_exact_retry() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("repo");
        let repo = Repository::create(&path, ProjectId::from_bytes([5; 16])).unwrap();
        let linear = repo.local_draft_capabilities().unwrap();
        let initial = repo
            .commit_in_local_draft_capabilities(&request(1, None, None), linear)
            .unwrap()
            .revision;
        repo.create_branch_in_local_draft_capabilities("workspace", None, linear)
            .unwrap();
        let edit = request(2, Some(initial), Some(1));
        let followup = |revision: ContentId| {
            let mut req = request(20, None, None);
            req.branch = "workspace".into();
            req.changes[0].value = Some(revision.as_bytes().to_vec());
            Ok(req)
        };
        repo.upgrade_merge_dag(MaintenanceLimits::default())
            .unwrap();
        let upgraded = snapshot(&repo, &path);
        assert!(
            repo.create_branch_in_local_draft_capabilities("rejected", None, linear)
                .is_err()
        );
        assert!(
            repo.commit_pair_in_local_draft_capabilities(&edit, linear, |_| panic!(
                "stale format invoked callback"
            ))
            .is_err()
        );
        assert_eq!(snapshot(&repo, &path), upgraded);
        let current = repo.local_draft_capabilities().unwrap();
        repo.create_branch_in_local_draft_capabilities("accepted", None, current)
            .unwrap();
        let (first, second) = repo
            .commit_pair_in_local_draft_capabilities(&edit, current, followup)
            .unwrap();
        assert!(!first.replayed && !second.replayed);
        repo.commit_in_local_draft_capabilities(
            &request(3, Some(first.revision), Some(2)),
            current,
        )
        .unwrap();
        let advanced = snapshot(&repo, &path);
        assert!(
            repo.commit_pair_in_local_draft_capabilities(&edit, linear, |_| panic!(
                "stale retry invoked callback"
            ))
            .is_err()
        );
        let (retry_first, retry_second) = repo
            .commit_pair_in_local_draft_capabilities(&edit, current, followup)
            .unwrap();
        assert!(retry_first.replayed && retry_second.replayed);
        assert_eq!(retry_first.revision, first.revision);
        assert_eq!(retry_second.revision, second.revision);
        assert_eq!(snapshot(&repo, &path), advanced);
    }
    #[test]
    fn merge_preparation_and_retention_compare_full_format_before_outcome() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("repo");
        let repo = Repository::create(&path, ProjectId::from_bytes([6; 16])).unwrap();
        repo.upgrade_merge_dag(MaintenanceLimits::default())
            .unwrap();
        let current = repo.local_draft_capabilities().unwrap();
        let first = repo
            .commit_in_local_draft_capabilities(&request(1, None, None), current)
            .unwrap()
            .revision;
        let second = repo
            .commit_in_local_draft_capabilities(&request(2, Some(first), Some(1)), current)
            .unwrap()
            .revision;
        let staged = LocalDraftCapabilities {
            project: repo.project(),
            profile: Profile::RefDraft,
        };
        let merge = crate::MergeCommitRequest {
            branch: "main".into(),
            transaction: TransactionId::from_bytes([30; 16]),
            expected_head: second,
            additional_parents: vec![first],
            changes: vec![],
            message: "Preserve explicit parent context".into(),
        };
        let before = snapshot(&repo, &path);
        assert!(
            repo.retained_merge_receipt_capabilities(&merge, staged)
                .is_err()
        );
        assert!(
            repo.prepare_merge_parents_capabilities(
                second,
                &[first],
                crate::MergeParentLimits::default(),
                staged
            )
            .is_err()
        );
        assert_eq!(snapshot(&repo, &path), before);
        assert!(
            repo.retained_merge_receipt_capabilities(&merge, current)
                .unwrap()
                .is_none()
        );
        let proof = repo
            .prepare_merge_parents_capabilities(
                second,
                &[first],
                crate::MergeParentLimits::default(),
                current,
            )
            .unwrap();
        let receipt = repo.commit_merge(&merge, &proof).unwrap();
        let after = snapshot(&repo, &path);
        assert!(
            repo.retained_merge_receipt_capabilities(&merge, staged)
                .is_err()
        );
        assert_eq!(
            repo.retained_merge_receipt_capabilities(&merge, current)
                .unwrap()
                .unwrap()
                .revision,
            receipt.revision
        );
        assert_eq!(snapshot(&repo, &path), after);
    }
}
