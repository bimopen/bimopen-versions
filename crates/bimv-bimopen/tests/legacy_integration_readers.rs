// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
#![cfg(all(feature = "native", not(target_family = "wasm")))]
//! Exact pinned legacy observations without migration, native reinterpretation or writes.
#[path = "support/incremental_workflow_fixtures.rs"]
mod fixtures;
use bimv_bimopen::{
    AdapterLimits,
    merge::{MergeResolution, ResolutionChoice, apply_resolutions, plan_three_way},
    repository::load_snapshot,
    resolution::RecordResolutionChoice,
    workflow::{
        self, FinalizeIntegration, ResolveIntegration, dag, edited,
        history::{self, LegacyIntegrationInspection, LegacyReadLimits},
        incremental,
    },
};
use bimv_core::{
    Change, CommitRequest, ContentId, ElementId, MaintenanceLimits, Receipt, RecordReadLimits,
    Repository,
};
use fixtures::{Fixture, WORKSPACE, tx};
use serde_json::Value;
use std::fs;

fn start(f: &mut Fixture, profile: u16) -> Receipt {
    if profile >= 3 {
        f.repository
            .upgrade_merge_dag(MaintenanceLimits::default())
            .unwrap();
    }
    match profile {
        1 => workflow::start_integration(&mut f.repository, &f.start, Default::default()).unwrap(),
        2 => {
            incremental::start_incremental_integration(&f.repository, &f.start, Default::default())
                .unwrap()
        }
        3 => dag::start_dag_integration(&f.repository, &f.start, Default::default()).unwrap(),
        4 => edited::start_edited_integration(&f.repository, &f.start, Default::default()).unwrap(),
        _ => unreachable!(),
    }
}
fn json(report: LegacyIntegrationInspection) -> Value {
    match report {
        LegacyIntegrationInspection::Complete(value) => serde_json::to_value(value).unwrap(),
        LegacyIntegrationInspection::Incremental(value) => serde_json::to_value(value).unwrap(),
        LegacyIntegrationInspection::Dag(value) => serde_json::to_value(value).unwrap(),
        LegacyIntegrationInspection::Edited(value) => serde_json::to_value(value).unwrap(),
    }
}
fn old_json(f: &Fixture, profile: u16) -> Value {
    match profile {
        1 => serde_json::to_value(
            workflow::inspect_integration(&f.repository, WORKSPACE, Default::default()).unwrap(),
        )
        .unwrap(),
        2 => serde_json::to_value(
            incremental::inspect_incremental_integration(
                &f.repository,
                WORKSPACE,
                Default::default(),
            )
            .unwrap(),
        )
        .unwrap(),
        3 => serde_json::to_value(
            dag::inspect_dag_integration(&f.repository, WORKSPACE, Default::default()).unwrap(),
        )
        .unwrap(),
        4 => serde_json::to_value(
            edited::inspect_edited_integration(&f.repository, WORKSPACE, Default::default())
                .unwrap(),
        )
        .unwrap(),
        _ => unreachable!(),
    }
}
fn read_only_image(f: &Fixture) -> (Vec<u8>, ContentId) {
    (
        fs::read(f.path.join("repository.redb")).unwrap(),
        f.witness(),
    )
}
fn decide(
    f: &mut Fixture,
    profile: u16,
    head: ContentId,
    conflict: ContentId,
    number: u128,
) -> ContentId {
    let request = ResolveIntegration {
        workspace: WORKSPACE.into(),
        expected_head: head,
        conflict,
        choice: ResolutionChoice::Ours,
        transaction: tx(number),
    };
    match profile {
        1 => {
            workflow::resolve_integration(&mut f.repository, &request, Default::default()).unwrap()
        }
        2 => incremental::resolve_incremental_integration(
            &f.repository,
            &request,
            Default::default(),
        )
        .unwrap(),
        3 => dag::resolve_dag_integration(&f.repository, &request, Default::default()).unwrap(),
        4 => edited::resolve_edited_integration(
            &f.repository,
            &edited::ResolveEditedIntegration {
                workspace: WORKSPACE.into(),
                expected_head: head,
                conflict,
                choice: RecordResolutionChoice::Ours,
                transaction: tx(number),
            },
            Default::default(),
        )
        .unwrap(),
        _ => unreachable!(),
    }
    .revision
}
fn finish(f: &mut Fixture, profile: u16, head: ContentId) -> workflow::FinalizationReceipt {
    let request = FinalizeIntegration {
        workspace: WORKSPACE.into(),
        expected_head: head,
        transaction: tx(200),
        allow_unvalidated: true,
        message: "Explicit historical selections".into(),
    };
    match profile {
        1 => {
            workflow::finalize_integration(&mut f.repository, &request, Default::default()).unwrap()
        }
        2 => incremental::finalize_incremental_integration(
            &f.repository,
            &request,
            Default::default(),
        )
        .unwrap(),
        3 => dag::finalize_dag_integration(&f.repository, &request, Default::default()).unwrap(),
        4 => edited::finalize_edited_integration(&f.repository, &request, Default::default())
            .unwrap(),
        _ => unreachable!(),
    }
}
fn state(f: &Fixture, revision: ContentId) -> (ElementId, Vec<u8>) {
    f.repository
        .records(revision, RecordReadLimits::default())
        .unwrap()
        .into_iter()
        .find(|(_, bytes)| bytes.starts_with(b"bimv/bimopen-integration/"))
        .unwrap()
}
fn append(
    f: &Fixture,
    branch: &str,
    parent: ContentId,
    element: ElementId,
    expected: Option<ContentId>,
    bytes: Vec<u8>,
    number: u128,
) -> ContentId {
    f.repository
        .commit(&CommitRequest {
            branch: branch.into(),
            transaction: tx(number),
            expected_head: Some(parent),
            changes: vec![Change {
                element,
                expected,
                value: Some(bytes),
            }],
            message: "Deliberately invalid historical fixture".into(),
        })
        .unwrap()
        .revision
}

#[test]
fn all_families_pin_exact_active_resolved_and_finalized_observations_after_head_changes() {
    for profile in 1..=4 {
        let mut f = Fixture::mixed();
        let begun = start(&mut f, profile);
        let expected = old_json(&f, profile);
        let before = read_only_image(&f);
        let observed = history::inspect(&f.repository, WORKSPACE, Default::default()).unwrap();
        assert_eq!(observed.profile(), profile);
        assert_eq!(observed.workspace_head(), begun.revision);
        assert_eq!(json(observed), expected);
        assert_eq!(read_only_image(&f), before);
        let complete =
            plan_three_way(&f.base, &f.ours, &f.theirs, AdapterLimits::default()).unwrap();
        let choices: Vec<_> = complete
            .conflicts
            .iter()
            .map(|c| MergeResolution {
                conflict: c.id,
                choice: ResolutionChoice::Ours,
            })
            .collect();
        let oracle = apply_resolutions(
            &f.base,
            &f.ours,
            &f.theirs,
            &choices,
            AdapterLimits::default(),
        )
        .unwrap();
        let mut head = begun.revision;
        // Each historical family retains its own conflict-ID domain. The full
        // snapshot oracle supplies content choices, never another codec's IDs.
        let conflict_ids: Vec<ContentId> = expected["plan"]["conflicts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| serde_json::from_value(row["id"].clone()).unwrap())
            .collect();
        assert_eq!(conflict_ids.len(), complete.conflicts.len());
        for (i, conflict) in conflict_ids.into_iter().enumerate() {
            head = decide(&mut f, profile, head, conflict, 100 + i as u128);
        }
        let resolved = old_json(&f, profile);
        let result = finish(&mut f, profile, head);
        assert_eq!(
            load_snapshot(
                &f.repository,
                result.target.revision,
                AdapterLimits::default()
            )
            .unwrap(),
            oracle
        );
        assert_eq!(
            f.repository
                .bounded_revision_envelope(result.target.revision)
                .unwrap()
                .parents()
                .len(),
            if profile < 3 { 1 } else { 2 }
        );
        let finalized = old_json(&f, profile);
        append(
            &f,
            WORKSPACE,
            result.workspace.revision,
            ElementId::from_bytes([99; 16]),
            None,
            b"unknown row".to_vec(),
            300,
        );
        let before = read_only_image(&f);
        assert!(history::inspect(&f.repository, WORKSPACE, Default::default()).is_err());
        for (revision, expected) in [
            (begun.revision, &expected),
            (head, &resolved),
            (result.workspace.revision, &finalized),
        ] {
            let observed =
                history::inspect_at(&f.repository, WORKSPACE, revision, Default::default())
                    .unwrap();
            assert_eq!(observed.profile(), profile);
            assert_eq!(observed.workspace_head(), revision);
            assert_eq!(json(observed), *expected);
            assert_eq!(expected["semantically_validated"], false);
        }
        assert_eq!(read_only_image(&f), before);
    }
}

#[test]
fn discovery_refuses_unknown_ambiguous_misplaced_and_oversized_states_without_fallback() {
    for mode in 0..5 {
        let mut f = Fixture::mixed();
        let first = start(&mut f, 1);
        let (key, bytes) = state(&f, first.revision);
        let mut other = f.start.clone();
        other.workspace = "integration/other".into();
        other.transaction = tx(400);
        let second =
            incremental::start_incremental_integration(&f.repository, &other, Default::default())
                .unwrap();
        let (second_key, second_bytes) = state(&f, second.revision);
        f.repository.set_limits(Default::default()).unwrap();
        let (element, expected, value) = match mode {
            0 => (second_key, None, second_bytes),
            1 => (key, Some(Repository::blob_id(&bytes)), second_bytes),
            2 => (key, Some(Repository::blob_id(&bytes)), vec![0; 17 << 10]),
            3 => (
                key,
                Some(Repository::blob_id(&bytes)),
                b"bimv/bimopen-integration/v1\0{".to_vec(),
            ),
            _ => (
                key,
                Some(Repository::blob_id(&bytes)),
                b"bimv/bimopen-integration/v99\0{}".to_vec(),
            ),
        };
        let bad = append(&f, WORKSPACE, first.revision, element, expected, value, 401);
        let before = read_only_image(&f);
        assert!(history::inspect_at(&f.repository, WORKSPACE, bad, Default::default()).is_err());
        assert!(
            history::inspect_at(&f.repository, WORKSPACE, f.start.ours, Default::default())
                .is_err()
        );
        assert_eq!(read_only_image(&f), before);
    }
}

#[test]
fn selected_reader_still_enforces_native_history_and_workspace_limits() {
    for profile in 1..=4 {
        let mut f = Fixture::mixed();
        let begun = start(&mut f, profile);
        let before = read_only_image(&f);
        for mode in 0..7 {
            if (profile == 1 && mode >= 5) || (profile != 4 && mode == 6) {
                continue;
            }
            let mut limits = LegacyReadLimits::default();
            match mode {
                0 => limits.session.adapter.max_records = 1,
                1 => limits.max_ancestry = 1,
                2 => limits.max_workspace_records = 0,
                3 => limits.max_workspace_bytes = 1,
                4 => limits.session.adapter.max_record_bytes = 1,
                5 => limits.max_history_bytes = 1,
                _ => limits.max_owned_bytes = 1,
            }
            assert!(
                history::inspect_at(&f.repository, WORKSPACE, begun.revision, limits).is_err(),
                "profile {profile}, limit {mode}"
            );
        }
        assert!(
            history::inspect_at(
                &f.repository,
                "../invalid",
                begun.revision,
                Default::default()
            )
            .is_err()
        );
        assert!(
            history::inspect_at(
                &f.repository,
                "integration/wrong",
                begun.revision,
                Default::default()
            )
            .is_err()
        );
        assert!(
            history::inspect_at(
                &f.repository,
                WORKSPACE,
                ContentId::from_bytes([255; 32]),
                Default::default()
            )
            .is_err()
        );
        assert_eq!(read_only_image(&f), before);
    }
}

#[test]
fn all_legacy_readers_reconstruct_after_source_deleted_backup_restore() {
    for profile in 1..=4 {
        let mut f = Fixture::mixed();
        let begun = start(&mut f, profile);
        let expected = old_json(&f, profile);
        let mut bytes = Vec::new();
        f.repository
            .write_backup(&mut bytes, MaintenanceLimits::default())
            .unwrap();
        let destination = tempfile::tempdir().unwrap();
        let archive = destination.path().join("history.backup");
        fs::write(&archive, bytes).unwrap();
        assert!(f.directory.path().exists());
        drop(f.repository);
        fs::remove_dir_all(&f.path).unwrap();
        assert!(!f.path.exists());
        let (restored, _) = Repository::restore_backup(
            &archive,
            destination.path().join("restored"),
            None,
            MaintenanceLimits::default(),
        )
        .unwrap();
        let database = fs::read(destination.path().join("restored/repository.redb")).unwrap();
        let witness = fs::read(
            destination
                .path()
                .join("restored/.bimv-storage/witness.json"),
        )
        .unwrap();
        assert_eq!(
            json(
                history::inspect_at(&restored, WORKSPACE, begun.revision, Default::default())
                    .unwrap()
            ),
            expected
        );
        assert_eq!(
            fs::read(destination.path().join("restored/repository.redb")).unwrap(),
            database
        );
        assert_eq!(
            fs::read(
                destination
                    .path()
                    .join("restored/.bimv-storage/witness.json")
            )
            .unwrap(),
            witness
        );
        restored.verify(MaintenanceLimits::default()).unwrap();
    }
}
