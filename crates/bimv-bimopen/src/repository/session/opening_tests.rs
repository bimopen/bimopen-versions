// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Private opening-owner tests: observations never replace completed native evidence.
use super::*;
use crate::repository::{ValidatedRevision, manifest, manifest_id};
use crate::{NativeSnapshot, reference_index::IndexLimits};
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
};

fn native_rows() -> NativeSnapshot {
    NativeSnapshot {
        records: [
            (RecordKey::Meta("format".into()), b"bimopen".to_vec()),
            (
                RecordKey::Meta("version".into()),
                2u32.to_le_bytes().to_vec(),
            ),
            (RecordKey::Meta("header".into()), vec![0x80]),
            (RecordKey::Meta("extension".into()), vec![0xff, 0xc1]),
            (RecordKey::Element(7), vec![1, 0x81, 0xa2, b'i', b'd', 7]),
            (RecordKey::Type(8), vec![1, 0x81, 0xa2, b'i', b'd', 8]),
        ]
        .into(),
    }
}

// Generic draft writes deliberately permit malformed adapter fixtures. No raw
// storage escape, imported validation report or bypass feature is involved.
fn fixture(
    rows: &NativeSnapshot,
    with_manifest: bool,
) -> (tempfile::TempDir, Repository, ContentId) {
    let directory = tempfile::tempdir().unwrap();
    let repository = Repository::create(
        directory.path().join("repo"),
        ProjectId::from_bytes([181; 16]),
    )
    .unwrap();
    let mut changes: Vec<_> = rows
        .records
        .iter()
        .map(|(key, value)| {
            let (element, value) = encoded(key, value).unwrap();
            Change {
                element,
                expected: None,
                value: Some(value),
            }
        })
        .collect();
    if with_manifest {
        changes.push(Change {
            element: manifest_id(),
            expected: None,
            value: Some(manifest(repository.project())),
        });
    }
    let revision = repository
        .commit(&CommitRequest {
            branch: "main".into(),
            transaction: TransactionId::from_bytes([1; 16]),
            expected_head: None,
            changes,
            message: "Opening evidence fixture".into(),
        })
        .unwrap()
        .revision;
    (directory, repository, revision)
}

fn files(root: &Path) -> BTreeMap<PathBuf, ContentId> {
    fn walk(root: &Path, directory: &Path, result: &mut BTreeMap<PathBuf, ContentId>) {
        for entry in std::fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(root, &path, result);
            } else {
                result.insert(
                    path.strip_prefix(root).unwrap().to_path_buf(),
                    ContentId::hash(&std::fs::read(path).unwrap()),
                );
            }
        }
    }
    let mut result = BTreeMap::new();
    walk(root, root, &mut result);
    result
}

#[derive(Default)]
struct Counts {
    factories: Cell<usize>,
    callbacks: Cell<usize>,
    admitted: Cell<usize>,
    finishes: Cell<usize>,
    drops: Cell<usize>,
}
struct Probe<'a> {
    counts: &'a Counts,
    failure: Option<Error>,
    fail_first: bool,
    during: Option<&'a dyn Fn(usize)>,
    finished: Option<&'a dyn Fn()>,
}
impl<'a> Probe<'a> {
    fn new(counts: &'a Counts) -> Self {
        counts.factories.set(counts.factories.get() + 1);
        Self {
            counts,
            failure: None,
            fail_first: false,
            during: None,
            finished: None,
        }
    }
}
impl Drop for Probe<'_> {
    fn drop(&mut self) {
        self.counts.drops.set(self.counts.drops.get() + 1);
    }
}
impl OpenObserver for Probe<'_> {
    type Output = usize;
    fn observe(&mut self, _: &RecordKey, _: &[u8]) {
        let callbacks = self.counts.callbacks.get() + 1;
        self.counts.callbacks.set(callbacks);
        if let Some(hook) = self.during {
            hook(callbacks);
        }
        if self.failure.is_none() {
            self.counts.admitted.set(self.counts.admitted.get() + 1);
            if self.fail_first {
                self.failure = Some(Error::Invalid("first opening observer failure"));
            }
        }
    }
    fn finish(mut self, validated: &ValidatedRevision) -> Result<Self::Output> {
        self.counts.finishes.set(self.counts.finishes.get() + 1);
        assert_eq!(self.counts.callbacks.get(), validated.counts.records);
        if let Some(hook) = self.finished {
            hook();
        }
        if let Some(error) = self.failure.take() {
            return Err(error);
        }
        Ok(self.counts.callbacks.get())
    }
}
fn failed<T>(result: Result<T>) -> Error {
    match result {
        Ok(_) => panic!("provisional opening owners must not escape"),
        Err(error) => error,
    }
}

#[test]
fn native_completion_outweighs_both_initializer_and_first_observer_errors() {
    for initializer in [true, false] {
        let mut rows = native_rows();
        rows.records.insert(
            RecordKey::Meta("version".into()),
            99u32.to_le_bytes().to_vec(),
        );
        let (directory, repository, revision) = fixture(&rows, true);
        let before = files(directory.path());
        let counts = Counts::default();
        let error = failed(NativeEditSession::open_observed(
            &repository,
            "main".into(),
            revision,
            SessionLimits::default(),
            || Ok(()),
            || {
                let mut observer = Probe::new(&counts);
                if initializer {
                    observer.failure = Some(Error::Limit("opening initializer"));
                } else {
                    observer.fail_first = true;
                }
                observer
            },
        ));
        assert!(matches!(error, Error::UnsupportedVersion(99)), "{error}");
        assert_eq!(
            counts.callbacks.get(),
            rows.records.len(),
            "the whole native walk still finishes"
        );
        assert_eq!(counts.admitted.get(), usize::from(!initializer));
        assert_eq!(
            counts.finishes.get(),
            0,
            "no owner finish after native failure"
        );
        assert_eq!(counts.drops.get(), 1);
        assert_eq!(files(directory.path()), before);
    }
}

#[test]
fn first_observer_error_does_not_hide_missing_manifest_or_allocate_later_facts() {
    let rows = native_rows();
    let (directory, repository, revision) = fixture(&rows, false);
    let before = files(directory.path());
    let counts = Counts::default();
    let error = failed(NativeEditSession::open_observed(
        &repository,
        "main".into(),
        revision,
        SessionLimits::default(),
        || Ok(()),
        || {
            let mut observer = Probe::new(&counts);
            observer.fail_first = true;
            observer
        },
    ));
    assert!(
        matches!(error, Error::Invalid("missing adapter manifest")),
        "{error}"
    );
    assert_eq!(counts.callbacks.get(), rows.records.len());
    assert_eq!(counts.admitted.get(), 1);
    assert_eq!(counts.finishes.get(), 0);
    assert_eq!(counts.drops.get(), 1);
    assert_eq!(files(directory.path()), before);
}

#[test]
fn valid_native_completion_returns_first_deferred_owner_error_and_drops_it() {
    let rows = native_rows();
    let (directory, repository, revision) = fixture(&rows, true);
    let before = files(directory.path());
    for initializer in [true, false] {
        let counts = Counts::default();
        let error = failed(NativeEditSession::open_observed(
            &repository,
            "main".into(),
            revision,
            SessionLimits::default(),
            || Ok(()),
            || {
                let mut observer = Probe::new(&counts);
                if initializer {
                    observer.failure = Some(Error::Limit("opening initializer"));
                } else {
                    observer.fail_first = true;
                }
                observer
            },
        ));
        assert!(matches!(error, Error::Limit("opening initializer")) == initializer);
        if !initializer {
            assert!(matches!(
                error,
                Error::Invalid("first opening observer failure")
            ));
        }
        assert_eq!(counts.callbacks.get(), rows.records.len());
        assert_eq!(counts.finishes.get(), 1);
        assert_eq!(counts.drops.get(), 1);
        assert_eq!(files(directory.path()), before);
    }
}

#[test]
fn real_index_observer_discards_failed_builder_and_preserves_first_error() {
    let mut observer = indexed::IndexOpenObserver::new(IndexLimits::default());
    let wall_without_required_references = [
        1, 0x82, 0xa2, b'i', b'd', 7, 0xa7, b'e', b'l', b'e', b'm', b'e', b'n', b't', 0xa4, b'W',
        b'a', b'l', b'l',
    ];
    observer.observe(&RecordKey::Element(7), &wall_without_required_references);
    assert!(
        observer.builder.is_none(),
        "failed provisional trees must be released"
    );
    let first = observer.failure.as_ref().unwrap().to_string();
    // A later invalid format/reference payload must not replace the first error
    // or resurrect a builder, even though the native walk still calls observe.
    observer.observe(&RecordKey::Element(8), &[0xc1]);
    observer.observe(&RecordKey::Meta("extension".into()), &[0; 32]);
    assert!(observer.builder.is_none());
    assert_eq!(observer.failure.as_ref().unwrap().to_string(), first);
}

#[test]
fn indexed_clean_gate_outweighs_deferred_initialization_without_changing_plain_open() {
    let mut rows = native_rows();
    rows.records.insert(RecordKey::Journal(7), vec![]);
    let (directory, repository, revision) = fixture(&rows, true);
    let before = files(directory.path());
    let error = failed(NativeEditSession::open_observed(
        &repository,
        "main".into(),
        revision,
        SessionLimits::default(),
        || Ok(()),
        || indexed::IndexOpenObserver {
            builder: None,
            failure: Some(Error::Limit("deferred initializer")),
        },
    ));
    assert!(
        matches!(
            error,
            Error::Invalid("native rebase requires clean saved snapshots")
        ),
        "{error}"
    );
    let plain = NativeEditSession::open(
        &repository,
        "main".into(),
        revision,
        SessionLimits::default(),
    )
    .unwrap();
    assert!(!plain.evidence.clean.is_clean());
    assert_eq!(plain.evidence.revision, revision);
    assert_eq!(files(directory.path()), before);
}

#[test]
fn capture_and_midwalk_capability_changes_drop_owner_before_finish() {
    for during_walk in [false, true] {
        let rows = native_rows();
        let (directory, repository, revision) = fixture(&rows, true);
        let counts = Counts::default();
        let upgraded = RefCell::new(None);
        let upgrade = || {
            repository
                .upgrade_merge_dag(bimv_core::MaintenanceLimits::default())
                .unwrap();
            *upgraded.borrow_mut() = Some(files(directory.path()));
        };
        let during = |count| {
            if count == 1 && during_walk {
                upgrade();
            }
        };
        let error = failed(NativeEditSession::open_observed(
            &repository,
            "main".into(),
            revision,
            SessionLimits::default(),
            || {
                if !during_walk {
                    upgrade();
                }
                Ok(())
            },
            || {
                let mut observer = Probe::new(&counts);
                observer.during = Some(&during);
                observer
            },
        ));
        assert!(error.to_string().contains("capability changed"), "{error}");
        assert_eq!(counts.factories.get(), 1);
        assert_eq!(counts.callbacks.get(), rows.records.len());
        assert_eq!(counts.finishes.get(), 0);
        assert_eq!(counts.drops.get(), 1);
        assert_eq!(Some(files(directory.path())), *upgraded.borrow());
    }
}

#[test]
fn final_capability_and_health_checks_run_after_fallible_owner_finish() {
    for remove_witness in [false, true] {
        let rows = native_rows();
        let (directory, repository, revision) = fixture(&rows, true);
        let counts = Counts::default();
        let changed = RefCell::new(None);
        let finish = || {
            if remove_witness {
                std::fs::remove_file(directory.path().join("repo/.bimv-storage/witness.json"))
                    .unwrap();
            } else {
                repository
                    .upgrade_merge_dag(bimv_core::MaintenanceLimits::default())
                    .unwrap();
            }
            *changed.borrow_mut() = Some(files(directory.path()));
        };
        let error = failed(NativeEditSession::open_observed(
            &repository,
            "main".into(),
            revision,
            SessionLimits::default(),
            || Ok(()),
            || {
                let mut observer = Probe::new(&counts);
                observer.finished = Some(&finish);
                observer
            },
        ));
        if remove_witness {
            assert!(matches!(error, Error::Core(_)), "{error}");
        } else {
            assert!(error.to_string().contains("capability changed"), "{error}");
        }
        assert_eq!(counts.finishes.get(), 1);
        assert_eq!(counts.drops.get(), 1);
        assert_eq!(Some(files(directory.path())), *changed.borrow());
    }
}

#[test]
fn early_session_failure_never_initializes_owner() {
    let rows = native_rows();
    let (directory, repository, revision) = fixture(&rows, true);
    let before = files(directory.path());
    let counts = Counts::default();
    let error = failed(NativeEditSession::open_observed(
        &repository,
        "missing".into(),
        revision,
        SessionLimits::default(),
        || panic!("capture hook must not run"),
        || Probe::new(&counts),
    ));
    assert!(matches!(
        error,
        Error::Core(bimv_core::Error::BranchMissing(_))
    ));
    assert_eq!(counts.factories.get(), 0);
    assert_eq!(counts.drops.get(), 0);
    let error = failed(NativeEditSession::open_observed(
        &repository,
        "main".into(),
        revision,
        SessionLimits::default(),
        || Err(Error::Invalid("capture refusal")),
        || Probe::new(&counts),
    ));
    assert!(matches!(error, Error::Invalid("capture refusal")));
    assert_eq!(counts.factories.get(), 0);
    assert_eq!(files(directory.path()), before);
}

#[test]
fn historical_open_publishes_only_exact_complete_private_evidence() {
    let rows = native_rows();
    let (directory, repository, original) = fixture(&rows, true);
    let key = RecordKey::Meta("extension".into());
    let (element, value) = encoded(&key, &[3]).unwrap();
    let (_, old) = encoded(&key, &rows.records[&key]).unwrap();
    let latest = repository
        .commit(&CommitRequest {
            branch: "main".into(),
            transaction: TransactionId::from_bytes([2; 16]),
            expected_head: Some(original),
            changes: vec![Change {
                element,
                expected: Some(Repository::blob_id(&old)),
                value: Some(value),
            }],
            message: "Later immutable head".into(),
        })
        .unwrap()
        .revision;
    let before = files(directory.path());
    let counts = Counts::default();
    let captured = Cell::new(false);
    let (session, observed) = NativeEditSession::open_observed(
        &repository,
        "main".into(),
        original,
        SessionLimits::default(),
        || {
            captured.set(true);
            Ok(())
        },
        || {
            assert!(captured.get());
            Probe::new(&counts)
        },
    )
    .unwrap();
    let validated = validate_snapshot(&repository, original, AdapterLimits::default()).unwrap();
    let report = repository
        .visit_records(
            original,
            read_limits(AdapterLimits::default()).unwrap(),
            |_, _| Ok(()),
        )
        .unwrap();
    assert_eq!(repository.head("main").unwrap(), Some(latest));
    assert_eq!(session.current.project, repository.project());
    assert_eq!(session.current.revision, original);
    assert_eq!(observed, rows.records.len());
    assert_eq!(session.current.records, validated.counts.records);
    assert_eq!(session.current.bytes, validated.counts.bytes);
    assert_eq!(session.current.records + 1, report.records);
    assert_eq!(
        session.evidence,
        RevisionEvidence {
            revision: original,
            root: Some(validated.root),
            depth: DepthEvidence::ObservedExact(report.max_depth.unwrap()),
            clean: validated.counts.clean,
        }
    );
    assert_eq!(session.pending().unwrap(), PendingUsage::default());
    assert_eq!(counts.finishes.get(), 1);
    assert_eq!(counts.drops.get(), 1);
    assert_eq!(files(directory.path()), before);
}

#[test]
fn actual_indexed_and_plain_open_each_use_one_complete_snapshot_walk() {
    let rows = native_rows();
    let (directory, repository, revision) = fixture(&rows, true);
    let before_files = files(directory.path());
    let before = crate::repository::snapshot_walk_count();
    let indexed = indexed::IndexedNativeSession::open(
        &repository,
        "main".into(),
        revision,
        indexed::IndexedSessionLimits::default(),
    )
    .unwrap();
    assert_eq!(crate::repository::snapshot_walk_count() - before, 1);
    assert_eq!(indexed.baseline().revision, revision);
    assert_eq!(indexed.baseline().records, rows.records.len());
    assert_eq!(
        indexed.index().unwrap().summary().source,
        crate::references::ReferenceSource::Revision {
            project: repository.project(),
            revision,
        }
    );
    let before = crate::repository::snapshot_walk_count();
    let plain = NativeEditSession::open(
        &repository,
        "main".into(),
        revision,
        SessionLimits::default(),
    )
    .unwrap();
    assert_eq!(crate::repository::snapshot_walk_count() - before, 1);
    assert_eq!(plain.baseline(), indexed.baseline());
    assert_eq!(files(directory.path()), before_files);
}
