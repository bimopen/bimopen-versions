// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
#![cfg(all(feature = "native", not(target_family = "wasm")))]

use gitb_core::{
    Change, CommitRequest, ElementId, MaintenanceLimits, ProjectId, Repository, TransactionId,
};
use gitb_exchange::{ExchangeLimits, stage_bundle, write_bundle};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
};

fn archive(repository: &Repository) -> Vec<u8> {
    let mut bytes = Vec::new();
    repository
        .write_backup(&mut bytes, MaintenanceLimits::default())
        .unwrap();
    bytes
}
fn witness(path: &Path) -> Vec<u8> {
    fs::read(path.join(".gitb-storage/witness.json")).unwrap()
}
fn change_profile(raw: &[u8], magic: u8, profile: u8) -> Vec<u8> {
    let mut changed = raw.to_vec();
    changed[6] = magic;
    let length = u64::from_be_bytes(changed[8..16].try_into().unwrap()) as usize;
    let field = b"{\"profile\":";
    assert_eq!(&changed[16..16 + field.len()], field);
    assert!(changed[16 + field.len()].is_ascii_digit());
    changed[16 + field.len()] = b'0' + profile;
    let _: serde_json::Value = serde_json::from_slice(&changed[16..16 + length]).unwrap();
    let end = changed.len() - 32;
    let checksum = Sha256::digest(&changed[..end]);
    changed[end..].copy_from_slice(&checksum);
    changed
}

#[test]
fn profile_three_cannot_claim_plain_or_dag_payload_even_with_valid_outer_checksum() {
    for dag in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("source");
        let mut repository = Repository::create(&path, ProjectId::from_bytes([77; 16])).unwrap();
        if dag {
            repository
                .upgrade_merge_dag(MaintenanceLimits::default())
                .unwrap();
        }
        let before = archive(&repository);
        let floor = witness(&path);
        let bundle = directory.path().join("original.bundle");
        let limits = ExchangeLimits::default();
        write_bundle(&mut repository, &[], &bundle, directory.path(), limits).unwrap();
        let valid = stage_bundle(&bundle, directory.path(), limits).unwrap();
        drop(valid);
        let raw = fs::read(&bundle).unwrap();
        assert_eq!(
            &raw[..8],
            if dag {
                b"GBEXCH\x02\0"
            } else {
                b"GBEXCH\x01\0"
            }
        );
        let altered = directory.path().join("altered.bundle");
        fs::write(&altered, change_profile(&raw, 3, 3)).unwrap();
        let error = match stage_bundle(&altered, directory.path(), limits) {
            Ok(_) => panic!("profile three must retain reference-event capability in its payload"),
            Err(error) => error,
        };
        assert!(
            error.to_string().contains("payload capability mismatch"),
            "{error}"
        );
        assert_eq!(archive(&repository), before);
        assert_eq!(witness(&path), floor);
    }
}

#[test]
fn new_outer_magic_and_header_profile_must_match_before_restore() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source");
    let mut repository = Repository::create(&path, ProjectId::from_bytes([78; 16])).unwrap();
    let bundle = directory.path().join("original.bundle");
    let limits = ExchangeLimits::default();
    write_bundle(&mut repository, &[], &bundle, directory.path(), limits).unwrap();
    let before = archive(&repository);
    let floor = witness(&path);
    let raw = fs::read(&bundle).unwrap();
    for (index, (magic, profile)) in [(3, 1), (1, 3)].into_iter().enumerate() {
        let altered = directory.path().join(format!("mismatch-{index}.bundle"));
        fs::write(&altered, change_profile(&raw, magic, profile)).unwrap();
        let error = match stage_bundle(&altered, directory.path(), limits) {
            Ok(_) => panic!("mixed exchange framing must not select a capability"),
            Err(error) => error,
        };
        assert!(
            error.to_string().contains("framing capability mismatch"),
            "{error}"
        );
        assert_eq!(archive(&repository), before);
        assert_eq!(witness(&path), floor);
    }
}

fn transaction(n: u8) -> TransactionId {
    TransactionId::from_bytes([n; 16])
}

struct Published {
    // Close native storage before removing its temporary parent on Windows.
    repository: Repository,
    path: PathBuf,
    event: gitb_core::ref_event::RefUpdateEvent,
    original: gitb_core::ContentId,
    boundary: gitb_core::ContentId,
    completion: gitb_core::ContentId,
    directory: tempfile::TempDir,
}

fn published() -> Published {
    use gitb_core::rebase_data::{
        self, OriginalDeltaEntry, RebaseDecision, RebaseMode, RebasePlan, RebaseStepContext,
    };
    use gitb_core::ref_event::{RefGuard, RefOnto, RefState, RefUpdateEvent, RefUpdateRequest};
    use gitb_core::{ContentId, RebaseOperationId};
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source");
    let repository = Repository::create(&path, ProjectId::from_bytes([180; 16])).unwrap();
    let element = ElementId::from_bytes([7; 16]);
    let boundary = repository
        .commit(&CommitRequest {
            branch: "main".into(),
            transaction: transaction(1),
            expected_head: None,
            changes: vec![Change {
                element,
                expected: None,
                value: Some(b"boundary".to_vec()),
            }],
            message: "Retained boundary".into(),
        })
        .unwrap()
        .revision;
    let original = repository
        .commit(&CommitRequest {
            branch: "main".into(),
            transaction: transaction(2),
            expected_head: Some(boundary),
            changes: vec![Change {
                element,
                expected: Some(Repository::blob_id(b"boundary")),
                value: Some(b"original".to_vec()),
            }],
            message: "Selected original change".into(),
        })
        .unwrap()
        .revision;
    repository.create_branch("onto", Some(boundary)).unwrap();
    repository
        .upgrade_merge_dag(MaintenanceLimits::default())
        .unwrap();
    repository
        .upgrade_ref_events(MaintenanceLimits::default())
        .unwrap();
    let project = repository.project();
    let operation = RebaseOperationId::from_bytes([190; 16]);
    let sources = vec![original];
    let selected_range_commitment =
        rebase_data::range_commitment(project, operation, boundary, &sources).unwrap();
    let plan = RebasePlan {
        project,
        operation,
        adapter_profile: 1,
        native_codec: 2,
        projection: 1,
        replay_mode: RebaseMode::LinearSource,
        source: "main".into(),
        original_tip: original,
        boundary,
        onto: RefOnto::ObservedHead {
            branch: "onto".into(),
            revision: boundary,
        },
        candidate: "candidate".into(),
        archive: "archive".into(),
        workspace: "workspace".into(),
        sources,
        selected_range_commitment,
    };
    let genesis = {
        let prepared = repository
            .prepare_rebase_start(&plan, MaintenanceLimits::default())
            .unwrap();
        repository
            .start_rebase(&prepared, transaction(10))
            .unwrap()
            .revision
    };
    let old_delta_commitment = rebase_data::original_delta_commitment(
        project,
        boundary,
        original,
        &[OriginalDeltaEntry {
            element,
            old: Some(Repository::blob_id(b"boundary")),
            new: Some(Repository::blob_id(b"original")),
        }],
        1,
    )
    .unwrap();
    let decision = RebaseDecision {
        context: RebaseStepContext {
            project,
            operation,
            plan: plan.id().unwrap(),
            selected_range_commitment,
            index: 0,
            original,
            original_parent: boundary,
            mapped_parent: boundary,
            workspace_predecessor: genesis,
            old_delta_commitment,
            adapter_context_commitment: ContentId::hash(b"explicit opaque declared skip"),
        },
        decision_profile: 1,
        payload: b"Declared generic choice; no native semantic proof".to_vec(),
    };
    let chosen = {
        let prepared = repository
            .prepare_rebase_workspace(genesis, genesis, MaintenanceLimits::default())
            .unwrap();
        repository
            .record_rebase_decision(&prepared, &decision, transaction(11))
            .unwrap()
            .revision
    };
    let ready = {
        let prepared = repository
            .prepare_rebase_workspace(genesis, chosen, MaintenanceLimits::default())
            .unwrap();
        repository
            .skip_rebase_step(&prepared, transaction(12))
            .unwrap()
            .revision
    };
    let mut guards = vec![
        RefGuard {
            branch: "archive".into(),
            state: RefState::Present(original),
        },
        RefGuard {
            branch: "candidate".into(),
            state: RefState::Present(boundary),
        },
        RefGuard {
            branch: "onto".into(),
            state: RefState::Present(boundary),
        },
        RefGuard {
            branch: "workspace".into(),
            state: RefState::Present(ready),
        },
    ];
    guards.sort_by(|a, b| a.branch.cmp(&b.branch));
    let event = RefUpdateEvent::new(RefUpdateRequest {
        project,
        transaction: transaction(90),
        operation,
        source: "main".into(),
        expected_source: RefState::Present(original),
        replacement_source: RefState::Present(boundary),
        plan_checkpoint: genesis,
        mapping_checkpoint: ready,
        ownership_checkpoint: genesis,
        selected_range_commitment,
        archive: "archive".into(),
        archive_head: original,
        onto: plan.onto.clone(),
        candidate: "candidate".into(),
        workspace: "workspace".into(),
        completion_transaction: transaction(91),
        completion_message: "Complete explicit declared publication".into(),
        read_guards: guards,
    })
    .unwrap();
    let receipt = {
        let prepared = repository
            .prepare_rebase_workspace(genesis, ready, MaintenanceLimits::default())
            .unwrap();
        repository
            .publish_rebase(&prepared, &event.request)
            .unwrap()
    };
    assert!(!receipt.replayed);
    assert!(!receipt.completion.replayed);
    assert_eq!(receipt.event_id, event.id().unwrap());
    assert_eq!(repository.head("main").unwrap(), Some(boundary));
    assert_eq!(repository.head("archive").unwrap(), Some(original));
    assert_eq!(
        repository.head("workspace").unwrap(),
        Some(receipt.completion.revision)
    );
    Published {
        repository,
        path,
        event,
        original,
        boundary,
        completion: receipt.completion.revision,
        directory,
    }
}

fn event_payload_tail(bytes: &[u8], event: &gitb_core::ref_event::RefUpdateEvent) {
    let canonical = event.canonical_bytes().unwrap();
    let offset = bytes.len() - 32 - canonical.len() - 24;
    assert_eq!(
        &bytes[offset..offset + 16],
        event.request.transaction.as_bytes()
    );
    assert_eq!(
        &bytes[offset + 16..offset + 24],
        &(canonical.len() as u64).to_be_bytes()
    );
    assert_eq!(&bytes[offset + 24..bytes.len() - 32], canonical);
}

#[test]
fn operational_profile_three_preserves_exact_event_and_reports_each_audit_pass() {
    let mut fixture = published();
    let limits = ExchangeLimits::default();
    let before = archive(&fixture.repository);
    let floor = witness(&fixture.path);
    let path = fixture.directory.path().join("events.bundle");
    let report = write_bundle(
        &mut fixture.repository,
        &[],
        &path,
        fixture.directory.path(),
        limits,
    )
    .unwrap();
    assert_eq!(report.verification.ref_events, 1);
    let raw = fs::read(&path).unwrap();
    assert_eq!(&raw[..8], b"GBEXCH\x03\0");
    let metadata_bytes = u64::from_be_bytes(raw[8..16].try_into().unwrap()) as usize;
    let header: serde_json::Value = serde_json::from_slice(&raw[16..16 + metadata_bytes]).unwrap();
    assert_eq!(header["profile"], 3);
    let payload = &raw[16 + metadata_bytes..raw.len() - 32];
    assert_eq!(payload, before);
    assert_eq!(&payload[..8], b"GBBACK\x06\0");
    event_payload_tail(payload, &fixture.event);
    let staged = stage_bundle(&path, fixture.directory.path(), limits).unwrap();
    assert_eq!(staged.report().verification.ref_events, 1);
    assert_eq!(
        staged.report().ref_event_audit,
        staged.report().verification.ref_event_audit
    );
    // Export checks its source once and its private restoration once. The
    // independent staging pass observes the same immutable typed history.
    let one = report.verification.ref_event_audit;
    assert_eq!(staged.report().ref_event_audit, one);
    assert!(one.workspace_revisions > 0);
    let mut twice = one;
    twice.immutable_fetches *= 2;
    twice.immutable_bytes *= 2;
    twice.workspace_revisions *= 2;
    twice.row_work *= 2;
    twice.delta_work *= 2;
    twice.model_edges *= 2;
    assert_eq!(report.ref_event_audit, twice);
    assert_eq!(
        fixture.repository.head("workspace").unwrap(),
        Some(fixture.completion)
    );
    assert_eq!(
        fixture.repository.head("archive").unwrap(),
        Some(fixture.original)
    );
    assert_eq!(archive(&fixture.repository), before);
    assert_eq!(witness(&fixture.path), floor);
}

#[test]
fn catalog_import_forwards_event_evidence_without_executing_it_or_growing_observations() {
    use gitb_core::NodeId;
    use gitb_exchange::{
        ImportRequest, PublishRequest, export, import, initialize, list, publish, tracking_ref,
    };
    let mut source = published();
    let limits = ExchangeLimits::default();
    let initial = initialize(&mut source.repository, transaction(100), limits).unwrap();
    let publication = publish(
        &mut source.repository,
        &PublishRequest {
            branch: "main".into(),
            origin: NodeId::from_bytes([201; 16]),
            expected_head: Some(source.boundary),
            expected_catalog_head: initial.head,
            transaction: transaction(101),
        },
        limits,
    )
    .unwrap();
    let outgoing = source.directory.path().join("outgoing.bundle");
    let sent = export(
        &mut source.repository,
        &outgoing,
        source.directory.path(),
        limits,
    )
    .unwrap();
    assert_eq!(sent.verification.ref_events, 1);
    let target_path = source.directory.path().join("target");
    let mut target = Repository::create(&target_path, source.repository.project()).unwrap();
    target
        .upgrade_merge_dag(MaintenanceLimits::default())
        .unwrap();
    target
        .upgrade_ref_events(MaintenanceLimits::default())
        .unwrap();
    let initial_target = initialize(&mut target, transaction(102), limits).unwrap();
    let request = ImportRequest {
        transaction: transaction(103),
        expected_catalog_head: initial_target.head,
        expected_bundle: Some(sent.checksum),
    };
    let received = import(
        &mut target,
        &outgoing,
        source.directory.path(),
        &request,
        limits,
    )
    .unwrap();
    assert_eq!(received.intake.ref_events_inserted, 1);
    assert_eq!(received.intake.source.ref_events, 1);
    assert_eq!(received.catalog.advertisements, 1);
    assert_eq!(target.head("main").unwrap(), None);
    assert!(target.head("workspace").is_err());
    assert_eq!(
        target
            .head(&tracking_ref(publication.advertisement.id()))
            .unwrap(),
        Some(source.boundary)
    );
    assert_eq!(
        target
            .verify(MaintenanceLimits::default())
            .unwrap()
            .ref_events,
        1
    );
    event_payload_tail(&archive(&target), &source.event);
    let target_bytes = archive(&target);
    let target_floor = witness(&target_path);
    let replay = import(
        &mut target,
        &outgoing,
        source.directory.path(),
        &request,
        limits,
    )
    .unwrap();
    assert!(replay.intake.catalog.as_ref().unwrap().replayed);
    assert_eq!(
        replay.intake.catalog.as_ref().unwrap().revision,
        received.intake.catalog.as_ref().unwrap().revision
    );
    assert_eq!(replay.intake.ref_events_inserted, 0);
    assert_eq!(replay.intake.ref_events_deduplicated, 1);
    assert_eq!(archive(&target), target_bytes);
    assert_eq!(witness(&target_path), target_floor);
    let forwarded = source.directory.path().join("forwarded.bundle");
    let forward = export(&mut target, &forwarded, source.directory.path(), limits).unwrap();
    assert_eq!(forward.advertisements, 1);
    let staged = stage_bundle(&forwarded, source.directory.path(), limits).unwrap();
    assert_eq!(
        staged.advertisements(),
        std::slice::from_ref(&publication.advertisement)
    );
    assert_eq!(staged.report().verification.ref_events, 1);
    drop(staged);
    let back = ImportRequest {
        transaction: transaction(104),
        expected_catalog_head: publication.catalog.head,
        expected_bundle: Some(forward.checksum),
    };
    let first_back = import(
        &mut source.repository,
        &forwarded,
        source.directory.path(),
        &back,
        limits,
    )
    .unwrap();
    assert_eq!(first_back.catalog.advertisements, 1);
    assert_eq!(first_back.advertisements_added, 0);
    assert!(first_back.intake.catalog.is_none());
    let source_bytes = archive(&source.repository);
    let source_floor = witness(&source.path);
    let again = import(
        &mut source.repository,
        &forwarded,
        source.directory.path(),
        &back,
        limits,
    )
    .unwrap();
    assert_eq!(again.advertisements_added, 0);
    assert_eq!(again.intake.ref_events_inserted, 0);
    assert_eq!(again.intake.ref_events_deduplicated, 1);
    assert_eq!(archive(&source.repository), source_bytes);
    assert_eq!(witness(&source.path), source_floor);
    assert_eq!(
        source.repository.head("main").unwrap(),
        Some(source.boundary)
    );
    assert_eq!(
        list(&source.repository, None, 100, limits).unwrap().items,
        list(&target, None, 100, limits).unwrap().items
    );
}
