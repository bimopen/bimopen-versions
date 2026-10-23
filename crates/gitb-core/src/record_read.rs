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
    tree::visit_in_order(store, root, limits.max_records, |store, element, value| {
        let bytes = store.get(value)?;
        deliver(&mut report, limits, element, &bytes, &mut visitor)
    })?;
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
mod native {
    use super::*;
    use crate::{
        Repository, Revision,
        repository::{META, OBJECTS},
        tree::Objects,
    };
    use redb::{ReadableDatabase, ReadableTable};

    // Canonical node and revision encodings have fixed bounded structural
    // overhead; revision messages are at most 4096 bytes in every profile.
    const MAX_NODE_BYTES: usize = 118;
    const MAX_REVISION_BYTES: usize = 4338;

    struct ReadObjects<T> {
        table: T,
        max_value_bytes: usize,
    }
    impl<T: ReadableTable<&'static [u8], &'static [u8]>> Objects for ReadObjects<T> {
        fn get(&mut self, id: ContentId) -> Result<Vec<u8>> {
            let guard = self
                .table
                .get(id.as_bytes().as_slice())?
                .ok_or(Error::Missing(id))?;
            let bytes = guard.value();
            if bytes.get(..3) != Some(codec::MAGIC.as_slice()) {
                return Err(Error::Integrity(
                    "unsupported object profile or kind".into(),
                ));
            }
            let limit = match bytes.get(3).copied() {
                Some(codec::BLOB) => self.max_value_bytes.saturating_add(4),
                Some(codec::NODE) => MAX_NODE_BYTES,
                Some(codec::REVISION) => MAX_REVISION_BYTES,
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
            Ok(bytes.to_vec())
        }
        fn put(&mut self, _: &[u8]) -> Result<ContentId> {
            Err(Error::Invalid("read-only record enumeration".into()))
        }
    }

    impl Repository {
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
            let tx = self.db.begin_read()?;
            crate::schema::read_profile(&tx)?;
            let meta = tx.open_table(META)?;
            if meta
                .get("project")?
                .is_none_or(|value| value.value() != self.project.as_bytes())
            {
                return Err(Error::Integrity(
                    "repository project identity changed".into(),
                ));
            }
            let mut store = ReadObjects {
                table: tx.open_table(OBJECTS)?,
                max_value_bytes: limits.max_value_bytes.min(limits.max_total_bytes),
            };
            let revision = Revision::decode(&store.get(revision)?)?;
            if revision.project != self.project {
                return Err(Error::Integrity("foreign project revision".into()));
            }
            let mut report = RecordReadReport::default();
            tree::visit_in_order(
                &mut store,
                revision.root,
                limits.max_records,
                |store, element, id| {
                    let guard = store
                        .table
                        .get(id.as_bytes().as_slice())?
                        .ok_or(Error::Missing(id))?;
                    let bytes = guard.value();
                    // Reject oversized raw values before hashing or allocating;
                    // native streaming borrows the pinned table bytes directly.
                    check_value_size(&report, limits, bytes.len().saturating_sub(4))?;
                    if ContentId::hash(bytes) != id {
                        return Err(Error::Integrity(format!("content hash mismatch: {id}")));
                    }
                    deliver(&mut report, limits, element, bytes, &mut visitor)
                },
            )?;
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
                bytes: 6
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
        use redb::ReadableDatabase;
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
                    bytes: 6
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
