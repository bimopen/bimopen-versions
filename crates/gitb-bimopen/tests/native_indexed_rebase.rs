// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Independent raw and recognized-graph oracles across original and mapped replay cursors.
#![cfg(all(feature = "native", not(target_family = "wasm")))]
use gitb_bimopen::{
    AdapterLimits, NativeSnapshot, RecordKey,
    merge::{MergeKey, MergeResolution, ResolutionChoice, apply_resolutions, plan_three_way},
    rebase::{IndexedNativeRebaseSession, NativeRebaseDisposition, NativeRebaseLimits},
    rebase_edited,
    reference_index::{IndexLimits, ReferenceIndex},
    references,
    references::{ReferenceEdge, ReferenceSource},
    repository::{ImportRequest, import_snapshot, load_snapshot},
    resolution::{RecordResolution, RecordResolutionChoice},
};
use gitb_core::{
    Change, CommitRequest, ContentId, ElementId, MaintenanceLimits, ProjectId, RebaseOperationId,
    Repository, TransactionId,
    rebase_data::{self, RebaseMode, RebasePlan},
    ref_event::RefOnto,
};
use serde_json::{Value, json};
use std::{fs, path::PathBuf};
const PROJECT: ProjectId = ProjectId::from_bytes([175; 16]);
const HIGH: u64 = u64::MAX - 7;
fn tx(n: u128) -> TransactionId {
    TransactionId::from_bytes(n.to_be_bytes())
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
            for value in v {
                pack(out, value);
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
fn opening(id: u64, host: Value) -> Vec<u8> {
    element(
        id,
        "Opening",
        json!({"opening_type":3,"host":host,"ordinary_integer":900}),
    )
}
fn snapshot() -> NativeSnapshot {
    NativeSnapshot { records: [
        (RecordKey::Meta("format".into()),b"bimopen".to_vec()),
        (RecordKey::Meta("version".into()),2u32.to_le_bytes().to_vec()),
        (RecordKey::Meta("header".into()),raw(json!({"format":"bimopen","version":1,"pinned":[7,7,u64::MAX],"unknown_setting":false}))),
        (RecordKey::Meta("opaque-long-metadata-key".into()),vec![255,0xc1,0]),
        (RecordKey::Element(1),element(1,"Level",json!({}))),
        (RecordKey::View(4),element(4,"Level",json!({}))),
        (RecordKey::Type(2),element(2,"WallType",json!({}))),
        (RecordKey::Type(3),element(3,"OpeningType",json!({}))),
        (RecordKey::Element(7),element(7,"Wall",json!({"wall_type":2,"base_level":1,"top":{"Level":{"level":4,"offset":0}}}))),
        (RecordKey::Element(8),opening(8,json!(7))),
        (RecordKey::Element(HIGH),element(HIGH,"FutureFixtureKind",json!({"ordinary_integer":901}))),
        (RecordKey::Blob(vec![255,0]),vec![0xc1;512]),
        (RecordKey::Family(91),vec![255,0xc1,0]),
    ].into() }
}
fn sorted(edges: &mut [ReferenceEdge]) {
    edges.sort_by(|a, b| {
        (a.target, &a.source, a.path, a.expected_kinds).cmp(&(
            b.target,
            &b.source,
            b.path,
            b.expected_kinds,
        ))
    });
}
fn assert_graph(index: &ReferenceIndex, snapshot: &NativeSnapshot, revision: ContentId) {
    let audit =
        references::audit_snapshot(snapshot, references::ReferenceLimits::default()).unwrap();
    let summary = index.summary();
    let expected = audit.summary();
    assert_eq!(
        summary.source,
        ReferenceSource::Revision {
            project: PROJECT,
            revision
        }
    );
    assert_eq!(
        (summary.records, summary.elements, summary.edges),
        (expected.records, expected.elements, expected.edges)
    );
    assert_eq!(
        (
            summary.missing_targets,
            summary.unexpected_target_kinds,
            summary.unsupported_records,
            summary.unsupported_observations
        ),
        (
            expected.missing_targets,
            expected.unexpected_target_kinds,
            expected.unsupported_records,
            expected.unsupported_observations
        )
    );
    assert!(!summary.complete_reference_coverage && !summary.semantically_validated);
    let mut nodes = Vec::new();
    index
        .visit_nodes(&mut |node| {
            nodes.push(node.clone());
            Ok(())
        })
        .unwrap();
    assert_eq!(nodes, audit.nodes().cloned().collect::<Vec<_>>());
    let mut edges = Vec::new();
    index
        .visit_edges(&mut |edge| {
            edges.push(edge.clone());
            Ok(())
        })
        .unwrap();
    let mut expected = audit.edges().to_vec();
    sorted(&mut edges);
    sorted(&mut expected);
    assert_eq!(edges, expected);
    let targets: std::collections::BTreeSet<_> = nodes
        .iter()
        .map(|node| node.id)
        .chain(edges.iter().map(|edge| edge.target))
        .chain([900, 901, HIGH, u64::MAX])
        .collect();
    for target in targets {
        let query = index.dependents(target, usize::MAX, 64 << 10).unwrap();
        assert_eq!(query.source, summary.source);
        assert_eq!(query.total, audit.dependents(target).len());
        let mut samples = query.samples;
        sorted(&mut samples);
        let mut expected = audit.dependents(target).to_vec();
        sorted(&mut expected);
        assert_eq!(samples, expected);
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
            message: format!("Indexed rebase fixture {n}"),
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
    _directory: tempfile::TempDir,
}
impl Fixture {
    fn new(
        base: NativeSnapshot,
        originals: Vec<NativeSnapshot>,
        onto: NativeSnapshot,
        profile: u16,
    ) -> Self {
        let parent = std::env::var_os("TMPDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.local/tmp"));
        fs::create_dir_all(&parent).unwrap();
        let mut builder = tempfile::Builder::new();
        builder.prefix("native-indexed-rebase-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(fs::Permissions::from_mode(0o700));
        }
        let directory = builder.tempdir_in(parent).unwrap();
        let path = directory.path().join("repository");
        let mut repo = Repository::create(&path, PROJECT).unwrap();
        let boundary = import(&mut repo, &base, "main", None, 1);
        repo.create_branch("onto", Some(boundary)).unwrap();
        let mut head = boundary;
        let mut sources = Vec::new();
        for (i, original) in originals.iter().enumerate() {
            let next = import(&mut repo, original, "main", Some(head), 2 + i as u128);
            assert_ne!(next, head);
            sources.push(next);
            head = next;
        }
        let onto_id = import(&mut repo, &onto, "onto", Some(boundary), 8);
        repo.upgrade_merge_dag(MaintenanceLimits::default())
            .unwrap();
        repo.upgrade_ref_events(MaintenanceLimits::default())
            .unwrap();
        let operation = RebaseOperationId::from_bytes([179; 16]);
        let plan = RebasePlan {
            project: PROJECT,
            operation,
            adapter_profile: profile,
            native_codec: 2,
            projection: 1,
            replay_mode: RebaseMode::LinearSource,
            source: "main".into(),
            original_tip: head,
            boundary,
            onto: RefOnto::ObservedHead {
                branch: "onto".into(),
                revision: onto_id,
            },
            candidate: "candidate".into(),
            archive: "archive".into(),
            workspace: "workspace".into(),
            selected_range_commitment: rebase_data::range_commitment(
                PROJECT, operation, boundary, &sources,
            )
            .unwrap(),
            sources,
        };
        let prepared = repo
            .prepare_rebase_start(&plan, MaintenanceLimits::default())
            .unwrap();
        let genesis = repo.start_rebase(&prepared, tx(10)).unwrap().revision;
        drop(prepared);
        Self {
            repo,
            path,
            base,
            originals,
            onto,
            plan,
            genesis,
            _directory: directory,
        }
    }
    fn simple(profile: u16) -> Self {
        let b = snapshot();
        let mut original = b.clone();
        let mut onto = b.clone();
        original
            .records
            .insert(RecordKey::Element(8), opening(8, json!(4)));
        onto.records
            .insert(RecordKey::Element(8), opening(8, json!(1)));
        onto.records
            .insert(RecordKey::Element(50), element(50, "Level", json!({})));
        Self::new(b, vec![original], onto, profile)
    }
    fn unchanged(&self) -> (Vec<u8>, Vec<u8>) {
        let mut backup = Vec::new();
        self.repo
            .write_backup(&mut backup, MaintenanceLimits::default())
            .unwrap();
        (
            backup,
            fs::read(self.path.join(".gitb-storage/witness.json")).unwrap(),
        )
    }
    fn snapshot(&self, id: ContentId) -> NativeSnapshot {
        load_snapshot(&self.repo, id, AdapterLimits::default()).unwrap()
    }
    fn onto_revision(&self) -> ContentId {
        match self.plan.onto {
            RefOnto::ObservedHead { revision, .. } => revision,
            _ => panic!("fixture onto"),
        }
    }
}
fn index_limits() -> IndexLimits {
    IndexLimits {
        max_update_bytes: 1 << 20,
        ..IndexLimits::default()
    }
}
fn choices(
    plan: &gitb_bimopen::delta_merge::DeltaMergePlan,
    choice: ResolutionChoice,
) -> Vec<MergeResolution> {
    plan.conflicts
        .iter()
        .map(|c| MergeResolution {
            conflict: c.id,
            choice,
        })
        .collect()
}
fn oracle(
    base: &NativeSnapshot,
    mapped: &NativeSnapshot,
    original: &NativeSnapshot,
    choice: ResolutionChoice,
) -> NativeSnapshot {
    let plan = plan_three_way(base, mapped, original, AdapterLimits::default()).unwrap();
    let resolutions: Vec<_> = plan
        .conflicts
        .iter()
        .map(|c| MergeResolution {
            conflict: c.id,
            choice,
        })
        .collect();
    apply_resolutions(
        base,
        mapped,
        original,
        &resolutions,
        AdapterLimits::default(),
    )
    .unwrap()
}
fn assert_candidate(
    session: &IndexedNativeRebaseSession<'_>,
    f: &Fixture,
    expected: &NativeSnapshot,
    revision: ContentId,
) {
    assert_eq!(session.candidate_revision().unwrap(), revision);
    assert_graph(session.candidate_index().unwrap(), expected, revision);
    assert_eq!(f.snapshot(revision), *expected);
}

#[test]
fn divergent_original_and_mapped_lineages_keep_exact_candidate_graphs_and_historical_retry() {
    let b = snapshot();
    let mut first = b.clone();
    first
        .records
        .insert(RecordKey::Element(8), opening(8, json!(4)));
    first
        .records
        .insert(RecordKey::Meta("first".into()), vec![0, 255, 0xc1]);
    let mut second = first.clone();
    second
        .records
        .insert(RecordKey::Element(8), opening(8, json!(1)));
    second.records.insert(RecordKey::Family(91), vec![]);
    let mut onto = b.clone();
    onto.records
        .insert(RecordKey::Element(8), opening(8, json!(50)));
    onto.records
        .insert(RecordKey::Element(50), element(50, "Level", json!({})));
    let f = Fixture::new(b, vec![first, second], onto, 1);
    let mut s = IndexedNativeRebaseSession::open(
        &f.repo,
        f.genesis,
        f.genesis,
        NativeRebaseLimits::default(),
        index_limits(),
    )
    .unwrap();
    assert_eq!(s.source_baseline().revision, f.plan.boundary);
    assert_candidate(&s, &f, &f.onto, f.onto_revision());
    let p = s.prepare_step(f.genesis).unwrap();
    let d1 = s
        .record_decision(&p, &choices(p.plan(), ResolutionChoice::Ours), tx(20))
        .unwrap();
    drop(p);
    let a = s
        .complete_step(
            d1.revision,
            tx(21),
            tx(22),
            "First mapped replay".into(),
            true,
        )
        .unwrap();
    assert_eq!(a.disposition, NativeRebaseDisposition::Applied);
    assert!(!a.semantically_validated);
    let first_model = a.model.as_ref().unwrap().revision;
    let expected1 = oracle(&f.base, &f.onto, &f.originals[0], ResolutionChoice::Ours);
    assert_candidate(&s, &f, &expected1, first_model);
    assert_eq!(s.source_baseline().revision, f.plan.sources[0]);
    assert_ne!(
        s.source_baseline().revision,
        s.candidate_revision().unwrap()
    );
    let p = s.prepare_step(a.checkpoint).unwrap();
    assert_eq!(p.context().original_parent, f.plan.sources[0]);
    assert_eq!(p.context().mapped_parent, first_model);
    let d2 = s
        .record_decision(&p, &choices(p.plan(), ResolutionChoice::Theirs), tx(23))
        .unwrap();
    drop(p);
    let z = s
        .complete_step(
            d2.revision,
            tx(24),
            tx(25),
            "Second mapped replay".into(),
            true,
        )
        .unwrap();
    let final_model = z.model.as_ref().unwrap().revision;
    let expected2 = oracle(
        &f.originals[0],
        &expected1,
        &f.originals[1],
        ResolutionChoice::Theirs,
    );
    assert_candidate(&s, &f, &expected2, final_model);
    assert_eq!(s.source_baseline().revision, f.plan.sources[1]);
    assert!(expected2.records.contains_key(&RecordKey::Element(50)));
    let ready = f
        .repo
        .prepare_rebase_workspace(f.genesis, z.checkpoint, MaintenanceLimits::default())
        .unwrap();
    let cancelled = f.repo.cancel_rebase(&ready, tx(26)).unwrap();
    drop(ready);
    let before = f.unchanged();
    let source = s.source_baseline();
    let old = s
        .complete_step(
            d1.revision,
            tx(21),
            tx(22),
            "First mapped replay".into(),
            true,
        )
        .unwrap();
    assert!(old.model.as_ref().unwrap().replayed && old.completion.replayed);
    assert_eq!(old.model.unwrap().revision, first_model);
    assert_eq!(f.repo.head("workspace").unwrap(), Some(cancelled.revision));
    assert_eq!(s.source_baseline(), source);
    assert_candidate(&s, &f, &expected2, final_model);
    assert_eq!(f.unchanged(), before);
    for (id, original) in f.plan.sources.iter().zip(&f.originals) {
        assert_eq!(f.snapshot(*id), *original);
    }
    assert_eq!(f.snapshot(f.plan.boundary), f.base);
}

#[test]
fn reopening_predecessor_recognizes_retained_step_and_mid_active_opens_actual_mapped_tip() {
    let b = snapshot();
    let mut first = b.clone();
    first
        .records
        .insert(RecordKey::Element(8), opening(8, json!(4)));
    let mut second = first.clone();
    second
        .records
        .insert(RecordKey::Blob(vec![255, 0]), vec![4]);
    let mut onto = b.clone();
    onto.records
        .insert(RecordKey::Element(50), element(50, "Level", json!({})));
    let f = Fixture::new(b, vec![first, second], onto, 1);
    let mut s = IndexedNativeRebaseSession::open(
        &f.repo,
        f.genesis,
        f.genesis,
        NativeRebaseLimits::default(),
        index_limits(),
    )
    .unwrap();
    let p = s.prepare_step(f.genesis).unwrap();
    let d = s
        .record_decision(&p, &choices(p.plan(), ResolutionChoice::Theirs), tx(30))
        .unwrap();
    drop(p);
    let a = s
        .complete_step(
            d.revision,
            tx(31),
            tx(32),
            "Retained mapped first step".into(),
            true,
        )
        .unwrap();
    let mapped = a.model.as_ref().unwrap().revision;
    let expected = oracle(&f.base, &f.onto, &f.originals[0], ResolutionChoice::Theirs);
    drop(s);
    let before = f.unchanged();
    let mut historical = IndexedNativeRebaseSession::open(
        &f.repo,
        f.genesis,
        f.genesis,
        NativeRebaseLimits::default(),
        index_limits(),
    )
    .unwrap();
    assert_candidate(&historical, &f, &f.onto, f.onto_revision());
    let replay = historical
        .complete_step(
            d.revision,
            tx(31),
            tx(32),
            "Retained mapped first step".into(),
            true,
        )
        .unwrap();
    assert!(replay.completion.replayed && replay.model.unwrap().replayed);
    assert_eq!(historical.source_baseline().revision, f.plan.sources[0]);
    assert_candidate(&historical, &f, &expected, mapped);
    let fresh = IndexedNativeRebaseSession::open(
        &f.repo,
        f.genesis,
        a.checkpoint,
        NativeRebaseLimits::default(),
        index_limits(),
    )
    .unwrap();
    assert_eq!(fresh.source_baseline().revision, f.plan.sources[0]);
    assert_candidate(&fresh, &f, &expected, mapped);
    assert_eq!(f.unchanged(), before);
}

#[test]
fn genuine_skip_advances_only_original_cursor_and_preserves_candidate_identity() {
    let b = snapshot();
    let mut original = b.clone();
    original
        .records
        .insert(RecordKey::Element(8), opening(8, json!(4)));
    let f = Fixture::new(b, vec![original.clone()], original, 1);
    let mut s = IndexedNativeRebaseSession::open(
        &f.repo,
        f.genesis,
        f.genesis,
        NativeRebaseLimits::default(),
        index_limits(),
    )
    .unwrap();
    let before = serde_json::to_value(s.candidate_index().unwrap().summary()).unwrap();
    let p = s.prepare_step(f.genesis).unwrap();
    let d = s
        .record_decision(&p, &choices(p.plan(), ResolutionChoice::Ours), tx(40))
        .unwrap();
    drop(p);
    let a = s
        .complete_step(
            d.revision,
            tx(41),
            tx(42),
            "Truly empty resolved replay".into(),
            true,
        )
        .unwrap();
    assert_eq!(a.disposition, NativeRebaseDisposition::Skipped);
    assert!(a.model.is_none());
    assert_eq!(s.source_baseline().revision, f.plan.sources[0]);
    assert_candidate(&s, &f, &f.onto, f.onto_revision());
    assert_eq!(
        serde_json::to_value(s.candidate_index().unwrap().summary()).unwrap(),
        before
    );
    let evidence = f.unchanged();
    s.complete_step(
        d.revision,
        tx(41),
        tx(42),
        "Truly empty resolved replay".into(),
        true,
    )
    .unwrap();
    assert_eq!(f.unchanged(), evidence);
}

fn wall(marker: u8) -> Vec<u8> {
    element(
        7,
        "Wall",
        json!({"wall_type":2,"base_level":1,"top":{"Level":{"level":4,"offset":0}},"marker":marker}),
    )
}
fn edited(
    plan: &gitb_bimopen::delta_merge::DeltaMergePlan,
    id: u64,
    key: RecordKey,
    raw: Vec<u8>,
) -> RecordResolution {
    RecordResolution {
        conflict: plan
            .conflicts
            .iter()
            .find(|c| c.key == MergeKey::Element(id))
            .unwrap()
            .id,
        choice: RecordResolutionChoice::Edited { key, raw },
    }
}
fn assert_edited(
    s: &rebase_edited::IndexedNativeRebaseSession<'_>,
    f: &Fixture,
    expected: &NativeSnapshot,
    id: ContentId,
) {
    assert_eq!(s.candidate_revision().unwrap(), id);
    assert_graph(s.candidate_index().unwrap(), expected, id);
    assert_eq!(f.snapshot(id), *expected);
}

#[test]
fn edited_placement_deletion_and_opaque_bytes_keep_the_complete_mapped_index() {
    let b = snapshot();
    let mut o1 = b.clone();
    o1.records.insert(RecordKey::Element(7), wall(1));
    o1.records.remove(&RecordKey::Element(HIGH));
    o1.records.insert(RecordKey::Blob(vec![255, 0]), vec![]);
    let mut o2 = o1.clone();
    o2.records.insert(RecordKey::Element(7), wall(3));
    o2.records.remove(&RecordKey::Family(91));
    let mut onto = b.clone();
    onto.records.insert(RecordKey::Element(7), wall(2));
    onto.records.insert(
        RecordKey::Element(HIGH),
        element(HIGH, "FutureFixtureKind", json!({"other":true})),
    );
    onto.records
        .insert(RecordKey::Meta("mapped-only".into()), vec![255, 0xc1, 0]);
    let f = Fixture::new(b, vec![o1, o2], onto, 2);
    let mut s = rebase_edited::IndexedNativeRebaseSession::open(
        &f.repo,
        f.genesis,
        f.genesis,
        rebase_edited::NativeRebaseLimits::default(),
        index_limits(),
    )
    .unwrap();
    let p = s.prepare_step(f.genesis).unwrap();
    let mut first = vec![
        edited(p.plan(), 7, RecordKey::Type(7), wall(9)),
        RecordResolution {
            conflict: p
                .plan()
                .conflicts
                .iter()
                .find(|c| c.key == MergeKey::Element(HIGH))
                .unwrap()
                .id,
            choice: RecordResolutionChoice::Delete,
        },
    ];
    first.sort_unstable_by_key(|choice| choice.conflict);
    let d = s.record_decision(&p, &first, tx(50)).unwrap();
    drop(p);
    let p = s.prepare_step(d.revision).unwrap();
    assert_eq!(
        s.retained_choices(&p).unwrap().unwrap().resolutions(),
        first.as_slice()
    );
    drop(p);
    let a = s
        .complete_step(
            d.revision,
            tx(51),
            tx(52),
            "Edited mapped type placement".into(),
            true,
        )
        .unwrap();
    assert!(!a.semantically_validated);
    let first_model = a.model.as_ref().unwrap().revision;
    let mut expected = f.onto.clone();
    expected.records.remove(&RecordKey::Element(7));
    expected.records.insert(RecordKey::Type(7), wall(9));
    expected.records.remove(&RecordKey::Element(HIGH));
    expected
        .records
        .insert(RecordKey::Blob(vec![255, 0]), vec![]);
    assert_edited(&s, &f, &expected, first_model);
    assert_eq!(s.source_baseline().revision, f.plan.sources[0]);
    let p = s.prepare_step(a.checkpoint).unwrap();
    let second = edited(p.plan(), 7, RecordKey::View(7), wall(10));
    let d2 = s
        .record_decision(&p, std::slice::from_ref(&second), tx(53))
        .unwrap();
    drop(p);
    let z = s
        .complete_step(
            d2.revision,
            tx(54),
            tx(55),
            "Edited mapped view placement".into(),
            true,
        )
        .unwrap();
    let final_model = z.model.as_ref().unwrap().revision;
    expected.records.remove(&RecordKey::Type(7));
    expected.records.insert(RecordKey::View(7), wall(10));
    expected.records.remove(&RecordKey::Family(91));
    assert_edited(&s, &f, &expected, final_model);
    assert_eq!(s.source_baseline().revision, f.plan.sources[1]);
    let before = f.unchanged();
    let source = s.source_baseline();
    let old = s
        .complete_step(
            d.revision,
            tx(51),
            tx(52),
            "Edited mapped type placement".into(),
            true,
        )
        .unwrap();
    assert!(old.completion.replayed);
    assert_eq!(s.source_baseline(), source);
    assert_edited(&s, &f, &expected, final_model);
    assert_eq!(f.unchanged(), before);
}

#[test]
fn edited_equal_to_mapped_bytes_skips_without_replacing_candidate_index() {
    let f = Fixture::simple(2);
    let mut s = rebase_edited::IndexedNativeRebaseSession::open(
        &f.repo,
        f.genesis,
        f.genesis,
        rebase_edited::NativeRebaseLimits::default(),
        index_limits(),
    )
    .unwrap();
    let p = s.prepare_step(f.genesis).unwrap();
    let choice = edited(
        p.plan(),
        8,
        RecordKey::Element(8),
        f.onto.records[&RecordKey::Element(8)].clone(),
    );
    let d = s
        .record_decision(&p, std::slice::from_ref(&choice), tx(60))
        .unwrap();
    drop(p);
    let p = s.prepare_step(d.revision).unwrap();
    assert_eq!(
        s.retained_choices(&p).unwrap().unwrap().resolutions(),
        std::slice::from_ref(&choice)
    );
    drop(p);
    let summary = serde_json::to_value(s.candidate_index().unwrap().summary()).unwrap();
    let result = s
        .complete_step(
            d.revision,
            tx(61),
            tx(62),
            "Edited exact mapped bytes".into(),
            true,
        )
        .unwrap();
    assert_eq!(
        result.disposition,
        rebase_edited::NativeRebaseDisposition::Skipped
    );
    assert!(result.model.is_none());
    assert_eq!(s.source_baseline().revision, f.plan.sources[0]);
    assert_edited(&s, &f, &f.onto, f.onto_revision());
    assert_eq!(
        serde_json::to_value(s.candidate_index().unwrap().summary()).unwrap(),
        summary
    );
}

#[test]
fn candidate_patch_limit_and_unvalidated_refusal_leave_both_cursors_and_writer_untouched() {
    let f = Fixture::simple(1);
    let mut index = index_limits();
    index.max_affected_edges = 0;
    let mut s = IndexedNativeRebaseSession::open(
        &f.repo,
        f.genesis,
        f.genesis,
        NativeRebaseLimits::default(),
        index,
    )
    .unwrap();
    let p = s.prepare_step(f.genesis).unwrap();
    let d = s
        .record_decision(&p, &choices(p.plan(), ResolutionChoice::Theirs), tx(70))
        .unwrap();
    drop(p);
    let before = f.unchanged();
    let source = s.source_baseline();
    let pending = s.pending().unwrap();
    let summary = serde_json::to_value(s.candidate_index().unwrap().summary()).unwrap();
    assert!(
        s.complete_step(
            d.revision,
            tx(71),
            tx(72),
            "Refused candidate patch".into(),
            false
        )
        .is_err()
    );
    assert!(
        s.complete_step(
            d.revision,
            tx(71),
            tx(72),
            "Refused candidate patch".into(),
            true
        )
        .is_err()
    );
    assert_eq!(s.source_baseline(), source);
    assert_eq!(s.pending().unwrap(), pending);
    assert_eq!(
        serde_json::to_value(s.candidate_index().unwrap().summary()).unwrap(),
        summary
    );
    assert_eq!(f.unchanged(), before);
    drop(s);
    let mut widened = IndexedNativeRebaseSession::open(
        &f.repo,
        f.genesis,
        d.revision,
        NativeRebaseLimits::default(),
        index_limits(),
    )
    .unwrap();
    let result = widened
        .complete_step(
            d.revision,
            tx(71),
            tx(72),
            "Refused candidate patch".into(),
            true,
        )
        .unwrap();
    assert!(!result.completion.replayed);
    let expected = oracle(&f.base, &f.onto, &f.originals[0], ResolutionChoice::Theirs);
    assert_candidate(&widened, &f, &expected, result.model.unwrap().revision);
}

#[test]
fn default_limits_fit_simple_completion_and_retained_tokens_exert_shared_pressure() {
    let f = Fixture::simple(1);
    let mut s = IndexedNativeRebaseSession::open(
        &f.repo,
        f.genesis,
        f.genesis,
        NativeRebaseLimits::default(),
        IndexLimits::default(),
    )
    .unwrap();
    let p = s.prepare_step(f.genesis).unwrap();
    let d = s
        .record_decision(&p, &choices(p.plan(), ResolutionChoice::Theirs), tx(80))
        .unwrap();
    drop(p);
    let a = s
        .complete_step(
            d.revision,
            tx(81),
            tx(82),
            "Default indexed replay".into(),
            true,
        )
        .unwrap();
    assert_eq!(s.pending().unwrap().batches, 0);
    assert_candidate(
        &s,
        &f,
        &oracle(&f.base, &f.onto, &f.originals[0], ResolutionChoice::Theirs),
        a.model.unwrap().revision,
    );
    let mut limits = NativeRebaseLimits::default();
    limits.session.max_pending_batches = 4;
    let bounded =
        IndexedNativeRebaseSession::open(&f.repo, f.genesis, f.genesis, limits, index_limits())
            .unwrap();
    let mut held = vec![bounded.prepare_step(f.genesis).unwrap()];
    let evidence = f.unchanged();
    loop {
        let usage = bounded.pending().unwrap();
        assert!(usage.batches > 0 && usage.batches <= 4);
        match bounded.prepare_step(f.genesis) {
            Ok(step) => {
                held.push(step);
                assert!(
                    held.len() <= 4,
                    "count cap must bound retained preparations"
                );
            }
            Err(error) => {
                assert!(matches!(error, gitb_bimopen::Error::Limit(_)));
                assert_eq!(bounded.pending().unwrap(), usage);
                break;
            }
        }
    }
    assert_eq!(f.unchanged(), evidence);
    drop(held);
    assert_eq!(bounded.pending().unwrap().batches, 0);
    assert!(bounded.prepare_step(f.genesis).is_ok());
}

#[test]
fn cancellation_and_stale_candidate_do_not_publish_prepared_index_or_rewind_history() {
    let f = Fixture::simple(1);
    let mut s = IndexedNativeRebaseSession::open(
        &f.repo,
        f.genesis,
        f.genesis,
        NativeRebaseLimits::default(),
        index_limits(),
    )
    .unwrap();
    let p = s.prepare_step(f.genesis).unwrap();
    let d = s
        .record_decision(&p, &choices(p.plan(), ResolutionChoice::Theirs), tx(90))
        .unwrap();
    drop(p);
    // Publish a native-framed metadata addition through the same public core handle.
    // This avoids a second physical database opener while the facade is borrowed.
    let mut identity = b"gitb/bimopen-record-id/v1\0".to_vec();
    identity.push(0);
    identity.extend(b"external");
    let digest = ContentId::hash(&identity);
    let element = ElementId::from_bytes(digest.as_bytes()[..16].try_into().unwrap());
    let mut value = b"gbbr\x01".to_vec();
    value.extend(9u32.to_be_bytes());
    value.push(0);
    value.extend(b"external");
    value.push(1);
    f.repo
        .commit(&CommitRequest {
            branch: "candidate".into(),
            transaction: tx(91),
            expected_head: Some(f.onto_revision()),
            changes: vec![Change {
                element,
                expected: None,
                value: Some(value),
            }],
            message: "Concurrent mapped metadata".into(),
        })
        .unwrap();
    let before = f.unchanged();
    let source = s.source_baseline();
    assert!(
        s.complete_step(d.revision, tx(92), tx(93), "Stale mapped head".into(), true)
            .is_err()
    );
    assert_eq!(s.source_baseline(), source);
    assert_candidate(&s, &f, &f.onto, f.onto_revision());
    assert_eq!(f.unchanged(), before);
    let prepared = f
        .repo
        .prepare_rebase_workspace(f.genesis, d.revision, MaintenanceLimits::default())
        .unwrap();
    let cancelled = f.repo.cancel_rebase(&prepared, tx(94)).unwrap();
    drop(prepared);
    let before = f.unchanged();
    assert!(
        s.complete_step(d.revision, tx(92), tx(93), "Stale mapped head".into(), true)
            .is_err()
    );
    assert_eq!(f.repo.head("workspace").unwrap(), Some(cancelled.revision));
    assert_eq!(f.unchanged(), before);
    assert_candidate(&s, &f, &f.onto, f.onto_revision());
}

#[test]
fn dirty_or_malformed_recognized_endpoints_refuse_open_without_partial_owner() {
    for which in 0..3 {
        let b = snapshot();
        let mut original = b.clone();
        original
            .records
            .insert(RecordKey::Element(8), opening(8, json!(4)));
        let mut onto = b.clone();
        onto.records
            .insert(RecordKey::Meta("mapped-only".into()), vec![0xc1]);
        match which {
            0 => {
                onto.records.insert(RecordKey::Journal(8), vec![]);
            }
            1 => {
                onto.records
                    .insert(RecordKey::Element(8), opening(8, json!("bad reference")));
            }
            2 => {
                onto.records
                    .insert(RecordKey::Meta("journal_header".into()), raw(json!({})));
            }
            _ => unreachable!(),
        }
        let f = Fixture::new(b, vec![original], onto, 1);
        let before = f.unchanged();
        assert!(
            IndexedNativeRebaseSession::open(
                &f.repo,
                f.genesis,
                f.genesis,
                NativeRebaseLimits::default(),
                index_limits()
            )
            .is_err()
        );
        assert_eq!(f.unchanged(), before);
    }
}
