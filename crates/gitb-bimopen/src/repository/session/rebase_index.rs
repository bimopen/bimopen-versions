// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Private diagnostic state for the mapped side of native reapplication.
//!
//! The source session follows original revisions. This owner instead describes
//! one exact mapped candidate revision; the two revision identities must never
//! be substituted. A completed index is neither semantic validity nor authority
//! to publish a model or move a reference.
use super::{Association, NativeEditSession, PendingLease, add, indexed::IndexOpenObserver};
use crate::{
    Error, Result,
    reference_index::{IndexChange, IndexLimits, PreparedIndex, ReferenceIndex},
    references::ReferenceSource,
};
use gitb_core::{ContentId, ProjectId};
use std::mem::size_of;

pub(crate) struct MappedRebaseIndex {
    index: ReferenceIndex,
    revision: ContentId,
    project: ProjectId,
    association: Association,
    limits: IndexLimits,
}
impl MappedRebaseIndex {
    /// Completely validate the exact immutable mapped parent while building its
    /// index. The temporary native owner never escapes or changes a selected
    /// head; only the original source owner's ledger is used for later updates.
    pub(crate) fn open(
        native: &NativeEditSession<'_>,
        revision: ContentId,
        mut limits: IndexLimits,
    ) -> Result<Self> {
        native.check_rebase_ready()?;
        let source = native.limits.adapter;
        let indexed = limits.references.adapter;
        let effective = crate::AdapterLimits {
            max_records: source.max_records.min(indexed.max_records),
            max_record_bytes: source.max_record_bytes.min(indexed.max_record_bytes),
            max_total_bytes: source.max_total_bytes.min(indexed.max_total_bytes),
            max_key_bytes: source.max_key_bytes.min(indexed.max_key_bytes),
            max_file_bytes: source.max_file_bytes.min(indexed.max_file_bytes),
        };
        limits.references.adapter = effective;
        let temporary_limits = super::SessionLimits {
            adapter: effective,
            ..native.limits
        };
        let (temporary, index) = NativeEditSession::open_observed(
            native.owner.repository(),
            native.owner.branch().to_owned(),
            revision,
            temporary_limits,
            || Ok(()),
            || IndexOpenObserver::new(limits),
        )?;
        if temporary.owner.capabilities() != native.owner.capabilities()
            || temporary.current.project != native.current.project
            || temporary.current.revision != revision
        {
            return Err(Error::Invalid("mapped rebase index native context"));
        }
        drop(temporary);
        // A format/health change during mapped validation or tree construction
        // must not attach new derived state to an older source capability.
        native.check_rebase_ready()?;
        Ok(Self {
            index,
            revision,
            project: native.current.project,
            association: native.owner.association(),
            limits,
        })
    }

    /// The containing facade checks its native health before exposing this
    /// diagnostic view. This method alone is not a fresh storage/head check.
    pub(crate) fn index(&self) -> &ReferenceIndex {
        &self.index
    }
    pub(crate) fn revision(&self) -> ContentId {
        self.revision
    }

    /// Reserve before creating borrowed-change metadata or staging any index
    /// facts. The integration observer separately enforces `max_changes`.
    pub(crate) fn reserve(
        &self,
        native: &NativeEditSession<'_>,
        expected_parent: ContentId,
        max_changes: usize,
    ) -> Result<PendingLease> {
        native.check_rebase_ready()?;
        if !native.owner.association().same_as(&self.association)
            || native.current.project != self.project
        {
            return Err(Error::Invalid(
                "mapped rebase index belongs to another source session",
            ));
        }
        if expected_parent != self.revision
            || self.index.summary().source
                != (ReferenceSource::Revision {
                    project: self.project,
                    revision: self.revision,
                })
        {
            return Err(Error::Invalid("mapped rebase index parent mismatch"));
        }
        let metadata = max_changes
            .checked_mul(size_of::<IndexChange<'_>>())
            .ok_or(Error::Limit("mapped rebase index staging bytes"))?;
        let fixed = add(
            size_of::<Self>(),
            size_of::<PreparedIndex>(),
            "mapped rebase index staging bytes",
        )?;
        let bytes = add(
            add(fixed, metadata, "mapped rebase index staging bytes")?,
            self.limits.max_update_bytes,
            "mapped rebase index staging bytes",
        )?;
        native.reserve_rebase_bytes(bytes)
    }

    /// Complete, bounded diagnostic transition from the exact mapped parent.
    /// Empty changes remain an empty overlay; the caller must not invent a
    /// model revision or advance this owner's source for a guarded Skip.
    pub(crate) fn stage(&self, changes: &[IndexChange<'_>]) -> Result<PreparedIndex> {
        let patch = self.index.prepare(changes)?;
        if patch.staged_bytes() > self.limits.max_update_bytes {
            return Err(Error::Limit("mapped rebase index staging bytes"));
        }
        Ok(patch)
    }

    /// Call only with the exact model revision acknowledged by the guarded
    /// completion and the privately staged matching candidate. All fallible
    /// preparation and checks precede that acknowledgment in the containing
    /// facade. No I/O, decoding, allocation or validation happens here.
    pub(crate) fn acknowledge(&mut self, patch: PreparedIndex, revision: ContentId) {
        self.index.adopt(
            patch,
            ReferenceSource::Revision {
                project: self.project,
                revision,
            },
        );
        self.revision = revision;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        NativeSnapshot, RecordKey,
        repository::{ImportRequest, encoded, import_snapshot},
    };
    use gitb_core::{Change, CommitRequest, Repository, TransactionId};
    use serde_json::{Value, json};

    fn pack(out: &mut Vec<u8>, value: &Value) {
        match value {
            Value::Null => out.push(0xc0),
            Value::Bool(value) => out.push(if *value { 0xc3 } else { 0xc2 }),
            Value::Number(value) => {
                out.push(0xcf);
                out.extend(value.as_u64().unwrap().to_be_bytes());
            }
            Value::String(value) => {
                out.push(0xdb);
                out.extend(u32::try_from(value.len()).unwrap().to_be_bytes());
                out.extend(value.as_bytes());
            }
            Value::Array(values) => {
                out.push(0xdd);
                out.extend(u32::try_from(values.len()).unwrap().to_be_bytes());
                for value in values {
                    pack(out, value);
                }
            }
            Value::Object(values) => {
                out.push(0xdf);
                out.extend(u32::try_from(values.len()).unwrap().to_be_bytes());
                for (key, value) in values {
                    pack(out, &json!(key));
                    pack(out, value);
                }
            }
        }
    }
    fn element(id: u64, kind: &str, mut fields: Value) -> Vec<u8> {
        fields["id"] = json!(id);
        fields["element"] = json!(kind);
        let mut bytes = vec![1];
        pack(&mut bytes, &fields);
        bytes
    }
    fn fixture() -> (tempfile::TempDir, Repository, ContentId, ContentId) {
        let directory = tempfile::tempdir().unwrap();
        let mut repository = Repository::create(
            directory.path().join("repo"),
            ProjectId::from_bytes([183; 16]),
        )
        .unwrap();
        let snapshot = NativeSnapshot {
            records: [
                (RecordKey::Meta("format".into()), b"bimopen".to_vec()),
                (
                    RecordKey::Meta("version".into()),
                    2u32.to_le_bytes().to_vec(),
                ),
                (RecordKey::Meta("header".into()), vec![0x80]),
                (RecordKey::Meta("extension".into()), vec![1]),
                (RecordKey::Element(1), element(1, "Level", json!({}))),
                (RecordKey::Type(2), element(2, "WallType", json!({}))),
                (
                    RecordKey::Element(7),
                    element(
                        7,
                        "Wall",
                        json!({"wall_type":2,"base_level":1,"top":{"Height":3}}),
                    ),
                ),
            ]
            .into(),
        };
        let original = import_snapshot(
            &mut repository,
            &snapshot,
            &ImportRequest {
                branch: "main".into(),
                transaction: TransactionId::from_bytes([1; 16]),
                expected_head: None,
                message: "Mapped index source fixture".into(),
            },
            crate::AdapterLimits::default(),
        )
        .unwrap()
        .revision
        .unwrap();
        let key = RecordKey::Meta("extension".into());
        let (identifier, old) = encoded(&key, &[1]).unwrap();
        let (_, new) = encoded(&key, &[2]).unwrap();
        let mapped = repository
            .commit(&CommitRequest {
                branch: "main".into(),
                transaction: TransactionId::from_bytes([2; 16]),
                expected_head: Some(original),
                changes: vec![Change {
                    element: identifier,
                    expected: Some(Repository::blob_id(&old)),
                    value: Some(new),
                }],
                message: "Distinct mapped parent".into(),
            })
            .unwrap()
            .revision;
        (directory, repository, original, mapped)
    }
    fn open(repository: &Repository, original: ContentId, bytes: usize) -> NativeEditSession<'_> {
        NativeEditSession::open(
            repository,
            "main".into(),
            original,
            super::super::SessionLimits {
                max_pending_bytes: bytes,
                ..super::super::SessionLimits::default()
            },
        )
        .unwrap()
    }
    fn graph(index: &MappedRebaseIndex) -> Value {
        let mut nodes = Vec::new();
        let mut edges = Vec::new();
        index
            .index()
            .visit_nodes(&mut |node| {
                nodes.push(serde_json::to_value(node).unwrap());
                Ok(())
            })
            .unwrap();
        index
            .index()
            .visit_edges(&mut |edge| {
                edges.push(serde_json::to_value(edge).unwrap());
                Ok(())
            })
            .unwrap();
        json!({"revision":index.revision(),"summary":index.index().summary(),"nodes":nodes,"edges":edges})
    }

    #[test]
    fn mapped_owner_binds_source_association_and_exact_parent_independently() {
        let (_directory, repository, original, mapped) = fixture();
        let native = open(&repository, original, 128 << 20);
        let foreign = open(&repository, original, 128 << 20);
        let index = MappedRebaseIndex::open(&native, mapped, IndexLimits::default()).unwrap();
        let before = graph(&index);
        assert_eq!(native.baseline().revision, original);
        assert_eq!(index.revision(), mapped);
        assert!(index.reserve(&foreign, mapped, 1).is_err());
        assert!(index.reserve(&native, original, 1).is_err());
        assert_eq!(
            native.pending().unwrap(),
            super::super::PendingUsage::default()
        );
        assert_eq!(
            foreign.pending().unwrap(),
            super::super::PendingUsage::default()
        );
        let lease = index.reserve(&native, mapped, 1).unwrap();
        assert!(native.pending().unwrap().bytes > 0);
        assert_eq!(graph(&index), before);
        drop(lease);
        assert_eq!(
            native.pending().unwrap(),
            super::super::PendingUsage::default()
        );
    }

    #[test]
    fn reservation_exact_boundary_and_other_source_leases_share_one_ledger() {
        let (_directory, repository, original, mapped) = fixture();
        let native = open(&repository, original, 128 << 20);
        let index = MappedRebaseIndex::open(&native, mapped, IndexLimits::default()).unwrap();
        let lease = index.reserve(&native, mapped, 2).unwrap();
        let needed = native.pending().unwrap().bytes;
        drop(lease);
        let exact = open(&repository, original, needed);
        let exact_index = MappedRebaseIndex::open(&exact, mapped, IndexLimits::default()).unwrap();
        let unrelated = exact.reserve_rebase_bytes(1).unwrap();
        assert!(exact_index.reserve(&exact, mapped, 2).is_err());
        assert_eq!(exact.pending().unwrap().bytes, 1);
        drop(unrelated);
        let lease = exact_index.reserve(&exact, mapped, 2).unwrap();
        assert_eq!(exact.pending().unwrap().bytes, needed);
        assert_eq!(exact.pending().unwrap().batches, 1);
        drop(lease);
        assert_eq!(
            exact.pending().unwrap(),
            super::super::PendingUsage::default()
        );
        let below = open(&repository, original, needed - 1);
        let below_index = MappedRebaseIndex::open(&below, mapped, IndexLimits::default()).unwrap();
        assert!(below_index.reserve(&below, mapped, 2).is_err());
        assert_eq!(
            below.pending().unwrap(),
            super::super::PendingUsage::default()
        );
        assert!(below_index.reserve(&below, mapped, usize::MAX).is_err());
        assert_eq!(
            below.pending().unwrap(),
            super::super::PendingUsage::default()
        );
    }

    #[test]
    fn malformed_reference_stage_never_changes_the_published_mapped_roots() {
        let (_directory, repository, original, mapped) = fixture();
        let native = open(&repository, original, 128 << 20);
        let index = MappedRebaseIndex::open(&native, mapped, IndexLimits::default()).unwrap();
        let before = graph(&index);
        let lease = index.reserve(&native, mapped, 1).unwrap();
        let malformed = element(
            7,
            "Wall",
            json!({"wall_type":"not-an-id","base_level":1,"top":{"Height":3}}),
        );
        assert!(
            index
                .stage(&[IndexChange {
                    key: &RecordKey::Element(7),
                    replacement: Some(&malformed)
                }])
                .is_err()
        );
        assert_eq!(graph(&index), before);
        assert_eq!(native.baseline().revision, original);
        assert_eq!(repository.head("main").unwrap(), Some(mapped));
        drop(lease);
        assert_eq!(
            native.pending().unwrap(),
            super::super::PendingUsage::default()
        );
    }

    #[test]
    fn affected_edge_refusal_preserves_roots_and_unacknowledged_empty_patch() {
        let (_directory, repository, original, mapped) = fixture();
        let native = open(&repository, original, 128 << 20);
        let index = MappedRebaseIndex::open(
            &native,
            mapped,
            IndexLimits {
                max_affected_edges: 1,
                ..IndexLimits::default()
            },
        )
        .unwrap();
        let before = graph(&index);
        let lease = index.reserve(&native, mapped, 1).unwrap();
        let changed = element(1, "DraftingView", json!({}));
        assert!(matches!(
            index.stage(&[IndexChange {
                key: &RecordKey::Element(1),
                replacement: Some(&changed)
            }]),
            Err(Error::Limit(_))
        ));
        assert_eq!(graph(&index), before);
        // A prepared empty overlay remains private and does not fabricate a
        // revision. The guarded Skip path discards it instead of acknowledging.
        let empty = index.stage(&[]).unwrap();
        drop(empty);
        assert_eq!(graph(&index), before);
        assert_eq!(native.baseline().revision, original);
        assert_eq!(repository.head("main").unwrap(), Some(mapped));
        drop(lease);
        assert_eq!(
            native.pending().unwrap(),
            super::super::PendingUsage::default()
        );
    }
}
