// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Private owner, lease and retained-first boundaries for indexed adoption.
use super::*;
use crate::{
    NativeSnapshot,
    repository::{ImportRequest, encoded, import_snapshot},
};
use bimv_core::{Change, CommitRequest, MaintenanceLimits, ProjectId};
use serde_json::{Value, json};
use std::{cell::Cell, path::PathBuf};

fn tx(n: u8) -> TransactionId {
    TransactionId::from_bytes([n; 16])
}
fn pack(out: &mut Vec<u8>, value: &Value) {
    match value {
        Value::Null => out.push(0xc0),
        Value::Bool(v) => out.push(if *v { 0xc3 } else { 0xc2 }),
        Value::Number(v) => {
            out.push(0xcf);
            out.extend(v.as_u64().unwrap().to_be_bytes());
        }
        Value::String(v) => {
            out.push(0xdb);
            out.extend(u32::try_from(v.len()).unwrap().to_be_bytes());
            out.extend(v.as_bytes());
        }
        Value::Array(v) => {
            out.push(0xdd);
            out.extend(u32::try_from(v.len()).unwrap().to_be_bytes());
            for item in v {
                pack(out, item);
            }
        }
        Value::Object(v) => {
            out.push(0xdf);
            out.extend(u32::try_from(v.len()).unwrap().to_be_bytes());
            for (key, value) in v {
                pack(out, &json!(key));
                pack(out, value);
            }
        }
    }
}
fn raw(value: Value) -> Vec<u8> {
    let mut out = Vec::new();
    pack(&mut out, &value);
    out
}
fn element(id: u64, kind: &str, mut fields: Value) -> Vec<u8> {
    fields["id"] = json!(id);
    fields["element"] = json!(kind);
    let mut out = vec![1];
    pack(&mut out, &fields);
    out
}
fn opening(host: Value) -> Vec<u8> {
    element(8, "Opening", json!({"opening_type":3,"host":host}))
}
struct Fixture {
    repo: Repository,
    initial: ContentId,
    path: PathBuf,
    _directory: tempfile::TempDir,
}
impl Fixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("repo");
        let mut repo = Repository::create(&path, ProjectId::from_bytes([182; 16])).unwrap();
        let snapshot = NativeSnapshot {
            records: [
                (RecordKey::Meta("format".into()), b"bimopen".to_vec()),
                (
                    RecordKey::Meta("version".into()),
                    2u32.to_le_bytes().to_vec(),
                ),
                (
                    RecordKey::Meta("header".into()),
                    raw(json!({"format":"bimopen","version":1,"pinned":[7,7]})),
                ),
                (RecordKey::Meta("extension".into()), vec![1]),
                (RecordKey::Element(1), element(1, "Level", json!({}))),
                (RecordKey::Type(2), element(2, "WallType", json!({}))),
                (RecordKey::Type(3), element(3, "OpeningType", json!({}))),
                (
                    RecordKey::Element(7),
                    element(
                        7,
                        "Wall",
                        json!({"wall_type":2,"base_level":1,"top":{"Height":3}}),
                    ),
                ),
                (
                    RecordKey::Element(9),
                    element(
                        9,
                        "Wall",
                        json!({"wall_type":2,"base_level":1,"top":{"Height":4}}),
                    ),
                ),
                (RecordKey::Element(8), opening(json!(7))),
            ]
            .into(),
        };
        let initial = import_snapshot(
            &mut repo,
            &snapshot,
            &ImportRequest {
                branch: "main".into(),
                transaction: tx(1),
                expected_head: None,
                message: "Indexed comparison fixture".into(),
            },
            crate::AdapterLimits::default(),
        )
        .unwrap()
        .revision
        .unwrap();
        Self {
            repo,
            initial,
            path,
            _directory: directory,
        }
    }
    fn open(&self) -> IndexedNativeSession<'_> {
        self.open_with(IndexedSessionLimits::default())
    }
    fn open_with(&self, limits: IndexedSessionLimits) -> IndexedNativeSession<'_> {
        IndexedNativeSession::open(&self.repo, "main".into(), self.initial, limits).unwrap()
    }
    fn publish(
        &self,
        parent: ContentId,
        transaction: u8,
        replacements: Vec<(RecordKey, Option<Vec<u8>>)>,
    ) -> ContentId {
        let changes = replacements
            .into_iter()
            .map(|(key, replacement)| {
                let (element, _) = encoded(&key, &[]).unwrap();
                let expected = self
                    .repo
                    .value_bounded(parent, element, 1 << 20)
                    .unwrap()
                    .map(|value| Repository::blob_id(&value));
                let value = replacement.map(|value| encoded(&key, &value).unwrap().1);
                Change {
                    element,
                    expected,
                    value,
                }
            })
            .collect();
        self.repo
            .commit(&CommitRequest {
                branch: "main".into(),
                transaction: tx(transaction),
                expected_head: Some(parent),
                changes,
                message: format!("Independent external publication {transaction}"),
            })
            .unwrap()
            .revision
    }
    fn evidence(&self) -> (Vec<u8>, Vec<u8>) {
        let mut backup = Vec::new();
        self.repo
            .write_backup(&mut backup, MaintenanceLimits::default())
            .unwrap();
        (
            backup,
            std::fs::read(self.path.join(".bimv-storage/witness.json")).unwrap(),
        )
    }
}
fn failed<T>(result: Result<T>) -> Error {
    match result {
        Ok(_) => panic!("unqualified operation accepted"),
        Err(error) => error,
    }
}
fn batch(session: &NativeEditSession<'_>, transaction: u8, value: u8) -> NativeBatch {
    let key = RecordKey::Meta("extension".into());
    NativeBatch {
        projection: 1,
        native_version: 2,
        project: session.current.project,
        branch: "main".into(),
        expected_head: session.current.revision,
        transaction: tx(transaction),
        message: format!("Indexed retained-first request {transaction}"),
        changes: vec![super::super::NativeRecordChange {
            expected_record: session
                .read_record(&key, 1024)
                .unwrap()
                .map(|record| record.expected_record),
            key,
            replacement: Some(vec![value]),
        }],
    }
}
fn summary(session: &IndexedNativeSession<'_>) -> Value {
    serde_json::to_value(session.index().unwrap().summary()).unwrap()
}

#[test]
fn foreign_association_refuses_without_consuming_the_correct_owners_patch() {
    let f = Fixture::new();
    let mut first = f.open();
    let mut foreign = f.open();
    let target = f.publish(
        f.initial,
        2,
        vec![(RecordKey::Element(8), Some(opening(json!(9))))],
    );
    let prepared = first
        .prepare_comparison(target, IndexedComparisonLimits::default())
        .unwrap();
    let before = f.evidence();
    let foreign_summary = summary(&foreign);
    let error = failed(foreign.adopt_comparison(&prepared));
    assert!(matches!(error, Error::Invalid(_)));
    assert!(prepared.patch.borrow().is_some());
    assert_eq!(foreign.baseline().revision, f.initial);
    assert_eq!(summary(&foreign), foreign_summary);
    let adopted = first.adopt_comparison(&prepared).unwrap();
    assert_eq!(adopted.target_revision, target);
    assert!(adopted.changed_cursor);
    assert!(prepared.patch.borrow().is_none());
    assert_eq!(
        first.index().unwrap().dependents(9, 0, 4096).unwrap().total,
        1
    );
    assert_eq!(
        first.index().unwrap().dependents(7, 0, 4096).unwrap().total,
        2
    );
    assert_eq!(f.evidence(), before);
}

#[test]
fn wrapper_association_cannot_replace_the_native_comparisons_private_proof() {
    let f = Fixture::new();
    let original = f.open();
    let mut foreign = f.open();
    let target = f.publish(
        f.initial,
        2,
        vec![(RecordKey::Meta("extension".into()), Some(vec![2]))],
    );
    let mut prepared = original
        .prepare_comparison(target, IndexedComparisonLimits::default())
        .unwrap();
    prepared.association = foreign.session.owner.association();
    let before = summary(&foreign);
    let disk = f.evidence();
    assert!(foreign.adopt_comparison(&prepared).is_err());
    assert_eq!(foreign.baseline().revision, f.initial);
    assert_eq!(summary(&foreign), before);
    assert!(prepared.patch.borrow().is_some());
    assert_eq!(f.evidence(), disk);
}

#[test]
fn stale_selected_head_and_consumed_patch_refuse_before_any_cursor_change() {
    let f = Fixture::new();
    let mut session = f.open_with(IndexedSessionLimits {
        session: SessionLimits {
            max_pending_bytes: 256 << 20,
            ..SessionLimits::default()
        },
        ..IndexedSessionLimits::default()
    });
    let first = f.publish(
        f.initial,
        2,
        vec![(RecordKey::Meta("extension".into()), Some(vec![2]))],
    );
    let stale = session
        .prepare_comparison(first, IndexedComparisonLimits::default())
        .unwrap();
    let second = f.publish(
        first,
        3,
        vec![(RecordKey::Meta("extension".into()), Some(vec![3]))],
    );
    let before = summary(&session);
    let disk = f.evidence();
    assert!(matches!(
        failed(session.adopt_comparison(&stale)),
        Error::Core(bimv_core::Error::HeadChanged)
    ));
    assert!(stale.patch.borrow().is_some());
    assert_eq!(summary(&session), before);
    let current = session
        .prepare_comparison(second, IndexedComparisonLimits::default())
        .unwrap();
    let removed = current.patch.borrow_mut().take().unwrap();
    assert!(session.adopt_comparison(&current).is_err());
    assert_eq!(session.baseline().revision, f.initial);
    assert_eq!(summary(&session), before);
    *current.patch.borrow_mut() = Some(removed);
    session.adopt_comparison(&current).unwrap();
    assert_eq!(session.baseline().revision, second);
    assert!(session.adopt_comparison(&stale).is_err());
    assert_eq!(session.baseline().revision, second);
    assert_eq!(f.evidence(), disk);
}

#[test]
fn equal_target_and_equal_tree_new_revision_are_each_one_shot_adoptions() {
    let f = Fixture::new();
    let mut session = f.open();
    let same = session
        .prepare_comparison(f.initial, IndexedComparisonLimits::default())
        .unwrap();
    assert!(same.raw_events().is_empty());
    let report = session.adopt_comparison(&same).unwrap();
    assert!(!report.changed_cursor);
    assert!(same.patch.borrow().is_none());
    assert!(session.adopt_comparison(&same).is_err());
    drop(same);
    let same_tree = f.publish(
        f.initial,
        2,
        vec![(RecordKey::Meta("extension".into()), Some(vec![1]))],
    );
    assert_eq!(
        f.repo.bounded_revision(f.initial).unwrap().root,
        f.repo.bounded_revision(same_tree).unwrap().root
    );
    let prepared = session
        .prepare_comparison(same_tree, IndexedComparisonLimits::default())
        .unwrap();
    assert!(prepared.raw_events().is_empty());
    let before = f.evidence();
    assert!(session.adopt_comparison(&prepared).unwrap().changed_cursor);
    assert_eq!(session.indexed_revision, same_tree);
    assert_eq!(
        session.index().unwrap().summary().source,
        ReferenceSource::Revision {
            project: f.repo.project(),
            revision: same_tree
        }
    );
    assert!(session.adopt_comparison(&prepared).is_err());
    assert_eq!(f.evidence(), before);
}

#[test]
fn comparison_pending_cap_is_exact_and_failed_or_dropped_leases_are_released() {
    let f = Fixture::new();
    let target = f.publish(
        f.initial,
        2,
        vec![(RecordKey::Element(8), Some(opening(json!(9))))],
    );
    let session = f.open();
    let limits = IndexedComparisonLimits::default();
    assert_eq!(limits.comparison.max_staged_bytes, 32 << 20);
    let prepared = session.prepare_comparison(target, limits).unwrap();
    let used = session.pending().unwrap();
    assert!(used.bytes > (96 << 20));
    assert!(used.batches > 0);
    drop(prepared);
    assert_eq!(session.pending().unwrap(), PendingUsage::default());
    let exact = f.open_with(IndexedSessionLimits {
        session: SessionLimits {
            max_pending_bytes: used.bytes,
            ..SessionLimits::default()
        },
        ..IndexedSessionLimits::default()
    });
    let prepared = exact.prepare_comparison(target, limits).unwrap();
    assert_eq!(exact.pending().unwrap().bytes, used.bytes);
    drop(prepared);
    assert_eq!(exact.pending().unwrap(), PendingUsage::default());
    let below = f.open_with(IndexedSessionLimits {
        session: SessionLimits {
            max_pending_bytes: used.bytes - 1,
            ..SessionLimits::default()
        },
        ..IndexedSessionLimits::default()
    });
    let disk = f.evidence();
    assert!(matches!(
        failed(below.prepare_comparison(target, limits)),
        Error::Limit(_)
    ));
    assert_eq!(below.pending().unwrap(), PendingUsage::default());
    assert_eq!(below.baseline().revision, f.initial);
    assert_eq!(f.evidence(), disk);
}

#[test]
fn dirty_saved_target_and_reference_parse_failure_release_every_lease() {
    let f = Fixture::new();
    let session = f.open();
    let initial = summary(&session);
    let dirty = f.publish(f.initial, 2, vec![(RecordKey::Journal(8), Some(vec![]))]);
    let disk = f.evidence();
    assert!(
        session
            .prepare_comparison(dirty, IndexedComparisonLimits::default())
            .is_err()
    );
    assert_eq!(session.pending().unwrap(), PendingUsage::default());
    assert_eq!(summary(&session), initial);
    assert_eq!(f.evidence(), disk);
    let clean = f.publish(dirty, 3, vec![(RecordKey::Journal(8), None)]);
    let malformed = f.publish(
        clean,
        4,
        vec![(
            RecordKey::Element(8),
            Some(opening(json!("not-an-element-id"))),
        )],
    );
    let disk = f.evidence();
    assert!(
        session
            .prepare_comparison(malformed, IndexedComparisonLimits::default())
            .is_err()
    );
    assert_eq!(session.pending().unwrap(), PendingUsage::default());
    assert_eq!(summary(&session), initial);
    assert_eq!(f.evidence(), disk);
    let fixed = f.publish(
        malformed,
        5,
        vec![(RecordKey::Element(8), Some(opening(json!(9))))],
    );
    let prepared = session
        .prepare_comparison(fixed, IndexedComparisonLimits::default())
        .unwrap();
    assert_eq!(prepared.target().revision, fixed);
    drop(prepared);
    assert_eq!(session.pending().unwrap(), PendingUsage::default());
}

#[test]
fn indexed_retained_batch_retry_after_adoption_never_requires_or_rewinds_old_patch() {
    let f = Fixture::new();
    // Keep the original batch lease while staging a separate comparison.
    let mut session = f.open_with(IndexedSessionLimits {
        session: SessionLimits {
            max_pending_bytes: 256 << 20,
            ..SessionLimits::default()
        },
        ..IndexedSessionLimits::default()
    });
    let prepared = session.prepare(batch(&session.session, 2, 2)).unwrap();
    let first = session.commit(&prepared).unwrap();
    assert!(!first.receipt.replayed);
    assert!(prepared.patch.borrow().is_none());
    let target = f.publish(
        first.receipt.revision,
        3,
        vec![(RecordKey::Element(8), Some(opening(json!(9))))],
    );
    let comparison = session
        .prepare_comparison(target, IndexedComparisonLimits::default())
        .unwrap();
    session.adopt_comparison(&comparison).unwrap();
    let current = session.baseline();
    let graph = summary(&session);
    let disk = f.evidence();
    let retry = session.commit(&prepared).unwrap();
    assert!(retry.receipt.replayed);
    assert_eq!(retry.receipt.revision, first.receipt.revision);
    assert_eq!(retry.session_revision, target);
    assert_eq!(session.baseline(), current);
    assert_eq!(summary(&session), graph);
    assert_eq!(f.evidence(), disk);
    drop(comparison);
    drop(prepared);
    assert_eq!(session.pending().unwrap(), PendingUsage::default());
}

#[test]
fn fresh_callback_runs_before_writer_but_never_before_exact_retained_retry() {
    let f = Fixture::new();
    let mut session =
        NativeEditSession::open(&f.repo, "main".into(), f.initial, SessionLimits::default())
            .unwrap();
    let prepared = session.prepare(batch(&session, 2, 2)).unwrap();
    let calls = Cell::new(0);
    let before = f.evidence();
    let error = failed(session.commit_observed(&prepared, || {
        calls.set(calls.get() + 1);
        Err(Error::Invalid("fresh observer refusal"))
    }));
    assert!(matches!(error, Error::Invalid("fresh observer refusal")));
    assert_eq!(calls.get(), 1);
    assert_eq!(f.evidence(), before);
    let retained = f
        .repo
        .commit_in_local_draft_capabilities(&prepared.request, session.owner.capabilities())
        .unwrap();
    let before = f.evidence();
    let retry = session
        .commit_observed(&prepared, || {
            calls.set(calls.get() + 1);
            Err(Error::Invalid("must not run on retained retry"))
        })
        .unwrap();
    assert_eq!(calls.get(), 1);
    assert!(retry.receipt.replayed);
    assert_eq!(retry.receipt.revision, retained.revision);
    assert_eq!(session.current.revision, f.initial);
    assert_eq!(f.evidence(), before);
}

#[test]
fn foreign_batch_proof_refuses_before_fresh_callback_or_retained_lookup() {
    let f = Fixture::new();
    let first =
        NativeEditSession::open(&f.repo, "main".into(), f.initial, SessionLimits::default())
            .unwrap();
    let mut foreign =
        NativeEditSession::open(&f.repo, "main".into(), f.initial, SessionLimits::default())
            .unwrap();
    let prepared = first.prepare(batch(&first, 2, 2)).unwrap();
    f.repo
        .commit_in_local_draft_capabilities(&prepared.request, first.owner.capabilities())
        .unwrap();
    let calls = Cell::new(0);
    let disk = f.evidence();
    assert!(
        foreign
            .commit_observed(&prepared, || {
                calls.set(calls.get() + 1);
                Ok(())
            })
            .is_err()
    );
    assert_eq!(calls.get(), 0);
    assert_eq!(foreign.current.revision, f.initial);
    assert_eq!(f.evidence(), disk);
}
