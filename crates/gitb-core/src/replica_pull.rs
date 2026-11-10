// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Sparse local transfer of one selected revision and its immutable closure.

use crate::{
    ContentId, Error, MaintenanceLimits, Repository, Result, RevisionEnvelope, VerificationReport,
    codec,
    native_write::NativeWrite,
    repository::{META, OBJECTS, REFS, TRANSACTIONS, branch_name, read_head},
    schema::{self, Profile, REF_EVENTS},
    tree::Node,
    verification::{IntegrityTables, verify_selected_tables},
};
use redb::{Durability, ReadTransaction, ReadableTable};
use serde::Serialize;
use std::time::Instant;

/// The explicit scope of a selected model transfer from a local draft.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ModelTransferScope {
    #[default]
    Standard,
    /// Allow an event-enabled source and select only the model closure.
    ModelOnly,
}

impl ModelTransferScope {
    pub(crate) fn check_source(self, profile: Profile) -> Result<()> {
        if profile.base() != Profile::Draft {
            return Err(Error::Invalid(
                "model exchange source requires LocalDraft storage".into(),
            ));
        }
        if profile.has_ref_events() && self != Self::ModelOnly {
            return Err(Error::Invalid(
                "source has reference-event storage; select model-only exchange or use full-history exchange"
                    .into(),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Serialize)]
pub struct LocalPullReport {
    pub head: ContentId,
    pub received_ref: String,
    pub ref_created: bool,
    /// Every source object probe, including matching boundary objects.
    pub objects_examined: u64,
    pub source_bytes_examined: u64,
    pub objects_copied: u64,
    pub object_bytes_copied: u64,
    pub receipts_copied: u64,
    /// Complete selected closure in the resulting destination tables.
    pub verification: VerificationReport,
}

#[derive(Default)]
struct CopyWork {
    objects_examined: u64,
    source_bytes_examined: u64,
    objects_copied: u64,
    object_bytes_copied: u64,
    receipts_copied: u64,
}

fn add_bytes(counter: &mut u64, bytes: usize) -> Result<()> {
    *counter = counter
        .checked_add(bytes as u64)
        .ok_or(Error::Limit("pull byte count"))?;
    Ok(())
}

struct Pull<'a> {
    source: &'a ReadTransaction,
    target: &'a NativeWrite,
    project: crate::ProjectId,
    source_profile: Profile,
    target_profile: Profile,
    limits: MaintenanceLimits,
    start: Instant,
}

impl Pull<'_> {
    fn push(
        &self,
        stack: &mut Vec<ContentId>,
        ids: impl IntoIterator<Item = ContentId>,
    ) -> Result<()> {
        for id in ids {
            if stack.len() == self.limits.max_pending_work {
                return Err(Error::Limit("pull pending objects"));
            }
            stack
                .try_reserve(1)
                .map_err(|_| Error::Limit("pull pending allocation"))?;
            stack.push(id);
        }
        Ok(())
    }

    fn charge_bytes(&self, work: &mut CopyWork, bytes: usize) -> Result<()> {
        add_bytes(&mut work.source_bytes_examined, bytes)?;
        if work.source_bytes_examined > self.limits.max_bytes {
            return Err(Error::Limit("pull source bytes"));
        }
        Ok(())
    }

    fn copy(&self, head: ContentId) -> Result<CopyWork> {
        let source_objects = self.source.open_table(OBJECTS)?;
        let source_receipts = self.source.open_table(TRANSACTIONS)?;
        let mut objects = self.target.open_table(OBJECTS)?;
        let mut receipts = self.target.open_table(TRANSACTIONS)?;
        let mut stack = Vec::new();
        self.push(&mut stack, [head])?;
        let mut work = CopyWork::default();
        while let Some(id) = stack.pop() {
            self.limits.deadline(self.start)?;
            work.objects_examined += 1;
            self.limits
                .counts(work.objects_examined, 0, work.receipts_copied)?;
            let key = id.as_bytes().as_slice();
            let value = source_objects.get(key)?.ok_or(Error::Missing(id))?;
            let bytes = value.value();
            if bytes.len() as u64 > self.limits.max_object_bytes {
                return Err(Error::Limit("pull object bytes"));
            }
            self.charge_bytes(&mut work, bytes.len())?;
            if let Some(existing) = objects.get(key)? {
                if existing.value() != bytes {
                    return Err(Error::Integrity("pull object bytes disagree".into()));
                }
                // A shared object can be a complete frontier. The assembled
                // destination closure is verified before acknowledging it.
                continue;
            }
            match bytes.get(3).copied() {
                Some(codec::BLOB) => {}
                Some(codec::NODE) => {
                    let node = Node::decode(bytes)?;
                    self.push(
                        &mut stack,
                        [node.left, node.right, Some(node.value)]
                            .into_iter()
                            .flatten(),
                    )?;
                }
                Some(codec::REVISION | codec::MERGE_REVISION) => {
                    let revision = RevisionEnvelope::decode(bytes)?;
                    if revision.project() != self.project
                        || (revision.is_merge() && !self.source_profile.has_dag())
                    {
                        return Err(Error::Integrity("pull revision context mismatch".into()));
                    }
                    let transaction = revision.transaction();
                    let transaction_key = transaction.as_bytes().as_slice();
                    let retained = source_receipts.get(transaction_key)?.ok_or_else(|| {
                        Error::Integrity("pull revision has no source receipt".into())
                    })?;
                    let retained = retained.value();
                    self.charge_bytes(&mut work, retained.len())?;
                    if retained.len() != 64
                        || &retained[..32] != revision.request().as_bytes()
                        || &retained[32..] != key
                    {
                        return Err(Error::Integrity("pull source receipt mismatch".into()));
                    }
                    crate::ref_namespace::ensure_model_write(
                        self.target,
                        self.target_profile,
                        transaction,
                    )?;
                    let insert = if let Some(existing) = receipts.get(transaction_key)? {
                        if existing.value() != retained {
                            return Err(Error::TransactionReused);
                        }
                        false
                    } else {
                        true
                    };
                    if insert {
                        work.receipts_copied += 1;
                        self.limits
                            .counts(work.objects_examined, 0, work.receipts_copied)?;
                        receipts.insert(transaction_key, retained)?;
                    }
                    self.push(
                        &mut stack,
                        revision.parents().iter().copied().chain(revision.root()),
                    )?;
                }
                _ => return Err(Error::Integrity("pull object kind".into())),
            }
            add_bytes(&mut work.object_bytes_copied, bytes.len())?;
            work.objects_copied += 1;
            objects.insert(key, bytes)?;
        }
        Ok(work)
    }
}

impl Repository {
    /// Receive one exact local branch head into an immutable received ref.
    /// The destination verifies its complete selected closure in the same
    /// writer that would publish it. Local model refs stay unchanged.
    pub fn pull_local_draft(
        &self,
        source: &Repository,
        branch: &str,
        expected_head: ContentId,
        limits: MaintenanceLimits,
    ) -> Result<LocalPullReport> {
        self.pull_local_draft_scoped(
            source,
            branch,
            expected_head,
            limits,
            ModelTransferScope::Standard,
        )
    }

    /// Receive one selected native model closure with an explicit source scope.
    pub fn pull_local_draft_scoped(
        &self,
        source: &Repository,
        branch: &str,
        expected_head: ContentId,
        limits: MaintenanceLimits,
        scope: ModelTransferScope,
    ) -> Result<LocalPullReport> {
        let start = Instant::now();
        limits.deadline(start)?;
        branch_name(branch)?;
        if std::ptr::eq(self, source) || self.project() != source.project() {
            return Err(Error::Invalid(
                "pull requires distinct repositories for the same project".into(),
            ));
        }
        let source_read = source.db.begin_read()?;
        let source_profile = schema::read_profile(&source_read)?;
        scope.check_source(source_profile)?;
        let source_events = source_profile
            .has_ref_events()
            .then(|| source_read.open_table(REF_EVENTS))
            .transpose()?;
        let refs = source_read.open_table(REFS)?;
        let current = refs
            .get(branch)?
            .ok_or_else(|| Error::BranchMissing(branch.into()))?;
        if read_head(current.value())? != Some(expected_head) {
            return Err(Error::HeadChanged);
        }
        let mut tx = self.db.begin_write()?;
        tx.set_durability(Durability::Immediate)?;
        tx.set_two_phase_commit(true);
        let target_profile = schema::write_profile(&tx)?;
        if target_profile.base() != Profile::Draft
            || (source_profile.has_dag() && !target_profile.has_dag())
        {
            return Err(Error::Invalid(
                "pull target requires compatible LocalDraft storage".into(),
            ));
        }
        let project = self.project();
        if source_read
            .open_table(META)?
            .get("project")?
            .is_none_or(|row| row.value() != project.as_bytes())
            || tx
                .open_table(META)?
                .get("project")?
                .is_none_or(|row| row.value() != project.as_bytes())
        {
            return Err(Error::Integrity("pull project identity changed".into()));
        }
        let received_ref = format!("received/closure/{expected_head}");
        let existing = tx
            .open_table(REFS)?
            .get(received_ref.as_str())?
            .map(|row| read_head(row.value()))
            .transpose()?;
        let ref_created = match existing {
            None => true,
            Some(Some(head)) if head == expected_head => false,
            Some(_) => return Err(Error::HeadChanged),
        };
        if ref_created {
            limits.counts(0, 1, 0)?;
        }
        let work = Pull {
            source: &source_read,
            target: &tx,
            project,
            source_profile,
            target_profile,
            limits,
            start,
        }
        .copy(expected_head)?;
        let verification = verify_selected_tables(
            IntegrityTables {
                source_ref_events: source_events.as_ref(),
                objects: tx.open_table(OBJECTS)?,
                transactions: tx.open_table(TRANSACTIONS)?,
                ref_events: if target_profile.has_ref_events() {
                    Some(tx.open_table(REF_EVENTS)?)
                } else {
                    None
                },
            },
            project,
            source_profile.has_dag(),
            &[expected_head],
            limits,
            start,
        )?;
        if ref_created {
            tx.open_table(REFS)?
                .insert(received_ref.as_str(), expected_head.as_bytes().as_slice())?;
        }
        limits.deadline(start)?;
        if ref_created || work.objects_copied != 0 || work.receipts_copied != 0 {
            tx.commit()?;
        }
        Ok(LocalPullReport {
            head: expected_head,
            received_ref,
            ref_created,
            objects_examined: work.objects_examined,
            source_bytes_examined: work.source_bytes_examined,
            objects_copied: work.objects_copied,
            object_bytes_copied: work.object_bytes_copied,
            receipts_copied: work.receipts_copied,
            verification,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Change, CommitRequest, ElementId, ProjectId, TransactionId};
    use std::fs;

    #[test]
    fn invalid_staged_payload_cannot_publish_or_reserve_a_receipt() {
        let directory = tempfile::tempdir().unwrap();
        let source_path = directory.path().join("source");
        let target_path = directory.path().join("target");
        let project = ProjectId::from_bytes([93; 16]);
        let source = Repository::create(&source_path, project).unwrap();
        let target = Repository::create(&target_path, project).unwrap();
        let element = ElementId::from_bytes([1; 16]);
        let transaction = TransactionId::from_bytes([2; 16]);
        let request = CommitRequest {
            branch: "main".into(),
            transaction,
            expected_head: None,
            changes: vec![Change {
                element,
                expected: None,
                value: Some(b"selected".to_vec()),
            }],
            message: "Selected payload".into(),
        };
        let head = source.commit(&request).unwrap().revision;
        let payload = Repository::blob_id(b"selected");
        let mut tampered = codec::header(codec::BLOB);
        tampered.extend_from_slice(b"different");
        let write = source.db.raw_write_for_test().unwrap();
        write
            .open_table(OBJECTS)
            .unwrap()
            .insert(payload.as_bytes().as_slice(), tampered.as_slice())
            .unwrap();
        write.commit().unwrap();
        let witness = target_path.join(".gitb-storage/witness.json");
        let before = fs::read(&witness).unwrap();
        assert!(matches!(
            target.pull_local_draft(&source, "main", head, MaintenanceLimits::default()),
            Err(Error::Integrity(message)) if message.contains("content hash mismatch")
        ));
        assert!(target.head(&format!("received/closure/{head}")).is_err());
        assert_eq!(target.head("main").unwrap(), None);
        assert_eq!(
            target.verify(MaintenanceLimits::default()).unwrap().objects,
            0
        );
        assert_eq!(fs::read(witness).unwrap(), before);
        assert_eq!(target.commit(&request).unwrap().revision, head);
    }

    #[test]
    fn source_event_namespace_is_checked_past_the_shared_frontier() {
        let directory = tempfile::tempdir().unwrap();
        let source = Repository::create(
            directory.path().join("source"),
            ProjectId::from_bytes([1; 16]),
        )
        .unwrap();
        let target = Repository::create(directory.path().join("target"), source.project()).unwrap();
        let transaction = TransactionId::from_bytes([2; 16]);
        let request = CommitRequest {
            branch: "main".into(),
            transaction,
            expected_head: None,
            changes: vec![Change {
                element: ElementId::from_bytes([3; 16]),
                expected: None,
                value: Some(vec![4]),
            }],
            message: "Shared model frontier".into(),
        };
        let head = source.commit(&request).unwrap().revision;
        assert_eq!(target.commit(&request).unwrap().revision, head);
        let limits = MaintenanceLimits::default();
        source.upgrade_merge_dag(limits).unwrap();
        source.upgrade_ref_events(limits).unwrap();
        target.upgrade_merge_dag(limits).unwrap();
        // Model writers cannot create this collision. Inject inconsistent
        // retained storage and ensure an already-present frontier cannot hide it.
        let tx = source.db.raw_write_for_test().unwrap();
        tx.open_table(REF_EVENTS)
            .unwrap()
            .insert(transaction.as_bytes().as_slice(), &[0][..])
            .unwrap();
        tx.commit().unwrap();
        let result = target.pull_local_draft_scoped(
            &source,
            "main",
            head,
            limits,
            ModelTransferScope::ModelOnly,
        );
        assert!(matches!(result, Err(Error::Integrity(message))
            if message.contains("source revision transaction belongs to a reference event")));
        assert_eq!(target.head("main").unwrap(), Some(head));
        assert!(target.head(&format!("received/closure/{head}")).is_err());
    }
}
