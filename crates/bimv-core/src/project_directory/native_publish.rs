// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::StagedInventoryPack;
use crate::{
    ContentId, Error, MaintenanceLimits, Receipt, Repository, Result, VerificationReport,
    WriteStats,
    repository::{META, OBJECTS, REFS, TRANSACTIONS, branch_name, read_head},
    revision::{MAX_REVISION_BYTES, ProjectInventoryRevision},
    schema::{self, Profile},
    verification::verify_snapshot,
};
use redb::{Durability, ReadableTable, ReadableTableMetadata};
use std::time::Instant;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Publication {
    Transition,
    Advance,
    Receive,
    RangeAdvance,
    RangeReceive,
}

impl Repository {
    // Recheck the exact reference and storage generation after any costly
    // verification outside the writer. None means a missing reference.
    fn inventory_writer(
        &self,
        branch: &str,
        current_head: Option<Option<ContentId>>,
        profile: Profile,
        floor: &[u8],
    ) -> Result<crate::native_write::NativeWrite> {
        let mut write = self.db.begin_write()?;
        write.set_durability(Durability::Immediate)?;
        write.set_two_phase_commit(true);
        if schema::write_verification_profile(&write)? != profile {
            return Err(Error::HeadChanged);
        }
        {
            let metadata = write.open_table(META)?;
            if metadata
                .get("project")?
                .is_none_or(|value| value.value() != self.project().as_bytes())
                || metadata.get("storage")?.as_ref().map(|value| value.value()) != Some(floor)
            {
                return Err(Error::HeadChanged);
            }
        }
        {
            let refs = write.open_table(REFS)?;
            let current = refs
                .get(branch)?
                .map(|row| read_head(row.value()))
                .transpose()?;
            if current != current_head {
                return Err(Error::HeadChanged);
            }
        }
        Ok(write)
    }

    pub(super) fn set_inventory_branch(
        &self,
        branch: &str,
        base: Option<ContentId>,
        target: ContentId,
        limits: MaintenanceLimits,
    ) -> Result<VerificationReport> {
        branch_name(branch)?;
        working_branch(branch)?;
        let start = Instant::now();
        self.check_storage_health()?;
        let read = self.db.begin_read()?;
        let metadata = read.open_table(META)?;
        crate::merge_store::project(&metadata, self)?;
        let floor = metadata
            .get("storage")?
            .ok_or(Error::LegacyStorageReadOnly)?
            .value()
            .to_vec();
        let refs = read.open_table(REFS)?;
        let current = refs
            .get(branch)?
            .map(|row| read_head(row.value()))
            .transpose()?;
        match base {
            None if current.is_some() => return Err(Error::BranchExists(branch.into())),
            Some(_) if current.is_none() => return Err(Error::BranchMissing(branch.into())),
            Some(id) if current != Some(Some(id)) => return Err(Error::HeadChanged),
            _ => {}
        }
        drop(refs);
        drop(metadata);
        let report = crate::verification::verify_inventory_target(
            &read,
            self.project(),
            target,
            base,
            limits,
            start,
        )?;
        drop(read);
        limits.deadline(start)?;
        let write = self.inventory_writer(branch, current, Profile::InventoryDraft, &floor)?;
        {
            let mut refs = write.open_table(REFS)?;
            if base.is_none() && refs.len()? >= limits.max_branches {
                return Err(Error::Limit("inventory branches"));
            }
            refs.insert(branch, target.as_bytes().as_slice())?;
        }
        limits.deadline(start)?;
        write.commit()?;
        Ok(report)
    }

    /// Explicitly transition an exact protected reference-event draft to the
    /// inventory profile. This is a one-time migration. Future ordinary
    /// repository operations remain subject to the inventory capability gate.
    pub fn publish_native_inventory_transition(
        &self,
        branch: &str,
        staged: &StagedInventoryPack,
        limits: MaintenanceLimits,
    ) -> Result<Receipt> {
        self.publish_native_inventory(branch, staged, limits, Publication::Transition)
    }

    pub(crate) fn publish_native_inventory_advance(
        &self,
        branch: &str,
        staged: &StagedInventoryPack,
        limits: MaintenanceLimits,
    ) -> Result<Receipt> {
        self.publish_native_inventory(branch, staged, limits, Publication::Advance)
    }

    pub(super) fn receive_native_inventory(
        &self,
        staged: &StagedInventoryPack,
        limits: MaintenanceLimits,
    ) -> Result<(String, Receipt)> {
        let branch = format!("received/closure/{}", staged.endpoints().head);
        let receipt =
            self.publish_native_inventory(&branch, staged, limits, Publication::Receive)?;
        Ok((branch, receipt))
    }

    pub(super) fn publish_inventory_range(
        &self,
        branch: &str,
        staged: &StagedInventoryPack,
        limits: MaintenanceLimits,
        receive: bool,
    ) -> Result<Receipt> {
        self.publish_native_inventory(
            branch,
            staged,
            limits,
            if receive {
                Publication::RangeReceive
            } else {
                Publication::RangeAdvance
            },
        )
    }

    fn publish_native_inventory(
        &self,
        branch: &str,
        staged: &StagedInventoryPack,
        limits: MaintenanceLimits,
        publication: Publication,
    ) -> Result<Receipt> {
        branch_name(branch)?;
        let start = Instant::now();
        self.check_storage_health()?;
        let endpoints = staged.endpoints();
        let read = self.db.begin_read()?;
        let profile = schema::read_verification_profile(&read)?;
        let transition = publication == Publication::Transition;
        let receive = matches!(
            publication,
            Publication::Receive | Publication::RangeReceive
        );
        let range = matches!(
            publication,
            Publication::RangeAdvance | Publication::RangeReceive
        );
        if !receive {
            working_branch(branch)?;
        }
        let expected_profile = if transition {
            Profile::RefDraft
        } else {
            Profile::InventoryDraft
        };
        if profile != expected_profile {
            return Err(Error::Invalid(
                "inventory publication profile disagrees".into(),
            ));
        }

        let metadata = read.open_table(META)?;
        crate::merge_store::project(&metadata, self)?;
        let floor = metadata
            .get("storage")?
            .ok_or(Error::LegacyStorageReadOnly)?
            .value()
            .to_vec();
        let refs = read.open_table(REFS)?;
        let current_head = refs
            .get(branch)?
            .map(|row| read_head(row.value()))
            .transpose()?;
        let replayed = !transition && current_head == Some(Some(endpoints.head));
        if receive {
            if current_head.is_some() && !replayed {
                return Err(Error::HeadChanged);
            }
            if !replayed && refs.len()? >= limits.max_branches {
                return Err(Error::Limit("inventory received references"));
            }
        } else if !replayed && current_head != Some(Some(endpoints.base)) {
            return Err(Error::HeadChanged);
        }
        drop(refs);
        drop(metadata);
        // As with other explicit profile upgrades, verify retained branches,
        // objects, receipts and reference events before changing the marker.
        let prior = if transition {
            Some(verify_snapshot(&read, self.project(), limits, start)?)
        } else {
            let objects = read.open_table(OBJECTS)?;
            let base = objects
                .get(endpoints.base.as_bytes().as_slice())?
                .ok_or(Error::Missing(endpoints.base))?;
            ProjectInventoryRevision::decode_stored(base.value())?;
            None
        };
        drop(read);
        limits.deadline(start)?;

        let revision = ProjectInventoryRevision::decode_stored(
            &staged.read_object(endpoints.head, MAX_REVISION_BYTES + 128)?,
        )?;
        if revision.project != self.project()
            || (!range && revision.parents.first() != Some(&endpoints.base))
            || (transition && revision.parents.len() != 1)
        {
            return Err(Error::Integrity(
                "inventory publication parent or project disagrees".into(),
            ));
        }
        let legacy_root = if transition {
            self.bounded_revision_envelope(endpoints.base)?.root()
        } else {
            None
        };
        let prepared = self.prepare_staged_native_inventory_transition(
            endpoints.head,
            staged,
            MaintenanceLimits {
                max_duration: limits.max_duration.saturating_sub(start.elapsed()),
                ..limits
            },
            range,
            legacy_root,
        )?;
        if prepared.endpoints() != endpoints || prepared.report().project != self.project() {
            return Err(Error::Integrity(
                "inventory transition binding disagrees".into(),
            ));
        }
        let staged_read = staged.begin_read()?;
        let frames = StagedInventoryPack::open_frames(&staged_read)?;
        limits.deadline(start)?;

        let write = self.inventory_writer(branch, current_head, profile, &floor)?;
        crate::ref_namespace::ensure_model_write(&write, profile, revision.transaction)?;
        let transaction = revision.transaction.as_bytes().as_slice();
        let mut record = [0; 64];
        record[..32].copy_from_slice(revision.request.as_bytes());
        record[32..].copy_from_slice(endpoints.head.as_bytes());
        {
            let receipts = write.open_table(TRANSACTIONS)?;
            let saved = receipts.get(transaction)?;
            // A range may already be retained under a received reference.
            // Advancing from its verified ancestor only changes the reference.
            if replayed || ((receive || range) && saved.is_some()) {
                if saved.is_none_or(|row| row.value() != record.as_slice())
                    || !prepared.staged_object_ids().is_empty()
                {
                    return Err(Error::Integrity(
                        "inventory replay receipt or closure disagrees".into(),
                    ));
                }
                if !replayed {
                    drop(receipts);
                    write
                        .open_table(REFS)?
                        .insert(branch, endpoints.head.as_bytes().as_slice())?;
                    limits.deadline(start)?;
                    write.commit()?;
                }
                return Ok(retained_receipt(endpoints.head));
            }
            if saved.is_some() {
                return Err(Error::TransactionReused);
            }
        }
        let mut stats = WriteStats::default();
        {
            let mut objects = write.open_table(OBJECTS)?;
            for id in prepared.staged_object_ids() {
                limits.deadline(start)?;
                let key = id.as_bytes().as_slice();
                if objects.get(key)?.is_some() {
                    return Err(Error::HeadChanged);
                }
                let row = frames.get(key)?.ok_or(Error::Missing(*id))?;
                let bytes = row.value();
                // Each verified new inventory ancestor needs its own
                // receipt. The head receipt is bound separately below.
                if range
                    && *id != endpoints.head
                    && bytes.get(3) == Some(&crate::codec::PROJECT_REVISION)
                {
                    let parent = ProjectInventoryRevision::decode_stored(bytes)?;
                    if parent.transaction == revision.transaction {
                        return Err(Error::TransactionReused);
                    }
                    crate::ref_namespace::ensure_model_write(&write, profile, parent.transaction)?;
                    let mut receipt = [0; 64];
                    receipt[..32].copy_from_slice(parent.request.as_bytes());
                    receipt[32..].copy_from_slice(id.as_bytes());
                    if write
                        .open_table(TRANSACTIONS)?
                        .insert(parent.transaction.as_bytes().as_slice(), receipt.as_slice())?
                        .is_some()
                    {
                        return Err(Error::TransactionReused);
                    }
                }
                stats.objects_inserted += 1;
                stats.bytes_inserted = stats
                    .bytes_inserted
                    .checked_add(bytes.len() as u64)
                    .ok_or(Error::Limit("inventory transition object bytes"))?;
                objects.insert(key, bytes)?;
            }
        }
        if let Some(prior) = prior {
            limits.counts(
                prior
                    .objects
                    .checked_add(stats.objects_inserted)
                    .ok_or(Error::Limit("inventory transition object count"))?,
                prior.branches,
                prior
                    .transactions
                    .checked_add(prior.ref_events)
                    .and_then(|total| total.checked_add(1))
                    .ok_or(Error::Limit("inventory transition transaction count"))?,
            )?;
            prior
                .object_bytes
                .checked_add(prior.ref_event_bytes)
                .and_then(|total| total.checked_add(stats.bytes_inserted))
                .filter(|&total| total <= limits.max_bytes)
                .ok_or(Error::Limit("inventory transition total bytes"))?;
        }
        write
            .open_table(TRANSACTIONS)?
            .insert(transaction, record.as_slice())?;
        write
            .open_table(REFS)?
            .insert(branch, endpoints.head.as_bytes().as_slice())?;
        if transition {
            write
                .open_table(META)?
                .insert("format", Profile::InventoryDraft.marker())?;
        }
        let receipt = Receipt {
            revision: endpoints.head,
            durability: "local-durable",
            attribution: "unattributed-draft",
            replayed: false,
            stats,
        };
        limits.deadline(start)?;
        write.commit()?;
        Ok(receipt)
    }
}

fn working_branch(name: &str) -> Result<()> {
    if name.starts_with("received/") {
        return Err(Error::Invalid(
            "received inventory references are read-only".into(),
        ));
    }
    Ok(())
}

pub(super) fn retained_receipt(revision: ContentId) -> Receipt {
    Receipt {
        revision,
        durability: "local-durable",
        attribution: "unattributed-draft",
        replayed: true,
        stats: WriteStats::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapter::{
        AdapterDeclaration, Clock, ModelAdapter, NeverCancelled, OperationContext, OperationLimits,
        codec::{encode_declaration, manifest_id},
        opaque::OpaqueAdapter,
    };
    use crate::project_directory::{DirectoryEntry, DirectoryTarget, ProjectArtifact};
    use std::time::Duration;

    struct FixedClock;
    impl Clock for FixedClock {
        fn now(&self) -> Duration {
            Duration::ZERO
        }
    }
    use crate::{
        Change, CommitRequest, ContentId, ProjectId, TransactionId,
        project_directory::{
            DirectoryEncodingLimits, InventoryPackEndpoints, InventoryPackLimits, ProjectDirectory,
            write_experimental_inventory_pack,
        },
    };

    #[test]
    fn commits_inventory_marker_head_and_receipt_together() {
        let temp = tempfile::tempdir().unwrap();
        let repository =
            Repository::create(temp.path().join("repo"), ProjectId::from_bytes([1; 16])).unwrap();
        let limits = MaintenanceLimits::default();
        repository.upgrade_merge_dag(limits).unwrap();
        repository.upgrade_ref_events(limits).unwrap();
        let declaration = AdapterDeclaration {
            project: repository.project(),
            lineage: Vec::new(),
            descriptor: OpaqueAdapter::default().descriptor().clone(),
        };
        let mut context =
            OperationContext::new(OperationLimits::default(), &FixedClock, &NeverCancelled)
                .unwrap();
        let base = repository
            .commit(&CommitRequest {
                branch: "main".into(),
                expected_head: None,
                transaction: TransactionId::from_bytes([1; 16]),
                message: "Initial draft".into(),
                changes: vec![Change {
                    element: manifest_id(),
                    expected: None,
                    value: Some(encode_declaration(&declaration, &mut context).unwrap()),
                }],
            })
            .unwrap()
            .revision;
        let old_bytes = repository.revision(base).unwrap().encode();
        let artifact = ProjectArtifact {
            identity: ContentId::hash(b"model artifact"),
            declaration,
            record_root: repository.revision(base).unwrap().root,
        }
        .encode_native_object(&mut context)
        .unwrap();
        let artifact_id = ContentId::hash(&artifact);
        let entry = DirectoryEntry::new(
            "model".into(),
            "model".into(),
            DirectoryTarget::Artifact(artifact_id),
        )
        .unwrap();
        let directory = ProjectDirectory::new(vec![entry], 1, 64)
            .unwrap()
            .encode_native_object(DirectoryEncodingLimits {
                max_entries: 1,
                max_name_bytes: 64,
                max_encoded_bytes: 512,
            })
            .unwrap();
        let revision = ProjectInventoryRevision {
            project: repository.project(),
            transaction: TransactionId::from_bytes([2; 16]),
            parents: vec![base],
            directory_root: ContentId::hash(&directory),
            request: ContentId::hash(b"activate inventory"),
            message: "First inventory".into(),
        };
        let bytes = revision.encode_stored().unwrap();
        let head = ContentId::hash(&bytes);
        let endpoints = InventoryPackEndpoints { base, head };
        let pack_limits = InventoryPackLimits {
            max_objects: 3,
            max_object_bytes: 1024,
            max_total_bytes: 4096,
        };
        let stage = |include_directory| {
            let mut frames = vec![(head, bytes.as_slice())];
            if include_directory {
                frames.push((revision.directory_root, directory.as_slice()));
                frames.push((artifact_id, artifact.as_slice()));
            }
            frames.sort_unstable_by_key(|frame| frame.0);
            let mut wire = Vec::new();
            write_experimental_inventory_pack(&mut wire, endpoints, &frames, pack_limits).unwrap();
            StagedInventoryPack::stage(wire.as_slice(), endpoints, pack_limits).unwrap()
        };
        assert!(matches!(
            repository.publish_native_inventory_transition("missing", &stage(true), limits),
            Err(Error::HeadChanged)
        ));
        assert!(matches!(
            repository.publish_native_inventory_transition("main", &stage(false), limits),
            Err(Error::Missing(id)) if id == revision.directory_root
        ));
        assert_eq!(repository.head("main").unwrap(), Some(base));

        let empty = ProjectDirectory::new(Vec::new(), 0, 0)
            .unwrap()
            .encode_native_object(DirectoryEncodingLimits {
                max_entries: 0,
                max_name_bytes: 0,
                max_encoded_bytes: 64,
            })
            .unwrap();
        let omitted_root = ContentId::hash(&empty);
        let omitted_model = ProjectInventoryRevision {
            directory_root: omitted_root,
            ..revision.clone()
        }
        .encode_stored()
        .unwrap();
        let omitted_head = ContentId::hash(&omitted_model);
        let omitted_endpoints = InventoryPackEndpoints {
            base,
            head: omitted_head,
        };
        let mut frames = [
            (omitted_root, empty.as_slice()),
            (omitted_head, omitted_model.as_slice()),
        ];
        frames.sort_unstable_by_key(|frame| frame.0);
        let mut wire = Vec::new();
        write_experimental_inventory_pack(&mut wire, omitted_endpoints, &frames, pack_limits)
            .unwrap();
        let omitted =
            StagedInventoryPack::stage(wire.as_slice(), omitted_endpoints, pack_limits).unwrap();
        assert!(matches!(
            repository.publish_native_inventory_transition("main", &omitted, limits),
            Err(Error::Integrity(message)) if message.contains("previous model records")
        ));
        assert_eq!(repository.head("main").unwrap(), Some(base));

        let staged = stage(true);
        let receipt = repository
            .publish_native_inventory_transition("main", &staged, limits)
            .unwrap();
        assert_eq!(receipt.revision, head);
        assert_eq!(receipt.stats.objects_inserted, 3);
        let tx = repository.db.begin_read().unwrap();
        assert_eq!(
            schema::read_verification_profile(&tx).unwrap(),
            Profile::InventoryDraft
        );
        let refs = tx.open_table(REFS).unwrap();
        assert_eq!(
            read_head(refs.get("main").unwrap().unwrap().value()).unwrap(),
            Some(head)
        );
        let transactions = tx.open_table(TRANSACTIONS).unwrap();
        let saved = transactions
            .get(revision.transaction.as_bytes().as_slice())
            .unwrap()
            .unwrap();
        assert_eq!(&saved.value()[..32], revision.request.as_bytes());
        assert_eq!(&saved.value()[32..], head.as_bytes());
        let objects = tx.open_table(OBJECTS).unwrap();
        assert_eq!(
            objects
                .get(base.as_bytes().as_slice())
                .unwrap()
                .unwrap()
                .value(),
            old_bytes
        );
        let report = verify_snapshot(&tx, repository.project(), limits, Instant::now()).unwrap();
        assert_eq!(report.revisions, 2);
        assert!(matches!(
            repository.publish_native_inventory_transition("main", &staged, limits),
            Err(Error::Invalid(_))
        ));
    }
}
