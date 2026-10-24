// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Selected native-save ownership permits explicit exact retry without editor-consumption claims.
#![cfg(all(feature = "native", not(target_family = "wasm")))]
use gitb_bimopen::repository::session::journal::recovery::{
    SelectedNativeSave, SelectedSaveKind as RecoveredKind, SelectedSaveLimits as RecoveryLimits,
    SelectedSaveRequest as RecoveryRequest,
};
use gitb_bimopen::{
    NativeSnapshot, RecordKey,
    repository::session::{
        NativeBatch, NativeEditSession, NativeRecordChange, SessionLimits,
        journal::{JournalLimits, JournalPlan},
    },
};
use gitb_core::{
    Change, CommitRequest, ContentId, ElementId, MaintenanceLimits, ProjectId, Repository,
    TransactionId,
};
fn recover<'a>(
    repo: &'a Repository,
    request: RecoveryRequest<'_>,
    limits: RecoveryLimits,
) -> gitb_bimopen::Result<SelectedNativeSave<'a>> {
    SelectedNativeSave::open(repo, request, limits)
}
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};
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
fn key_bytes(key: &RecordKey) -> Vec<u8> {
    let (tag, bytes) = match key {
        RecordKey::Meta(v) => (0, v.as_bytes().to_vec()),
        RecordKey::Element(v) => (1, v.to_be_bytes().to_vec()),
        RecordKey::Type(v) => (2, v.to_be_bytes().to_vec()),
        RecordKey::View(v) => (3, v.to_be_bytes().to_vec()),
        RecordKey::Blob(v) => (4, v.clone()),
        RecordKey::Family(v) => (5, v.to_be_bytes().to_vec()),
        RecordKey::Journal(v) => (6, v.to_be_bytes().to_vec()),
    };
    let mut out = vec![tag];
    out.extend(bytes);
    out
}
fn short(bytes: &[u8]) -> ElementId {
    let hash = ContentId::hash(bytes);
    ElementId::from_bytes(hash.as_bytes()[..16].try_into().unwrap())
}
fn manifest_id() -> ElementId {
    short(b"gitb/bimopen-manifest-id/v1\0")
}
fn projection(key: &RecordKey, value: &[u8]) -> (ElementId, Vec<u8>) {
    let key = key_bytes(key);
    let mut identity = b"gitb/bimopen-record-id/v1\0".to_vec();
    identity.extend(&key);
    let mut envelope = b"gbbr\x01".to_vec();
    envelope.extend(u32::try_from(key.len()).unwrap().to_be_bytes());
    envelope.extend(key);
    envelope.extend(value);
    (short(&identity), envelope)
}
fn rows(snapshot: &NativeSnapshot) -> BTreeMap<ElementId, Vec<u8>> {
    let mut rows: BTreeMap<_, _> = snapshot
        .records
        .iter()
        .map(|(key, value)| projection(key, value))
        .collect();
    let mut manifest =
        b"gitb/bimopen-native-records/v1\0native=2\0identity=local-u64-v1\0".to_vec();
    manifest.extend(PROJECT.as_bytes());
    assert!(rows.insert(manifest_id(), manifest).is_none());
    rows
}
fn request(
    before: &NativeSnapshot,
    after: &NativeSnapshot,
    revision: ContentId,
    n: u128,
) -> NativeBatch {
    let mut keys: std::collections::BTreeSet<_> = before.records.keys().cloned().collect();
    keys.extend(after.records.keys().cloned());
    NativeBatch {
        projection: 1,
        native_version: 2,
        project: PROJECT,
        branch: "main".into(),
        expected_head: revision,
        transaction: tx(n),
        message: "Exact retained native save request".into(),
        changes: keys
            .into_iter()
            .filter(|k| before.records.get(k) != after.records.get(k))
            .map(|key| NativeRecordChange {
                expected_record: before
                    .records
                    .get(&key)
                    .map(|v| Repository::blob_id(&projection(&key, v).1)),
                replacement: after.records.get(&key).cloned(),
                key,
            })
            .collect(),
    }
}
fn mixed(before: &NativeSnapshot) -> NativeSnapshot {
    let mut after = before.clone();
    after.records.insert(
        RecordKey::Meta("opaque-long-metadata-key".into()),
        vec![0, 255, 0xc1],
    );
    after.records.insert(RecordKey::Blob(vec![255, 0]), vec![]);
    after.records.remove(&RecordKey::Family(91));
    let level = after.records.remove(&RecordKey::Element(1)).unwrap();
    after.records.insert(RecordKey::Type(1), level);
    after
        .records
        .insert(RecordKey::Element(8), opening(8, json!(4)));
    after
}

const LANE: &str = "save/lane";
const CONSUMER: [u8; 16] = [181; 16];
const GENERATION: u64 = 7;
const KEY: ElementId = ElementId::from_bytes(*b"GB-native-save01");
struct Archive {
    _directory: tempfile::TempDir,
    path: PathBuf,
    base: ContentId,
    stage: ContentId,
    selected: ContentId,
    model: Option<ContentId>,
    envelope: Vec<u8>,
}
#[derive(Clone, Copy)]
enum Mode {
    Pending,
    ModelOnly,
    Completed,
}
type Evidence = (
    Vec<u8>,
    Vec<u8>,
    Vec<u8>,
    Option<ContentId>,
    Option<ContentId>,
);
fn evidence(repo: &Repository, path: &Path) -> Evidence {
    let mut backup = Vec::new();
    repo.write_backup(&mut backup, MaintenanceLimits::default())
        .unwrap();
    (
        fs::read(path.join("repository.redb")).unwrap(),
        fs::read(path.join(".gitb-storage/witness.json")).unwrap(),
        backup,
        repo.head("main").unwrap(),
        repo.head(LANE).unwrap(),
    )
}
fn archive(mode: Mode) -> Archive {
    archive_initial(mode, snapshot())
}
fn archive_initial(mode: Mode, initial: NativeSnapshot) -> Archive {
    let directory = tempfile::Builder::new()
        .prefix("recovery-flow-")
        .tempdir_in(std::env::var_os("TMPDIR").expect("project-contained TMPDIR"))
        .unwrap();
    let path = directory.path().join("repository");
    let repo = Repository::create(&path, PROJECT).unwrap();
    let base = repo
        .commit(&CommitRequest {
            branch: "main".into(),
            transaction: tx(1),
            expected_head: None,
            changes: rows(&initial)
                .into_iter()
                .map(|(element, value)| Change {
                    element,
                    expected: None,
                    value: Some(value),
                })
                .collect(),
            message: "Independent exact native baseline".into(),
        })
        .unwrap()
        .revision;
    repo.create_branch(LANE, None).unwrap();
    let (stage, selected, model, envelope) = {
        let mut session =
            NativeEditSession::open(&repo, "main".into(), base, SessionLimits::default()).unwrap();
        let target = mixed(&initial);
        let batch = request(&initial, &target, base, 10);
        let prepared = session.prepare(batch).unwrap();
        let journal = session
            .prepare_journal(
                &prepared,
                &request(&initial, &target, base, 10),
                JournalPlan {
                    branch: LANE.into(),
                    intent_transaction: tx(11),
                    completion_transaction: tx(12),
                    consumer: CONSUMER,
                    generation: GENERATION,
                },
                JournalLimits::default(),
            )
            .unwrap();
        let envelope = journal.envelope().to_vec();
        let intent = session.admit_journal(&prepared, &journal).unwrap();
        let stage = intent.intent_revision();
        match mode {
            Mode::Pending => (stage, stage, None, envelope),
            Mode::ModelOnly => {
                let model = session.commit(&prepared).unwrap().receipt.revision;
                (stage, stage, Some(model), envelope)
            }
            Mode::Completed => {
                let saved = session
                    .commit_with_journal(&prepared, &journal, &intent)
                    .unwrap();
                (
                    stage,
                    saved.journal.revision,
                    Some(saved.model.receipt.revision),
                    envelope,
                )
            }
        }
    };
    drop(repo); // Every original native handle and prepared token is gone before recovery.
    Archive {
        _directory: directory,
        path,
        base,
        stage,
        selected,
        model,
        envelope,
    }
}
fn query(repo: &Repository, revision: ContentId) -> RecoveryRequest<'static> {
    RecoveryRequest {
        lane: LANE,
        revision,
        project: PROJECT,
        consumer: CONSUMER,
        generation: GENERATION,
        capabilities: repo.local_draft_capabilities().unwrap(),
    }
}
fn assert_recovery(mode: Mode, kind: RecoveredKind) {
    let a = archive(mode);
    let repo = Repository::open(&a.path).unwrap();
    let before = evidence(&repo, &a.path);
    let facts = recover(&repo, query(&repo, a.selected), RecoveryLimits::default()).unwrap();
    assert_eq!(facts.facts().kind(), kind);
    assert_eq!(facts.facts().stage_revision(), a.stage);
    assert_eq!(facts.facts().model_revision(), a.model);
    assert_eq!(facts.facts().consumer(), CONSUMER);
    assert_eq!(facts.facts().generation(), GENERATION);
    assert_eq!(
        facts.facts().completion_revision(),
        if matches!(mode, Mode::Completed) {
            Some(a.selected)
        } else {
            None
        }
    );
    facts
        .check_context(
            &repo,
            repo.local_draft_capabilities().unwrap(),
            CONSUMER,
            GENERATION,
        )
        .unwrap();
    assert_eq!(evidence(&repo, &a.path), before);
}
#[test]
fn closed_archive_pending_is_read_only() {
    assert_recovery(Mode::Pending, RecoveredKind::PendingNoModel);
}
#[test]
fn closed_archive_model_only_is_read_only() {
    assert_recovery(Mode::ModelOnly, RecoveredKind::ModelOnly);
}
#[test]
fn closed_archive_completed_is_read_only() {
    assert_recovery(Mode::Completed, RecoveredKind::Completed);
}
#[test]
fn historical_selected_completion_does_not_follow_newer_heads() {
    let a = archive(Mode::Completed);
    let repo = Repository::open(&a.path).unwrap();
    for (branch, n) in [("main", 21), (LANE, 22)] {
        let parent = repo.head(branch).unwrap();
        repo.commit(&CommitRequest {
            branch: branch.into(),
            transaction: tx(n),
            expected_head: parent,
            changes: vec![Change {
                element: ElementId::from_bytes([n as u8; 16]),
                expected: None,
                value: Some(vec![n as u8]),
            }],
            message: "Later unrelated retained head".into(),
        })
        .unwrap();
    }
    let before = evidence(&repo, &a.path);
    let facts = recover(&repo, query(&repo, a.selected), RecoveryLimits::default()).unwrap();
    assert_eq!(facts.facts().kind(), RecoveredKind::Completed);
    assert_eq!(facts.facts().model_revision(), a.model);
    assert_eq!(evidence(&repo, &a.path), before);
}
#[test]
fn wrong_context_and_budget_are_rejected_without_writing() {
    let a = archive(Mode::Completed);
    let repo = Repository::open(&a.path).unwrap();
    let before = evidence(&repo, &a.path);
    let mut q = query(&repo, a.selected);
    q.consumer = [9; 16];
    assert!(recover(&repo, q, RecoveryLimits::default()).is_err());
    let mut q = query(&repo, a.selected);
    q.generation += 1;
    assert!(recover(&repo, q, RecoveryLimits::default()).is_err());
    let mut q = query(&repo, a.selected);
    q.project = ProjectId::from_bytes([9; 16]);
    assert!(recover(&repo, q, RecoveryLimits::default()).is_err());
    let mut q = query(&repo, a.selected);
    q.lane = "save/missing";
    assert!(recover(&repo, q, RecoveryLimits::default()).is_err());
    let small = RecoveryLimits {
        max_staged_bytes: 1,
        ..RecoveryLimits::default()
    };
    assert!(recover(&repo, query(&repo, a.selected), small).is_err());
    let small = RecoveryLimits {
        journal: JournalLimits {
            max_envelope_bytes: 8,
            ..JournalLimits::default()
        },
        ..RecoveryLimits::default()
    };
    assert!(recover(&repo, query(&repo, a.selected), small).is_err());
    let small = RecoveryLimits {
        session: SessionLimits {
            max_batch_changes: 1,
            ..SessionLimits::default()
        },
        ..RecoveryLimits::default()
    };
    assert!(recover(&repo, query(&repo, a.selected), small).is_err());
    for adapter in [
        gitb_bimopen::AdapterLimits {
            max_key_bytes: 1,
            ..Default::default()
        },
        gitb_bimopen::AdapterLimits {
            max_record_bytes: 1,
            ..Default::default()
        },
    ] {
        let small = RecoveryLimits {
            session: SessionLimits {
                adapter,
                ..Default::default()
            },
            ..Default::default()
        };
        assert!(recover(&repo, query(&repo, a.selected), small).is_err());
    }
    let small = RecoveryLimits {
        session: SessionLimits {
            max_batch_bytes: 1,
            ..Default::default()
        },
        ..Default::default()
    };
    assert!(recover(&repo, query(&repo, a.selected), small).is_err());
    let defaults = RecoveryLimits::default();
    let exact = 64 * a.envelope.len()
        + defaults.session.max_pending_bytes
        + defaults.session.max_preimage_bytes
        + (64 << 10);
    let exact_limits = RecoveryLimits {
        max_staged_bytes: exact,
        ..defaults
    };
    let facts = recover(&repo, query(&repo, a.stage), exact_limits).unwrap();
    assert_eq!(facts.facts().kind(), RecoveredKind::Completed);
    assert!(
        recover(
            &repo,
            query(&repo, a.stage),
            RecoveryLimits {
                max_staged_bytes: exact - 1,
                ..defaults
            }
        )
        .is_err()
    );
    assert!(
        recover(
            &repo,
            query(&repo, a.stage),
            RecoveryLimits {
                session: SessionLimits {
                    max_pending_bytes: usize::MAX,
                    ..defaults.session
                },
                ..defaults
            }
        )
        .is_err()
    );
    let two_leases = RecoveryLimits {
        session: SessionLimits {
            max_pending_batches: 2,
            ..defaults.session
        },
        ..defaults
    };
    assert!(recover(&repo, query(&repo, a.stage), two_leases).is_err());
    let three_leases = RecoveryLimits {
        session: SessionLimits {
            max_pending_batches: 3,
            ..defaults.session
        },
        ..defaults
    };
    let held = recover(&repo, query(&repo, a.stage), three_leases).unwrap();
    assert_eq!(held.pending().unwrap().batches, 3);
    drop(held);
    assert_eq!(evidence(&repo, &a.path), before);
}
#[test]
fn recovered_facts_bind_physical_handle_and_context() {
    let a = archive(Mode::Completed);
    let b = archive(Mode::Completed);
    let repo = Repository::open(&a.path).unwrap();
    let foreign = Repository::open(&b.path).unwrap();
    let facts = recover(&repo, query(&repo, a.selected), RecoveryLimits::default()).unwrap();
    assert!(
        facts
            .check_context(
                &foreign,
                foreign.local_draft_capabilities().unwrap(),
                CONSUMER,
                GENERATION
            )
            .is_err()
    );
    assert!(
        facts
            .check_context(
                &repo,
                repo.local_draft_capabilities().unwrap(),
                [8; 16],
                GENERATION
            )
            .is_err()
    );
    assert!(
        facts
            .check_context(
                &repo,
                repo.local_draft_capabilities().unwrap(),
                CONSUMER,
                GENERATION + 1
            )
            .is_err()
    );
}
#[test]
fn pending_absence_is_not_a_reservation_or_cancellation_authority() {
    let a = archive(Mode::Pending);
    let repo = Repository::open(&a.path).unwrap();
    let before = evidence(&repo, &a.path);
    {
        let facts = recover(&repo, query(&repo, a.stage), RecoveryLimits::default()).unwrap();
        assert_eq!(facts.facts().kind(), RecoveredKind::PendingNoModel);
        assert_eq!(evidence(&repo, &a.path), before);
    }
    let mut owner =
        NativeEditSession::open(&repo, "main".into(), a.base, SessionLimits::default()).unwrap();
    let initial = snapshot();
    let target = mixed(&initial);
    let p = owner
        .prepare(request(&initial, &target, a.base, 10))
        .unwrap();
    let saved = owner.commit(&p).unwrap();
    let before = evidence(&repo, &a.path);
    let facts = recover(&repo, query(&repo, a.stage), RecoveryLimits::default()).unwrap();
    assert_eq!(facts.facts().kind(), RecoveredKind::ModelOnly);
    assert_eq!(facts.facts().model_revision(), Some(saved.receipt.revision));
    assert_eq!(facts.facts().stage_revision(), a.stage);
    assert_eq!(evidence(&repo, &a.path), before);
}
fn store_marker(a: &Archive, bytes: Vec<u8>, n: u128) -> ContentId {
    let repo = Repository::open(&a.path).unwrap();
    let current = repo.head(LANE).unwrap().unwrap();
    let old = repo.value(current, KEY).unwrap().unwrap();
    repo.commit(&CommitRequest {
        branch: LANE.into(),
        transaction: tx(n),
        expected_head: Some(current),
        changes: vec![Change {
            element: KEY,
            expected: Some(Repository::blob_id(&old)),
            value: Some(bytes),
        }],
        message: "Independent marker cannot certify native model".into(),
    })
    .unwrap()
    .revision
}
#[test]
fn unsupported_trailing_and_false_completion_markers_are_not_proof() {
    for case in 0..5 {
        let a = archive(Mode::Pending);
        let mut bytes = a.envelope.clone();
        match case {
            0 => bytes[0] = b'X',
            1 => bytes.push(0),
            2 => {
                bytes[8] = 1;
                bytes.extend_from_slice(ContentId::hash(b"missing-model").as_bytes());
            }
            3 => {
                bytes[9] ^= 1;
            }
            _ => {
                let hits: Vec<_> = bytes
                    .windows(4)
                    .enumerate()
                    .filter_map(|(i, w)| (w == b"main").then_some(i))
                    .collect();
                assert_eq!(hits.len(), 1);
                bytes[hits[0]..hits[0] + 4].copy_from_slice(b"gone");
            }
        }
        let selected = store_marker(&a, bytes, 30);
        let repo = Repository::open(&a.path).unwrap();
        let before = evidence(&repo, &a.path);
        assert!(recover(&repo, query(&repo, selected), RecoveryLimits::default()).is_err());
        assert_eq!(repo.head("main").unwrap(), Some(a.base));
        assert_eq!(evidence(&repo, &a.path), before);
    }
}

#[test]
fn ordinary_dirty_archive_recovery_does_not_claim_indexed_saved_validity() {
    let mut initial = snapshot();
    initial
        .records
        .insert(RecordKey::Journal(8), opening(8, json!(4)));
    initial.records.insert(
        RecordKey::Meta("journal_header".into()),
        raw(json!({"pending_setting":true})),
    );
    let a = archive_initial(Mode::Completed, initial);
    let repo = Repository::open(&a.path).unwrap();
    let before = evidence(&repo, &a.path);
    assert!(
        gitb_bimopen::repository::session::indexed::IndexedNativeSession::open(
            &repo,
            "main".into(),
            a.base,
            Default::default()
        )
        .is_err()
    );
    let facts = recover(&repo, query(&repo, a.selected), RecoveryLimits::default()).unwrap();
    assert_eq!(facts.facts().kind(), RecoveredKind::Completed);
    assert_eq!(facts.facts().model_revision(), a.model);
    assert_eq!(evidence(&repo, &a.path), before);
}
#[test]
fn recovery_cannot_consume_a_newer_indexed_owner_preparation() {
    let a = archive(Mode::Completed);
    let repo = Repository::open(&a.path).unwrap();
    let owner = gitb_bimopen::repository::session::indexed::IndexedNativeSession::open(
        &repo,
        "main".into(),
        a.base,
        Default::default(),
    )
    .unwrap();
    let initial = snapshot();
    let mut target = initial.clone();
    target.records.insert(RecordKey::Family(91), vec![99]);
    let pending = owner
        .prepare(request(&initial, &target, a.base, 44))
        .unwrap();
    let held_before = serde_json::to_value(owner.pending().unwrap()).unwrap();
    let index_before = serde_json::to_value(owner.index().unwrap().summary()).unwrap();
    let before = evidence(&repo, &a.path);
    let local_dirty_generation = GENERATION + 100;
    let facts = recover(&repo, query(&repo, a.selected), RecoveryLimits::default()).unwrap();
    assert_eq!(facts.facts().generation(), GENERATION);
    assert_ne!(facts.facts().generation(), local_dirty_generation);
    assert_eq!(
        serde_json::to_value(owner.pending().unwrap()).unwrap(),
        held_before
    );
    assert_eq!(
        serde_json::to_value(owner.index().unwrap().summary()).unwrap(),
        index_before
    );
    assert!(owner.retained_receipt(&pending).unwrap().is_none());
    assert_eq!(evidence(&repo, &a.path), before);
}

#[test]
fn inherited_selected_record_cannot_substitute_for_original_stage_or_completion() {
    for mode in [Mode::Pending, Mode::Completed] {
        let a = archive(mode);
        let repo = Repository::open(&a.path).unwrap();
        let selected = repo
            .commit(&CommitRequest {
                branch: LANE.into(),
                transaction: tx(50),
                expected_head: Some(a.selected),
                changes: vec![Change {
                    element: ElementId::from_bytes([50; 16]),
                    expected: None,
                    value: Some(vec![1]),
                }],
                message: "Later revision inherits but does not establish journal receipt".into(),
            })
            .unwrap()
            .revision;
        assert_eq!(
            repo.value(selected, KEY).unwrap(),
            repo.value(a.selected, KEY).unwrap()
        );
        let before = evidence(&repo, &a.path);
        assert!(recover(&repo, query(&repo, selected), RecoveryLimits::default()).is_err());
        assert_eq!(evidence(&repo, &a.path), before);
    }
}

#[test]
fn genuinely_retained_canonical_stage_with_changed_model_request_is_refused() {
    let a = archive(Mode::Pending);
    let path = a._directory.path().join("changed-fingerprint-repository");
    let repo = Repository::create(&path, PROJECT).unwrap();
    let base = repo
        .commit(&CommitRequest {
            branch: "main".into(),
            transaction: tx(1),
            expected_head: None,
            changes: rows(&snapshot())
                .into_iter()
                .map(|(element, value)| Change {
                    element,
                    expected: None,
                    value: Some(value),
                })
                .collect(),
            message: "Independent exact native baseline".into(),
        })
        .unwrap()
        .revision;
    assert_eq!(base, a.base);
    repo.create_branch(LANE, None).unwrap();
    let mut changed = a.envelope.clone();
    assert_eq!(&changed[..8], b"GBNJS001");
    changed[81..113].copy_from_slice(ContentId::hash(b"different native model request").as_bytes());
    let stage_request = CommitRequest {
        branch: LANE.into(),
        transaction: tx(11),
        expected_head: None,
        changes: vec![Change {
            element: KEY,
            expected: None,
            value: Some(changed),
        }],
        message: "Record local native save intent".into(),
    };
    let stage = repo.commit(&stage_request).unwrap().revision;
    let capabilities = repo.local_draft_capabilities().unwrap();
    assert_eq!(
        repo.retained_draft_receipt_capabilities(&stage_request, capabilities)
            .unwrap()
            .unwrap()
            .revision,
        stage
    );
    repo.verify_draft_revision(stage, &stage_request, repo.draft_limits())
        .unwrap();
    let before = evidence(&repo, &path);
    assert!(recover(&repo, query(&repo, stage), RecoveryLimits::default()).is_err());
    assert_eq!(evidence(&repo, &path), before);
}

fn corrupted_completion_is_refused(missing_blob: bool) {
    use redb::ReadableTable;
    let a = archive(Mode::Completed);
    let mut completed = a.envelope.clone();
    completed[8] = 1;
    completed.extend_from_slice(a.model.unwrap().as_bytes());
    let completion_blob = Repository::blob_id(&completed);
    let completion_request = CommitRequest {
        branch: LANE.into(),
        transaction: tx(12),
        expected_head: Some(a.stage),
        changes: vec![Change {
            element: KEY,
            expected: Some(Repository::blob_id(&a.envelope)),
            value: Some(completed),
        }],
        message: "Record local native save outcome".into(),
    };
    // Deliberately weaken this isolated adversarial copy to legacy read-only.
    // This tests intrinsic transition proofs, not protected corruption recovery.
    let database = redb::Database::open(a.path.join("repository.redb")).unwrap();
    let write = database.begin_write().unwrap();
    let objects = redb::TableDefinition::<&[u8], &[u8]>::new("objects");
    let transactions = redb::TableDefinition::<&[u8], &[u8]>::new("transactions");
    let claimed = if missing_blob {
        assert!(
            write
                .open_table(objects)
                .unwrap()
                .remove(completion_blob.as_bytes().as_slice())
                .unwrap()
                .is_some()
        );
        a.selected
    } else {
        let mut bytes = write
            .open_table(objects)
            .unwrap()
            .get(a.selected.as_bytes().as_slice())
            .unwrap()
            .unwrap()
            .value()
            .to_vec();
        assert_eq!(&bytes[..4], b"GB\x01\x02");
        assert_eq!(bytes[36], 1);
        assert_eq!(bytes[69], 1);
        bytes[69] = 0;
        bytes.drain(70..102);
        let forged = ContentId::hash(&bytes);
        write
            .open_table(objects)
            .unwrap()
            .insert(forged.as_bytes().as_slice(), bytes.as_slice())
            .unwrap();
        let mut receipt = write
            .open_table(transactions)
            .unwrap()
            .get(tx(12).as_bytes().as_slice())
            .unwrap()
            .unwrap()
            .value()
            .to_vec();
        assert_eq!(receipt.len(), 64);
        receipt[32..].copy_from_slice(forged.as_bytes());
        write
            .open_table(transactions)
            .unwrap()
            .insert(tx(12).as_bytes().as_slice(), receipt.as_slice())
            .unwrap();
        forged
    };
    write
        .open_table(redb::TableDefinition::<&str, &[u8]>::new("metadata"))
        .unwrap()
        .remove("storage")
        .unwrap();
    write.commit().unwrap();
    drop(database);
    fs::remove_dir_all(a.path.join(".gitb-storage")).unwrap();
    let legacy_status = Repository::storage_status(&a.path).unwrap();
    assert_eq!(legacy_status.state, "legacy_read_only", "{legacy_status:?}");
    let repo = Repository::open(&a.path).unwrap();
    let capabilities = repo.local_draft_capabilities().unwrap();
    // The canonical request header and retained receipt still match. They are
    // insufficient: recovery of the pending intent must verify its actual
    // retained completion transition before reporting Completed.
    assert_eq!(
        repo.retained_draft_receipt_capabilities(&completion_request, capabilities)
            .unwrap()
            .unwrap()
            .revision,
        claimed
    );
    assert!(
        repo.verify_draft_revision(claimed, &completion_request, repo.draft_limits())
            .is_err()
    );
    let before = fs::read(a.path.join("repository.redb")).unwrap();
    assert!(recover(&repo, query(&repo, a.stage), RecoveryLimits::default()).is_err());
    assert!(
        fs::read(a.path.join("repository.redb")).unwrap() == before,
        "recovery changed database bytes"
    );
    assert!(!a.path.join(".gitb-storage").exists());
    // Native-handle shutdown may flush backend bookkeeping; it lies outside
    // the recovery call. Inspect the closed archive against its own snapshot.
    drop(repo);
    let closed_after = fs::read(a.path.join("repository.redb")).unwrap();
    let legacy_status = Repository::storage_status(&a.path).unwrap();
    assert_eq!(legacy_status.state, "legacy_read_only", "{legacy_status:?}");
    assert!(
        fs::read(a.path.join("repository.redb")).unwrap() == closed_after,
        "closed path inspection changed database bytes"
    );
}

#[test]
fn matching_completion_header_with_wrong_result_root_is_refused() {
    corrupted_completion_is_refused(false);
}
#[test]
fn matching_completion_header_with_missing_written_blob_is_refused() {
    corrupted_completion_is_refused(true);
}

fn rewind(repo: &Repository, base: ContentId, original: ContentId) {
    use gitb_core::{
        RebaseOperationId,
        rebase_data::{self, RebaseDecision, RebaseMode, RebasePlan},
        ref_event::{RefGuard, RefOnto, RefState, RefUpdateRequest},
    };
    let operation = RebaseOperationId::from_bytes([176; 16]);
    let sources = vec![original];
    let plan = RebasePlan {
        project: PROJECT,
        operation,
        adapter_profile: 1,
        native_codec: 2,
        projection: 1,
        replay_mode: RebaseMode::LinearSource,
        source: "main".into(),
        original_tip: original,
        boundary: base,
        onto: RefOnto::ObservedHead {
            branch: "upstream".into(),
            revision: base,
        },
        candidate: "candidate".into(),
        archive: "archive".into(),
        workspace: "workspace".into(),
        selected_range_commitment: rebase_data::range_commitment(
            PROJECT, operation, base, &sources,
        )
        .unwrap(),
        sources,
    };
    let start = repo
        .prepare_rebase_start(&plan, MaintenanceLimits::default())
        .unwrap();
    let genesis = repo.start_rebase(&start, tx(31)).unwrap().revision;
    let active = repo
        .prepare_rebase_workspace(genesis, genesis, MaintenanceLimits::default())
        .unwrap();
    // This generic explicit skip is not a native semantic replay certificate.
    let decision = RebaseDecision {
        context: active
            .step_context(ContentId::hash(b"Explicitly retain original base"))
            .unwrap(),
        decision_profile: 1,
        payload: b"Discard selected opaque resource edit by explicit local choice".to_vec(),
    };
    let decided = repo
        .record_rebase_decision(&active, &decision, tx(32))
        .unwrap()
        .revision;
    let active = repo
        .prepare_rebase_workspace(genesis, decided, MaintenanceLimits::default())
        .unwrap();
    let ready = repo.skip_rebase_step(&active, tx(33)).unwrap().revision;
    let prepared = repo
        .prepare_rebase_workspace(genesis, ready, MaintenanceLimits::default())
        .unwrap();
    let mut guards = vec![
        RefGuard {
            branch: "archive".into(),
            state: RefState::Present(original),
        },
        RefGuard {
            branch: "candidate".into(),
            state: RefState::Present(base),
        },
        RefGuard {
            branch: "upstream".into(),
            state: RefState::Present(base),
        },
        RefGuard {
            branch: "workspace".into(),
            state: RefState::Present(ready),
        },
    ];
    guards.sort_unstable_by(|a, b| a.branch.cmp(&b.branch));
    let request = RefUpdateRequest {
        project: PROJECT,
        transaction: tx(34),
        operation,
        source: "main".into(),
        expected_source: RefState::Present(original),
        replacement_source: RefState::Present(base),
        plan_checkpoint: genesis,
        mapping_checkpoint: ready,
        ownership_checkpoint: genesis,
        selected_range_commitment: plan.selected_range_commitment,
        archive: "archive".into(),
        archive_head: original,
        onto: plan.onto,
        candidate: "candidate".into(),
        workspace: "workspace".into(),
        completion_transaction: tx(35),
        completion_message: "Explicit guarded source rewind".into(),
        read_guards: guards,
    };
    repo.publish_rebase(&prepared, &request).unwrap();
}

#[test]
fn guarded_source_rewind_preserves_historical_completed_recovery() {
    let a = archive(Mode::Completed);
    let repo = Repository::open(&a.path).unwrap();
    repo.upgrade_merge_dag(MaintenanceLimits::default())
        .unwrap();
    repo.upgrade_ref_events(MaintenanceLimits::default())
        .unwrap();
    repo.create_branch("upstream", Some(a.base)).unwrap();
    let model = a.model.unwrap();
    // Explicit generic opaque-resource skip is not native semantic replay.
    rewind(&repo, a.base, model);
    assert_eq!(repo.head("main").unwrap(), Some(a.base));
    assert_eq!(repo.head("archive").unwrap(), Some(model));
    let before = evidence(&repo, &a.path);
    // Capture the complete new profile family after the explicit upgrades.
    let facts = recover(&repo, query(&repo, a.selected), RecoveryLimits::default()).unwrap();
    assert_eq!(facts.facts().kind(), RecoveredKind::Completed);
    assert_eq!(facts.facts().model_revision(), Some(model));
    assert_eq!(repo.head("main").unwrap(), Some(a.base));
    assert_eq!(repo.head("archive").unwrap(), Some(model));
    assert_eq!(evidence(&repo, &a.path), before);
}

#[test]
fn closed_pending_owner_explicit_atomic_save_and_reopened_lost_ack_are_exact() {
    let a = archive(Mode::Pending);
    let model = {
        let repo = Repository::open(&a.path).unwrap();
        let mut owner = recover(&repo, query(&repo, a.stage), RecoveryLimits::default()).unwrap();
        assert_eq!(owner.facts().kind(), RecoveredKind::PendingNoModel);
        let saved = owner.resume_atomic().unwrap();
        assert!(!saved.model.receipt.replayed);
        assert!(!saved.journal.replayed);
        assert_eq!(saved.intent_revision, a.stage);
        let actual = gitb_bimopen::repository::load_snapshot(
            &repo,
            saved.model.receipt.revision,
            Default::default(),
        )
        .unwrap();
        assert_eq!(actual, mixed(&snapshot()));
        assert_eq!(
            repo.head("main").unwrap(),
            Some(saved.model.receipt.revision)
        );
        assert_eq!(repo.head(LANE).unwrap(), Some(saved.journal.revision));
        saved.model.receipt.revision
    };
    // All handles and typed tokens have gone; the original selected pending CID
    // is sufficient to rediscover and prove the exact historical correspondence.
    let repo = Repository::open(&a.path).unwrap();
    let mut owner = recover(&repo, query(&repo, a.stage), RecoveryLimits::default()).unwrap();
    assert_eq!(owner.facts().kind(), RecoveredKind::Completed);
    assert_eq!(owner.facts().model_revision(), Some(model));
    let before = evidence(&repo, &a.path);
    let saved = owner.resume_atomic().unwrap();
    assert!(saved.model.receipt.replayed && saved.journal.replayed);
    assert_eq!(saved.model.receipt.revision, model);
    assert_eq!(evidence(&repo, &a.path), before);
}
#[test]
fn closed_model_only_owner_never_repairs_a_missing_outcome() {
    let a = archive(Mode::ModelOnly);
    let repo = Repository::open(&a.path).unwrap();
    let mut owner = recover(&repo, query(&repo, a.stage), RecoveryLimits::default()).unwrap();
    assert_eq!(owner.facts().kind(), RecoveredKind::ModelOnly);
    let before = evidence(&repo, &a.path);
    assert!(owner.resume_atomic().is_err());
    assert_eq!(repo.head("main").unwrap(), a.model);
    assert_eq!(repo.head(LANE).unwrap(), Some(a.stage));
    assert_eq!(evidence(&repo, &a.path), before);
}
#[test]
fn actual_completion_only_marker_occupancy_aborts_missing_model_publication() {
    let a = archive(Mode::Pending);
    let repo = Repository::open(&a.path).unwrap();
    let mut completed = a.envelope.clone();
    completed[8] = 1;
    completed.extend_from_slice(ContentId::hash(b"unpublished native model").as_bytes());
    let request = CommitRequest {
        branch: LANE.into(),
        transaction: tx(12),
        expected_head: Some(a.stage),
        changes: vec![Change {
            element: KEY,
            expected: Some(Repository::blob_id(&a.envelope)),
            value: Some(completed),
        }],
        message: "Record local native save outcome".into(),
    };
    let claimed = repo.commit(&request).unwrap().revision;
    repo.verify_draft_revision(claimed, &request, repo.draft_limits())
        .unwrap();
    let before = evidence(&repo, &a.path);
    assert!(recover(&repo, query(&repo, claimed), RecoveryLimits::default()).is_err());
    let mut owner = recover(&repo, query(&repo, a.stage), RecoveryLimits::default()).unwrap();
    assert_eq!(owner.facts().kind(), RecoveredKind::PendingNoModel);
    assert!(owner.resume_atomic().is_err());
    assert_eq!(repo.head("main").unwrap(), Some(a.base));
    assert_eq!(repo.head(LANE).unwrap(), Some(claimed));
    assert_eq!(evidence(&repo, &a.path), before);
}
#[test]
fn changed_model_or_lane_head_aborts_both_fresh_pair_members() {
    for branch in ["main", LANE] {
        let a = archive(Mode::Pending);
        let repo = Repository::open(&a.path).unwrap();
        let mut owner = recover(&repo, query(&repo, a.stage), RecoveryLimits::default()).unwrap();
        let advanced = repo
            .commit(&CommitRequest {
                branch: branch.into(),
                transaction: tx(65),
                expected_head: repo.head(branch).unwrap(),
                changes: vec![Change {
                    element: ElementId::from_bytes([65; 16]),
                    expected: None,
                    value: Some(vec![1]),
                }],
                message: "Independent head advance after selected owner opening".into(),
            })
            .unwrap()
            .revision;
        let before = evidence(&repo, &a.path);
        assert!(owner.resume_atomic().is_err());
        assert_eq!(repo.head(branch).unwrap(), Some(advanced));
        assert_eq!(evidence(&repo, &a.path), before);
        if branch == LANE {
            assert_eq!(repo.head("main").unwrap(), Some(a.base));
        } else {
            assert_eq!(repo.head(LANE).unwrap(), Some(a.stage));
        }
    }
}
#[test]
fn exact_two_owner_retry_preserves_later_indexed_preparation_and_cursor() {
    use gitb_bimopen::repository::session::indexed::IndexedNativeSession;
    let a = archive(Mode::Pending);
    let repo = Repository::open(&a.path).unwrap();
    let mut first = recover(&repo, query(&repo, a.stage), RecoveryLimits::default()).unwrap();
    let mut stale = recover(&repo, query(&repo, a.stage), RecoveryLimits::default()).unwrap();
    let old_baseline = serde_json::to_value(stale.baseline()).unwrap();
    let saved = first.resume_atomic().unwrap();
    let current = saved.model.receipt.revision;
    let indexed =
        IndexedNativeSession::open(&repo, "main".into(), current, Default::default()).unwrap();
    let initial = mixed(&snapshot());
    let mut target = initial.clone();
    target
        .records
        .insert(RecordKey::Blob(vec![255, 0]), vec![99]);
    let preparation = indexed
        .prepare(request(&initial, &target, current, 66))
        .unwrap();
    let held = serde_json::to_value(indexed.pending().unwrap()).unwrap();
    let index = serde_json::to_value(indexed.index().unwrap().summary()).unwrap();
    let newer_dirty_generation = GENERATION + 1;
    let before = evidence(&repo, &a.path);
    let retried = stale.resume_atomic().unwrap();
    assert!(retried.model.receipt.replayed && retried.journal.replayed);
    assert_eq!(retried.model.receipt.revision, current);
    assert_eq!(
        serde_json::to_value(stale.baseline()).unwrap(),
        old_baseline
    );
    assert_eq!(
        serde_json::to_value(indexed.pending().unwrap()).unwrap(),
        held
    );
    assert_eq!(
        serde_json::to_value(indexed.index().unwrap().summary()).unwrap(),
        index
    );
    assert!(indexed.retained_receipt(&preparation).unwrap().is_none());
    assert_ne!(stale.facts().generation(), newer_dirty_generation);
    assert_eq!(evidence(&repo, &a.path), before);
}
#[test]
fn selected_owner_capability_drift_refuses_retry_without_writing() {
    let a = archive(Mode::Pending);
    let repo = Repository::open(&a.path).unwrap();
    let old = repo.local_draft_capabilities().unwrap();
    let mut owner = recover(&repo, query(&repo, a.stage), RecoveryLimits::default()).unwrap();
    repo.upgrade_merge_dag(MaintenanceLimits::default())
        .unwrap();
    let new = repo.local_draft_capabilities().unwrap();
    assert_ne!(old, new);
    let before = evidence(&repo, &a.path);
    assert!(
        owner
            .check_context(&repo, old, CONSUMER, GENERATION)
            .is_err()
    );
    assert!(
        owner
            .check_context(&repo, new, CONSUMER, GENERATION)
            .is_err()
    );
    assert!(owner.resume_atomic().is_err());
    assert_eq!(evidence(&repo, &a.path), before);
}

#[test]
fn previously_pending_owner_refuses_a_later_standalone_model_without_outcome_repair() {
    let a = archive(Mode::Pending);
    let repo = Repository::open(&a.path).unwrap();
    let mut owner = recover(&repo, query(&repo, a.stage), RecoveryLimits::default()).unwrap();
    assert_eq!(owner.facts().kind(), RecoveredKind::PendingNoModel);
    let baseline = owner.baseline();
    let pending = owner.pending().unwrap();
    let model = {
        let mut writer =
            NativeEditSession::open(&repo, "main".into(), a.base, SessionLimits::default())
                .unwrap();
        let initial = snapshot();
        let target = mixed(&initial);
        let prepared = writer
            .prepare(request(&initial, &target, a.base, 10))
            .unwrap();
        writer.commit(&prepared).unwrap().receipt.revision
    };
    let before = evidence(&repo, &a.path);
    assert!(owner.resume_atomic().is_err());
    assert_eq!(owner.baseline(), baseline);
    assert_eq!(owner.pending().unwrap(), pending);
    assert_eq!(repo.head("main").unwrap(), Some(model));
    assert_eq!(repo.head(LANE).unwrap(), Some(a.stage));
    assert_eq!(evidence(&repo, &a.path), before);
}
