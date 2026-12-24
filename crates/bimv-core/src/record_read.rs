// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Bounded read-only enumeration of one immutable model tree.
//!
//! These APIs inspect opaque record values, not semantic model objects. They
//! neither authenticate authors nor establish freshness or shared admission.
use crate::{ContentId, ElementId, Error, Result, codec, tree};
use serde::Serialize;

/// Enumeration limits count raw value bytes, including each occurrence of a
/// shared value. They do not bound total process memory or native cache usage.
#[derive(Clone, Copy, Debug)]
pub struct RecordReadLimits {
    pub max_records: usize,
    pub max_total_bytes: usize,
    pub max_value_bytes: usize,
}
impl Default for RecordReadLimits {
    fn default() -> Self {
        Self {
            max_records: 1_000_000,
            max_total_bytes: 256 << 20,
            max_value_bytes: 16 << 20,
        }
    }
}

/// Completed enumeration counts; `bytes` excludes object headers and IDs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct RecordReadReport {
    pub records: usize,
    pub bytes: usize,
    /// Observed physical model-tree depth from the same completed traversal.
    /// Empty trees are None; reports cannot construct trusted baseline tokens.
    pub max_depth: Option<usize>,
}

/// Native structural hash preflights and record hash/verified deliveries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordReadEvent<'a> {
    /// Conservative bounded work allowance before a revision or tree-node
    /// provider read/hash. No stored bytes or unverified identity are exposed.
    BeforeStructureHash { max_encoded_bytes: usize },
    /// Sizes and BLOB framing passed, but the stored content hash is not yet
    /// checked. No payload bytes are exposed. Refusal skips this BLOB's SHA.
    /// value_bytes excludes the four-byte core object header; the provider
    /// hashes that header too. This event is not a verified record or proof.
    BeforeHash {
        element: ElementId,
        value_bytes: usize,
    },
    /// Complete core content identity passed. Bytes borrow the pinned read and
    /// are valid only for this callback. Earlier deliveries remain provisional
    /// until the entire visit returns successfully.
    Verified { element: ElementId, value: &'a [u8] },
}

/// Read-only structural gates and exact immutable BLOB identity changes.
/// No payload or unverified bytes are exposed by structural preflights.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordChangeEvent {
    BeforeStructureHash {
        max_encoded_bytes: usize,
    },
    BeforeTask,
    Changed {
        element: ElementId,
        before: Option<ContentId>,
        after: Option<ContentId>,
    },
}

/// Visit the values of a tree through a portable immutable object provider.
///
/// Values are delivered in strictly increasing element-ID order. Empty values
/// remain present records. The provider must enforce [`tree::Objects`]' hash
/// contract and bound allocation in its `get` implementation; this portable
/// function can check the returned value size only after the provider returns.
/// Traversal state is O(tree depth), excluding provider/callback memory.
///
/// A successful return verifies the complete traversed tree and every value.
/// A callback can observe an earlier valid row before a later corruption,
/// limit, or callback error. Callers needing atomic output must stage it until
/// this function returns successfully. Do not mutate this tree in a callback.
pub fn visit_records<O: tree::Objects>(
    store: &mut O,
    root: Option<ContentId>,
    limits: RecordReadLimits,
    mut visitor: impl FnMut(ElementId, &[u8]) -> Result<()>,
) -> Result<RecordReadReport> {
    let mut report = RecordReadReport::default();
    let tree_report =
        tree::visit_in_order_report(store, root, limits.max_records, |store, element, value| {
            let bytes = store.get(value)?;
            deliver(&mut report, limits, element, &bytes, &mut visitor)
        })?;
    report.max_depth = tree_report.max_depth;
    Ok(report)
}

fn check_value_size(
    report: &RecordReadReport,
    limits: RecordReadLimits,
    bytes: usize,
) -> Result<usize> {
    if bytes > limits.max_value_bytes {
        return Err(Error::Limit("record value bytes"));
    }
    let total = report
        .bytes
        .checked_add(bytes)
        .ok_or(Error::Limit("record total bytes"))?;
    if total > limits.max_total_bytes {
        return Err(Error::Limit("record total bytes"));
    }
    Ok(total)
}
fn deliver(
    report: &mut RecordReadReport,
    limits: RecordReadLimits,
    element: ElementId,
    bytes: &[u8],
    visitor: &mut impl FnMut(ElementId, &[u8]) -> Result<()>,
) -> Result<()> {
    crate::codec::Reader::new(bytes, codec::BLOB)?;
    let value = &bytes[4..];
    let total = check_value_size(report, limits, value.len())?;
    visitor(element, value)?;
    report.records += 1;
    report.bytes = total;
    Ok(())
}

#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
pub(crate) use native::ReadObjects as BoundedReadObjects;

#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
mod native {
    use super::*;
    use crate::{
        Repository,
        repository::{META, OBJECTS},
        tree::Objects,
    };
    use redb::ReadableTable;

    // Canonical node and revision encodings have fixed bounded structural
    // overhead; revision messages are at most 4096 bytes in every profile.
    use crate::tree::MAX_NODE_BYTES;
    const MAX_REVISION_BYTES: usize = crate::revision::MAX_LINEAR_REVISION_BYTES;

    pub(crate) struct ReadObjects<T> {
        pub(crate) table: T,
        pub(crate) max_value_bytes: usize,
    }
    impl<T: ReadableTable<&'static [u8], &'static [u8]>> ReadObjects<T> {
        fn with_checked<V>(
            &self,
            id: ContentId,
            expected_kind: Option<u8>,
            consume: impl FnOnce(&[u8]) -> Result<V>,
        ) -> Result<V> {
            let guard = self
                .table
                .get(id.as_bytes().as_slice())?
                .ok_or(Error::Missing(id))?;
            let bytes = guard.value();
            if let Some(kind) = expected_kind {
                crate::codec::Reader::new(bytes, kind)?;
            }
            if bytes.get(..3) != Some(codec::MAGIC.as_slice()) {
                return Err(Error::Integrity(
                    "unsupported object profile or kind".into(),
                ));
            }
            let limit = match bytes.get(3).copied() {
                Some(codec::BLOB) => self.max_value_bytes.saturating_add(4),
                Some(codec::NODE) => MAX_NODE_BYTES,
                Some(codec::REVISION) => MAX_REVISION_BYTES,
                Some(codec::MERGE_REVISION) => crate::revision::MAX_MERGE_REVISION_BYTES,
                _ => {
                    return Err(Error::Integrity(
                        "unsupported object profile or kind".into(),
                    ));
                }
            };
            if bytes.len() > limit {
                return Err(Error::Limit("record encoded object bytes"));
            }
            if ContentId::hash(bytes) != id {
                return Err(Error::Integrity(format!("content hash mismatch: {id}")));
            }
            consume(bytes)
        }
    }
    impl<T: ReadableTable<&'static [u8], &'static [u8]>> Objects for ReadObjects<T> {
        fn get(&mut self, id: ContentId) -> Result<Vec<u8>> {
            self.with_checked(id, None, |bytes| Ok(bytes.to_vec()))
        }
        fn put(&mut self, _: &[u8]) -> Result<ContentId> {
            Err(Error::Invalid("read-only record enumeration".into()))
        }
    }

    struct PreflightObjects<T, F> {
        inner: ReadObjects<T>,
        visitor: F,
    }
    impl<T, F> PreflightObjects<T, F>
    where
        T: ReadableTable<&'static [u8], &'static [u8]>,
        F: for<'a> FnMut(RecordReadEvent<'a>, Option<ContentId>) -> Result<()>,
    {
        fn load_node(&mut self, id: ContentId) -> Result<tree::Node> {
            (self.visitor)(
                RecordReadEvent::BeforeStructureHash {
                    max_encoded_bytes: MAX_NODE_BYTES,
                },
                None,
            )?;
            self.inner
                .with_checked(id, Some(codec::NODE), tree::Node::decode)
        }
    }

    struct ChangeObjects<T, F> {
        inner: ReadObjects<T>,
        visitor: F,
    }
    impl<T, F> Objects for ChangeObjects<T, F>
    where
        T: ReadableTable<&'static [u8], &'static [u8]>,
        F: FnMut(RecordChangeEvent) -> Result<()>,
    {
        fn get(&mut self, id: ContentId) -> Result<Vec<u8>> {
            (self.visitor)(RecordChangeEvent::BeforeStructureHash {
                // Preserve the legacy provider's kind/error ordering. A bad
                // node link can name a bounded revision before tree decoding
                // rejects it, so precharge its larger possible hash as well.
                max_encoded_bytes: crate::revision::MAX_MERGE_REVISION_BYTES,
            })?;
            self.inner.get(id)
        }
        fn put(&mut self, _: &[u8]) -> Result<ContentId> {
            Err(Error::Invalid("read-only change comparison".into()))
        }
    }

    impl Repository {
        /// Visit changed opaque record identities between two immutable revisions.
        ///
        /// Revision and tree reads share one pinned native read transaction. The
        /// callback receives old/new blob identities in increasing element order;
        /// no payloads are loaded. Equal subtree identities
        /// skip the root object itself and its descendants, including missing
        /// or corrupt objects in those skipped regions. This is a comparison,
        /// not complete graph verification, authentication, freshness, semantic
        /// validation, or proof that all required payloads are present. Validate
        /// source snapshots separately before relying on those properties.
        ///
        /// Limits/report count tree work, excluding the two bounded revision reads
        /// and native cache memory. Earlier callbacks are not rolled back when a
        /// later read, limit or callback fails; stage atomic output until success.
        pub fn visit_changes(
            &self,
            before: ContentId,
            after: ContentId,
            limits: tree::ChangeLimits,
            mut visitor: impl FnMut(ElementId, Option<ContentId>, Option<ContentId>) -> Result<()>,
        ) -> Result<tree::ChangeReport> {
            self.visit_changes_preflight(before, after, limits, |event| match event {
                RecordChangeEvent::BeforeStructureHash { .. } | RecordChangeEvent::BeforeTask => {
                    Ok(())
                }
                RecordChangeEvent::Changed {
                    element,
                    before,
                    after,
                } => visitor(element, before, after),
            })
        }
        /// Gate each revision/node hash and task before it runs. All events use
        /// one pinned native read; callers stage provisional changes until Ok.
        /// Tree counters retain their legacy meanings. Provider memory and
        /// callback work remain separate from ChangeLimits; gates can charge a
        /// shared caller context without resetting it between comparisons.
        pub fn visit_changes_preflight(
            &self,
            before: ContentId,
            after: ContentId,
            limits: tree::ChangeLimits,
            visitor: impl FnMut(RecordChangeEvent) -> Result<()>,
        ) -> Result<tree::ChangeReport> {
            let tx = self.db.begin_read()?;
            self.visit_changes_preflight_at(&tx, before, after, limits, visitor)
        }

        /// Reuse a pinned read when the caller also needs the changed payloads.
        pub(crate) fn visit_changes_preflight_at(
            &self,
            tx: &redb::ReadTransaction,
            before: ContentId,
            after: ContentId,
            limits: tree::ChangeLimits,
            visitor: impl FnMut(RecordChangeEvent) -> Result<()>,
        ) -> Result<tree::ChangeReport> {
            let profile = crate::schema::read_profile(tx)?;
            let meta = tx.open_table(META)?;
            if meta
                .get("project")?
                .is_none_or(|value| value.value() != self.project.as_bytes())
            {
                return Err(Error::Integrity(
                    "repository project identity changed".into(),
                ));
            }
            let mut store = ChangeObjects {
                inner: ReadObjects {
                    table: tx.open_table(OBJECTS)?,
                    max_value_bytes: 0,
                },
                visitor,
            };
            (store.visitor)(RecordChangeEvent::BeforeStructureHash {
                max_encoded_bytes: crate::revision::MAX_MERGE_REVISION_BYTES,
            })?;
            let before =
                crate::merge_store::envelope(&store.inner.table, before, profile.has_dag())?;
            (store.visitor)(RecordChangeEvent::BeforeStructureHash {
                max_encoded_bytes: crate::revision::MAX_MERGE_REVISION_BYTES,
            })?;
            let after = crate::merge_store::envelope(&store.inner.table, after, profile.has_dag())?;
            if before.project() != self.project || after.project() != self.project {
                return Err(Error::Integrity("foreign project revision".into()));
            }
            tree::visit_changes_preflight(
                &mut store,
                before.root(),
                after.root(),
                limits,
                |store, event| {
                    (store.visitor)(match event {
                        tree::ChangeEvent::BeforeTask => RecordChangeEvent::BeforeTask,
                        tree::ChangeEvent::Changed {
                            element,
                            before,
                            after,
                        } => RecordChangeEvent::Changed {
                            element,
                            before,
                            after,
                        },
                    })
                },
            )
        }

        /// Visit one revision's complete opaque record state in element order.
        ///
        /// All revision/tree/value reads share one pinned native transaction,
        /// including while concurrent writers commit newer revisions. Per-value
        /// limits are checked before copying stored bytes. No authentication or
        /// policy side effects occur. Callbacks are incremental: on an error,
        /// previously observed rows must not be treated as a complete snapshot.
        pub fn visit_records(
            &self,
            revision: ContentId,
            limits: RecordReadLimits,
            mut visitor: impl FnMut(ElementId, &[u8]) -> Result<()>,
        ) -> Result<RecordReadReport> {
            self.visit_records_preflight(revision, limits, |event| match event {
                RecordReadEvent::BeforeStructureHash { .. }
                | RecordReadEvent::BeforeHash { .. } => Ok(()),
                RecordReadEvent::Verified { element, value } => visitor(element, value),
            })
        }

        /// Visit a complete immutable model with a caller gate before each
        /// payload hash. Size and BLOB framing checks precede BeforeHash; no
        /// unverified payload is exposed. Verified follows only after SHA.
        /// All events share one pinned native read transaction. A bounded
        /// BeforeStructureHash also precedes the revision read and each tree
        /// provider get/hash. Record pairs occur in increasing element order.
        ///
        /// Callers can charge a cumulative budget or cancel at each BeforeHash
        /// without allowing a later BLOB hash to run against stale allowances.
        /// Events are incremental diagnostics, not baseline or writer proofs;
        /// discard staged output if any later read, gate or callback fails.
        pub fn visit_records_preflight(
            &self,
            revision: ContentId,
            limits: RecordReadLimits,
            mut visitor: impl FnMut(RecordReadEvent<'_>) -> Result<()>,
        ) -> Result<RecordReadReport> {
            self.visit_records_preflight_with_blob(revision, limits, |event, _| visitor(event))
        }

        pub(crate) fn visit_records_preflight_with_blob(
            &self,
            revision: ContentId,
            limits: RecordReadLimits,
            visitor: impl FnMut(RecordReadEvent<'_>, Option<ContentId>) -> Result<()>,
        ) -> Result<RecordReadReport> {
            let tx = self.db.begin_read()?;
            let profile = crate::schema::read_profile(&tx)?;
            let meta = tx.open_table(META)?;
            if meta
                .get("project")?
                .is_none_or(|value| value.value() != self.project.as_bytes())
            {
                return Err(Error::Integrity(
                    "repository project identity changed".into(),
                ));
            }
            let mut store = PreflightObjects {
                inner: ReadObjects {
                    table: tx.open_table(OBJECTS)?,
                    // Tree traversal requests structural nodes, never payloads.
                    max_value_bytes: 0,
                },
                visitor,
            };
            (store.visitor)(
                RecordReadEvent::BeforeStructureHash {
                    max_encoded_bytes: crate::revision::MAX_MERGE_REVISION_BYTES,
                },
                None,
            )?;
            let revision =
                crate::merge_store::envelope(&store.inner.table, revision, profile.has_dag())?;
            if revision.project() != self.project {
                return Err(Error::Integrity("foreign project revision".into()));
            }
            let mut report = RecordReadReport::default();
            let tree_report = tree::visit_in_order_report_with(
                &mut store,
                revision.root(),
                limits.max_records,
                PreflightObjects::load_node,
                |store, element, id| {
                    let guard = store
                        .inner
                        .table
                        .get(id.as_bytes().as_slice())?
                        .ok_or(Error::Missing(id))?;
                    let bytes = guard.value();
                    // Reject oversized raw values before hashing or allocating;
                    // native streaming borrows the pinned table bytes directly.
                    let total = check_value_size(&report, limits, bytes.len().saturating_sub(4))?;
                    crate::codec::Reader::new(bytes, codec::BLOB)?;
                    let value = &bytes[4..];
                    (store.visitor)(
                        RecordReadEvent::BeforeHash {
                            element,
                            value_bytes: value.len(),
                        },
                        None,
                    )?;
                    if ContentId::hash(bytes) != id {
                        return Err(Error::Integrity(format!("content hash mismatch: {id}")));
                    }
                    (store.visitor)(RecordReadEvent::Verified { element, value }, Some(id))?;
                    report.records += 1;
                    report.bytes = total;
                    Ok(())
                },
            )?;
            report.max_depth = tree_report.max_depth;
            Ok(report)
        }

        /// Collect the bounded values of one revision in element-ID order.
        ///
        /// The configured count/byte limits bound retained value payloads; Vec,
        /// record-ID and allocator overhead and native caches are additional.
        /// No partial collection is returned if verification or a limit fails.
        pub fn records(
            &self,
            revision: ContentId,
            limits: RecordReadLimits,
        ) -> Result<Vec<(ElementId, Vec<u8>)>> {
            let mut records = Vec::new();
            self.visit_records(revision, limits, |element, value| {
                records.push((element, value.to_vec()));
                Ok(())
            })?;
            Ok(records)
        }
    }

    // SPDX-License-Identifier: AGPL-3.0-or-later
    #[cfg(test)]
    mod change_tests {
        use crate::{
            Change, CommitRequest, ContentId, ElementId, Error, ProjectId, RecordReadLimits,
            Repository, Revision, TransactionId,
            repository::OBJECTS,
            tree::{self, ChangeLimits, ChangeReport},
        };

        type Row = (ElementId, Option<ContentId>, Option<ContentId>);

        fn key(number: u128) -> ElementId {
            ElementId::from_bytes(number.to_be_bytes())
        }
        fn limits() -> ChangeLimits {
            ChangeLimits {
                max_node_reads: 10_000,
                max_read_bytes: 1 << 20,
                max_changes: 1_000,
                max_pending_work: 1_000,
                max_work: 100_000,
            }
        }
        fn exact(report: ChangeReport) -> ChangeLimits {
            ChangeLimits {
                max_node_reads: report.nodes_read,
                max_read_bytes: report.node_bytes,
                max_changes: report.changes,
                max_pending_work: report.peak_pending_work,
                max_work: report.work,
            }
        }
        fn change(number: u128, old: Option<&[u8]>, new: Option<&[u8]>) -> Change {
            Change {
                element: key(number),
                expected: old.map(Repository::blob_id),
                value: new.map(<[u8]>::to_vec),
            }
        }
        fn commit(
            repository: &Repository,
            tx: u8,
            expected_head: Option<ContentId>,
            changes: Vec<Change>,
        ) -> ContentId {
            repository
                .commit(&CommitRequest {
                    branch: "main".into(),
                    transaction: TransactionId::from_bytes([tx; 16]),
                    expected_head,
                    changes,
                    message: format!("Test revision {tx}"),
                })
                .unwrap()
                .revision
        }
        fn fixture() -> (tempfile::TempDir, Repository, ContentId, ContentId) {
            let directory = tempfile::tempdir().unwrap();
            let repository = Repository::create(
                directory.path().join("model"),
                ProjectId::from_bytes([31; 16]),
            )
            .unwrap();
            let before = commit(
                &repository,
                1,
                None,
                vec![
                    change(7, None, Some(b"shared")),
                    change(4, None, Some(b"unchanged")),
                    change(2, None, Some(b"")),
                    change(1, None, Some(b"old")),
                ],
            );
            repository
                .create_branch("historical", Some(before))
                .unwrap();
            let after = commit(
                &repository,
                2,
                Some(before),
                vec![
                    change(3, None, Some(b"")),
                    change(2, Some(b""), Some(b"new")),
                    change(1, Some(b"old"), None),
                ],
            );
            (directory, repository, before, after)
        }
        fn collect(
            repository: &Repository,
            before: ContentId,
            after: ContentId,
            limits: ChangeLimits,
        ) -> (ChangeReport, Vec<Row>) {
            let mut rows = Vec::new();
            let report = repository
                .visit_changes(before, after, limits, |key, old, new| {
                    rows.push((key, old, new));
                    Ok(())
                })
                .unwrap();
            (report, rows)
        }
        fn expected() -> Vec<Row> {
            vec![
                (key(1), Some(Repository::blob_id(b"old")), None),
                (
                    key(2),
                    Some(Repository::blob_id(b"")),
                    Some(Repository::blob_id(b"new")),
                ),
                (key(3), None, Some(Repository::blob_id(b""))),
            ]
        }
        fn store_bytes(repository: &Repository, bytes: &[u8]) -> ContentId {
            let id = ContentId::hash(bytes);
            let tx = repository.db.begin_write().unwrap();
            tx.open_table(OBJECTS)
                .unwrap()
                .insert(id.as_bytes().as_slice(), bytes)
                .unwrap();
            tx.commit().unwrap();
            id
        }
        fn store_revision(repository: &Repository, revision: &Revision) -> ContentId {
            store_bytes(repository, &revision.encode())
        }
        fn remove_objects(repository: &Repository, ids: &[ContentId]) {
            let tx = repository.db.begin_write().unwrap();
            {
                let mut objects = tx.open_table(OBJECTS).unwrap();
                for id in ids {
                    objects.remove(id.as_bytes().as_slice()).unwrap();
                }
            }
            tx.commit().unwrap();
        }

        #[test]
        fn historical_changes_are_ordered_and_distinguish_absence_from_empty() {
            let (_directory, repository, before, after) = fixture();
            let latest = commit(
                &repository,
                3,
                Some(after),
                vec![change(2, Some(b"new"), Some(b"later"))],
            );
            let (report, rows) = collect(&repository, before, after, limits());
            assert_eq!(rows, expected());
            assert_eq!(
                (
                    report.changes,
                    report.added,
                    report.removed,
                    report.modified
                ),
                (3, 1, 1, 1)
            );
            assert_eq!(repository.head("historical").unwrap(), Some(before));
            assert_eq!(repository.head("main").unwrap(), Some(latest));
            assert_eq!(repository.value(before, key(2)).unwrap(), Some(vec![]));
            assert_eq!(
                repository.value(after, key(2)).unwrap(),
                Some(b"new".to_vec())
            );
            let (reverse, rows) = collect(&repository, after, before, limits());
            let reversed: Vec<_> = expected()
                .into_iter()
                .map(|(key, old, new)| (key, new, old))
                .collect();
            assert_eq!(rows, reversed);
            assert_eq!(
                (
                    reverse.changes,
                    reverse.added,
                    reverse.removed,
                    reverse.modified
                ),
                (3, 1, 1, 1)
            );
        }

        #[test]
        fn every_native_tree_budget_has_an_exact_success_and_one_below_failure() {
            let (_directory, repository, before, after) = fixture();
            let (report, rows) = collect(&repository, before, after, limits());
            let exact = exact(report);
            assert_eq!(
                collect(&repository, before, after, exact),
                (report, rows.clone())
            );
            assert!(report.nodes_read > 0 && report.node_bytes > 0);
            assert!(report.work > 0 && report.peak_pending_work > 0);
            let insufficient = [
                ChangeLimits {
                    max_node_reads: report.nodes_read - 1,
                    ..exact
                },
                ChangeLimits {
                    max_read_bytes: report.node_bytes - 1,
                    ..exact
                },
                ChangeLimits {
                    max_changes: report.changes - 1,
                    ..exact
                },
                ChangeLimits {
                    max_pending_work: report.peak_pending_work - 1,
                    ..exact
                },
                ChangeLimits {
                    max_work: report.work - 1,
                    ..exact
                },
            ];
            for budget in insufficient {
                let mut partial = Vec::new();
                assert!(matches!(
                    repository.visit_changes(before, after, budget, |key, old, new| {
                        partial.push((key, old, new));
                        Ok(())
                    }),
                    Err(Error::Limit(_))
                ));
                assert!(rows.starts_with(&partial));
            }
            let mut partial = Vec::new();
            assert!(matches!(
                repository.visit_changes(
                    before,
                    after,
                    ChangeLimits {
                        max_changes: 2,
                        ..exact
                    },
                    |key, old, new| {
                        partial.push((key, old, new));
                        Ok(())
                    }
                ),
                Err(Error::Limit(_))
            ));
            assert_eq!(partial, rows[..2]);
        }

        #[test]
        fn identical_roots_read_no_tree_nodes_but_still_validate_both_revisions() {
            let (_directory, repository, before, after) = fixture();
            let report = repository
                .visit_changes(
                    before,
                    before,
                    ChangeLimits {
                        max_node_reads: 0,
                        max_read_bytes: 0,
                        max_changes: 0,
                        ..limits()
                    },
                    |_, _, _| panic!("identical roots have no change"),
                )
                .unwrap();
            assert_eq!(
                (report.nodes_read, report.node_bytes, report.changes),
                (0, 0, 0)
            );
            assert_eq!(report.equal_subtrees_skipped, 1);
            let exact = exact(report);
            assert_eq!(collect(&repository, before, before, exact).0, report);
            let missing = ContentId::from_bytes([90; 32]);
            for (left, right) in [(missing, before), (before, missing), (missing, missing)] {
                assert!(matches!(
                    repository.visit_changes(left, right, limits(), |_, _, _| panic!("missing revision")),
                    Err(Error::Missing(id)) if id == missing
                ));
            }
            let mut foreign = repository.revision(after).unwrap();
            foreign.project = ProjectId::from_bytes([32; 16]);
            let foreign = store_revision(&repository, &foreign);
            for (left, right) in [(foreign, before), (before, foreign), (foreign, foreign)] {
                assert!(matches!(
                    repository
                        .visit_changes(left, right, limits(), |_, _, _| panic!("foreign revision")),
                    Err(Error::Integrity(_))
                ));
            }
        }

        #[test]
        fn empty_trees_and_revisions_with_equal_roots_have_explicit_change_counts() {
            let (_directory, repository, before, _after) = fixture();
            let mut empty = repository.revision(before).unwrap();
            empty.root = None;
            empty.message = "Empty native comparison fixture".into();
            let empty = store_revision(&repository, &empty);
            let (added, rows) = collect(&repository, empty, before, limits());
            assert_eq!(
                (added.changes, added.added, added.removed, added.modified),
                (4, 4, 0, 0)
            );
            assert!(rows.windows(2).all(|pair| pair[0].0 < pair[1].0));
            assert!(
                rows.iter()
                    .all(|(_, old, new)| old.is_none() && new.is_some())
            );
            let (removed, reverse) = collect(&repository, before, empty, limits());
            assert_eq!(
                (
                    removed.changes,
                    removed.added,
                    removed.removed,
                    removed.modified
                ),
                (4, 0, 4, 0)
            );
            assert_eq!(
                reverse,
                rows.into_iter()
                    .map(|(key, old, new)| (key, new, old))
                    .collect::<Vec<_>>()
            );
            let mut same = repository.revision(before).unwrap();
            same.message = "Distinct revision, identical model root".into();
            let same = store_revision(&repository, &same);
            assert_ne!(same, before);
            let (unchanged, rows) = collect(&repository, before, same, limits());
            assert!(rows.is_empty());
            assert_eq!(
                (
                    unchanged.nodes_read,
                    unchanged.node_bytes,
                    unchanged.changes
                ),
                (0, 0, 0)
            );
        }

        #[test]
        fn callback_cancellation_stops_before_later_changes_and_returns_no_report() {
            let (_directory, repository, before, after) = fixture();
            let mut partial = Vec::new();
            assert!(matches!(
                repository.visit_changes(before, after, limits(), |key, old, new| {
                    partial.push((key, old, new));
                    Err(Error::Invalid("consumer cancelled".into()))
                }),
                Err(Error::Invalid(message)) if message == "consumer cancelled"
            ));
            assert_eq!(partial, expected()[..1]);
            assert_eq!(collect(&repository, before, after, limits()).1, expected());
        }

        #[test]
        fn native_read_transaction_remains_pinned_across_callback_writer_and_object_removal() {
            let (_directory, repository, template, current) = fixture();
            let middle = (2..10_000u128)
                .find(|&n| tree::above(key(n), key(n - 1)) && tree::above(key(n), key(n + 1)))
                .unwrap();
            let old_value = Repository::blob_id(b"old");
            let new_value = Repository::blob_id(b"new");
            let leaf = |element, value| {
                tree::Node {
                    key: element,
                    value,
                    left: None,
                    right: None,
                }
                .encode()
            };
            let old_left = store_bytes(&repository, &leaf(key(middle - 1), old_value));
            let new_left = store_bytes(&repository, &leaf(key(middle - 1), new_value));
            let old_right = store_bytes(&repository, &leaf(key(middle + 1), old_value));
            let new_right = store_bytes(&repository, &leaf(key(middle + 1), new_value));
            let root = |left, right| {
                tree::Node {
                    key: key(middle),
                    value: Repository::blob_id(b"unchanged"),
                    left: Some(left),
                    right: Some(right),
                }
                .encode()
            };
            let old_root = store_bytes(&repository, &root(old_left, old_right));
            let new_root = store_bytes(&repository, &root(new_left, new_right));
            let mut revision = repository.revision(template).unwrap();
            revision.root = Some(old_root);
            let before = store_revision(&repository, &revision);
            revision.root = Some(new_root);
            let after = store_revision(&repository, &revision);
            let expected = vec![
                (key(middle - 1), Some(old_value), Some(new_value)),
                (key(middle + 1), Some(old_value), Some(new_value)),
            ];
            let mut partial = Vec::new();
            let mut newer = None;
            let report = repository
                .visit_changes(before, after, limits(), |key, old, new| {
                    partial.push((key, old, new));
                    if partial.len() == 1 {
                        assert_eq!(key, expected[0].0);
                        newer = Some(commit(
                            &repository,
                            4,
                            Some(current),
                            vec![change(9, None, Some(b"writer"))],
                        ));
                        // Both root comparisons and the left comparison precede the
                        // first emission. The RIGHT compare task is still pending:
                        // neither right leaf has been fetched from the pinned table.
                        // Removing only roots would not expose a per-node reopen bug.
                        remove_objects(&repository, &[old_right, new_right]);
                    }
                    Ok(())
                })
                .unwrap();
            assert_eq!(report.changes, 2);
            assert_eq!(partial, expected);
            assert_eq!(repository.head("main").unwrap(), newer);
            assert!(matches!(
                repository.visit_changes(before, after, limits(), |_, _, _| Ok(())),
                Err(Error::Missing(id)) if id == old_right || id == new_right
            ));
        }

        #[test]
        fn traversed_corruption_fails_while_blob_closure_is_explicitly_outside_comparison_scope() {
            let (_directory, repository, before, after) = fixture();
            remove_objects(
                &repository,
                &[Repository::blob_id(b"old"), Repository::blob_id(b"new")],
            );
            assert_eq!(collect(&repository, before, after, limits()).1, expected());
            assert!(matches!(
                repository.records(before, RecordReadLimits::default()),
                Err(Error::Missing(_))
            ));
            let root = repository.revision(before).unwrap().root.unwrap();
            let tx = repository.db.begin_write().unwrap();
            tx.open_table(OBJECTS)
                .unwrap()
                .insert(root.as_bytes().as_slice(), b"corrupt".as_slice())
                .unwrap();
            tx.commit().unwrap();
            assert!(matches!(
                repository.visit_changes(before, after, limits(), |_, _, _| panic!("corrupt root")),
                Err(Error::Integrity(_))
            ));
            // Equal roots skip the root and its entire closure by explicit contract.
            let (skipped, rows) = collect(&repository, before, before, limits());
            assert!(rows.is_empty());
            assert_eq!(skipped.nodes_read, 0);
            assert_eq!(skipped.equal_subtrees_skipped, 1);
        }

        #[test]
        fn changed_sibling_does_not_verify_the_interior_of_an_equal_shared_subtree() {
            let (_directory, repository, template, _after) = fixture();
            // Choose an interior key with valid deterministic treap priority over
            // both neighbors; do not depend on a guessed shape of the larger tree.
            let middle = (2..10_000u128)
                .find(|&n| tree::above(key(n), key(n - 1)) && tree::above(key(n), key(n + 1)))
                .unwrap();
            let leaf = |element, value| {
                tree::Node {
                    key: element,
                    value,
                    left: None,
                    right: None,
                }
                .encode()
            };
            let old_value = Repository::blob_id(b"old");
            let new_value = Repository::blob_id(b"new");
            let shared = store_bytes(&repository, &leaf(key(middle - 1), old_value));
            let old_right = store_bytes(&repository, &leaf(key(middle + 1), old_value));
            let new_right = store_bytes(&repository, &leaf(key(middle + 1), new_value));
            let root = |right| {
                tree::Node {
                    key: key(middle),
                    value: old_value,
                    left: Some(shared),
                    right: Some(right),
                }
                .encode()
            };
            let old_root = store_bytes(&repository, &root(old_right));
            let new_root = store_bytes(&repository, &root(new_right));
            let mut revision = repository.revision(template).unwrap();
            revision.root = Some(old_root);
            let before = store_revision(&repository, &revision);
            revision.root = Some(new_root);
            let after = store_revision(&repository, &revision);
            remove_objects(&repository, &[shared]);
            let (report, rows) = collect(&repository, before, after, limits());
            assert_eq!(
                rows,
                vec![(key(middle + 1), Some(old_value), Some(new_value))]
            );
            assert_eq!(report.modified, 1);
            assert!(report.equal_subtrees_skipped >= 1);
            assert!(
                matches!(repository.records(before, RecordReadLimits::default()), Err(Error::Missing(id)) if id == shared)
            );
        }
        #[test]
        fn native_provider_rejects_oversized_revisions_nodes_and_wrong_kind_roots_before_delivery()
        {
            let (_directory, repository, template, _after) = fixture();
            let mut revision = repository.revision(template).unwrap();
            revision.root = None;
            let empty = store_revision(&repository, &revision);

            let mut oversized_revision = revision.clone();
            oversized_revision.message = "r".repeat(5_000);
            assert!(oversized_revision.encode().len() > crate::revision::MAX_LINEAR_REVISION_BYTES);
            let oversized_revision = store_revision(&repository, &oversized_revision);
            assert!(matches!(
                repository.visit_changes(empty, oversized_revision, limits(), |_, _, _| panic!(
                    "oversized revision"
                )),
                Err(Error::Integrity(_))
            ));

            let mut oversized_node = tree::Node {
                key: key(1),
                value: Repository::blob_id(b"old"),
                left: None,
                right: None,
            }
            .encode();
            oversized_node.resize(119, 0);
            assert!(oversized_node.len() > 118);
            revision.root = Some(store_bytes(&repository, &oversized_node));
            let oversized_node_revision = store_revision(&repository, &revision);
            assert!(matches!(
                repository.visit_changes(
                    empty,
                    oversized_node_revision,
                    limits(),
                    |_, _, _| panic!("oversized node")
                ),
                Err(Error::Limit("record encoded object bytes"))
            ));

            // A canonical present-empty blob fits the provider's zero-value cap,
            // but it is still an invalid structural root, not an empty model tree.
            revision.root = Some(store_bytes(
                &repository,
                &crate::codec::header(crate::codec::BLOB),
            ));
            let wrong_kind = store_revision(&repository, &revision);
            assert!(matches!(
                repository.visit_changes(empty, wrong_kind, limits(), |_, _, _| panic!(
                    "wrong-kind root"
                )),
                Err(Error::Integrity(_))
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree::Objects;
    use std::collections::BTreeMap;

    #[derive(Default)]
    struct Memory(BTreeMap<ContentId, Vec<u8>>);
    impl Objects for Memory {
        fn get(&mut self, id: ContentId) -> Result<Vec<u8>> {
            let bytes = self.0.get(&id).ok_or(Error::Missing(id))?;
            if ContentId::hash(bytes) != id {
                return Err(Error::Integrity("memory object hash mismatch".into()));
            }
            Ok(bytes.clone())
        }
        fn put(&mut self, bytes: &[u8]) -> Result<ContentId> {
            let id = ContentId::hash(bytes);
            self.0.insert(id, bytes.to_vec());
            Ok(id)
        }
    }
    fn key(number: u128) -> ElementId {
        ElementId::from_bytes(number.to_be_bytes())
    }
    fn fixture() -> (Memory, Option<ContentId>) {
        let mut memory = Memory::default();
        let empty = memory.put(&codec::header(codec::BLOB)).unwrap();
        let value = memory
            .put(&[codec::header(codec::BLOB), b"abc".to_vec()].concat())
            .unwrap();
        let root = tree::build(
            &mut memory,
            &[(key(1), empty), (key(2), value), (key(3), value)],
        )
        .unwrap();
        (memory, root)
    }
    fn exact_limits() -> RecordReadLimits {
        RecordReadLimits {
            max_records: 3,
            max_total_bytes: 6,
            max_value_bytes: 3,
        }
    }
    #[test]
    fn portable_order_preserves_empty_and_counts_shared_values_per_record() {
        let (mut store, root) = fixture();
        let mut values = Vec::new();
        let report = visit_records(&mut store, root, exact_limits(), |id, bytes| {
            values.push((id, bytes.to_vec()));
            Ok(())
        })
        .unwrap();
        assert_eq!(
            report,
            RecordReadReport {
                records: 3,
                bytes: 6,
                max_depth: Some(1),
            }
        );
        assert_eq!(
            values,
            vec![
                (key(1), vec![]),
                (key(2), b"abc".to_vec()),
                (key(3), b"abc".to_vec())
            ]
        );
        let report = visit_records(
            &mut store,
            None,
            RecordReadLimits {
                max_records: 0,
                max_total_bytes: 0,
                max_value_bytes: 0,
            },
            |_, _| panic!("empty root has no callback"),
        )
        .unwrap();
        assert_eq!(report, RecordReadReport::default());
    }
    #[test]
    fn portable_exact_limits_and_callback_errors_stop_without_later_delivery() {
        let (mut store, root) = fixture();
        for limits in [
            RecordReadLimits {
                max_records: 2,
                ..exact_limits()
            },
            RecordReadLimits {
                max_total_bytes: 5,
                ..exact_limits()
            },
            RecordReadLimits {
                max_value_bytes: 2,
                ..exact_limits()
            },
            RecordReadLimits {
                max_records: 0,
                ..exact_limits()
            },
        ] {
            let mut calls = 0;
            assert!(matches!(
                visit_records(&mut store, root, limits, |_, _| {
                    calls += 1;
                    Ok(())
                }),
                Err(Error::Limit(_))
            ));
            assert!(calls < 3);
        }
        let mut calls = 0;
        assert!(matches!(
            visit_records(&mut store, root, exact_limits(), |_, _| {
                calls += 1;
                Err(Error::Invalid("consumer cancelled".into()))
            }),
            Err(Error::Invalid(_))
        ));
        assert_eq!(calls, 1);
    }
    #[test]
    fn portable_content_corruption_and_non_blob_values_fail() {
        let (mut store, root) = fixture();
        let blob = crate::draft::blob_id(b"abc");
        store.0.get_mut(&blob).unwrap()[4] ^= 1;
        assert!(matches!(
            visit_records(&mut store, root, exact_limits(), |_, _| Ok(())),
            Err(Error::Integrity(_))
        ));
        let mut store = Memory::default();
        let wrong = store.put(&codec::header(codec::NODE)).unwrap();
        let root = tree::build(&mut store, &[(key(1), wrong)]).unwrap();
        assert!(matches!(
            visit_records(&mut store, root, exact_limits(), |_, _| Ok(())),
            Err(Error::Integrity(_))
        ));
    }

    #[cfg(all(feature = "native-store", not(target_family = "wasm")))]
    mod native {
        use super::*;
        use crate::repository::OBJECTS;
        use crate::{Change, CommitRequest, ProjectId, Repository, Revision, TransactionId};
        fn fixture() -> (tempfile::TempDir, Repository, ContentId) {
            let directory = tempfile::tempdir().unwrap();
            let repository = Repository::create(
                directory.path().join("model"),
                ProjectId::from_bytes([1; 16]),
            )
            .unwrap();
            let receipt = repository
                .commit(&CommitRequest {
                    branch: "main".into(),
                    transaction: TransactionId::from_bytes([1; 16]),
                    expected_head: None,
                    changes: vec![
                        Change {
                            element: key(3),
                            expected: None,
                            value: Some(b"abc".to_vec()),
                        },
                        Change {
                            element: key(1),
                            expected: None,
                            value: Some(vec![]),
                        },
                        Change {
                            element: key(2),
                            expected: None,
                            value: Some(b"abc".to_vec()),
                        },
                    ],
                    message: "Initial records".into(),
                })
                .unwrap();
            (directory, repository, receipt.revision)
        }
        fn store_revision(repository: &Repository, revision: Revision) -> ContentId {
            let bytes = revision.encode();
            let id = ContentId::hash(&bytes);
            let tx = repository.db.begin_write().unwrap();
            tx.open_table(OBJECTS)
                .unwrap()
                .insert(id.as_bytes().as_slice(), bytes.as_slice())
                .unwrap();
            tx.commit().unwrap();
            id
        }
        #[test]
        fn hash_gate_refusal_precedes_known_corrupt_payload_hash() {
            let (directory, repository, revision) = fixture();
            let write = repository.db.begin_write().unwrap();
            let corrupt = [codec::header(codec::BLOB), b"xyz".to_vec()].concat();
            write
                .open_table(OBJECTS)
                .unwrap()
                .insert(
                    Repository::blob_id(b"abc").as_bytes().as_slice(),
                    corrupt.as_slice(),
                )
                .unwrap();
            write.commit().unwrap();
            let path = directory.path().join("model");
            let before = (
                std::fs::read(path.join("repository.redb")).unwrap(),
                std::fs::read(path.join(".bimv-storage/witness.json")).unwrap(),
                repository.head("main").unwrap(),
            );
            let mut gates = Vec::new();
            let mut delivered = Vec::new();
            let result = repository.visit_records_preflight(revision, exact_limits(), |event| {
                match event {
                    RecordReadEvent::BeforeStructureHash { .. } => {}
                    RecordReadEvent::BeforeHash {
                        element,
                        value_bytes,
                    } => {
                        gates.push((element, value_bytes));
                        if element == key(2) {
                            return Err(Error::Limit("caller hash budget"));
                        }
                    }
                    RecordReadEvent::Verified { element, value } => {
                        delivered.push((element, value.to_vec()))
                    }
                }
                Ok(())
            });
            assert!(matches!(result, Err(Error::Limit("caller hash budget"))));
            assert_eq!(gates, vec![(key(1), 0), (key(2), 3)]);
            assert_eq!(delivered, vec![(key(1), Vec::new())]);
            assert_eq!(
                std::fs::read(path.join("repository.redb")).unwrap(),
                before.0
            );
            assert_eq!(
                std::fs::read(path.join(".bimv-storage/witness.json")).unwrap(),
                before.1
            );
            assert_eq!(repository.head("main").unwrap(), before.2);
            let mut corrupt_gate = false;
            assert!(matches!(
                repository.visit_records_preflight(revision, exact_limits(), |event| {
                    if let RecordReadEvent::BeforeHash { element, .. } = event {
                        corrupt_gate |= element == key(2);
                    }
                    Ok(())
                }),
                Err(Error::Integrity(_))
            ));
            assert!(
                corrupt_gate,
                "the valid framing reached the gate before the hash failed"
            );
            assert!(matches!(
                repository.visit_records(revision, exact_limits(), |_, _| Ok(())),
                Err(Error::Integrity(_))
            ));
            let root = repository.revision(revision).unwrap().root.unwrap();
            let write = repository.db.begin_write().unwrap();
            write
                .open_table(OBJECTS)
                .unwrap()
                .insert(
                    root.as_bytes().as_slice(),
                    b"corrupt structural bytes".as_slice(),
                )
                .unwrap();
            write.commit().unwrap();
            let mut structural_calls = 0;
            assert!(matches!(
                repository.visit_records_preflight(revision, exact_limits(), |event| {
                    if let RecordReadEvent::BeforeStructureHash { .. } = event {
                        structural_calls += 1;
                        if structural_calls == 2 {
                            return Err(Error::Limit("caller structural hash budget"));
                        }
                    }
                    Ok(())
                }),
                Err(Error::Limit("caller structural hash budget"))
            ));
            assert_eq!(structural_calls, 2);
            assert!(matches!(
                repository.visit_records(revision, exact_limits(), |_, _| Ok(())),
                Err(Error::Integrity(_))
            ));
        }

        #[test]
        fn preflight_pairs_are_sorted_and_sizes_and_framing_precede_the_gate() {
            let (_directory, repository, revision) = fixture();
            let mut events = Vec::new();
            let mut structural = Vec::new();
            let report = repository
                .visit_records_preflight(revision, exact_limits(), |event| {
                    events.push(match event {
                        RecordReadEvent::BeforeStructureHash { max_encoded_bytes } => {
                            structural.push(max_encoded_bytes);
                            return Ok(());
                        }
                        RecordReadEvent::BeforeHash {
                            element,
                            value_bytes,
                        } => (false, element, value_bytes),
                        RecordReadEvent::Verified { element, value } => {
                            (true, element, value.len())
                        }
                    });
                    Ok(())
                })
                .unwrap();
            assert_eq!(
                events,
                vec![
                    (false, key(1), 0),
                    (true, key(1), 0),
                    (false, key(2), 3),
                    (true, key(2), 3),
                    (false, key(3), 3),
                    (true, key(3), 3),
                ]
            );
            assert_eq!(
                report,
                RecordReadReport {
                    records: 3,
                    bytes: 6,
                    max_depth: Some(1)
                }
            );
            assert_eq!(
                structural,
                vec![crate::revision::MAX_MERGE_REVISION_BYTES, 118, 118, 118]
            );
            let mut limited_gates = Vec::new();
            assert!(matches!(
                repository.visit_records_preflight(
                    revision,
                    RecordReadLimits {
                        max_value_bytes: 2,
                        ..exact_limits()
                    },
                    |event| {
                        if let RecordReadEvent::BeforeHash { element, .. } = event {
                            limited_gates.push(element);
                        }
                        Ok(())
                    }
                ),
                Err(Error::Limit("record value bytes"))
            ));
            assert_eq!(limited_gates, vec![key(1)]);
            let mut aggregate_gates = Vec::new();
            assert!(matches!(
                repository.visit_records_preflight(
                    revision,
                    RecordReadLimits {
                        max_total_bytes: 5,
                        ..exact_limits()
                    },
                    |event| {
                        if let RecordReadEvent::BeforeHash { element, .. } = event {
                            aggregate_gates.push(element);
                        }
                        Ok(())
                    }
                ),
                Err(Error::Limit("record total bytes"))
            ));
            assert_eq!(aggregate_gates, vec![key(1), key(2)]);
            let write = repository.db.begin_write().unwrap();
            write
                .open_table(OBJECTS)
                .unwrap()
                .insert(
                    Repository::blob_id(b"abc").as_bytes().as_slice(),
                    b"BAD!abc".as_slice(),
                )
                .unwrap();
            write.commit().unwrap();
            let mut malformed_gates = Vec::new();
            assert!(matches!(
                repository.visit_records_preflight(revision, exact_limits(), |event| {
                    if let RecordReadEvent::BeforeHash { element, .. } = event {
                        malformed_gates.push(element);
                    }
                    Ok(())
                }),
                Err(Error::Integrity(_))
            ));
            assert_eq!(
                malformed_gates,
                vec![key(1)],
                "invalid framing must not reach a payload gate"
            );
            // A structural edge must not turn its 118-byte node allowance into
            // hashing a revision-sized object. Give that object an invalid CID
            // too, so an integrity framing error proves hash was not reached.
            let original = repository.revision(revision).unwrap();
            let mut wrong_root = original.clone();
            wrong_root.root = Some(revision);
            let wrong_root = store_revision(&repository, wrong_root);
            let mut corrupt_revision = original.encode();
            assert!(corrupt_revision.len() > 118);
            *corrupt_revision.last_mut().unwrap() ^= 1;
            let write = repository.db.begin_write().unwrap();
            write
                .open_table(OBJECTS)
                .unwrap()
                .insert(revision.as_bytes().as_slice(), corrupt_revision.as_slice())
                .unwrap();
            write.commit().unwrap();
            let mut structure = Vec::new();
            let error = repository
                .visit_records_preflight(wrong_root, exact_limits(), |event| {
                    let RecordReadEvent::BeforeStructureHash { max_encoded_bytes } = event else {
                        panic!("wrong-kind structural object must not become a record");
                    };
                    structure.push(max_encoded_bytes);
                    Ok(())
                })
                .unwrap_err();
            assert!(
                matches!(error, Error::Integrity(message) if message == "unsupported object profile or kind")
            );
            assert_eq!(
                structure,
                vec![crate::revision::MAX_MERGE_REVISION_BYTES, 118]
            );
        }

        #[test]
        fn refused_preflight_preserves_complete_backup_native_bytes_witness_and_heads() {
            let (directory, repository, revision) = fixture();
            let path = directory.path().join("model");
            let mut archive = Vec::new();
            repository
                .write_backup(&mut archive, crate::MaintenanceLimits::default())
                .unwrap();
            let database = std::fs::read(path.join("repository.redb")).unwrap();
            let witness = std::fs::read(path.join(".bimv-storage/witness.json")).unwrap();
            let head = repository.head("main").unwrap();
            let mut delivered = 0;
            assert!(matches!(
                repository.visit_records_preflight(revision, exact_limits(), |event| {
                    match event {
                        RecordReadEvent::BeforeHash { element, .. } if element == key(2) => {
                            return Err(Error::Invalid("caller cancelled before hashing".into()));
                        }
                        RecordReadEvent::Verified { .. } => delivered += 1,
                        _ => {}
                    }
                    Ok(())
                }),
                Err(Error::Invalid(_))
            ));
            assert_eq!(delivered, 1);
            let mut after = Vec::new();
            repository
                .write_backup(&mut after, crate::MaintenanceLimits::default())
                .unwrap();
            assert_eq!(after, archive);
            assert_eq!(
                std::fs::read(path.join("repository.redb")).unwrap(),
                database
            );
            assert_eq!(
                std::fs::read(path.join(".bimv-storage/witness.json")).unwrap(),
                witness
            );
            assert_eq!(repository.head("main").unwrap(), head);
            assert_eq!(
                repository.records(revision, exact_limits()).unwrap(),
                vec![
                    (key(1), vec![]),
                    (key(2), b"abc".to_vec()),
                    (key(3), b"abc".to_vec())
                ]
            );
        }

        #[test]
        fn native_versions_branches_and_empty_revision_remain_separate() {
            let (_directory, repository, first) = fixture();
            repository.create_branch("other", Some(first)).unwrap();
            let second = repository
                .commit(&CommitRequest {
                    branch: "main".into(),
                    transaction: TransactionId::from_bytes([2; 16]),
                    expected_head: Some(first),
                    changes: vec![Change {
                        element: key(2),
                        expected: Some(Repository::blob_id(b"abc")),
                        value: None,
                    }],
                    message: "Delete one".into(),
                })
                .unwrap()
                .revision;
            assert_eq!(repository.records(first, exact_limits()).unwrap().len(), 3);
            assert_eq!(
                repository.records(second, exact_limits()).unwrap(),
                vec![(key(1), vec![]), (key(3), b"abc".to_vec())]
            );
            assert_eq!(repository.head("other").unwrap(), Some(first));
            let mut empty = repository.revision(first).unwrap();
            empty.root = None;
            let empty = store_revision(&repository, empty);
            assert!(
                repository
                    .records(
                        empty,
                        RecordReadLimits {
                            max_records: 0,
                            max_total_bytes: 0,
                            max_value_bytes: 0
                        }
                    )
                    .unwrap()
                    .is_empty()
            );
        }
        #[test]
        fn native_limits_missing_foreign_and_corrupt_objects_fail() {
            let (_directory, repository, first) = fixture();
            for limits in [
                RecordReadLimits {
                    max_records: 2,
                    ..exact_limits()
                },
                RecordReadLimits {
                    max_total_bytes: 5,
                    ..exact_limits()
                },
                RecordReadLimits {
                    max_value_bytes: 2,
                    ..exact_limits()
                },
            ] {
                assert!(matches!(
                    repository.records(first, limits),
                    Err(Error::Limit(_))
                ));
            }
            assert!(matches!(
                repository.records(ContentId::from_bytes([88; 32]), exact_limits()),
                Err(Error::Missing(_))
            ));
            let mut foreign = repository.revision(first).unwrap();
            foreign.project = ProjectId::from_bytes([2; 16]);
            let foreign = store_revision(&repository, foreign);
            assert!(matches!(
                repository.records(foreign, exact_limits()),
                Err(Error::Integrity(_))
            ));
            let tx = repository.db.begin_write().unwrap();
            let corrupt = [codec::header(codec::BLOB), b"xyz".to_vec()].concat();
            tx.open_table(OBJECTS)
                .unwrap()
                .insert(
                    Repository::blob_id(b"abc").as_bytes().as_slice(),
                    corrupt.as_slice(),
                )
                .unwrap();
            tx.commit().unwrap();
            assert!(matches!(
                repository.records(first, exact_limits()),
                Err(Error::Integrity(_))
            ));
        }
        #[test]
        fn native_stream_uses_one_pinned_transaction_despite_object_deletion() {
            let (_directory, repository, first) = fixture();
            let mut values = Vec::new();
            let report = repository
                .visit_records(first, exact_limits(), |id, bytes| {
                    values.push((id, bytes.to_vec()));
                    if id == key(1) {
                        let tx = repository.db.begin_write()?;
                        tx.open_table(OBJECTS)?
                            .remove(Repository::blob_id(b"abc").as_bytes().as_slice())?;
                        tx.commit()?;
                    }
                    Ok(())
                })
                .unwrap();
            assert_eq!(
                report,
                RecordReadReport {
                    records: 3,
                    bytes: 6,
                    max_depth: Some(1),
                }
            );
            assert_eq!(values[2], (key(3), b"abc".to_vec()));
            assert!(matches!(
                repository.records(first, exact_limits()),
                Err(Error::Missing(_))
            ));
        }
        #[test]
        fn native_large_value_is_rejected_before_callback_and_not_truncated() {
            let (_directory, repository, first) = fixture();
            let tx = repository.db.begin_write().unwrap();
            let mut bytes = codec::header(codec::BLOB);
            bytes.extend(vec![7; 1024]);
            let value = ContentId::hash(&bytes);
            let node = tree::Node {
                key: key(1),
                value,
                left: None,
                right: None,
            }
            .encode();
            let root = ContentId::hash(&node);
            {
                let mut objects = tx.open_table(OBJECTS).unwrap();
                objects
                    .insert(value.as_bytes().as_slice(), bytes.as_slice())
                    .unwrap();
                objects
                    .insert(root.as_bytes().as_slice(), node.as_slice())
                    .unwrap();
            }
            tx.commit().unwrap();
            let mut revision = repository.revision(first).unwrap();
            revision.root = Some(root);
            let revision = store_revision(&repository, revision);
            assert!(matches!(
                repository.visit_records(revision, exact_limits(), |_, _| panic!(
                    "oversize value must not be delivered"
                )),
                Err(Error::Limit(_))
            ));
            let values = repository
                .records(
                    revision,
                    RecordReadLimits {
                        max_records: 1,
                        max_total_bytes: 1024,
                        max_value_bytes: 1024,
                    },
                )
                .unwrap();
            assert_eq!(values, vec![(key(1), vec![7; 1024])]);
            let tx = repository.db.begin_read().unwrap();
            assert!(
                tx.open_table(OBJECTS)
                    .unwrap()
                    .get(value.as_bytes().as_slice())
                    .unwrap()
                    .is_some()
            );
        }
    }
}
