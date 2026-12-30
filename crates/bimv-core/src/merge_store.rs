// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Native DAG reads and exact local merge publication.
use crate::{
    CommitRequest, ContentId, Error, MaintenanceLimits, MergeCommitRequest, Receipt, Repository,
    Result, RevisionEnvelope, WriteStats, merge_commit,
    repository::{META, OBJECTS, TRANSACTIONS},
    revision, revision_graph,
};
use redb::{Durability, ReadableTable};
use std::time::Instant;

#[derive(Clone, Copy, Debug, Default)]
pub struct MergeParentLimits {
    pub graph: revision_graph::GraphLimits,
    pub closure: MaintenanceLimits,
}

/// Private observation of complete retained parent closure in this exact handle.
/// Immutable closure is inherited; the writer rechecks direct parents and health,
/// not every unread descendant for new physical corruption. This is not authority.
pub struct VerifiedMergeParents<'a> {
    repository: &'a Repository,
    profile: crate::schema::Profile,
    parents: Vec<ContentId>,
    graph: revision_graph::GraphReport,
    closure: crate::VerificationReport,
}
impl VerifiedMergeParents<'_> {
    pub fn parents(&self) -> &[ContentId] {
        &self.parents
    }
    pub fn graph_report(&self) -> &revision_graph::GraphReport {
        &self.graph
    }
    pub fn closure_report(&self) -> &crate::VerificationReport {
        &self.closure
    }
}

pub(crate) fn revision_bytes<T: ReadableTable<&'static [u8], &'static [u8]>>(
    table: &T,
    id: ContentId,
    dag: bool,
    max_bytes: usize,
) -> Result<Vec<u8>> {
    revision_bytes_preflight(table, id, dag, max_bytes, |_| Ok(()))
}

pub(crate) fn revision_bytes_preflight<T: ReadableTable<&'static [u8], &'static [u8]>>(
    table: &T,
    id: ContentId,
    dag: bool,
    max_bytes: usize,
    preflight: impl FnOnce(usize) -> Result<()>,
) -> Result<Vec<u8>> {
    let row = table
        .get(id.as_bytes().as_slice())?
        .ok_or(Error::Missing(id))?;
    let bytes = row.value();
    let bound = match bytes.get(3).copied() {
        Some(crate::codec::REVISION) => revision::MAX_LINEAR_REVISION_BYTES,
        Some(crate::codec::MERGE_REVISION) if dag => revision::MAX_MERGE_REVISION_BYTES,
        _ => {
            return Err(Error::Integrity(
                "unsupported revision kind for repository capability".into(),
            ));
        }
    };
    if bytes.len() > bound {
        return Err(Error::Integrity(
            "revision exceeds its fixed encoded size".into(),
        ));
    }
    if bytes.len() > max_bytes {
        return Err(Error::Limit("revision graph encoded bytes"));
    }
    preflight(bytes.len())?;
    if ContentId::hash(bytes) != id {
        return Err(Error::Integrity("revision content hash mismatch".into()));
    }
    RevisionEnvelope::decode(bytes)?;
    Ok(bytes.to_vec())
}
pub(crate) fn envelope<T: ReadableTable<&'static [u8], &'static [u8]>>(
    table: &T,
    id: ContentId,
    dag: bool,
) -> Result<RevisionEnvelope> {
    RevisionEnvelope::decode(&revision_bytes(
        table,
        id,
        dag,
        revision::MAX_REVISION_BYTES,
    )?)
}
pub(crate) fn project<T: ReadableTable<&'static str, &'static [u8]>>(
    metadata: &T,
    repository: &Repository,
) -> Result<()> {
    if metadata
        .get("project")?
        .is_none_or(|row| row.value() != repository.project.as_bytes())
    {
        return Err(Error::Integrity(
            "repository project identity changed".into(),
        ));
    }
    Ok(())
}
pub(crate) struct NativeGraph<T> {
    pub(crate) table: T,
    pub(crate) dag: bool,
    pub(crate) started: Instant,
}
impl<T: ReadableTable<&'static [u8], &'static [u8]>> revision_graph::RevisionStore
    for NativeGraph<T>
{
    fn read_revision(&mut self, id: ContentId, max_bytes: usize) -> Result<Vec<u8>> {
        revision_bytes(&self.table, id, self.dag, max_bytes)
    }
    fn elapsed(&self) -> std::time::Duration {
        self.started.elapsed()
    }
}
impl Repository {
    pub fn supports_merge_dag(&self) -> Result<bool> {
        let tx = self.db.begin_read()?;
        project(&tx.open_table(META)?, self)?;
        Ok(crate::schema::read_profile(&tx)?.has_dag())
    }
    /// Bounded hash/kind/project inspection. This is not full history/closure verification.
    pub fn bounded_revision_envelope(&self, id: ContentId) -> Result<RevisionEnvelope> {
        let tx = self.db.begin_read()?;
        let profile = crate::schema::read_profile(&tx)?;
        project(&tx.open_table(META)?, self)?;
        let revision = envelope(&tx.open_table(OBJECTS)?, id, profile.has_dag())?;
        if revision.project() != self.project {
            return Err(Error::Integrity("foreign project revision".into()));
        }
        Ok(revision)
    }
    /// Read exact revision metadata in caller order under one pinned native
    /// read. Each envelope is size-, hash-, kind- and project-checked.
    /// This does not verify the history or model closure of the selected IDs.
    pub fn bounded_revision_envelopes(
        &self,
        ids: &[ContentId],
        max_revisions: usize,
    ) -> Result<Vec<RevisionEnvelope>> {
        if ids.len() > max_revisions {
            return Err(Error::Limit("revision metadata count"));
        }
        let tx = self.db.begin_read()?;
        let profile = crate::schema::read_profile(&tx)?;
        project(&tx.open_table(META)?, self)?;
        let table = tx.open_table(OBJECTS)?;
        let mut revisions = Vec::new();
        revisions
            .try_reserve_exact(ids.len())
            .map_err(|_| Error::Limit("revision metadata allocation"))?;
        for &id in ids {
            let revision = envelope(&table, id, profile.has_dag())?;
            if revision.project() != self.project {
                return Err(Error::Integrity("foreign project revision".into()));
            }
            revisions.push(revision);
        }
        Ok(revisions)
    }
    pub fn is_ancestor(
        &self,
        ancestor: ContentId,
        descendant: ContentId,
        limits: revision_graph::GraphLimits,
    ) -> Result<revision_graph::GraphResult<bool>> {
        let tx = self.db.begin_read()?;
        let profile = crate::schema::read_profile(&tx)?;
        project(&tx.open_table(META)?, self)?;
        let mut store = NativeGraph {
            table: tx.open_table(OBJECTS)?,
            dag: profile.has_dag(),
            started: Instant::now(),
        };
        revision_graph::is_ancestor(&mut store, self.project, ancestor, descendant, limits)
    }
    /// Count all-parent history differences between two exact saved tips.
    pub fn revision_distance(
        &self,
        left: ContentId,
        right: ContentId,
        limits: revision_graph::GraphLimits,
    ) -> Result<revision_graph::GraphResult<revision_graph::RevisionDistance>> {
        let tx = self.db.begin_read()?;
        let profile = crate::schema::read_profile(&tx)?;
        project(&tx.open_table(META)?, self)?;
        let mut store = NativeGraph {
            table: tx.open_table(OBJECTS)?,
            dag: profile.has_dag(),
            started: Instant::now(),
        };
        revision_graph::revision_distance(&mut store, self.project, left, right, limits)
    }
    pub fn topological_log(
        &self,
        tips: &[ContentId],
        limits: revision_graph::GraphLimits,
    ) -> Result<revision_graph::GraphResult<Vec<ContentId>>> {
        let tx = self.db.begin_read()?;
        let profile = crate::schema::read_profile(&tx)?;
        project(&tx.open_table(META)?, self)?;
        let mut store = NativeGraph {
            table: tx.open_table(OBJECTS)?,
            dag: profile.has_dag(),
            started: Instant::now(),
        };
        revision_graph::topological_log(&mut store, self.project, tips, limits)
    }
    pub fn first_parent_log(
        &self,
        tip: ContentId,
        limits: revision_graph::GraphLimits,
    ) -> Result<revision_graph::GraphResult<Vec<ContentId>>> {
        let tx = self.db.begin_read()?;
        let profile = crate::schema::read_profile(&tx)?;
        project(&tx.open_table(META)?, self)?;
        let mut store = NativeGraph {
            table: tx.open_table(OBJECTS)?,
            dag: profile.has_dag(),
            started: Instant::now(),
        };
        revision_graph::first_parent_log(&mut store, self.project, tip, limits)
    }
    pub fn merge_bases(
        &self,
        a: ContentId,
        b: ContentId,
        limits: revision_graph::GraphLimits,
    ) -> Result<revision_graph::GraphResult<Vec<ContentId>>> {
        let tx = self.db.begin_read()?;
        let profile = crate::schema::read_profile(&tx)?;
        project(&tx.open_table(META)?, self)?;
        let mut store = NativeGraph {
            table: tx.open_table(OBJECTS)?,
            dag: profile.has_dag(),
            started: Instant::now(),
        };
        revision_graph::merge_bases(&mut store, self.project, a, b, limits)
    }
    /// Page immutable merge bases in ID order. Each call checks the bounded graph.
    pub fn merge_base_page(
        &self,
        left: ContentId,
        right: ContentId,
        after: Option<ContentId>,
        limit: u16,
        limits: revision_graph::GraphLimits,
    ) -> Result<revision_graph::MergeBasePage> {
        if !(1..=revision_graph::MAX_MERGE_BASE_PAGE).contains(&limit) {
            return Err(Error::Limit("merge base page size"));
        }
        self.observe_merge_bases(left, right, limits)?
            .page(after, limit)
    }

    /// Verify two immutable tips and retain only their maximal common ancestors.
    pub fn observe_merge_bases(
        &self,
        left: ContentId,
        right: ContentId,
        limits: revision_graph::GraphLimits,
    ) -> Result<revision_graph::MergeBaseObservation> {
        let result = self.merge_bases(left, right, limits)?;
        Ok(revision_graph::MergeBaseObservation {
            left,
            right,
            result,
        })
    }

    /// Validate complete selected parent/model closure once, under explicit graph
    /// and maintenance budgets in one pinned read. No unrelated branch is scanned.
    pub fn prepare_merge_parents(
        &self,
        expected_head: ContentId,
        additional: &[ContentId],
        limits: MergeParentLimits,
    ) -> Result<VerifiedMergeParents<'_>> {
        self.prepare_merge_parents_for_capabilities(expected_head, additional, limits, None)
    }
    /// Bind the same pinned full parent proof to a session's observed complete
    /// format. The resulting exact-profile proof also guards the merge writer.
    pub fn prepare_merge_parents_capabilities(
        &self,
        expected_head: ContentId,
        additional: &[ContentId],
        limits: MergeParentLimits,
        expected: crate::LocalDraftCapabilities,
    ) -> Result<VerifiedMergeParents<'_>> {
        self.prepare_merge_parents_for_capabilities(
            expected_head,
            additional,
            limits,
            Some(expected),
        )
    }
    fn prepare_merge_parents_for_capabilities(
        &self,
        expected_head: ContentId,
        additional: &[ContentId],
        limits: MergeParentLimits,
        expected: Option<crate::LocalDraftCapabilities>,
    ) -> Result<VerifiedMergeParents<'_>> {
        merge_commit::validate_parents(expected_head, additional)?;
        let started = Instant::now();
        let tx = self.db.begin_read()?;
        let profile = crate::schema::read_profile(&tx)?;
        if profile.base() != crate::schema::Profile::Draft || !profile.has_dag() {
            return Err(Error::Invalid(
                "merge parent preparation requires explicit local DAG capability".into(),
            ));
        }
        if let Some(expected) = expected {
            expected.check(self.project, profile)?;
        }
        project(&tx.open_table(META)?, self)?;
        let mut parents = Vec::with_capacity(additional.len() + 1);
        parents.push(expected_head);
        parents.extend_from_slice(additional);
        let graph = {
            let mut store = NativeGraph {
                table: tx.open_table(OBJECTS)?,
                dag: true,
                started,
            };
            revision_graph::topological_log(&mut store, self.project, &parents, limits.graph)?
                .report
        };
        let closure = crate::verification::verify_selected_revisions(
            &tx,
            self.project,
            &parents,
            limits.closure,
            started,
        )?;
        limits.closure.deadline(started)?;
        Ok(VerifiedMergeParents {
            repository: self,
            profile,
            parents,
            graph,
            closure,
        })
    }
    fn check_merge_context(
        &self,
        tx: &crate::native_write::NativeWrite,
        request: &MergeCommitRequest,
        proof: &VerifiedMergeParents<'_>,
    ) -> Result<()> {
        self.check_merge_parents_at(
            tx,
            request.expected_head,
            &request.additional_parents,
            proof,
        )
    }

    pub(crate) fn check_merge_parents_at(
        &self,
        tx: &crate::native_write::NativeWrite,
        first: ContentId,
        additional: &[ContentId],
        proof: &VerifiedMergeParents<'_>,
    ) -> Result<()> {
        if !std::ptr::eq(self, proof.repository)
            || proof.parents.first() != Some(&first)
            || proof.parents[1..] != *additional
        {
            return Err(Error::Invalid(
                "merge proof belongs to another handle or parent context".into(),
            ));
        }
        let profile = crate::schema::write_profile(tx)?;
        if profile != proof.profile
            || profile.base() != crate::schema::Profile::Draft
            || !profile.has_dag()
        {
            return Err(Error::Invalid(
                "merge requires matching local DAG capability".into(),
            ));
        }
        project(&tx.open_table(META)?, self)?;
        let table = tx.open_table(OBJECTS)?;
        for id in &proof.parents {
            if envelope(&table, *id, true)?.project() != self.project {
                return Err(Error::Integrity("foreign project merge parent".into()));
            }
        }
        Ok(())
    }
    /// Publish an explicit resolved local merge. A new signed/shared merge intent
    /// is a separate profile and cannot be inferred from an unsigned draft.
    pub fn commit_merge(
        &self,
        request: &MergeCommitRequest,
        proof: &VerifiedMergeParents<'_>,
    ) -> Result<Receipt> {
        let fingerprint = ContentId::hash(&merge_commit::request_bytes(
            self.project,
            request,
            self.limits,
        )?);
        let mut tx = self.db.begin_write()?;
        tx.set_durability(Durability::Immediate)?;
        self.check_merge_context(&tx, request, proof)?;
        let receipt = self.model_in_transaction(
            &tx,
            request.into(),
            fingerprint,
            Some(&proof.parents),
            &mut crate::tree::EditBudget::default(),
        )?;
        if !receipt.replayed {
            tx.commit()?;
        }
        Ok(receipt)
    }
    pub fn retained_merge_receipt(&self, request: &MergeCommitRequest) -> Result<Option<Receipt>> {
        self.retained_merge_receipt_for_capabilities(request, None)
    }
    /// Compare the full observed format in the retained receipt's own read.
    pub fn retained_merge_receipt_capabilities(
        &self,
        request: &MergeCommitRequest,
        expected: crate::LocalDraftCapabilities,
    ) -> Result<Option<Receipt>> {
        self.retained_merge_receipt_for_capabilities(request, Some(expected))
    }
    fn retained_merge_receipt_for_capabilities(
        &self,
        request: &MergeCommitRequest,
        expected: Option<crate::LocalDraftCapabilities>,
    ) -> Result<Option<Receipt>> {
        let fingerprint = ContentId::hash(&merge_commit::request_bytes(
            self.project,
            request,
            self.limits,
        )?);
        let tx = self.db.begin_read()?;
        let profile = crate::schema::read_profile(&tx)?;
        if !profile.has_dag() || profile.base() != crate::schema::Profile::Draft {
            return Err(Error::Invalid(
                "merge receipt requires local DAG capability".into(),
            ));
        }
        if let Some(expected) = expected {
            expected.check(self.project, profile)?;
        }
        project(&tx.open_table(META)?, self)?;
        crate::ref_namespace::ensure_model_read(&tx, profile, request.transaction)?;
        let table = tx.open_table(TRANSACTIONS)?;
        let Some(row) = table.get(request.transaction.as_bytes().as_slice())? else {
            return Ok(None);
        };
        let row = row.value();
        if row.len() != 64 {
            return Err(Error::Integrity("invalid transaction receipt".into()));
        }
        if row[..32] != *fingerprint.as_bytes() {
            return Err(Error::TransactionReused);
        }
        let id = ContentId::from_bytes(row[32..].try_into().expect("checked length"));
        let actual = envelope(&tx.open_table(OBJECTS)?, id, true)?;
        if !actual.is_merge()
            || actual.project() != self.project
            || actual.transaction() != request.transaction
            || actual.request() != fingerprint
            || actual.first_parent() != Some(request.expected_head)
            || actual.additional_parents() != request.additional_parents
            || actual.message() != request.message
        {
            return Err(Error::Integrity("merge receipt context mismatch".into()));
        }
        Ok(Some(Receipt {
            revision: id,
            durability: "local-durable",
            attribution: "unattributed-draft",
            replayed: true,
            stats: WriteStats {
                objects_read: 1,
                ..Default::default()
            },
        }))
    }
    /// Atomically publish one merge revision and one linear completion record.
    /// The callback must be pure, deterministic and non-reentrant while holding
    /// the writer. Historical receipts establish exact outcomes, not pair origin.
    pub fn commit_merge_pair(
        &self,
        request: &MergeCommitRequest,
        proof: &VerifiedMergeParents<'_>,
        followup: impl FnOnce(ContentId) -> Result<CommitRequest>,
    ) -> Result<(Receipt, Receipt)> {
        let fingerprint = ContentId::hash(&merge_commit::request_bytes(
            self.project,
            request,
            self.limits,
        )?);
        let mut tx = self.db.begin_write()?;
        tx.set_durability(Durability::Immediate)?;
        tx.set_two_phase_commit(true);
        self.check_merge_context(&tx, request, proof)?;
        let mut shape = crate::tree::EditBudget::default();
        let first = self.model_in_transaction(
            &tx,
            request.into(),
            fingerprint,
            Some(&proof.parents),
            &mut shape,
        )?;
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
        let bytes = request
            .changes
            .iter()
            .chain(&second_request.changes)
            .try_fold(0usize, |sum, change| {
                sum.checked_add(change.value.as_ref().map_or(0, Vec::len))
                    .ok_or(Error::Limit("paired changeset bytes"))
            })?;
        if bytes > self.limits.max_commit_bytes {
            return Err(Error::Limit("paired changeset bytes"));
        }
        let second_fingerprint = ContentId::hash(&crate::draft::request_bytes(
            self.project,
            &second_request,
            self.limits,
        )?);
        let second =
            self.draft_in_transaction(&tx, &second_request, second_fingerprint, &mut shape)?;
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
    use crate::{Change, ElementId, ProjectId, TransactionId};
    fn key(n: u8) -> ElementId {
        ElementId::from_bytes([n; 16])
    }
    fn linear(
        branch: &str,
        tx: u8,
        head: Option<ContentId>,
        id: u8,
        old: Option<&[u8]>,
        value: &[u8],
    ) -> CommitRequest {
        CommitRequest {
            branch: branch.into(),
            transaction: TransactionId::from_bytes([tx; 16]),
            expected_head: head,
            changes: vec![Change {
                element: key(id),
                expected: old.map(Repository::blob_id),
                value: Some(value.to_vec()),
            }],
            message: format!("Linear {tx}"),
        }
    }
    fn populate(path: &std::path::Path) -> (Repository, ContentId, ContentId, ContentId) {
        let repo = Repository::create(path, ProjectId::from_bytes([6; 16])).unwrap();
        let base = repo
            .commit(&linear("main", 1, None, 1, None, b"base"))
            .unwrap()
            .revision;
        repo.create_branch("theirs", Some(base)).unwrap();
        let ours = repo
            .commit(&linear("main", 2, Some(base), 1, Some(b"base"), b"ours"))
            .unwrap()
            .revision;
        let theirs = repo
            .commit(&linear("theirs", 3, Some(base), 2, None, b"theirs"))
            .unwrap()
            .revision;
        repo.upgrade_merge_dag(MaintenanceLimits::default())
            .unwrap();
        (repo, base, ours, theirs)
    }
    fn merge(ours: ContentId, theirs: ContentId) -> MergeCommitRequest {
        MergeCommitRequest {
            branch: "main".into(),
            transaction: TransactionId::from_bytes([4; 16]),
            expected_head: ours,
            additional_parents: vec![theirs],
            changes: vec![Change {
                element: key(2),
                expected: None,
                value: Some(b"theirs".to_vec()),
            }],
            message: "Join resolved alternatives".into(),
        }
    }
    fn fixture() -> (
        tempfile::TempDir,
        Repository,
        ContentId,
        ContentId,
        ContentId,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let (repo, base, ours, theirs) = populate(&dir.path().join("repo"));
        (dir, repo, base, ours, theirs)
    }
    #[test]
    fn real_parent_edges_result_values_and_later_linear_edit_survive_reopen() {
        let (dir, repo, base, ours, theirs) = fixture();
        let request = merge(ours, theirs);
        let proof = repo
            .prepare_merge_parents(ours, &[theirs], MergeParentLimits::default())
            .unwrap();
        let receipt = repo.commit_merge(&request, &proof).unwrap();
        let actual = repo.bounded_revision_envelope(receipt.revision).unwrap();
        assert!(actual.is_merge());
        assert_eq!(actual.parents(), &[ours, theirs]);
        assert_eq!(
            repo.value(receipt.revision, key(1)).unwrap(),
            Some(b"ours".to_vec())
        );
        assert_eq!(
            repo.value_bounded(receipt.revision, key(2), 6).unwrap(),
            Some(b"theirs".to_vec())
        );
        assert!(repo.revision(receipt.revision).is_err());
        assert!(repo.bounded_revision(receipt.revision).is_err());
        repo.verify_merge_revision(receipt.revision, &request, repo.draft_limits())
            .unwrap();
        let next_request = linear("main", 5, Some(receipt.revision), 1, Some(b"ours"), b"next");
        let next = repo.commit(&next_request).unwrap().revision;
        repo.verify_draft_revision(next, &next_request, repo.draft_limits())
            .unwrap();
        for parent in [base, ours, theirs, receipt.revision] {
            assert!(
                repo.is_ancestor(parent, next, revision_graph::GraphLimits::default())
                    .unwrap()
                    .value
            );
        }
        repo.verify(MaintenanceLimits::default()).unwrap();
        drop(proof);
        drop(repo);
        let repo = Repository::open(dir.path().join("repo")).unwrap();
        assert_eq!(
            repo.bounded_revision_envelope(receipt.revision)
                .unwrap()
                .parents(),
            &[ours, theirs]
        );
        let replay = repo.retained_merge_receipt(&request).unwrap().unwrap();
        assert!(replay.replayed);
        assert_eq!(replay.revision, receipt.revision);
        assert_eq!(repo.head("main").unwrap(), Some(next));
    }
    #[test]
    fn zero_change_merge_joins_equal_trees_without_an_invented_record() {
        let (_dir, repo, _, ours, _) = fixture();
        repo.create_branch("equal", Some(ours)).unwrap();
        let equal = repo
            .commit(&linear("equal", 9, Some(ours), 1, Some(b"ours"), b"ours"))
            .unwrap()
            .revision;
        let mut request = merge(ours, equal);
        request.changes.clear();
        let proof = repo
            .prepare_merge_parents(ours, &[equal], MergeParentLimits::default())
            .unwrap();
        let result = repo.commit_merge(&request, &proof).unwrap();
        let before = repo.bounded_revision_envelope(ours).unwrap();
        assert_eq!(
            before.root(),
            repo.bounded_revision_envelope(equal).unwrap().root()
        );
        let actual = repo.bounded_revision_envelope(result.revision).unwrap();
        assert_eq!(actual.root(), before.root());
        assert_ne!(result.revision, ours);
        assert_eq!(actual.parents(), &[ours, equal]);
        repo.verify_merge_revision(result.revision, &request, repo.draft_limits())
            .unwrap();
        repo.verify(MaintenanceLimits::default()).unwrap();
    }
    #[test]
    fn proof_association_and_parent_context_cannot_be_forged_or_retargeted() {
        let (_a, repo, base, ours, theirs) = fixture();
        let (_b, other, _, _, _) = fixture();
        let proof = repo
            .prepare_merge_parents(ours, &[theirs], MergeParentLimits::default())
            .unwrap();
        let request = merge(ours, theirs);
        assert!(matches!(
            other.commit_merge(&request, &proof),
            Err(Error::Invalid(_))
        ));
        let mut changed = request.clone();
        changed.additional_parents = vec![base];
        assert!(matches!(
            repo.commit_merge(&changed, &proof),
            Err(Error::Invalid(_))
        ));
        assert_eq!(repo.head("main").unwrap(), Some(ours));
        assert!(repo.retained_merge_receipt(&request).unwrap().is_none());
    }
    #[test]
    fn changed_parent_retry_is_transaction_reuse_and_exact_retry_preserves_later_tip() {
        let (_dir, repo, base, ours, theirs) = fixture();
        let request = merge(ours, theirs);
        let proof = repo
            .prepare_merge_parents(ours, &[theirs], MergeParentLimits::default())
            .unwrap();
        let receipt = repo.commit_merge(&request, &proof).unwrap();
        let later = repo
            .commit(&linear(
                "main",
                5,
                Some(receipt.revision),
                3,
                None,
                b"later",
            ))
            .unwrap()
            .revision;
        let retry = repo.commit_merge(&request, &proof).unwrap();
        assert!(retry.replayed);
        assert_eq!(retry.revision, receipt.revision);
        assert_eq!(repo.head("main").unwrap(), Some(later));
        let mut changed = request.clone();
        changed.additional_parents = vec![base];
        let changed_proof = repo
            .prepare_merge_parents(ours, &[base], MergeParentLimits::default())
            .unwrap();
        assert!(matches!(
            repo.commit_merge(&changed, &changed_proof),
            Err(Error::TransactionReused)
        ));
        assert!(matches!(
            repo.retained_merge_receipt(&changed),
            Err(Error::TransactionReused)
        ));
        assert!(
            repo.verify_merge_revision(receipt.revision, &changed, repo.draft_limits())
                .is_err()
        );
    }
    #[test]
    fn stale_branch_bad_old_value_and_failed_followup_leave_no_merge_receipt() {
        for mode in 0..3 {
            let (_dir, repo, _, ours, theirs) = fixture();
            repo.create_branch("workspace", None).unwrap();
            let mut request = merge(ours, theirs);
            let proof = repo
                .prepare_merge_parents(ours, &[theirs], MergeParentLimits::default())
                .unwrap();
            let original = if mode == 0 {
                Some(
                    repo.commit(&linear("main", 8, Some(ours), 3, None, b"later"))
                        .unwrap()
                        .revision,
                )
            } else {
                Some(ours)
            };
            if mode == 1 {
                request.changes[0].expected = Some(Repository::blob_id(b"false"));
            }
            let result = repo.commit_merge_pair(&request, &proof, |_| {
                Err(Error::Invalid("no completion".into()))
            });
            assert!(result.is_err());
            assert_eq!(repo.head("main").unwrap(), original);
            assert_eq!(repo.head("workspace").unwrap(), None);
            assert!(repo.retained_merge_receipt(&request).unwrap().is_none());
        }
    }
    #[test]
    fn paired_merge_completion_retries_and_shared_caps_are_atomic() {
        let (_dir, mut repo, _, ours, theirs) = fixture();
        repo.create_branch("workspace", None).unwrap();
        repo.set_limits(crate::Limits {
            max_changes: 1,
            ..Default::default()
        })
        .unwrap();
        let request = merge(ours, theirs);
        let proof = repo
            .prepare_merge_parents(ours, &[theirs], MergeParentLimits::default())
            .unwrap();
        let followup = |id: ContentId| Ok(linear("workspace", 6, None, 9, None, id.as_bytes()));
        assert!(matches!(
            repo.commit_merge_pair(&request, &proof, followup),
            Err(Error::Limit(_))
        ));
        assert_eq!(repo.head("main").unwrap(), Some(ours));
        assert_eq!(repo.head("workspace").unwrap(), None);
        drop(proof);
        repo.set_limits(crate::Limits {
            max_changes: 2,
            ..Default::default()
        })
        .unwrap();
        let proof = repo
            .prepare_merge_parents(ours, &[theirs], MergeParentLimits::default())
            .unwrap();
        let pair = repo.commit_merge_pair(&request, &proof, followup).unwrap();
        let after = repo
            .commit(&linear("main", 7, Some(pair.0.revision), 7, None, b"later"))
            .unwrap()
            .revision;
        let replay = repo.commit_merge_pair(&request, &proof, followup).unwrap();
        assert!(replay.0.replayed && replay.1.replayed);
        assert_eq!(
            (replay.0.revision, replay.1.revision),
            (pair.0.revision, pair.1.revision)
        );
        assert_eq!(repo.head("main").unwrap(), Some(after));
        assert_eq!(
            repo.value(pair.1.revision, key(9)).unwrap().unwrap(),
            pair.0.revision.as_bytes()
        );
        repo.verify(MaintenanceLimits::default()).unwrap();
    }
    #[test]
    fn selected_parent_limits_fail_without_turning_incompleteness_into_a_proof() {
        let (_dir, repo, _, ours, theirs) = fixture();
        for limits in [
            MergeParentLimits {
                graph: revision_graph::GraphLimits {
                    max_revisions: 1,
                    ..Default::default()
                },
                ..Default::default()
            },
            MergeParentLimits {
                closure: MaintenanceLimits {
                    max_objects: 1,
                    ..Default::default()
                },
                ..Default::default()
            },
        ] {
            assert!(matches!(
                repo.prepare_merge_parents(ours, &[theirs], limits),
                Err(Error::Limit(_))
            ));
            assert_eq!(repo.head("main").unwrap(), Some(ours));
        }
    }
    #[test]
    fn coherent_root_and_receipt_forgery_fails_independent_exact_merge_replay() {
        let (_dir, repo, _, ours, theirs) = fixture();
        let request = merge(ours, theirs);
        let proof = repo
            .prepare_merge_parents(ours, &[theirs], MergeParentLimits::default())
            .unwrap();
        let good = repo.commit_merge(&request, &proof).unwrap();
        let RevisionEnvelope::Merge(mut forged) =
            repo.bounded_revision_envelope(good.revision).unwrap()
        else {
            panic!("merge required")
        };
        forged.root = repo.bounded_revision_envelope(ours).unwrap().root();
        let encoded = forged.encode().unwrap();
        let id = ContentId::hash(&encoded);
        let mut receipt = forged.request.as_bytes().to_vec();
        receipt.extend_from_slice(id.as_bytes());
        let tx = repo.db.begin_write().unwrap();
        tx.open_table(OBJECTS)
            .unwrap()
            .insert(id.as_bytes().as_slice(), encoded.as_slice())
            .unwrap();
        tx.open_table(OBJECTS)
            .unwrap()
            .remove(good.revision.as_bytes().as_slice())
            .unwrap();
        tx.open_table(TRANSACTIONS)
            .unwrap()
            .insert(
                request.transaction.as_bytes().as_slice(),
                receipt.as_slice(),
            )
            .unwrap();
        tx.open_table(crate::repository::REFS)
            .unwrap()
            .insert("main", id.as_bytes().as_slice())
            .unwrap();
        tx.commit().unwrap();
        // Matching context and a coherent content-addressed graph do not prove
        // that the request was actually applied to produce this root.
        assert!(repo.retained_merge_receipt(&request).unwrap().is_some());
        repo.verify(MaintenanceLimits::default()).unwrap();
        assert!(matches!(
            repo.verify_merge_revision(id, &request, repo.draft_limits()),
            Err(Error::Integrity(_))
        ));
    }
    #[test]
    fn missing_or_corrupt_second_parent_payload_never_yields_a_parent_proof() {
        for missing in [true, false] {
            let (_dir, repo, _, ours, theirs) = fixture();
            let id = Repository::blob_id(b"theirs");
            let tx = repo.db.begin_write().unwrap();
            if missing {
                tx.open_table(OBJECTS)
                    .unwrap()
                    .remove(id.as_bytes().as_slice())
                    .unwrap();
            } else {
                tx.open_table(OBJECTS)
                    .unwrap()
                    .insert(id.as_bytes().as_slice(), b"corrupt".as_slice())
                    .unwrap();
            }
            tx.commit().unwrap();
            assert!(
                repo.prepare_merge_parents(ours, &[theirs], MergeParentLimits::default())
                    .is_err()
            );
            assert_eq!(repo.head("main").unwrap(), Some(ours));
        }
    }
    #[test]
    fn mixed_merge_pair_retries_abort_fresh_half_in_both_orders() {
        for first_saved in [true, false] {
            let (_dir, repo, _, ours, theirs) = fixture();
            repo.create_branch("workspace", None).unwrap();
            let request = merge(ours, theirs);
            let proof = repo
                .prepare_merge_parents(ours, &[theirs], MergeParentLimits::default())
                .unwrap();
            let completion = linear("workspace", 6, None, 9, None, b"independent");
            let heads = if first_saved {
                let first = repo.commit_merge(&request, &proof).unwrap();
                (Some(first.revision), None)
            } else {
                let second = repo.commit(&completion).unwrap();
                (Some(ours), Some(second.revision))
            };
            assert!(matches!(
                repo.commit_merge_pair(&request, &proof, |_| Ok(completion)),
                Err(Error::TransactionReused)
            ));
            assert_eq!(
                (repo.head("main").unwrap(), repo.head("workspace").unwrap()),
                heads
            );
        }
    }
    #[test]
    fn eight_parent_history_round_trips_after_deleting_only_the_fresh_test_source() {
        let (dir, repo, base, ours, theirs) = fixture();
        let mut additional = vec![base, theirs];
        for tx in 10..15 {
            let branch = format!("extra-{tx}");
            repo.create_branch(&branch, Some(base)).unwrap();
            let head = repo
                .commit(&linear(&branch, tx, Some(base), tx, None, &[tx]))
                .unwrap()
                .revision;
            additional.push(head);
        }
        additional.sort_unstable();
        assert_eq!(additional.len(), 7);
        let mut request = merge(ours, theirs);
        request.additional_parents = additional.clone();
        let proof = repo
            .prepare_merge_parents(ours, &additional, MergeParentLimits::default())
            .unwrap();
        let merged = repo.commit_merge(&request, &proof).unwrap().revision;
        repo.verify_merge_revision(merged, &request, repo.draft_limits())
            .unwrap();
        let mut expected = vec![ours];
        expected.extend(additional);
        let archive = dir.path().join("snapshot.bin");
        repo.export_backup(&archive, MaintenanceLimits::default())
            .unwrap();
        drop(proof);
        drop(repo);
        std::fs::remove_dir_all(dir.path().join("repo")).unwrap();
        let (restored, _) = Repository::restore_backup(
            &archive,
            dir.path().join("restored"),
            None,
            MaintenanceLimits::default(),
        )
        .unwrap();
        assert_eq!(
            restored
                .bounded_revision_envelope(merged)
                .unwrap()
                .parents(),
            expected
        );
        let mut bytes = Vec::new();
        restored
            .write_backup(&mut bytes, MaintenanceLimits::default())
            .unwrap();
        assert_eq!(bytes, std::fs::read(archive).unwrap());
        let report = restored.verify(MaintenanceLimits::default()).unwrap();
        assert_eq!(report.merge_revisions, 1);
        for parent in expected {
            assert!(
                restored
                    .is_ancestor(parent, merged, revision_graph::GraphLimits::default())
                    .unwrap()
                    .value
            );
        }
    }

    #[test]
    #[ignore = "subprocess worker invoked by merge pair durability regression"]
    fn merge_pair_crash_worker() {
        use crate::native_write::recovery_fault::{self, Boundary};
        use std::{fs, io::Write, path::PathBuf};
        let root = PathBuf::from(std::env::var_os("BIMV_DAG_PAIR_TEST_ROOT").expect("test root"));
        let phase = std::env::var("BIMV_DAG_PAIR_TEST_PHASE").expect("test phase");
        let (repo, _, ours, theirs) = populate(&root.join("source"));
        repo.create_branch("workspace", None).unwrap();
        let request = merge(ours, theirs);
        let mut input = fs::File::create(root.join("input.json")).unwrap();
        input
            .write_all(&serde_json::to_vec(&request).unwrap())
            .unwrap();
        input.sync_all().unwrap();
        let proof = repo
            .prepare_merge_parents(ours, &[theirs], MergeParentLimits::default())
            .unwrap();
        match phase.as_str() {
            "prepared" => recovery_fault::arm(Boundary::Prepared),
            "native" => recovery_fault::arm(Boundary::NativeCommitted),
            "completed" => recovery_fault::arm(Boundary::Completed),
            "before" | "ack" => {}
            _ => panic!("unknown test boundary"),
        }
        let pair = repo
            .commit_merge_pair(&request, &proof, |result| {
                if phase == "before" {
                    std::process::exit(86);
                }
                Ok(linear("workspace", 6, None, 9, None, result.as_bytes()))
            })
            .unwrap();
        assert_eq!(
            phase, "ack",
            "an armed boundary must terminate before return"
        );
        let mut output = fs::File::create(root.join("ack.json")).unwrap();
        output
            .write_all(&serde_json::to_vec(&(pair.0.revision, pair.1.revision)).unwrap())
            .unwrap();
        output.sync_all().unwrap();
        std::process::exit(86);
    }
    #[test]
    fn merge_pair_process_boundaries_preserve_both_references_and_exact_receipts() {
        use crate::{
            PreparedRecoveryLimits,
            storage_floor::{GuardFiles, Witness},
        };
        use std::{fs, process::Command};
        for phase in ["before", "prepared", "native", "completed", "ack"] {
            let directory = tempfile::tempdir().unwrap();
            let status = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "merge_store::tests::merge_pair_crash_worker",
                    "--ignored",
                    "--nocapture",
                ])
                .env("BIMV_DAG_PAIR_TEST_ROOT", directory.path())
                .env("BIMV_DAG_PAIR_TEST_PHASE", phase)
                .status()
                .unwrap();
            assert_eq!(
                status.code(),
                Some(if matches!(phase, "before" | "ack") {
                    86
                } else {
                    87
                })
            );
            let source = directory.path().join("source");
            let request: MergeCommitRequest =
                serde_json::from_slice(&fs::read(directory.path().join("input.json")).unwrap())
                    .unwrap();
            let source_witness = fs::read(source.join(".bimv-storage/witness.json")).unwrap();
            let source_database =
                ContentId::hash(&fs::read(source.join("repository.redb")).unwrap());
            if phase == "before" {
                assert!(matches!(
                    Repository::open(&source),
                    Err(Error::StorageQuarantined(_))
                ));
                let (_, witness) = GuardFiles::load(&source).unwrap();
                assert!(matches!(witness, Witness::Completed { .. }));
                let (repo, _) = Repository::recover_completed_storage(
                    &source,
                    directory.path().join("recovered"),
                    crate::RecoveryLimits::default(),
                )
                .unwrap();
                assert_eq!(repo.head("main").unwrap(), Some(request.expected_head));
                assert_eq!(repo.head("workspace").unwrap(), None);
                assert!(repo.retained_merge_receipt(&request).unwrap().is_none());
                let tx = repo.db.begin_read().unwrap();
                assert!(
                    tx.open_table(TRANSACTIONS)
                        .unwrap()
                        .get(TransactionId::from_bytes([6; 16]).as_bytes().as_slice())
                        .unwrap()
                        .is_none()
                );
                assert!(!directory.path().join("ack.json").exists());
                assert_eq!(
                    fs::read(source.join(".bimv-storage/witness.json")).unwrap(),
                    source_witness
                );
                assert_eq!(
                    ContentId::hash(&fs::read(source.join("repository.redb")).unwrap()),
                    source_database
                );
                continue;
            }
            let repo = if matches!(phase, "prepared" | "native") {
                assert!(matches!(
                    Repository::open(&source),
                    Err(Error::StorageQuarantined(_))
                ));
                let (_, witness) = GuardFiles::load(&source).unwrap();
                assert!(matches!(witness, Witness::Prepared { .. }));
                let prepared = Repository::prepare_storage_recovery(
                    &source,
                    PreparedRecoveryLimits::default(),
                )
                .unwrap();
                let prior = prepared.prior_repository().unwrap();
                assert_eq!(prior.head("main").unwrap(), Some(request.expected_head));
                assert_eq!(prior.head("workspace").unwrap(), None);
                assert!(prior.retained_merge_receipt(&request).unwrap().is_none());
                let proposed = prepared.proposed_repository();
                assert!(proposed.head("main").unwrap().is_some());
                assert!(proposed.head("workspace").unwrap().is_some());
                let confirmation = prepared.summary().confirmation;
                prepared
                    .publish_proposed(directory.path().join("recovered"), confirmation)
                    .unwrap()
                    .0
            } else {
                let (_, witness) = GuardFiles::load(&source).unwrap();
                assert!(matches!(witness, Witness::Completed { .. }));
                assert!(matches!(
                    Repository::open(&source),
                    Err(Error::StorageQuarantined(_))
                ));
                Repository::recover_completed_storage(
                    &source,
                    directory.path().join("recovered"),
                    crate::RecoveryLimits::default(),
                )
                .unwrap()
                .0
            };
            let result = repo.head("main").unwrap().unwrap();
            let completion = repo.head("workspace").unwrap().unwrap();
            let actual = repo.bounded_revision_envelope(result).unwrap();
            assert!(actual.is_merge());
            assert_eq!(
                actual.parents(),
                &[request.expected_head, request.additional_parents[0]]
            );
            repo.verify_merge_revision(result, &request, repo.draft_limits())
                .unwrap();
            let completion_request = linear("workspace", 6, None, 9, None, result.as_bytes());
            repo.verify_draft_revision(completion, &completion_request, repo.draft_limits())
                .unwrap();
            assert_eq!(
                repo.value(completion, key(9)).unwrap().unwrap(),
                result.as_bytes()
            );
            let proof = repo
                .prepare_merge_parents(
                    request.expected_head,
                    &request.additional_parents,
                    MergeParentLimits::default(),
                )
                .unwrap();
            let repeated = repo
                .commit_merge_pair(&request, &proof, |_| Ok(completion_request))
                .unwrap();
            assert!(repeated.0.replayed && repeated.1.replayed);
            assert_eq!(
                (repeated.0.revision, repeated.1.revision),
                (result, completion)
            );
            repo.verify(MaintenanceLimits::default()).unwrap();
            assert_eq!(
                fs::read(source.join(".bimv-storage/witness.json")).unwrap(),
                source_witness
            );
            assert_eq!(
                ContentId::hash(&fs::read(source.join("repository.redb")).unwrap()),
                source_database
            );
            if phase == "ack" {
                let acknowledged: (ContentId, ContentId) =
                    serde_json::from_slice(&fs::read(directory.path().join("ack.json")).unwrap())
                        .unwrap();
                assert_eq!(acknowledged, (result, completion));
            } else {
                assert!(!directory.path().join("ack.json").exists());
            }
        }
    }
    #[test]
    fn eight_parent_closure_survives_each_authority_family_without_signed_merge_claims() {
        use crate::{
            BranchBinding, BranchId, DomainId,
            identity::{
                crypto::{MemorySigner, Signer},
                policy::{ControlChange, PolicyState, TrustAnchor},
            },
        };
        for role in 0..4 {
            let (directory, repo, base, ours, theirs) = fixture();
            let mut additional = vec![base, theirs];
            let mut names = vec!["main".to_owned(), "theirs".to_owned()];
            for transaction in 10..15 {
                let branch = format!("extra-{transaction}");
                repo.create_branch(&branch, Some(base)).unwrap();
                additional.push(
                    repo.commit(&linear(
                        &branch,
                        transaction,
                        Some(base),
                        transaction,
                        None,
                        &[transaction],
                    ))
                    .unwrap()
                    .revision,
                );
                names.push(branch);
            }
            additional.sort_unstable();
            let mut request = merge(ours, theirs);
            request.additional_parents = additional.clone();
            request.changes.clear();
            let proof = repo
                .prepare_merge_parents(ours, &additional, MergeParentLimits::default())
                .unwrap();
            let result = repo.commit_merge(&request, &proof).unwrap().revision;
            drop(proof);
            if role > 0 {
                repo.enable_authority_journal().unwrap();
                let mut root = MemorySigner::from_seed([91; 32]);
                let domain = DomainId::from_bytes([92; 16]);
                let anchor = TrustAnchor::new(repo.project(), domain, root.public_key());
                repo.register_authority(anchor.clone()).unwrap();
                if role > 1 {
                    let bindings: Vec<_> = names
                        .iter()
                        .enumerate()
                        .map(|(index, name)| BranchBinding {
                            name: name.clone(),
                            branch: BranchId::from_bytes([index as u8 + 1; 16]),
                            domain,
                        })
                        .collect();
                    repo.enable_signed_realization(&bindings).unwrap();
                }
                if role > 2 {
                    let policy = PolicyState::new(anchor);
                    let change = ControlChange::RequireCredentialProofs;
                    let confirmation = policy
                        .prepare_control(change.clone(), root.public_key().credential_id())
                        .digest()
                        .unwrap();
                    let activation = policy
                        .create_control(change, &mut root, confirmation)
                        .unwrap();
                    repo.enable_credential_lifecycle(&[activation]).unwrap();
                }
            }
            assert!(repo.supports_merge_dag().unwrap());
            let mut parents = vec![ours];
            parents.extend_from_slice(&additional);
            assert_eq!(
                repo.bounded_revision_envelope(result).unwrap().parents(),
                parents
            );
            let report = repo.verify(MaintenanceLimits::default()).unwrap();
            assert_eq!(report.merge_revisions, 1);
            let backup = directory.path().join("all-parents.backup");
            repo.export_backup(&backup, MaintenanceLimits::default())
                .unwrap();
            drop(repo);
            std::fs::remove_dir_all(directory.path().join("repo")).unwrap();
            let (restored, _) = Repository::restore_backup(
                &backup,
                directory.path().join("restored"),
                None,
                MaintenanceLimits::default(),
            )
            .unwrap();
            assert!(restored.supports_merge_dag().unwrap());
            assert_eq!(
                restored
                    .bounded_revision_envelope(result)
                    .unwrap()
                    .parents(),
                parents
            );
            let report = restored.verify(MaintenanceLimits::default()).unwrap();
            assert_eq!(report.merge_revisions, 1);
            for parent in parents {
                assert!(
                    restored
                        .is_ancestor(parent, result, revision_graph::GraphLimits::default())
                        .unwrap()
                        .value
                );
            }
        }
    }
    #[test]
    fn missing_payload_only_on_additional_parent_prevents_export_without_publication() {
        let (directory, repo, _, ours, theirs) = fixture();
        let mut request = merge(ours, theirs);
        request.changes.clear();
        let proof = repo
            .prepare_merge_parents(ours, &[theirs], MergeParentLimits::default())
            .unwrap();
        let merged = repo.commit_merge(&request, &proof).unwrap().revision;
        drop(proof);
        assert_eq!(
            repo.bounded_revision_envelope(merged).unwrap().root(),
            repo.bounded_revision_envelope(ours).unwrap().root()
        );
        let limits = MaintenanceLimits::default();
        let closure = repo.verify_revision(merged, limits).unwrap();
        assert_eq!(closure.revisions, 4);
        assert_eq!(closure.merge_revisions, 1);
        assert_eq!(closure.revision_parent_edges, 4);

        let extra_payload = Repository::blob_id(b"theirs");
        let tx = repo.db.begin_write().unwrap();
        tx.open_table(OBJECTS)
            .unwrap()
            .remove(extra_payload.as_bytes().as_slice())
            .unwrap();
        tx.commit().unwrap();
        let witness =
            std::fs::read(directory.path().join("repo/.bimv-storage/witness.json")).unwrap();
        assert_eq!(repo.verify_revision(ours, limits).unwrap().revisions, 2);
        assert!(matches!(
            repo.verify_revision(merged, limits),
            Err(Error::Missing(id)) if id == extra_payload
        ));
        let destination = directory.path().join("incomplete.backup");
        assert!(repo.export_backup(&destination, limits).is_err());
        assert!(!destination.exists());
        assert_eq!(repo.head("main").unwrap(), Some(merged));
        assert_eq!(
            std::fs::read(directory.path().join("repo/.bimv-storage/witness.json")).unwrap(),
            witness
        );
    }
}
