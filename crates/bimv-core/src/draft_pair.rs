// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Atomic publication of two bounded, unattributed local draft requests.
use crate::{CommitRequest, ContentId, Error, Receipt, Repository, Result, draft};
use redb::{Durability, ReadableTable};

impl Repository {
    /// Read an exact retained local-draft receipt without consulting current
    /// branch heads or applying any changes. A retained receipt proves this
    /// request's immutable revision context, not pair origin or authorship.
    pub fn retained_draft_receipt(&self, request: &CommitRequest) -> Result<Option<Receipt>> {
        self.retained_draft_receipt_for_capability(request, None, None)
    }
    /// Read a session receipt only in a pinned snapshot with the observed
    /// revision capability. A separately checked role is insufficient when an
    /// upgrade and an exact fresh retention can occur between those reads.
    pub fn retained_draft_receipt_capability(
        &self,
        request: &CommitRequest,
        expected_merge_dag: bool,
    ) -> Result<Option<Receipt>> {
        self.retained_draft_receipt_for_capability(request, Some(expected_merge_dag), None)
    }
    /// Compare the exact observed format in the SAME pinned snapshot as the
    /// retained lookup, before either a historical acknowledgment or a miss.
    pub fn retained_draft_receipt_capabilities(
        &self,
        request: &CommitRequest,
        expected: crate::LocalDraftCapabilities,
    ) -> Result<Option<Receipt>> {
        self.retained_draft_receipt_for_capability(request, None, Some(expected))
    }
    fn retained_draft_receipt_for_capability(
        &self,
        request: &CommitRequest,
        expected_merge_dag: Option<bool>,
        expected_capabilities: Option<crate::LocalDraftCapabilities>,
    ) -> Result<Option<Receipt>> {
        let fingerprint =
            ContentId::hash(&draft::request_bytes(self.project, request, self.limits)?);
        let tx = self.db.begin_read()?;
        self.retained_draft_receipt_at(
            &tx,
            request,
            fingerprint,
            expected_merge_dag,
            expected_capabilities,
        )
    }

    pub(crate) fn retained_draft_receipt_at(
        &self,
        tx: &redb::ReadTransaction,
        request: &CommitRequest,
        fingerprint: ContentId,
        expected_merge_dag: Option<bool>,
        expected_capabilities: Option<crate::LocalDraftCapabilities>,
    ) -> Result<Option<Receipt>> {
        let profile = crate::schema::read_profile(tx)?;
        if profile.base() != crate::schema::Profile::Draft {
            return Err(Error::Invalid(
                "retained draft receipt lookup requires local draft profile".into(),
            ));
        }
        if expected_merge_dag.is_some_and(|expected| expected != profile.has_dag()) {
            return Err(Error::Invalid(
                "native revision capability changed; reopening required".into(),
            ));
        }
        if let Some(expected) = expected_capabilities {
            expected.check(self.project, profile)?;
        }
        let metadata = tx.open_table(crate::repository::META)?;
        if metadata
            .get("project")?
            .is_none_or(|v| v.value() != self.project.as_bytes())
        {
            return Err(Error::Integrity(
                "repository project identity changed".into(),
            ));
        }
        crate::ref_namespace::ensure_model_read(tx, profile, request.transaction)?;
        self.read_exact_draft_receipt(tx, request, fingerprint)
    }

    pub(crate) fn read_exact_draft_receipt(
        &self,
        tx: &redb::ReadTransaction,
        request: &CommitRequest,
        fingerprint: ContentId,
    ) -> Result<Option<Receipt>> {
        let transactions = tx.open_table(crate::repository::TRANSACTIONS)?;
        let Some(stored) = transactions.get(request.transaction.as_bytes().as_slice())? else {
            return Ok(None);
        };
        let stored = stored.value();
        if stored.len() != 64 {
            return Err(Error::Integrity("invalid transaction receipt".into()));
        }
        if &stored[..32] != fingerprint.as_bytes() {
            return Err(Error::TransactionReused);
        }
        let id = ContentId::from_bytes(stored[32..].try_into().expect("length checked"));
        let objects = tx.open_table(crate::repository::OBJECTS)?;
        let bytes = objects
            .get(id.as_bytes().as_slice())?
            .ok_or(Error::Missing(id))?;
        let bytes = bytes.value();
        // Fixed revision fields and the profile's 4096-byte message ceiling.
        if bytes.len() > crate::revision::MAX_LINEAR_REVISION_BYTES || ContentId::hash(bytes) != id
        {
            return Err(Error::Integrity("invalid retained revision content".into()));
        }
        let revision = crate::Revision::decode(bytes)?;
        if revision.project != self.project
            || revision.transaction != request.transaction
            || revision.request != fingerprint
            || revision.parent != request.expected_head
            || revision.message != request.message
        {
            return Err(Error::Integrity(
                "retry receipt does not match its revision".into(),
            ));
        }
        Ok(Some(Receipt {
            revision: id,
            durability: "local-durable",
            attribution: "unattributed-draft",
            replayed: true,
            stats: crate::WriteStats {
                objects_read: 1,
                ..Default::default()
            },
        }))
    }

    /// Commit two requests to distinct local draft branches in one transaction.
    ///
    /// `followup` receives the exact immutable first revision ID and constructs
    /// the second request. It must be deterministic, pure, and non-reentrant:
    /// do not call repository writers, perform external effects, or wait for
    /// user/network input while this callback owns the native writer.
    ///
    /// Both requests together must fit the configured change-count and
    /// replacement-byte limits. Each request retains its ordinary profile-1
    /// identity, preconditions, single parent and unattributed receipt. No
    /// additional tables, pair record, verified author, or shared admission are
    /// created. Two matching historical receipts permit an exact replay, but
    /// do not independently prove that those receipts originated as a pair.
    /// A mixed historical/fresh result fails without publishing either change.
    pub fn commit_pair(
        &self,
        request: &CommitRequest,
        followup: impl FnOnce(ContentId) -> Result<CommitRequest>,
    ) -> Result<(Receipt, Receipt)> {
        self.commit_pair_for_capabilities(request, None, followup)
    }
    /// Preserve the pair contract while guarding the captured complete local
    /// format inside the writer, before both fresh and historical outcomes.
    pub fn commit_pair_in_local_draft_capabilities(
        &self,
        request: &CommitRequest,
        expected: crate::LocalDraftCapabilities,
        followup: impl FnOnce(ContentId) -> Result<CommitRequest>,
    ) -> Result<(Receipt, Receipt)> {
        self.commit_pair_for_capabilities(request, Some(expected), followup)
    }
    fn commit_pair_for_capabilities(
        &self,
        request: &CommitRequest,
        expected: Option<crate::LocalDraftCapabilities>,
        followup: impl FnOnce(ContentId) -> Result<CommitRequest>,
    ) -> Result<(Receipt, Receipt)> {
        let fingerprint =
            ContentId::hash(&draft::request_bytes(self.project, request, self.limits)?);
        let mut tx = self.db.begin_write()?;
        tx.set_durability(Durability::Immediate)?;
        tx.set_two_phase_commit(true);
        let profile = crate::schema::write_profile(&tx)?;
        if profile.base() != crate::schema::Profile::Draft {
            return Err(Error::Invalid(
                "paired commits require local draft profile".into(),
            ));
        }
        if let Some(expected) = expected {
            expected.check(self.project, profile)?;
        }
        {
            let metadata = tx.open_table(crate::repository::META)?;
            if metadata
                .get("project")?
                .is_none_or(|value| value.value() != self.project.as_bytes())
            {
                return Err(Error::Integrity(
                    "repository project identity changed".into(),
                ));
            }
        }
        let mut shape_budget = crate::tree::EditBudget::default();
        let first = self.draft_in_transaction(&tx, request, fingerprint, &mut shape_budget)?;
        let second_request = followup(first.revision)?;
        if request.branch == second_request.branch {
            return Err(Error::Invalid(
                "paired commits require distinct branches".into(),
            ));
        }
        if request.transaction == second_request.transaction {
            return Err(Error::TransactionReused);
        }
        let count = request
            .changes
            .len()
            .checked_add(second_request.changes.len())
            .ok_or(Error::Limit("paired changes"))?;
        if count > self.limits.max_changes {
            return Err(Error::Limit("paired changes"));
        }
        let mut bytes = 0usize;
        for change in request.changes.iter().chain(&second_request.changes) {
            if let Some(value) = &change.value {
                bytes = bytes
                    .checked_add(value.len())
                    .ok_or(Error::Limit("paired changeset bytes"))?;
            }
        }
        if bytes > self.limits.max_commit_bytes {
            return Err(Error::Limit("paired changeset bytes"));
        }
        let second_fingerprint = ContentId::hash(&draft::request_bytes(
            self.project,
            &second_request,
            self.limits,
        )?);
        let second =
            self.draft_in_transaction(&tx, &second_request, second_fingerprint, &mut shape_budget)?;
        if first.replayed != second.replayed {
            return Err(Error::TransactionReused);
        }
        if !first.replayed {
            tx.commit()?;
        }
        Ok((first, second))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Change, ElementId, Limits, MaintenanceLimits, ProjectId, TransactionId};

    fn request(branch: &str, tx: u8, head: Option<ContentId>, value: &[u8]) -> CommitRequest {
        CommitRequest {
            branch: branch.into(),
            transaction: TransactionId::from_bytes([tx; 16]),
            expected_head: head,
            changes: vec![Change {
                element: ElementId::from_bytes([tx; 16]),
                expected: None,
                value: Some(value.to_vec()),
            }],
            message: format!("Draft {tx}"),
        }
    }
    fn followup(first: ContentId) -> CommitRequest {
        request("workspace", 2, None, first.as_bytes())
    }
    fn fixture() -> (tempfile::TempDir, Repository) {
        let dir = tempfile::tempdir().unwrap();
        let repo =
            Repository::create(dir.path().join("repo"), ProjectId::from_bytes([1; 16])).unwrap();
        repo.create_branch("workspace", None).unwrap();
        (dir, repo)
    }
    fn unchanged(repo: &Repository) {
        assert_eq!(repo.head("main").unwrap(), None);
        assert_eq!(repo.head("workspace").unwrap(), None);
    }

    #[test]
    fn both_publish_and_replay_preserves_original_revisions_after_later_edits() {
        let (dir, repo) = fixture();
        let first = request("main", 1, None, b"model");
        let (a, b) = repo.commit_pair(&first, |id| Ok(followup(id))).unwrap();
        assert!(!a.replayed && !b.replayed);
        assert_eq!(repo.head("main").unwrap(), Some(a.revision));
        assert_eq!(repo.head("workspace").unwrap(), Some(b.revision));
        assert_eq!(
            repo.value(b.revision, ElementId::from_bytes([2; 16]))
                .unwrap()
                .unwrap(),
            a.revision.as_bytes()
        );
        let newer_a = repo
            .commit(&request("main", 3, Some(a.revision), b"later"))
            .unwrap();
        let newer_b = repo
            .commit(&request("workspace", 4, Some(b.revision), b"later"))
            .unwrap();
        let (replay_a, replay_b) = repo.commit_pair(&first, |id| Ok(followup(id))).unwrap();
        assert!(replay_a.replayed && replay_b.replayed);
        assert_eq!(
            (replay_a.revision, replay_b.revision),
            (a.revision, b.revision)
        );
        assert_eq!(repo.head("main").unwrap(), Some(newer_a.revision));
        assert_eq!(repo.head("workspace").unwrap(), Some(newer_b.revision));
        repo.verify(MaintenanceLimits::default()).unwrap();
        drop(repo);
        let reopened = Repository::open(dir.path().join("repo")).unwrap();
        let pair = reopened.commit_pair(&first, |id| Ok(followup(id))).unwrap();
        assert!(pair.0.replayed && pair.1.replayed);
    }

    #[test]
    fn followup_error_invalid_context_and_precondition_abort_first_request() {
        for mode in 0..6 {
            let (_dir, repo) = fixture();
            let first = request("main", 1, None, b"model");
            let result = repo.commit_pair(&first, |id| {
                if mode == 0 {
                    return Err(Error::Invalid("rejected followup".into()));
                }
                let mut second = followup(id);
                match mode {
                    1 => second.branch = "main".into(),
                    2 => second.transaction = first.transaction,
                    3 => second.branch = "missing".into(),
                    4 => second.changes[0].expected = Some(ContentId::from_bytes([99; 32])),
                    _ => second.changes.push(second.changes[0].clone()),
                }
                Ok(second)
            });
            assert!(result.is_err());
            unchanged(&repo);
            let receipt = repo.commit(&first).unwrap();
            assert!(
                !receipt.replayed,
                "aborted first request must not retain a receipt"
            );
            repo.verify(MaintenanceLimits::default()).unwrap();
        }
    }

    #[test]
    fn stale_first_and_second_branch_heads_fail_without_partial_publication() {
        let (_dir, repo) = fixture();
        repo.commit(&request("main", 7, None, b"existing")).unwrap();
        assert!(matches!(
            repo.commit_pair(&request("main", 1, None, b"model"), |_| panic!(
                "must not build after stale first head"
            )),
            Err(Error::HeadChanged)
        ));
        let (_dir, repo) = fixture();
        let existing = repo
            .commit(&request("workspace", 7, None, b"existing"))
            .unwrap();
        assert!(matches!(
            repo.commit_pair(&request("main", 1, None, b"model"), |id| Ok(followup(id))),
            Err(Error::HeadChanged)
        ));
        assert_eq!(repo.head("main").unwrap(), None);
        assert_eq!(repo.head("workspace").unwrap(), Some(existing.revision));
    }

    #[test]
    fn changed_native_project_metadata_cannot_publish_under_cached_identity() {
        let (_dir, repo) = fixture();
        let tx = repo.db.raw_write_for_test().unwrap();
        tx.open_table(crate::repository::META)
            .unwrap()
            .insert(
                "project",
                ProjectId::from_bytes([9; 16]).as_bytes().as_slice(),
            )
            .unwrap();
        tx.commit().unwrap();
        assert!(matches!(
            repo.commit_pair(&request("main", 1, None, b"model"), |_| panic!(
                "context rejection precedes callback"
            )),
            Err(Error::StorageQuarantined(_))
        ));
        assert!(repo.head("main").is_err());
    }

    #[test]
    fn aggregate_change_and_payload_caps_are_enforced_atomically() {
        for limits in [
            Limits {
                max_changes: 1,
                ..Limits::default()
            },
            Limits {
                max_commit_bytes: 3,
                ..Limits::default()
            },
        ] {
            let (_dir, mut repo) = fixture();
            repo.set_limits(limits).unwrap();
            assert!(matches!(
                repo.commit_pair(&request("main", 1, None, b"aa"), |_| Ok(request(
                    "workspace",
                    2,
                    None,
                    b"bb"
                ))),
                Err(Error::Limit(_))
            ));
            unchanged(&repo);
        }
        let (_dir, mut repo) = fixture();
        repo.set_limits(Limits {
            max_changes: 2,
            max_commit_bytes: 4,
            ..Limits::default()
        })
        .unwrap();
        let pair = repo
            .commit_pair(&request("main", 1, None, b"aa"), |_| {
                Ok(request("workspace", 2, None, b"bb"))
            })
            .unwrap();
        assert!(!pair.0.replayed && !pair.1.replayed);
    }

    #[test]
    fn mixed_replay_and_fresh_requests_are_rejected_in_both_orders() {
        let (_dir, repo) = fixture();
        let first = request("main", 1, None, b"model");
        let saved = repo.commit(&first).unwrap();
        assert!(matches!(
            repo.commit_pair(&first, |id| Ok(followup(id))),
            Err(Error::TransactionReused)
        ));
        assert_eq!(repo.head("main").unwrap(), Some(saved.revision));
        assert_eq!(repo.head("workspace").unwrap(), None);
        let (_dir, repo) = fixture();
        let second = request("workspace", 2, None, b"independent");
        let saved = repo.commit(&second).unwrap();
        assert!(matches!(
            repo.commit_pair(&first, |_| Ok(second)),
            Err(Error::TransactionReused)
        ));
        assert_eq!(repo.head("main").unwrap(), None);
        assert_eq!(repo.head("workspace").unwrap(), Some(saved.revision));
    }

    #[test]
    fn changed_pair_retry_and_authenticated_profiles_are_rejected() {
        let (_dir, repo) = fixture();
        let first = request("main", 1, None, b"model");
        repo.commit_pair(&first, |id| Ok(followup(id))).unwrap();
        assert!(matches!(
            repo.commit_pair(&first, |id| {
                let mut req = followup(id);
                req.message.push('!');
                Ok(req)
            }),
            Err(Error::TransactionReused)
        ));
        let (_dir, repo) = fixture();
        repo.enable_authority_journal().unwrap();
        assert!(matches!(
            repo.commit_pair(&first, |_| panic!("profile check precedes callback")),
            Err(Error::Invalid(_))
        ));
        unchanged(&repo);
    }

    #[test]
    fn retained_receipt_lookup_is_read_only_and_ignores_later_branch_heads() {
        let (_dir, repo) = fixture();
        let first = request("main", 1, None, b"model");
        assert!(repo.retained_draft_receipt(&first).unwrap().is_none());
        unchanged(&repo);
        let receipt = repo.commit(&first).unwrap();
        let later = repo
            .commit(&request("main", 3, Some(receipt.revision), b"later"))
            .unwrap();
        let retained = repo.retained_draft_receipt(&first).unwrap().unwrap();
        assert!(retained.replayed);
        assert_eq!(retained.revision, receipt.revision);
        assert_eq!(repo.head("main").unwrap(), Some(later.revision));
        let mut altered = first.clone();
        altered.message.push('!');
        assert!(matches!(
            repo.retained_draft_receipt(&altered),
            Err(Error::TransactionReused)
        ));
        repo.enable_authority_journal().unwrap();
        assert!(matches!(
            repo.retained_draft_receipt(&first),
            Err(Error::Invalid(_))
        ));
    }

    #[test]
    fn retained_receipt_lookup_rejects_malformed_missing_and_forged_revisions() {
        for mode in 0..4 {
            let (_dir, repo) = fixture();
            let first = request("main", 1, None, b"model");
            let receipt = repo.commit(&first).unwrap();
            let tx = repo.db.begin_write().unwrap();
            match mode {
                0 => {
                    tx.open_table(crate::repository::TRANSACTIONS)
                        .unwrap()
                        .insert(
                            first.transaction.as_bytes().as_slice(),
                            b"invalid".as_slice(),
                        )
                        .unwrap();
                }
                1 => {
                    tx.open_table(crate::repository::OBJECTS)
                        .unwrap()
                        .remove(receipt.revision.as_bytes().as_slice())
                        .unwrap();
                }
                2 => {
                    tx.open_table(crate::repository::OBJECTS)
                        .unwrap()
                        .insert(
                            receipt.revision.as_bytes().as_slice(),
                            b"invalid".as_slice(),
                        )
                        .unwrap();
                }
                _ => {
                    let mut revision = repo.revision(receipt.revision).unwrap();
                    revision.project = ProjectId::from_bytes([9; 16]);
                    let encoded = revision.encode();
                    let id = ContentId::hash(&encoded);
                    tx.open_table(crate::repository::OBJECTS)
                        .unwrap()
                        .insert(id.as_bytes().as_slice(), encoded.as_slice())
                        .unwrap();
                    let mut row = draft::request_bytes(repo.project(), &first, repo.limits)
                        .map(|bytes| ContentId::hash(&bytes).as_bytes().to_vec())
                        .unwrap();
                    row.extend(id.as_bytes());
                    tx.open_table(crate::repository::TRANSACTIONS)
                        .unwrap()
                        .insert(first.transaction.as_bytes().as_slice(), row.as_slice())
                        .unwrap();
                }
            }
            tx.commit().unwrap();
            assert!(repo.retained_draft_receipt(&first).is_err());
        }
    }

    #[test]
    fn process_termination_preserves_pair_atomicity_before_commit_and_after_ack() {
        for phase in ["before", "after"] {
            let dir = tempfile::tempdir().unwrap();
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "draft_pair::tests::pair_crash_worker",
                    "--ignored",
                    "--nocapture",
                ])
                .env("BIMV_PAIR_CRASH_DIRECTORY", dir.path())
                .env("BIMV_PAIR_CRASH_PHASE", phase)
                .status()
                .unwrap();
            assert_eq!(status.code(), Some(86));
            let source = dir.path().join("repo");
            assert!(matches!(
                Repository::open(&source),
                Err(Error::StorageQuarantined(_))
            ));
            let (repo, _) = Repository::recover_completed_storage(
                &source,
                dir.path().join("recovered"),
                crate::RecoveryLimits::default(),
            )
            .unwrap();
            let first = request("main", 1, None, b"model");
            if phase == "before" {
                unchanged(&repo);
            } else {
                assert!(repo.head("main").unwrap().is_some());
                assert!(repo.head("workspace").unwrap().is_some());
            }
            let (a, b) = repo.commit_pair(&first, |id| Ok(followup(id))).unwrap();
            assert_eq!(a.replayed, phase == "after");
            assert_eq!(b.replayed, phase == "after");
            repo.verify(MaintenanceLimits::default()).unwrap();
        }
    }

    #[test]
    #[ignore = "subprocess worker invoked by the pair atomicity test"]
    fn pair_crash_worker() {
        let path = std::env::var_os("BIMV_PAIR_CRASH_DIRECTORY").expect("worker directory");
        let phase = std::env::var("BIMV_PAIR_CRASH_PHASE").expect("worker phase");
        let repo = Repository::create(
            std::path::Path::new(&path).join("repo"),
            ProjectId::from_bytes([1; 16]),
        )
        .unwrap();
        repo.create_branch("workspace", None).unwrap();
        repo.commit_pair(&request("main", 1, None, b"model"), |id| {
            if phase == "before" {
                std::process::exit(86);
            }
            Ok(followup(id))
        })
        .unwrap();
        std::process::exit(86);
    }
}
