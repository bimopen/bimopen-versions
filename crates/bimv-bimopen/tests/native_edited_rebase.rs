// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
#![cfg(all(feature = "native", not(target_family = "wasm")))]
//! Exact edited bytes across divergent mapped history, genuine skips and recovery.
use bimv_bimopen::{
    AdapterLimits, NativeSnapshot, RecordKey,
    merge::MergeKey,
    rebase_edited::{
        NATIVE_REBASE_ADAPTER_PROFILE, NativeRebaseDisposition, NativeRebaseLimits,
        NativeRebaseSession,
    },
    repository::{ImportRequest, import_snapshot, load_snapshot},
    resolution::{RecordResolution, RecordResolutionChoice as Choice},
    workflow::history::inspect_rebase_at,
};
use bimv_core::{
    ContentId, MaintenanceLimits, ProjectId, RebaseOperationId, Repository, TransactionId,
    rebase_data::{self, RebaseMode, RebasePhase, RebasePlan},
    ref_event::{RefGuard, RefOnto, RefState, RefUpdateRequest},
};
use std::{fs, path::PathBuf};
fn tx(n: u128) -> TransactionId {
    TransactionId::from_bytes(n.to_be_bytes())
}
fn element(id: u64, marker: u8) -> Vec<u8> {
    let mut v = vec![1, 0x84, 0xa2, b'i', b'd', 0xcf];
    v.extend(id.to_be_bytes());
    v.extend([
        0xa7, b'e', b'l', b'e', b'm', b'e', b'n', b't', 0xa4, b'W', b'a', b'l', b'l', 0xa1, b'x',
        marker, 0xa1, b'u', 0xc4, 3, 0, 255, 0xc1,
    ]);
    v
}
fn base() -> NativeSnapshot {
    NativeSnapshot {
        records: [
            (RecordKey::Meta("format".into()), b"bimopen".to_vec()),
            (
                RecordKey::Meta("version".into()),
                2u32.to_le_bytes().to_vec(),
            ),
            (RecordKey::Meta("header".into()), vec![0x81, 0xa1, b'x', 0]),
            (RecordKey::Element(7), element(7, 0)),
            (RecordKey::Blob(vec![255, 0, 128]), vec![0xc1, 255]),
            (RecordKey::Family(8), Vec::new()),
        ]
        .into(),
    }
}
fn import(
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
            expected_head: head,
            transaction: tx(n),
            message: format!("Edited native original {n}"),
        },
        AdapterLimits::default(),
    )
    .unwrap()
    .revision
    .unwrap()
}
struct Fixture {
    repo: Repository,
    path: PathBuf,
    base: NativeSnapshot,
    originals: Vec<NativeSnapshot>,
    onto: NativeSnapshot,
    plan: RebasePlan,
    genesis: ContentId,
    directory: tempfile::TempDir,
}
impl Fixture {
    fn new(b: NativeSnapshot, originals: Vec<NativeSnapshot>, onto: NativeSnapshot) -> Self {
        let parent = std::env::var_os("TMPDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.local/tmp"));
        fs::create_dir_all(&parent).unwrap();
        let mut builder = tempfile::Builder::new();
        builder.prefix("native-edited-rebase-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(fs::Permissions::from_mode(0o700));
        }
        let directory = builder.tempdir_in(parent).unwrap();
        let path = directory.path().join("repository");
        let mut repo = Repository::create(&path, ProjectId::from_bytes([154; 16])).unwrap();
        let boundary = import(&mut repo, &b, "main", None, 1);
        repo.create_branch("onto", Some(boundary)).unwrap();
        let mut tip = boundary;
        let mut sources = Vec::new();
        for (i, s) in originals.iter().enumerate() {
            let next = import(&mut repo, s, "main", Some(tip), 2 + i as u128);
            assert_ne!(tip, next);
            sources.push(next);
            tip = next;
        }
        let onto_id = import(&mut repo, &onto, "onto", Some(boundary), 8);
        repo.upgrade_merge_dag(MaintenanceLimits::default())
            .unwrap();
        repo.upgrade_ref_events(MaintenanceLimits::default())
            .unwrap();
        let project = repo.project();
        let operation = RebaseOperationId::from_bytes([155; 16]);
        let plan = RebasePlan {
            project,
            operation,
            adapter_profile: NATIVE_REBASE_ADAPTER_PROFILE,
            native_codec: 2,
            projection: 1,
            replay_mode: RebaseMode::LinearSource,
            source: "main".into(),
            original_tip: tip,
            boundary,
            onto: RefOnto::ObservedHead {
                branch: "onto".into(),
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
            let p = repo
                .prepare_rebase_start(&plan, MaintenanceLimits::default())
                .unwrap();
            repo.start_rebase(&p, tx(10)).unwrap().revision
        };
        Self {
            repo,
            path,
            base: b,
            originals,
            onto,
            plan,
            genesis,
            directory,
        }
    }
    fn simple() -> Self {
        let b = base();
        let mut o = b.clone();
        o.records.insert(RecordKey::Element(7), element(7, 1));
        let mut onto = b.clone();
        onto.records.insert(RecordKey::Element(7), element(7, 2));
        Self::new(b, vec![o], onto)
    }
    fn unchanged(&self) -> (Vec<u8>, Vec<u8>) {
        let mut bytes = Vec::new();
        self.repo
            .write_backup(&mut bytes, MaintenanceLimits::default())
            .unwrap();
        (
            bytes,
            fs::read(self.path.join(".bimv-storage/witness.json")).unwrap(),
        )
    }
    fn snapshot(&self, r: ContentId) -> NativeSnapshot {
        load_snapshot(&self.repo, r, AdapterLimits::default()).unwrap()
    }
}
fn choice(
    plan: &bimv_bimopen::delta_merge::DeltaMergePlan,
    raw: Vec<u8>,
    key: RecordKey,
) -> RecordResolution {
    RecordResolution {
        conflict: plan
            .conflicts
            .iter()
            .find(|c| c.key == MergeKey::Element(7))
            .unwrap()
            .id,
        choice: Choice::Edited { key, raw },
    }
}
#[test]
fn successive_edited_steps_use_original_parent_and_divergent_mapped_parent() {
    let b = base();
    let mut first = b.clone();
    first.records.insert(RecordKey::Element(7), element(7, 1));
    first
        .records
        .insert(RecordKey::Meta("first".into()), vec![0, 255]);
    let mut second = first.clone();
    second.records.insert(RecordKey::Element(7), element(7, 3));
    second.records.insert(RecordKey::Family(8), vec![255, 0xc1]);
    let mut onto = b.clone();
    onto.records.insert(RecordKey::Element(7), element(7, 2));
    onto.records
        .insert(RecordKey::Meta("onto".into()), vec![255]);
    let f = Fixture::new(b, vec![first, second], onto);
    assert_eq!(NATIVE_REBASE_ADAPTER_PROFILE, 2);
    let mut s =
        NativeRebaseSession::open(&f.repo, f.genesis, f.genesis, NativeRebaseLimits::default())
            .unwrap();
    let p = s.prepare_step(f.genesis).unwrap();
    assert_eq!(p.context().original_parent, f.plan.boundary);
    let first_choice = choice(p.plan(), element(7, 9), RecordKey::Type(7));
    let d1 = s
        .record_decision(&p, std::slice::from_ref(&first_choice), tx(20))
        .unwrap();
    drop(p);
    let a = s
        .complete_step(
            d1.revision,
            tx(21),
            tx(22),
            "First edited replay".into(),
            true,
        )
        .unwrap();
    assert_eq!(a.disposition, NativeRebaseDisposition::Applied);
    assert!(!a.semantically_validated);
    let first_model = a.model.as_ref().unwrap().revision;
    let mut expected = f.onto.clone();
    expected.records.remove(&RecordKey::Element(7));
    expected.records.insert(RecordKey::Type(7), element(7, 9));
    expected
        .records
        .insert(RecordKey::Meta("first".into()), vec![0, 255]);
    assert_eq!(f.snapshot(first_model), expected);
    let p2 = s.prepare_step(a.checkpoint).unwrap();
    assert_eq!(p2.context().original_parent, f.plan.sources[0]);
    assert_eq!(p2.context().mapped_parent, first_model);
    let c2 = choice(p2.plan(), element(7, 10), RecordKey::View(7));
    let d2 = s
        .record_decision(&p2, std::slice::from_ref(&c2), tx(23))
        .unwrap();
    drop(p2);
    let b = s
        .complete_step(
            d2.revision,
            tx(24),
            tx(25),
            "Second edited replay".into(),
            true,
        )
        .unwrap();
    let final_model = b.model.as_ref().unwrap().revision;
    expected.records.remove(&RecordKey::Type(7));
    expected.records.insert(RecordKey::View(7), element(7, 10));
    expected
        .records
        .insert(RecordKey::Family(8), vec![255, 0xc1]);
    assert_eq!(f.snapshot(final_model), expected);
    let cursor = s.baseline().revision;
    let before = f.unchanged();
    let retry = s
        .complete_step(
            d1.revision,
            tx(21),
            tx(22),
            "First edited replay".into(),
            true,
        )
        .unwrap();
    assert_eq!(retry.model.unwrap().revision, first_model);
    assert_eq!(s.baseline().revision, cursor);
    assert_eq!(f.repo.head("candidate").unwrap(), Some(final_model));
    assert_eq!(f.unchanged(), before);
    assert_eq!(f.snapshot(f.plan.sources[0]), f.originals[0]);
    assert_eq!(f.snapshot(f.plan.boundary), f.base);
    f.repo.verify(MaintenanceLimits::default()).unwrap();
}
#[test]
fn edited_equal_to_ours_is_a_real_skip_and_retains_owned_decision_bytes() {
    let f = Fixture::simple();
    let mut s =
        NativeRebaseSession::open(&f.repo, f.genesis, f.genesis, NativeRebaseLimits::default())
            .unwrap();
    let p = s.prepare_step(f.genesis).unwrap();
    let c = choice(p.plan(), element(7, 2), RecordKey::Element(7));
    let mapped = p.context().mapped_parent;
    let d = s
        .record_decision(&p, std::slice::from_ref(&c), tx(30))
        .unwrap();
    drop(p);
    let decided = s.prepare_step(d.revision).unwrap();
    assert_eq!(
        s.retained_choices(&decided).unwrap().unwrap().resolutions(),
        std::slice::from_ref(&c)
    );
    drop(decided);
    let result = s
        .complete_step(
            d.revision,
            tx(31),
            tx(32),
            "Genuine edited empty delta".into(),
            true,
        )
        .unwrap();
    assert_eq!(result.disposition, NativeRebaseDisposition::Skipped);
    assert!(result.model.is_none());
    assert_eq!(f.repo.head("candidate").unwrap(), Some(mapped));
    assert_eq!(f.snapshot(mapped), f.onto);
    let before = f.unchanged();
    let replay = s
        .complete_step(
            d.revision,
            tx(31),
            tx(32),
            "Genuine edited empty delta".into(),
            true,
        )
        .unwrap();
    assert_eq!(replay.checkpoint, result.checkpoint);
    assert_eq!(f.unchanged(), before);
}
#[test]
fn partial_durable_choices_can_be_replaced_without_reinterpreting_old_payloads() {
    let f = Fixture::simple();
    let mut s =
        NativeRebaseSession::open(&f.repo, f.genesis, f.genesis, NativeRebaseLimits::default())
            .unwrap();
    let p = s.prepare_step(f.genesis).unwrap();
    let partial = s.record_decision(&p, &[], tx(40)).unwrap();
    drop(p);
    let next = s.prepare_step(partial.revision).unwrap();
    assert!(
        s.retained_choices(&next)
            .unwrap()
            .unwrap()
            .resolutions()
            .is_empty()
    );
    let before = f.unchanged();
    assert!(
        s.complete_step(
            partial.revision,
            tx(41),
            tx(42),
            "Unresolved native edit".into(),
            true
        )
        .is_err()
    );
    assert_eq!(f.unchanged(), before);
    let c = choice(next.plan(), element(7, 9), RecordKey::Element(7));
    let d = s
        .record_decision(&next, std::slice::from_ref(&c), tx(43))
        .unwrap();
    drop(next);
    let again = s.prepare_step(d.revision).unwrap();
    let replacement = choice(again.plan(), element(7, 11), RecordKey::Type(7));
    let final_choice = s
        .record_decision(&again, std::slice::from_ref(&replacement), tx(44))
        .unwrap();
    let current = s.prepare_step(final_choice.revision).unwrap();
    assert_eq!(
        s.retained_choices(&current).unwrap().unwrap().resolutions(),
        std::slice::from_ref(&replacement)
    );
    drop(current);
    let before = f.unchanged();
    assert!(
        s.record_decision(&again, std::slice::from_ref(&c), tx(44))
            .is_err()
    );
    assert_eq!(f.unchanged(), before);
    drop(again);
    let result = s
        .complete_step(
            final_choice.revision,
            tx(45),
            tx(46),
            "Replace retained edit".into(),
            true,
        )
        .unwrap();
    let actual = f.snapshot(result.model.unwrap().revision);
    assert!(!actual.records.contains_key(&RecordKey::Element(7)));
    assert_eq!(actual.records[&RecordKey::Type(7)], element(7, 11));
}
#[test]
fn foreign_prepared_steps_invalid_identity_and_decision_caps_refuse_without_writes() {
    let f = Fixture::simple();
    let a = NativeRebaseSession::open(&f.repo, f.genesis, f.genesis, NativeRebaseLimits::default())
        .unwrap();
    let b = NativeRebaseSession::open(&f.repo, f.genesis, f.genesis, NativeRebaseLimits::default())
        .unwrap();
    let p = a.prepare_step(f.genesis).unwrap();
    let c = choice(p.plan(), element(7, 3), RecordKey::Element(7));
    let before = f.unchanged();
    assert!(
        b.record_decision(&p, std::slice::from_ref(&c), tx(50))
            .is_err()
    );
    assert_eq!(f.unchanged(), before);
    for (key, raw) in [
        (RecordKey::Element(8), element(8, 3)),
        (RecordKey::Type(7), element(8, 3)),
        (RecordKey::Journal(7), element(7, 3)),
    ] {
        let invalid = choice(p.plan(), raw, key);
        assert!(a.record_decision(&p, &[invalid], tx(51)).is_err());
        assert_eq!(f.unchanged(), before);
    }
    drop(p);
    drop(a);
    drop(b);
    let narrow = NativeRebaseSession::open(
        &f.repo,
        f.genesis,
        f.genesis,
        NativeRebaseLimits {
            max_decision_bytes: 1,
            ..NativeRebaseLimits::default()
        },
    )
    .unwrap();
    let p = narrow.prepare_step(f.genesis).unwrap();
    let c = choice(p.plan(), element(7, 3), RecordKey::Element(7));
    assert!(
        narrow
            .record_decision(&p, std::slice::from_ref(&c), tx(52))
            .is_err()
    );
    assert_eq!(f.unchanged(), before);
    drop(p);
    drop(narrow);
    let wide =
        NativeRebaseSession::open(&f.repo, f.genesis, f.genesis, NativeRebaseLimits::default())
            .unwrap();
    let p = wide.prepare_step(f.genesis).unwrap();
    assert!(wide.record_decision(&p, &[c], tx(52)).is_ok());
}
#[test]
fn cancellation_preserves_edited_history_and_old_decision_retry_without_completing() {
    let f = Fixture::simple();
    let mut s =
        NativeRebaseSession::open(&f.repo, f.genesis, f.genesis, NativeRebaseLimits::default())
            .unwrap();
    let p = s.prepare_step(f.genesis).unwrap();
    let c = choice(p.plan(), element(7, 3), RecordKey::Element(7));
    let d = s
        .record_decision(&p, std::slice::from_ref(&c), tx(60))
        .unwrap();
    let cancelled = {
        let ready = f
            .repo
            .prepare_rebase_workspace(f.genesis, d.revision, MaintenanceLimits::default())
            .unwrap();
        f.repo.cancel_rebase(&ready, tx(61)).unwrap()
    };
    let before = f.unchanged();
    let observed = inspect_rebase_at(
        &f.repo,
        f.genesis,
        cancelled.revision,
        MaintenanceLimits::default(),
        0,
    )
    .unwrap();
    assert_eq!(observed.plan(), &f.plan);
    assert_eq!(observed.state().phase, RebasePhase::Cancelled { reason: 0 });
    assert!(observed.retained_decision().is_none());
    assert_eq!(
        s.record_decision(&p, std::slice::from_ref(&c), tx(60))
            .unwrap()
            .revision,
        d.revision
    );
    drop(p);
    assert!(
        s.complete_step(
            d.revision,
            tx(62),
            tx(63),
            "Must not advance cancelled work".into(),
            true
        )
        .is_err()
    );
    assert_eq!(f.repo.head("workspace").unwrap(), Some(cancelled.revision));
    assert_eq!(f.unchanged(), before);
}
#[test]
fn edited_decisions_and_mapping_survive_source_deleted_restore() {
    let f = Fixture::simple();
    let (result, expected, decision_checkpoint, decision_bytes) = {
        let mut s =
            NativeRebaseSession::open(&f.repo, f.genesis, f.genesis, NativeRebaseLimits::default())
                .unwrap();
        let p = s.prepare_step(f.genesis).unwrap();
        let c = choice(p.plan(), element(7, 8), RecordKey::View(7));
        let d = s.record_decision(&p, &[c], tx(70)).unwrap();
        let saved = f
            .repo
            .prepare_rebase_workspace(f.genesis, d.revision, MaintenanceLimits::default())
            .unwrap();
        let decision_bytes = saved.retained_decision().unwrap().payload.clone();
        drop(p);
        let r = s
            .complete_step(
                d.revision,
                tx(71),
                tx(72),
                "Durable edited mapping".into(),
                true,
            )
            .unwrap();
        let expected = f.snapshot(r.model.as_ref().unwrap().revision);
        (r, expected, d.revision, decision_bytes)
    };
    let (publication, request) = {
        let ready = f
            .repo
            .prepare_rebase_workspace(f.genesis, result.checkpoint, MaintenanceLimits::default())
            .unwrap();
        let plan = ready.plan();
        let request = RefUpdateRequest {
            project: plan.project,
            transaction: tx(73),
            operation: plan.operation,
            source: plan.source.clone(),
            expected_source: RefState::Present(plan.original_tip),
            replacement_source: RefState::Present(ready.state().mapped_tip),
            plan_checkpoint: f.genesis,
            mapping_checkpoint: ready.checkpoint(),
            ownership_checkpoint: f.genesis,
            selected_range_commitment: plan.selected_range_commitment,
            archive: plan.archive.clone(),
            archive_head: plan.original_tip,
            onto: plan.onto.clone(),
            candidate: plan.candidate.clone(),
            workspace: plan.workspace.clone(),
            completion_transaction: tx(74),
            completion_message: "Publish durable edited replay".into(),
            read_guards: [
                (plan.archive.as_str(), plan.original_tip),
                (plan.candidate.as_str(), ready.state().mapped_tip),
                ("onto", plan.onto_revision()),
                (plan.workspace.as_str(), ready.checkpoint()),
            ]
            .into_iter()
            .map(|(branch, revision)| RefGuard {
                branch: branch.into(),
                state: RefState::Present(revision),
            })
            .collect(),
        };
        let publication = f.repo.publish_rebase(&ready, &request).unwrap();
        (publication, request)
    };
    let backup = f.directory.path().join("edited.backup");
    f.repo
        .export_backup(&backup, MaintenanceLimits::default())
        .unwrap();
    let restored = f.directory.path().join("restored");
    let Fixture {
        repo,
        path,
        genesis,
        directory,
        ..
    } = f;
    drop(repo);
    fs::remove_dir_all(&path).unwrap();
    let (repo, _) =
        Repository::restore_backup(&backup, &restored, None, MaintenanceLimits::default()).unwrap();
    let before = fs::read(restored.join(".bimv-storage/witness.json")).unwrap();
    let historical = inspect_rebase_at(
        &repo,
        genesis,
        decision_checkpoint,
        MaintenanceLimits::default(),
        1,
    )
    .unwrap();
    assert_eq!(historical.plan().adapter_profile, 2);
    assert_eq!(historical.state().phase, RebasePhase::Active);
    let observed = historical.retained_decision().unwrap();
    assert_eq!(observed.choice_count, 1);
    assert_eq!(observed.decision.decision_profile, 2);
    assert_eq!(observed.decision.payload, decision_bytes);
    assert!(observed.decision.payload.ends_with(&element(7, 8)));
    assert_eq!(observed.decision.context.workspace_predecessor, genesis);
    assert_eq!(
        repo.head("workspace").unwrap(),
        Some(publication.completion.revision)
    );
    let published = inspect_rebase_at(
        &repo,
        genesis,
        publication.completion.revision,
        MaintenanceLimits::default(),
        0,
    )
    .unwrap();
    assert_eq!(published.plan().adapter_profile, 2);
    assert_eq!(published.publication().unwrap().request, request);
    assert!(matches!(
        published.state().phase,
        RebasePhase::Published { event_id, .. } if event_id == publication.event_id
    ));
    assert!(published.retained_decision().is_none());
    assert_eq!(
        fs::read(restored.join(".bimv-storage/witness.json")).unwrap(),
        before
    );
    let mut s = NativeRebaseSession::open(
        &repo,
        genesis,
        decision_checkpoint,
        NativeRebaseLimits::default(),
    )
    .unwrap();
    let p = s.prepare_step(decision_checkpoint).unwrap();
    let retained = s.retained_choices(&p).unwrap().unwrap();
    assert!(
        matches!(&retained.resolutions()[0].choice,Choice::Edited{key:RecordKey::View(7),raw} if *raw==element(7,8))
    );
    drop(retained);
    drop(p);
    assert_eq!(
        load_snapshot(
            &repo,
            result.model.as_ref().unwrap().revision,
            AdapterLimits::default()
        )
        .unwrap(),
        expected
    );
    let before = fs::read(restored.join(".bimv-storage/witness.json")).unwrap();
    assert_eq!(
        s.complete_step(
            decision_checkpoint,
            tx(71),
            tx(72),
            "Durable edited mapping".into(),
            true
        )
        .unwrap()
        .model
        .unwrap()
        .revision,
        result.model.unwrap().revision
    );
    assert_eq!(
        fs::read(restored.join(".bimv-storage/witness.json")).unwrap(),
        before
    );
    repo.verify(MaintenanceLimits::default()).unwrap();
    drop(s);
    drop(repo);
    drop(directory);
}

#[test]
fn historical_replay_vectors_remain_exact() {
    for (index, (key, raw)) in [
        (RecordKey::Element(7), element(7, 2)),
        (RecordKey::Type(7), element(7, 9)),
    ]
    .into_iter()
    .enumerate()
    {
        let f = Fixture::simple();
        let mut s =
            NativeRebaseSession::open(&f.repo, f.genesis, f.genesis, NativeRebaseLimits::default())
                .unwrap();
        let p = s.prepare_step(f.genesis).unwrap();
        let c = choice(p.plan(), raw, key);
        let d = s.record_decision(&p, &[c], tx(80)).unwrap();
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
        f.repo
            .write_backup(&mut archive, MaintenanceLimits::default())
            .unwrap();
        // Captured from the original handler before replay-driver consolidation.
        let expected = [
            (
                "f5c50d2a57fdb6bf716cd515755a10e365ab4a42bce667a2fa31eca8b4039011",
                "skip",
                "4880d8b200e7dc3ffa40067c0fdaf842516c8d79fabac3034423f7d915219801",
                "59d1006309e338a71f9c5f04fa6ff3e28e0792aa07dc736a4f8d097ad8da3184",
            ),
            (
                "17f2c7363a3ea6eb69d758bf7229992cfce964f181c87123a383fe75f10d54ec",
                "a57b9f1e78456307ba64bd8c15ecdafcdc8f21bc60a9c024009876f0e3c4ad1c",
                "25f29e022d7db6a754be040bb8a9628b17d03320ce30e1a611ac794be07858a2",
                "f1ea9055eda7260ecc2c655f7c74b7e52211ccc78bc199932f95ae5765bc79c5",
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
    }
}
