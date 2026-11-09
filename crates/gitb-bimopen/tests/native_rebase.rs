// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
#![cfg(all(feature = "native", not(target_family = "wasm")))]
//! Native record replay must match complete three-way oracles without claiming semantics.
use gitb_bimopen::{
    AdapterLimits, NativeSnapshot, RecordKey,
    merge::{
        ConflictKind, MergeKey, MergeResolution, ResolutionChoice, apply_resolutions,
        plan_three_way,
    },
    native,
    rebase::{
        NATIVE_REBASE_ADAPTER_PROFILE, NativeRebaseDisposition, NativeRebaseLimits,
        NativeRebaseSession,
    },
    repository::{ImportRequest, import_snapshot, load_snapshot},
    workflow::history::inspect_rebase_at,
};
use gitb_core::{
    Change, CommitRequest, ContentId, ElementId, MaintenanceLimits, RebaseOperationId, Repository,
    TransactionId,
    rebase_data::{self, RebaseDecision, RebaseMode, RebasePhase, RebasePlan},
    ref_event::RefOnto,
    revision_graph::GraphLimits,
};
use std::{fs, path::PathBuf};

const HIGH: u64 = u64::MAX - 5;
fn tx(n: u128) -> TransactionId {
    TransactionId::from_bytes(n.to_be_bytes())
}
fn element(id: u64, marker: u8) -> Vec<u8> {
    assert!(marker < 128);
    let mut bytes = vec![1, 0x84, 0xa2, b'i', b'd', 0xcf];
    bytes.extend(id.to_be_bytes());
    bytes.extend([
        0xa7, b'e', b'l', b'e', b'm', b'e', b'n', b't', 0xa4, b'W', b'a', b'l', b'l', 0xa1, b'x',
        marker,
    ]);
    bytes.extend([0xa1, b'u', 0xc4, 3, 0, 255, 0xc1]);
    bytes
}
fn header(marker: u8) -> Vec<u8> {
    vec![0x81, 0xa1, b'x', marker]
}
fn base() -> NativeSnapshot {
    NativeSnapshot {
        records: [
            (RecordKey::Meta("format".into()), b"bimopen".to_vec()),
            (
                RecordKey::Meta("version".into()),
                2u32.to_le_bytes().to_vec(),
            ),
            (RecordKey::Meta("header".into()), header(0)),
            (RecordKey::Meta("unknown-λ".into()), vec![0, 255, 0xc1]),
            (RecordKey::Element(7), element(7, 0)),
            (RecordKey::Element(13), element(13, 0)),
            (RecordKey::Type(HIGH), element(HIGH, 0)),
            (RecordKey::View(9), element(9, 0)),
            (RecordKey::Blob(vec![255, 0, 128]), vec![0xc1, 255, 0]),
            (RecordKey::Family(8), Vec::new()),
        ]
        .into(),
    }
}
fn imported(
    repo: &mut Repository,
    snapshot: &NativeSnapshot,
    branch: &str,
    head: Option<ContentId>,
    n: u128,
) -> ContentId {
    import_snapshot(
        repo,
        snapshot,
        &ImportRequest {
            branch: branch.into(),
            transaction: tx(n),
            expected_head: head,
            message: format!("Native rebase source {n}"),
        },
        AdapterLimits::default(),
    )
    .unwrap()
    .revision
    .unwrap()
}
struct Fixture {
    repository: Repository,
    path: PathBuf,
    base: NativeSnapshot,
    originals: Vec<NativeSnapshot>,
    onto: NativeSnapshot,
    plan: RebasePlan,
    genesis: ContentId,
    // Native handles close before removing their directory, including on Windows.
    directory: tempfile::TempDir,
}
impl Fixture {
    fn new(base: NativeSnapshot, originals: Vec<NativeSnapshot>, onto: NativeSnapshot) -> Self {
        let parent = std::env::var_os("TMPDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.local/tmp"));
        fs::create_dir_all(&parent).unwrap();
        let mut builder = tempfile::Builder::new();
        builder.prefix("native-rebase-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(fs::Permissions::from_mode(0o700));
        }
        let directory = builder.tempdir_in(parent).unwrap();
        let path = directory.path().join("repository");
        let mut repository =
            Repository::create(&path, gitb_core::ProjectId::from_bytes([126; 16])).unwrap();
        let boundary = imported(&mut repository, &base, "main", None, 1);
        repository
            .create_branch("upstream", Some(boundary))
            .unwrap();
        let mut head = boundary;
        let mut sources = Vec::new();
        for (index, snapshot) in originals.iter().enumerate() {
            let next = imported(
                &mut repository,
                snapshot,
                "main",
                Some(head),
                index as u128 + 2,
            );
            assert_ne!(
                next, head,
                "source fixture requires a real original transition"
            );
            sources.push(next);
            head = next;
        }
        let onto_id = imported(&mut repository, &onto, "upstream", Some(boundary), 8);
        repository
            .upgrade_merge_dag(MaintenanceLimits::default())
            .unwrap();
        repository
            .upgrade_ref_events(MaintenanceLimits::default())
            .unwrap();
        let project = repository.project();
        let operation = RebaseOperationId::from_bytes([127; 16]);
        let plan = RebasePlan {
            project,
            operation,
            adapter_profile: NATIVE_REBASE_ADAPTER_PROFILE,
            native_codec: 2,
            projection: 1,
            replay_mode: RebaseMode::LinearSource,
            source: "main".into(),
            original_tip: head,
            boundary,
            onto: RefOnto::ObservedHead {
                branch: "upstream".into(),
                revision: onto_id,
            },
            candidate: "candidate".into(),
            archive: "archive".into(),
            workspace: "workspace".into(),
            selected_range_commitment: rebase_data::range_commitment(
                project, operation, boundary, &sources,
            )
            .unwrap(),
            sources,
        };
        let genesis = {
            let prepared = repository
                .prepare_rebase_start(&plan, MaintenanceLimits::default())
                .unwrap();
            repository.start_rebase(&prepared, tx(10)).unwrap().revision
        };
        Self {
            repository,
            path,
            base,
            originals,
            onto,
            plan,
            genesis,
            directory,
        }
    }
    fn simple() -> Self {
        let base = base();
        let mut original = base.clone();
        let mut onto = base.clone();
        original
            .records
            .insert(RecordKey::Element(7), element(7, 1));
        onto.records.insert(RecordKey::Element(7), element(7, 2));
        Self::new(base, vec![original], onto)
    }
    fn snapshot(&self, revision: ContentId) -> NativeSnapshot {
        load_snapshot(&self.repository, revision, AdapterLimits::default()).unwrap()
    }
    fn unchanged(&self) -> (Vec<u8>, Vec<u8>) {
        let mut backup = Vec::new();
        self.repository
            .write_backup(&mut backup, MaintenanceLimits::default())
            .unwrap();
        (
            backup,
            fs::read(self.path.join(".gitb-storage/witness.json")).unwrap(),
        )
    }
}
fn choices(
    plan: &gitb_bimopen::delta_merge::DeltaMergePlan,
    choice: ResolutionChoice,
) -> Vec<MergeResolution> {
    plan.conflicts
        .iter()
        .map(|conflict| MergeResolution {
            conflict: conflict.id,
            choice,
        })
        .collect()
}
fn full_oracle(
    base: &NativeSnapshot,
    mapped: &NativeSnapshot,
    original: &NativeSnapshot,
    choice: ResolutionChoice,
) -> NativeSnapshot {
    let plan = plan_three_way(base, mapped, original, AdapterLimits::default()).unwrap();
    let choices: Vec<_> = plan
        .conflicts
        .iter()
        .map(|conflict| MergeResolution {
            conflict: conflict.id,
            choice,
        })
        .collect();
    apply_resolutions(base, mapped, original, &choices, AdapterLimits::default()).unwrap()
}
fn assert_plan(
    actual: &gitb_bimopen::delta_merge::DeltaMergePlan,
    base: &NativeSnapshot,
    mapped: &NativeSnapshot,
    original: &NativeSnapshot,
) {
    let full = plan_three_way(base, mapped, original, AdapterLimits::default()).unwrap();
    assert!(!actual.semantically_validated);
    assert_eq!(actual.conflicts.len(), full.conflicts.len());
    assert_eq!(actual.automatic_changes, full.automatic_changes);
    for conflict in &actual.conflicts {
        let old = full
            .conflicts
            .iter()
            .find(|old| old.key == conflict.key)
            .unwrap();
        assert_eq!(
            (
                conflict.kind,
                &conflict.base,
                &conflict.ours,
                &conflict.theirs
            ),
            (old.kind, &old.base, &old.ours, &old.theirs)
        );
    }
}
#[test]
fn two_originals_replay_against_divergent_mapped_lineage_and_full_native_oracle() {
    let base = base();
    let mut first = base.clone();
    let mut onto = base.clone();
    first.records.insert(RecordKey::Element(7), element(7, 1));
    first.records.remove(&RecordKey::Element(13));
    first.records.insert(RecordKey::Element(20), element(20, 1));
    first.records.remove(&RecordKey::Type(HIGH));
    first
        .records
        .insert(RecordKey::View(HIGH), element(HIGH, 1));
    first
        .records
        .insert(RecordKey::Meta("header".into()), header(1));
    first
        .records
        .insert(RecordKey::Meta("unknown-λ".into()), Vec::new());
    first
        .records
        .insert(RecordKey::Blob(vec![255, 0, 128]), Vec::new());
    let mut second = first.clone();
    second.records.insert(RecordKey::Element(7), element(7, 3));
    second.records.remove(&RecordKey::View(9));
    second.records.remove(&RecordKey::View(HIGH));
    second
        .records
        .insert(RecordKey::Element(HIGH), element(HIGH, 3));
    second
        .records
        .insert(RecordKey::Element(21), element(21, 3));
    onto.records.insert(RecordKey::Element(7), element(7, 2));
    onto.records.insert(RecordKey::Type(HIGH), element(HIGH, 2));
    onto.records.insert(RecordKey::Element(30), element(30, 2));
    onto.records
        .insert(RecordKey::Meta("header".into()), header(2));
    onto.records.insert(RecordKey::Family(8), vec![255, 0xc1]);
    let f = Fixture::new(base, vec![first, second], onto);
    let mut session = NativeRebaseSession::open(
        &f.repository,
        f.genesis,
        f.genesis,
        NativeRebaseLimits::default(),
    )
    .unwrap();
    let mut checkpoint = f.genesis;
    let mut mapped = f.onto.clone();
    let mut mapped_id = f.plan.onto_revision();
    for index in 0..2 {
        let prepared = session.prepare_step(checkpoint).unwrap();
        let old_base = if index == 0 {
            &f.base
        } else {
            &f.originals[index - 1]
        };
        assert_plan(prepared.plan(), old_base, &mapped, &f.originals[index]);
        assert_eq!(prepared.context().original, f.plan.sources[index]);
        if index == 1 {
            assert!(
                !f.repository
                    .is_ancestor(f.plan.sources[0], mapped_id, GraphLimits::default())
                    .unwrap()
                    .value
            );
        }
        let expected = full_oracle(
            old_base,
            &mapped,
            &f.originals[index],
            ResolutionChoice::Theirs,
        );
        let selected = choices(prepared.plan(), ResolutionChoice::Theirs);
        let decision = session
            .record_decision(&prepared, &selected, tx(20 + index as u128))
            .unwrap();
        drop(prepared);
        let outcome = session
            .complete_step(
                decision.revision,
                tx(30 + index as u128 * 2),
                tx(31 + index as u128 * 2),
                format!("Explicit record replay step {index}"),
                true,
            )
            .unwrap();
        assert_eq!(outcome.disposition, NativeRebaseDisposition::Applied);
        assert!(!outcome.semantically_validated);
        let receipt = outcome.model.as_ref().unwrap();
        assert!(!receipt.replayed);
        assert_eq!(
            f.repository
                .bounded_revision(receipt.revision)
                .unwrap()
                .parent,
            Some(mapped_id)
        );
        assert_eq!(f.snapshot(receipt.revision), expected);
        assert_eq!(outcome.checkpoint, outcome.completion.revision);
        mapped_id = receipt.revision;
        mapped = expected;
        checkpoint = outcome.checkpoint;
        assert_eq!(session.pending().unwrap().batches, 0);
    }
    assert_eq!(
        f.repository.head("main").unwrap(),
        Some(f.plan.original_tip)
    );
    assert_eq!(
        f.repository.head("archive").unwrap(),
        Some(f.plan.original_tip)
    );
    assert_eq!(f.repository.head("candidate").unwrap(), Some(mapped_id));
    let ready = f
        .repository
        .prepare_rebase_workspace(f.genesis, checkpoint, MaintenanceLimits::default())
        .unwrap();
    assert_eq!(ready.state().phase, RebasePhase::Ready);
    assert_eq!(ready.state().mapped_tip, mapped_id);
    assert_eq!(f.snapshot(f.plan.boundary), f.base);
    for (id, expected) in f.plan.sources.iter().zip(&f.originals) {
        assert_eq!(f.snapshot(*id), *expected);
    }
    let exported = f.directory.path().join("replayed.bimopen");
    native::write_new(&mapped, &exported, AdapterLimits::default()).unwrap();
    assert_eq!(
        native::read_exported_copy(&exported, AdapterLimits::default()).unwrap(),
        mapped
    );
    f.repository.verify(MaintenanceLimits::default()).unwrap();
}
#[test]
fn all_whole_record_choices_match_full_oracle_and_only_real_empty_delta_skips() {
    for choice in [
        ResolutionChoice::Base,
        ResolutionChoice::Ours,
        ResolutionChoice::Theirs,
        ResolutionChoice::Delete,
    ] {
        let f = Fixture::simple();
        let mut session = NativeRebaseSession::open(
            &f.repository,
            f.genesis,
            f.genesis,
            NativeRebaseLimits::default(),
        )
        .unwrap();
        let prepared = session.prepare_step(f.genesis).unwrap();
        assert_eq!(prepared.plan().conflicts.len(), 1);
        assert_eq!(prepared.plan().conflicts[0].key, MergeKey::Element(7));
        let expected = full_oracle(&f.base, &f.onto, &f.originals[0], choice);
        let decision = session
            .record_decision(&prepared, &choices(prepared.plan(), choice), tx(20))
            .unwrap();
        drop(prepared);
        let before = f.unchanged();
        assert!(
            session
                .complete_step(
                    decision.revision,
                    tx(30),
                    tx(31),
                    "Explicit structural replay".into(),
                    false
                )
                .is_err()
        );
        assert_eq!(f.unchanged(), before);
        let counts = f.repository.verify(MaintenanceLimits::default()).unwrap();
        let outcome = session
            .complete_step(
                decision.revision,
                tx(30),
                tx(31),
                "Explicit structural replay".into(),
                true,
            )
            .unwrap();
        assert!(!outcome.semantically_validated);
        let after = f.repository.verify(MaintenanceLimits::default()).unwrap();
        if choice == ResolutionChoice::Ours {
            assert_eq!(outcome.disposition, NativeRebaseDisposition::Skipped);
            assert!(outcome.model.is_none());
            assert_eq!(
                f.repository.head("candidate").unwrap(),
                Some(f.plan.onto_revision())
            );
            assert_eq!(after.revisions, counts.revisions + 1);
            assert_eq!(after.transactions, counts.transactions + 1);
        } else {
            assert_eq!(outcome.disposition, NativeRebaseDisposition::Applied);
            assert_eq!(after.revisions, counts.revisions + 2);
        }
        let revision = outcome
            .model
            .as_ref()
            .map_or(f.plan.onto_revision(), |r| r.revision);
        assert_eq!(f.snapshot(revision), expected);
        let before_retry = f.unchanged();
        let retry = session
            .complete_step(
                decision.revision,
                tx(30),
                tx(31),
                "Explicit structural replay".into(),
                true,
            )
            .unwrap();
        assert!(retry.completion.replayed);
        assert_eq!(retry.checkpoint, outcome.checkpoint);
        assert_eq!(retry.disposition, outcome.disposition);
        assert_eq!(f.unchanged(), before_retry);
    }
}
#[test]
fn identical_concurrent_native_add_requires_explicit_choice_then_records_skip() {
    let base = base();
    let mut original = base.clone();
    let mut onto = base.clone();
    original
        .records
        .insert(RecordKey::Element(21), element(21, 1));
    onto.records.insert(RecordKey::Element(21), element(21, 1));
    let f = Fixture::new(base, vec![original], onto);
    let mut session = NativeRebaseSession::open(
        &f.repository,
        f.genesis,
        f.genesis,
        NativeRebaseLimits::default(),
    )
    .unwrap();
    let prepared = session.prepare_step(f.genesis).unwrap();
    assert_eq!(prepared.plan().conflicts.len(), 1);
    assert_eq!(
        prepared.plan().conflicts[0].kind,
        ConflictKind::ConcurrentAdd
    );
    assert!(session.retained_choices(&prepared).unwrap().is_none());
    let partial = session.record_decision(&prepared, &[], tx(20)).unwrap();
    let after_partial = f.unchanged();
    assert!(
        session
            .complete_step(
                partial.revision,
                tx(30),
                tx(31),
                "Unresolved equal add".into(),
                true
            )
            .is_err()
    );
    assert_eq!(f.unchanged(), after_partial);
    drop(prepared);
    let prepared = session.prepare_step(partial.revision).unwrap();
    let retained = session.retained_choices(&prepared).unwrap().unwrap();
    assert!(retained.resolutions().is_empty());
    drop(retained);
    let selected = choices(prepared.plan(), ResolutionChoice::Theirs);
    let decision = session
        .record_decision(&prepared, &selected, tx(21))
        .unwrap();
    drop(prepared);
    let prepared = session.prepare_step(decision.revision).unwrap();
    let retained = session.retained_choices(&prepared).unwrap().unwrap();
    assert_eq!(retained.resolutions(), selected);
    drop(retained);
    drop(prepared);
    let outcome = session
        .complete_step(
            decision.revision,
            tx(30),
            tx(31),
            "Identical resolved records".into(),
            true,
        )
        .unwrap();
    assert_eq!(outcome.disposition, NativeRebaseDisposition::Skipped);
    assert!(outcome.model.is_none());
    assert_eq!(f.snapshot(f.plan.onto_revision()), f.onto);
}
#[test]
fn any_dirty_endpoint_or_hidden_unchanged_journal_refuses_without_mutation() {
    for journal_header in [false, true] {
        for position in 0..4 {
            let mut base = base();
            let mut original = base.clone();
            let mut onto = base.clone();
            original
                .records
                .insert(RecordKey::Element(7), element(7, 1));
            onto.records.insert(RecordKey::Element(7), element(7, 2));
            for (index, snapshot) in [&mut base, &mut onto, &mut original]
                .into_iter()
                .enumerate()
            {
                if position == 3 || position == index {
                    let key = if journal_header {
                        RecordKey::Meta("journal_header".into())
                    } else {
                        RecordKey::Journal(7)
                    };
                    snapshot.records.insert(
                        key,
                        if journal_header {
                            vec![0x80]
                        } else {
                            Vec::new()
                        },
                    );
                }
            }
            let f = Fixture::new(base, vec![original], onto);
            let before = f.unchanged();
            match NativeRebaseSession::open(
                &f.repository,
                f.genesis,
                f.genesis,
                NativeRebaseLimits::default(),
            ) {
                Err(_) => {}
                Ok(session) => {
                    assert!(session.prepare_step(f.genesis).is_err());
                }
            }
            assert_eq!(f.unchanged(), before);
        }
    }
}
#[test]
fn opaque_generic_decision_is_not_native_replay_evidence() {
    let f = Fixture::simple();
    let chosen = {
        let prepared = f
            .repository
            .prepare_rebase_workspace(f.genesis, f.genesis, MaintenanceLimits::default())
            .unwrap();
        let decision = RebaseDecision {
            context: prepared
                .step_context(ContentId::hash(b"opaque generic content"))
                .unwrap(),
            decision_profile: 1,
            payload: b"not a canonical native resolution set".to_vec(),
        };
        f.repository
            .record_rebase_decision(&prepared, &decision, tx(20))
            .unwrap()
            .revision
    };
    let before = f.unchanged();
    assert!(matches!(
        inspect_rebase_at(
            &f.repository,
            f.genesis,
            chosen,
            MaintenanceLimits::default(),
            1
        ),
        Err(gitb_bimopen::Error::Invalid(
            "truncated native rebase decision"
        ))
    ));
    match NativeRebaseSession::open(
        &f.repository,
        f.genesis,
        chosen,
        NativeRebaseLimits::default(),
    ) {
        Err(_) => {}
        Ok(mut session) => assert!(
            session
                .complete_step(
                    chosen,
                    tx(30),
                    tx(31),
                    "Refuse opaque authority".into(),
                    true
                )
                .is_err()
        ),
    }
    assert_eq!(f.unchanged(), before);
}
#[test]
fn low_preview_decision_and_pending_caps_refuse_with_no_persistent_effects() {
    let f = Fixture::simple();
    let mut configurations = Vec::new();
    let mut preview = NativeRebaseLimits::default();
    preview.preview.max_logical_keys = 0;
    configurations.push(preview);
    let mut pending = NativeRebaseLimits::default();
    pending.session.max_pending_batches = 0;
    configurations.push(pending);
    let mut pending = NativeRebaseLimits::default();
    pending.session.max_pending_bytes = 0;
    configurations.push(pending);
    for limits in configurations {
        let before = f.unchanged();
        match NativeRebaseSession::open(&f.repository, f.genesis, f.genesis, limits) {
            Err(_) => {}
            Ok(session) => {
                assert!(session.prepare_step(f.genesis).is_err());
                assert_eq!(session.pending().unwrap().batches, 0);
            }
        }
        assert_eq!(f.unchanged(), before);
    }
    for choice_cap in [true, false] {
        let mut limits = NativeRebaseLimits::default();
        if choice_cap {
            limits.max_decision_choices = 0;
        } else {
            limits.max_decision_bytes = 0;
        }
        let session =
            NativeRebaseSession::open(&f.repository, f.genesis, f.genesis, limits).unwrap();
        let prepared = session.prepare_step(f.genesis).unwrap();
        let before = f.unchanged();
        assert!(
            session
                .record_decision(
                    &prepared,
                    &choices(prepared.plan(), ResolutionChoice::Theirs),
                    tx(20)
                )
                .is_err()
        );
        drop(prepared);
        assert_eq!(session.pending().unwrap().batches, 0);
        assert_eq!(f.unchanged(), before);
    }
}

// Independently encode one valid opaque native metadata addition through the
// public generic core API, allowing a live external writer to move a head.
fn advance_metadata(f: &Fixture, branch: &str, transaction: u128) -> ContentId {
    let mut key = vec![0];
    key.extend(format!("later-{branch}").as_bytes());
    let mut identity = b"gitb/bimopen-record-id/v1\0".to_vec();
    identity.extend(&key);
    let digest = ContentId::hash(&identity);
    let identifier = ElementId::from_bytes(digest.as_bytes()[..16].try_into().unwrap());
    let mut encoded = b"gbbr\x01".to_vec();
    encoded.extend(u32::try_from(key.len()).unwrap().to_be_bytes());
    encoded.extend(key);
    encoded.extend([0, 255, 128]);
    f.repository
        .commit(&CommitRequest {
            branch: branch.into(),
            transaction: tx(transaction),
            expected_head: f.repository.head(branch).unwrap(),
            changes: vec![Change {
                element: identifier,
                expected: None,
                value: Some(encoded),
            }],
            message: "Independent valid native metadata publication".into(),
        })
        .unwrap()
        .revision
}
#[test]
fn stale_candidate_refuses_and_historical_native_retries_preserve_later_heads_and_cursor() {
    {
        let f = Fixture::simple();
        let mut session = NativeRebaseSession::open(
            &f.repository,
            f.genesis,
            f.genesis,
            NativeRebaseLimits::default(),
        )
        .unwrap();
        let prepared = session.prepare_step(f.genesis).unwrap();
        let decision = session
            .record_decision(
                &prepared,
                &choices(prepared.plan(), ResolutionChoice::Theirs),
                tx(20),
            )
            .unwrap();
        drop(prepared);
        advance_metadata(&f, "candidate", 50);
        let before = f.unchanged();
        let baseline = session.baseline();
        assert!(
            session
                .complete_step(
                    decision.revision,
                    tx(30),
                    tx(31),
                    "Stale candidate replay".into(),
                    true
                )
                .is_err()
        );
        assert_eq!(session.baseline(), baseline);
        assert_eq!(f.unchanged(), before);
    }
    let f = Fixture::simple();
    let mut historical = NativeRebaseSession::open(
        &f.repository,
        f.genesis,
        f.genesis,
        NativeRebaseLimits::default(),
    )
    .unwrap();
    let prepared = historical.prepare_step(f.genesis).unwrap();
    let decision = historical
        .record_decision(
            &prepared,
            &choices(prepared.plan(), ResolutionChoice::Theirs),
            tx(20),
        )
        .unwrap();
    drop(prepared);
    let original = historical
        .complete_step(
            decision.revision,
            tx(30),
            tx(31),
            "Historical native replay".into(),
            true,
        )
        .unwrap();
    assert_eq!(original.disposition, NativeRebaseDisposition::Applied);
    for (index, branch) in ["main", "candidate", "archive", "upstream"]
        .into_iter()
        .enumerate()
    {
        advance_metadata(&f, branch, 60 + index as u128);
    }
    let ready = f
        .repository
        .prepare_rebase_workspace(f.genesis, original.checkpoint, MaintenanceLimits::default())
        .unwrap();
    let cancelled = f.repository.cancel_rebase(&ready, tx(70)).unwrap();
    drop(ready);
    let prepared = historical.prepare_step(f.genesis).unwrap();
    let selected = choices(prepared.plan(), ResolutionChoice::Theirs);
    let before = f.unchanged();
    let baseline = historical.baseline();
    let decision_retry = historical
        .record_decision(&prepared, &selected, tx(20))
        .unwrap();
    drop(prepared);
    assert!(decision_retry.replayed);
    assert_eq!(decision_retry.revision, decision.revision);
    let retry = historical
        .complete_step(
            decision.revision,
            tx(30),
            tx(31),
            "Historical native replay".into(),
            true,
        )
        .unwrap();
    assert!(retry.completion.replayed && retry.model.as_ref().unwrap().replayed);
    assert_eq!(
        retry.model.as_ref().unwrap().revision,
        original.model.as_ref().unwrap().revision
    );
    assert_eq!(retry.checkpoint, original.checkpoint);
    assert_eq!(historical.baseline(), baseline);
    assert_eq!(historical.pending().unwrap().batches, 0);
    assert_eq!(
        f.repository.head("workspace").unwrap(),
        Some(cancelled.revision)
    );
    assert_eq!(f.unchanged(), before);
    f.repository.verify(MaintenanceLimits::default()).unwrap();
}

#[test]
fn prepared_steps_belong_to_the_exact_facade_even_for_identical_public_context() {
    let f = Fixture::simple();
    let first = NativeRebaseSession::open(
        &f.repository,
        f.genesis,
        f.genesis,
        NativeRebaseLimits::default(),
    )
    .unwrap();
    let second = NativeRebaseSession::open(
        &f.repository,
        f.genesis,
        f.genesis,
        NativeRebaseLimits::default(),
    )
    .unwrap();
    let prepared = first.prepare_step(f.genesis).unwrap();
    let selected = choices(prepared.plan(), ResolutionChoice::Theirs);
    let before = f.unchanged();
    assert!(
        second
            .record_decision(&prepared, &selected, tx(20))
            .is_err()
    );
    assert!(second.retained_choices(&prepared).is_err());
    assert_eq!(f.unchanged(), before);
    let saved = first.record_decision(&prepared, &selected, tx(20)).unwrap();
    assert!(!saved.replayed);
}

#[test]
fn generic_core_plan_with_unsupported_native_tuple_cannot_open_a_native_facade() {
    let f = Fixture::simple();
    for variant in 0..3u8 {
        let mut plan = f.plan.clone();
        plan.operation = RebaseOperationId::from_bytes([140 + variant; 16]);
        plan.candidate = format!("candidate-{variant}");
        plan.archive = format!("archive-{variant}");
        plan.workspace = format!("workspace-{variant}");
        match variant {
            0 => plan.adapter_profile = 99,
            1 => plan.native_codec = 3,
            _ => plan.projection = 2,
        }
        plan.selected_range_commitment = rebase_data::range_commitment(
            plan.project,
            plan.operation,
            plan.boundary,
            &plan.sources,
        )
        .unwrap();
        let prepared = f
            .repository
            .prepare_rebase_start(&plan, MaintenanceLimits::default())
            .unwrap();
        let genesis = f
            .repository
            .start_rebase(&prepared, tx(100 + u128::from(variant)))
            .unwrap()
            .revision;
        drop(prepared);
        let before = f.unchanged();
        assert!(
            NativeRebaseSession::open(
                &f.repository,
                genesis,
                genesis,
                NativeRebaseLimits::default()
            )
            .is_err()
        );
        assert!(matches!(
            inspect_rebase_at(
                &f.repository,
                genesis,
                genesis,
                MaintenanceLimits::default(),
                1
            ),
            Err(gitb_bimopen::Error::Invalid(
                "unsupported native rebase profile"
            ))
        ));
        assert_eq!(f.unchanged(), before);
    }
}

#[test]
fn live_full_profile_change_retires_each_old_native_facade_entrypoint() {
    // Each operation encounters the upgrade as its first subsequent call.
    for operation in 0..4 {
        let f = Fixture::simple();
        let mut session = NativeRebaseSession::open(
            &f.repository,
            f.genesis,
            f.genesis,
            NativeRebaseLimits::default(),
        )
        .unwrap();
        let prepared = session.prepare_step(f.genesis).unwrap();
        let selected = choices(prepared.plan(), ResolutionChoice::Theirs);
        let decision = session
            .record_decision(&prepared, &selected, tx(20))
            .unwrap();
        let baseline = session.baseline();
        f.repository.enable_authority_journal().unwrap();
        assert!(f.repository.supports_ref_events().unwrap());
        let before = f.unchanged();
        let rejected = match operation {
            0 => session.prepare_step(f.genesis).is_err(),
            1 => session
                .record_decision(&prepared, &selected, tx(20))
                .is_err(),
            2 => session
                .complete_step(
                    decision.revision,
                    tx(30),
                    tx(31),
                    "Retired native replay".into(),
                    true,
                )
                .is_err(),
            _ => session.retained_choices(&prepared).is_err(),
        };
        assert!(
            rejected,
            "operation {operation} acknowledged after a format-role change"
        );
        assert_eq!(session.baseline(), baseline);
        assert_eq!(f.unchanged(), before);
        assert!(session.prepare_step(f.genesis).is_err());
        drop(prepared);
        assert_eq!(session.pending().unwrap().batches, 0);
        assert!(
            NativeRebaseSession::open(
                &f.repository,
                f.genesis,
                f.genesis,
                NativeRebaseLimits::default()
            )
            .is_err()
        );
    }
}

#[test]
fn combined_core_pair_quota_rolls_back_then_same_transactions_succeed_after_reopening() {
    let mut f = Fixture::simple();
    f.repository
        .set_limits(gitb_core::Limits {
            max_changes: 2,
            ..gitb_core::Limits::default()
        })
        .unwrap();
    let decision = {
        let mut session = NativeRebaseSession::open(
            &f.repository,
            f.genesis,
            f.genesis,
            NativeRebaseLimits::default(),
        )
        .unwrap();
        let prepared = session.prepare_step(f.genesis).unwrap();
        let decision = session
            .record_decision(
                &prepared,
                &choices(prepared.plan(), ResolutionChoice::Theirs),
                tx(20),
            )
            .unwrap();
        drop(prepared);
        let before = f.unchanged();
        let baseline = session.baseline();
        let result = session.complete_step(
            decision.revision,
            tx(30),
            tx(31),
            "Same guarded native pair".into(),
            true,
        );
        assert!(matches!(
            result,
            Err(gitb_bimopen::Error::Core(gitb_core::Error::Limit(
                "rebase pair changes"
            )))
        ));
        assert_eq!(session.baseline(), baseline);
        assert_eq!(session.pending().unwrap().batches, 0);
        assert_eq!(f.unchanged(), before);
        decision.revision
    };
    f.repository
        .set_limits(gitb_core::Limits::default())
        .unwrap();
    let mut widened = NativeRebaseSession::open(
        &f.repository,
        f.genesis,
        decision,
        NativeRebaseLimits::default(),
    )
    .unwrap();
    let result = widened
        .complete_step(
            decision,
            tx(30),
            tx(31),
            "Same guarded native pair".into(),
            true,
        )
        .unwrap();
    assert_eq!(result.disposition, NativeRebaseDisposition::Applied);
    assert!(!result.completion.replayed && !result.model.as_ref().unwrap().replayed);
    assert_eq!(
        f.snapshot(result.model.as_ref().unwrap().revision),
        f.originals[0]
    );
    f.repository.verify(MaintenanceLimits::default()).unwrap();
}

fn manual_native_choices(plan: ContentId, conflict: ContentId) -> Vec<u8> {
    let mut bytes = b"GBNR".to_vec();
    bytes.extend(1u16.to_be_bytes());
    bytes.extend(2u32.to_be_bytes());
    bytes.extend(1u32.to_be_bytes());
    bytes.extend(2u16.to_be_bytes());
    bytes.extend(plan.as_bytes());
    bytes.extend(1u32.to_be_bytes());
    bytes.extend(conflict.as_bytes());
    bytes.push(2); // Exact whole-record Theirs, with no semantic assertion.
    bytes
}
fn manual_native_context(
    genesis: ContentId,
    step: &gitb_core::rebase_data::RebaseStepContext,
    payload: &[u8],
) -> ContentId {
    let mut bytes = b"gitb/bimopen-rebase-decision-context/v1\0".to_vec();
    bytes.extend(genesis.as_bytes());
    bytes.extend(step.project.as_bytes());
    bytes.extend(step.operation.as_bytes());
    bytes.extend(step.plan.as_bytes());
    bytes.extend(step.selected_range_commitment.as_bytes());
    bytes.extend(step.index.to_be_bytes());
    for id in [
        step.original,
        step.original_parent,
        step.mapped_parent,
        step.workspace_predecessor,
        step.old_delta_commitment,
    ] {
        bytes.extend(id.as_bytes());
    }
    bytes.extend(u64::try_from(payload.len()).unwrap().to_be_bytes());
    bytes.extend(payload);
    ContentId::hash(&bytes)
}
#[test]
fn framed_generic_choices_with_forged_plan_hash_or_conflict_never_become_native_evidence() {
    for variant in 0..4 {
        let f = Fixture::simple();
        let mut session = NativeRebaseSession::open(
            &f.repository,
            f.genesis,
            f.genesis,
            NativeRebaseLimits::default(),
        )
        .unwrap();
        let preview = session.prepare_step(f.genesis).unwrap();
        let mut plan = preview.plan().id;
        let mut conflict = preview.plan().conflicts[0].id;
        if variant == 0 {
            plan = ContentId::hash(b"different native endpoint plan");
        }
        if variant == 3 {
            conflict = ContentId::hash(b"unknown whole-record conflict");
        }
        let mut payload = manual_native_choices(plan, conflict);
        if variant == 2 {
            payload.push(0);
        }
        drop(preview);
        let core = f
            .repository
            .prepare_rebase_workspace(f.genesis, f.genesis, MaintenanceLimits::default())
            .unwrap();
        let mut context = core.step_context(ContentId::from_bytes([0; 32])).unwrap();
        context.adapter_context_commitment = if variant == 1 {
            ContentId::hash(b"wrong native context commitment")
        } else {
            manual_native_context(f.genesis, &context, &payload)
        };
        // Generic core validity deliberately does not establish native validity.
        let decision = RebaseDecision {
            context,
            decision_profile: 1,
            payload,
        };
        let chosen = f
            .repository
            .record_rebase_decision(&core, &decision, tx(20))
            .unwrap();
        drop(core);
        let before = f.unchanged();
        let observation = inspect_rebase_at(
            &f.repository,
            f.genesis,
            chosen.revision,
            MaintenanceLimits::default(),
            1,
        );
        match variant {
            1 => assert!(matches!(
                observation,
                Err(gitb_bimopen::Error::Invalid(
                    "native rebase retained context mismatch"
                ))
            )),
            2 => assert!(matches!(
                observation,
                Err(gitb_bimopen::Error::Invalid(
                    "noncanonical native rebase decision length"
                ))
            )),
            _ => {
                let observation = observation.unwrap();
                let retained = observation.retained_decision().unwrap();
                assert_eq!(retained.native_plan, plan);
                assert_eq!(retained.decision, &decision);
            }
        }
        let baseline = session.baseline();
        let prepared = session.prepare_step(chosen.revision).unwrap();
        assert!(session.retained_choices(&prepared).is_err());
        drop(prepared);
        assert!(
            session
                .complete_step(
                    chosen.revision,
                    tx(30),
                    tx(31),
                    "Refuse forged native choice context".into(),
                    true
                )
                .is_err()
        );
        assert_eq!(session.baseline(), baseline);
        assert_eq!(session.pending().unwrap().batches, 0);
        assert_eq!(f.unchanged(), before);
    }
}

#[test]
fn retained_core_plan_and_decision_share_the_native_pending_ledger() {
    let f = Fixture::simple();
    let mut limits = NativeRebaseLimits::default();
    limits.session.max_pending_batches = 4;
    limits.session.max_pending_bytes = 256 << 20;
    let session = NativeRebaseSession::open(&f.repository, f.genesis, f.genesis, limits).unwrap();
    let first = session.prepare_step(f.genesis).unwrap();
    let initial_usage = session.pending().unwrap();
    assert!(
        initial_usage.batches >= 2,
        "both retained core and native preview require leases"
    );
    let chosen = session
        .record_decision(
            &first,
            &choices(first.plan(), ResolutionChoice::Theirs),
            tx(20),
        )
        .unwrap();
    drop(first);
    assert_eq!(session.pending().unwrap().batches, 0);
    let held = session.prepare_step(chosen.revision).unwrap();
    let held_usage = session.pending().unwrap();
    let decision_bytes = {
        let core = f
            .repository
            .prepare_rebase_workspace(f.genesis, chosen.revision, MaintenanceLimits::default())
            .unwrap();
        core.retained_decision().unwrap().payload.len()
    };
    assert!(held_usage.bytes >= initial_usage.bytes + decision_bytes);
    let second = session.prepare_step(chosen.revision).unwrap();
    let full_usage = session.pending().unwrap();
    assert_eq!(full_usage.batches, 4);
    let before = f.unchanged();
    assert!(session.prepare_step(chosen.revision).is_err());
    assert_eq!(session.pending().unwrap(), full_usage);
    assert_eq!(f.unchanged(), before);
    drop(second);
    assert_eq!(session.pending().unwrap(), held_usage);
    let retained = session.retained_choices(&held).unwrap().unwrap();
    assert_eq!(session.pending().unwrap().batches, held_usage.batches + 1);
    assert!(session.pending().unwrap().bytes > held_usage.bytes);
    drop(retained);
    assert_eq!(session.pending().unwrap(), held_usage);
    drop(held);
    assert_eq!(session.pending().unwrap().batches, 0);
    let replacement = session.prepare_step(chosen.revision).unwrap();
    drop(replacement);
    assert_eq!(session.pending().unwrap().batches, 0);
}

#[test]
fn historical_replay_vectors_remain_exact() {
    for (index, selected) in [ResolutionChoice::Ours, ResolutionChoice::Theirs]
        .into_iter()
        .enumerate()
    {
        let f = Fixture::simple();
        let mut s = NativeRebaseSession::open(
            &f.repository,
            f.genesis,
            f.genesis,
            NativeRebaseLimits::default(),
        )
        .unwrap();
        let p = s.prepare_step(f.genesis).unwrap();
        let d = s
            .record_decision(&p, &choices(p.plan(), selected), tx(80))
            .unwrap();
        let outcome = s
            .complete_step(
                d.revision,
                tx(81),
                tx(82),
                "Frozen historical replay".into(),
                true,
            )
            .unwrap();
        let mut archive = Vec::new();
        f.repository
            .write_backup(&mut archive, MaintenanceLimits::default())
            .unwrap();
        // Captured from the original handler before replay-driver consolidation.
        let expected = [
            (
                "f5b520db076c63abfb1381fdea34fba036388edb45cc9c20f98db00cf04fa55c",
                "skip",
                "b55b37c889c8061fdb60588410e8e8c8fb6f52b9f831ec1c0e31f1dca2bc333d",
                "cc7130e63d852f469c4b5cb82534d49cdf0f105297d092d1f5f0cf7dbb7b07f2",
            ),
            (
                "7ffc60b557860ac3c1c9ee923d85e6ba7cfece35aa2cbb5fa045873130f185d6",
                "ef74cf2809ec001315b1d0511080154af7f502f248a0c09994ebafe3e83b5180",
                "34df17bc744de8955ffe48d52caaf9df3f3345ac769ef68fc99b24c70ed6d434",
                "e46d9a869424355b510edef5e3fdf53aa251d8c668667e186ec55b257e18c66b",
            ),
        ];
        let actual = (
            d.revision.to_string(),
            outcome
                .model
                .as_ref()
                .map(|r| r.revision.to_string())
                .unwrap_or_else(|| "skip".into()),
            outcome.completion.revision.to_string(),
            ContentId::hash(&archive).to_string(),
        );
        assert_eq!(
            (
                actual.0.as_str(),
                actual.1.as_str(),
                actual.2.as_str(),
                actual.3.as_str()
            ),
            expected[index]
        );

        let before = f.unchanged();
        let limits = MaintenanceLimits::default();
        let started = inspect_rebase_at(&f.repository, f.genesis, f.genesis, limits, 0).unwrap();
        assert_eq!(started.genesis(), f.genesis);
        assert_eq!(started.checkpoint(), f.genesis);
        assert_eq!(started.plan(), &f.plan);
        assert_eq!(started.state().phase, RebasePhase::Active);
        assert!(started.retained_decision().is_none());

        let historical =
            inspect_rebase_at(&f.repository, f.genesis, d.revision, limits, 1).unwrap();
        assert_eq!(historical.checkpoint(), d.revision);
        assert_eq!(historical.state().phase, RebasePhase::Active);
        let retained = historical.retained_decision().unwrap();
        assert_eq!(retained.native_plan, p.plan().id);
        assert_eq!(retained.choice_count, 1);
        assert_eq!(retained.decision.decision_profile, 1);
        assert_eq!(retained.decision.context.workspace_predecessor, f.genesis);
        assert_eq!(&retained.decision.payload[16..48], p.plan().id.as_bytes());
        assert_eq!(*retained.decision.payload.last().unwrap(), 1 + index as u8);
        assert!(matches!(
            inspect_rebase_at(&f.repository, f.genesis, d.revision, limits, 0),
            Err(gitb_bimopen::Error::Limit("native rebase decision choices"))
        ));
        let mut short_history = limits;
        short_history.rebase_audit.max_workspace_revisions = 1;
        assert!(matches!(
            inspect_rebase_at(&f.repository, f.genesis, d.revision, short_history, 1),
            Err(gitb_bimopen::Error::Core(gitb_core::Error::Limit(_)))
        ));

        let ready =
            inspect_rebase_at(&f.repository, f.genesis, outcome.checkpoint, limits, 0).unwrap();
        assert_eq!(ready.state().phase, RebasePhase::Ready);
        assert_eq!(ready.state().next_index, 1);
        assert!(ready.retained_decision().is_none());
        assert_eq!(f.unchanged(), before);
    }
}
