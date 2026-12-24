// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
#![cfg(all(feature = "native", not(target_family = "wasm")))]
//! Durable edited bytes and real model parents, independently checked as whole snapshots.
#[path = "support/incremental_workflow_fixtures.rs"]
mod fixtures;
use bimv_bimopen::{
    AdapterLimits, RecordKey,
    merge::MergeKey,
    native,
    repository::load_snapshot,
    resolution::RecordResolutionChoice as Choice,
    workflow::{
        FinalizeIntegration,
        edited::{
            EditedIntegrationLimits, ResolveEditedIntegration,
            finalize_edited_integration as finalize, inspect_edited_integration as inspect,
            resolve_edited_integration as resolve, start_edited_integration as start,
        },
    },
};
use bimv_core::{ContentId, MaintenanceLimits, Repository};
use fixtures::{Fixture, HIGH, WORKSPACE, base, element, import, tx};
use std::fs;
fn migrated(f: Fixture) -> Fixture {
    f.repository
        .upgrade_merge_dag(MaintenanceLimits::default())
        .unwrap();
    f
}
fn finish_request(head: ContentId) -> FinalizeIntegration {
    FinalizeIntegration {
        workspace: WORKSPACE.into(),
        expected_head: head,
        transaction: tx(90),
        allow_unvalidated: true,
        message: "Retain explicit edited whole records".into(),
    }
}
fn durable(f: &Fixture) -> (ContentId, Vec<u8>) {
    let mut bytes = Vec::new();
    f.repository
        .write_backup(&mut bytes, MaintenanceLimits::default())
        .unwrap();
    (f.witness(), bytes)
}
fn decision(
    head: ContentId,
    conflict: ContentId,
    choice: Choice,
    n: u128,
) -> ResolveEditedIntegration {
    ResolveEditedIntegration {
        workspace: WORKSPACE.into(),
        expected_head: head,
        conflict,
        choice,
        transaction: tx(n),
    }
}
fn element_conflict(f: &Fixture) -> (ContentId, ContentId) {
    let begun = start(&f.repository, &f.start, EditedIntegrationLimits::default()).unwrap();
    let state = inspect(&f.repository, WORKSPACE, EditedIntegrationLimits::default()).unwrap();
    assert_eq!(state.metadata.profile, 4);
    assert_eq!(state.plan.profile, 2);
    (
        begun.revision,
        state
            .plan
            .conflicts
            .iter()
            .find(|c| c.key == MergeKey::Element(7))
            .unwrap()
            .id,
    )
}

#[test]
fn legacy_pair_vectors_remain_exact() {
    let f = migrated(Fixture::mixed());
    let limits = EditedIntegrationLimits::default();
    let begun = start(&f.repository, &f.start, limits).unwrap();
    let plan = inspect(&f.repository, WORKSPACE, limits).unwrap();
    let mut head = begun.revision;
    for (i, c) in plan.plan.conflicts.iter().enumerate() {
        let choice = if c.key == MergeKey::Element(7) {
            Choice::Edited {
                key: RecordKey::Element(7),
                raw: element(7, 23),
            }
        } else {
            Choice::Ours
        };
        head = resolve(
            &f.repository,
            &decision(head, c.id, choice, 20 + i as u128),
            limits,
        )
        .unwrap()
        .revision;
    }
    let receipt = finalize(&f.repository, &finish_request(head), limits).unwrap();
    let mut archive = Vec::new();
    f.repository
        .write_backup(&mut archive, MaintenanceLimits::default())
        .unwrap();
    // Frozen from the retained handlers before atomic-service consolidation.
    assert_eq!(
        (
            receipt.target.revision.to_string(),
            receipt.workspace.revision.to_string(),
            bimv_core::ContentId::hash(&archive).to_string()
        ),
        (
            "ca5ddf7148d93b06c13daf9b8311bbd7418e14b0be32317e2988500e16e4f99c".to_string(),
            "eac3981026afcdbd2c90701827b241145afe68e7073ac966efd226e57b06f101".to_string(),
            "260e99218efad08c0e0eb2381fc10c0c2ca70d02d9497a834317331e66aecde3".to_string()
        )
    );
}
#[test]
fn mixed_edited_alternatives_match_manual_full_snapshot_and_real_parent_oracle() {
    let f = migrated(Fixture::mixed());
    let limits = EditedIntegrationLimits::default();
    let begun = start(&f.repository, &f.start, limits).unwrap();
    let state = inspect(&f.repository, WORKSPACE, limits).unwrap();
    assert_eq!(state.metadata.profile, 4);
    assert!(!state.semantically_validated);
    assert_eq!(state.plan.conflicts.len(), 4);
    let mut head = begun.revision;
    for (i, c) in state.plan.conflicts.iter().enumerate() {
        let choice = match &c.key {
            MergeKey::Element(7) => Choice::Edited {
                key: RecordKey::Element(7),
                raw: element(7, 9),
            },
            MergeKey::Element(id) if *id == HIGH => Choice::Edited {
                key: RecordKey::Element(HIGH),
                raw: element(HIGH, 9),
            },
            MergeKey::Element(101) => Choice::Edited {
                key: RecordKey::Type(101),
                raw: element(101, 9),
            },
            MergeKey::Record(RecordKey::Family(8)) => Choice::Edited {
                key: RecordKey::Family(8),
                raw: Vec::new(),
            },
            _ => panic!("unexpected fixture conflict"),
        };
        head = resolve(
            &f.repository,
            &decision(head, c.id, choice, 20 + i as u128),
            limits,
        )
        .unwrap()
        .revision;
    }
    let ready = inspect(&f.repository, WORKSPACE, limits).unwrap();
    assert_eq!(ready.unresolved, 0);
    assert!(ready.candidate_available);
    assert!(!ready.semantically_validated);
    let result = finalize(&f.repository, &finish_request(head), limits).unwrap();
    let mut expected = f.ours.clone();
    expected
        .records
        .insert(RecordKey::Element(7), element(7, 9));
    expected.records.remove(&RecordKey::View(HIGH));
    expected
        .records
        .insert(RecordKey::Element(HIGH), element(HIGH, 9));
    expected.records.remove(&RecordKey::Element(101));
    expected
        .records
        .insert(RecordKey::Type(101), element(101, 9));
    expected.records.insert(RecordKey::Family(8), Vec::new());
    expected
        .records
        .insert(RecordKey::Blob(vec![255, 0, 128]), Vec::new());
    expected.records.remove(&RecordKey::View(9));
    assert_eq!(
        load_snapshot(
            &f.repository,
            result.target.revision,
            AdapterLimits::default()
        )
        .unwrap(),
        expected
    );
    let model = f
        .repository
        .bounded_revision_envelope(result.target.revision)
        .unwrap();
    assert!(model.is_merge());
    assert_eq!(model.parents(), &[f.start.ours, f.start.theirs]);
    let path = f.directory.path().join("edited-native.bimopen");
    native::write_new(&expected, &path, AdapterLimits::default()).unwrap();
    assert_eq!(
        native::read_exported_copy(&path, AdapterLimits::default()).unwrap(),
        expected
    );
    assert_eq!(
        load_snapshot(&f.repository, f.start.base, AdapterLimits::default()).unwrap(),
        f.base
    );
    assert_eq!(
        load_snapshot(&f.repository, f.start.theirs, AdapterLimits::default()).unwrap(),
        f.theirs
    );
    f.repository.verify(MaintenanceLimits::default()).unwrap();
}
#[test]
fn partial_choices_replacement_and_exact_historical_retries_preserve_newer_heads() {
    let mut f = migrated(Fixture::mixed());
    let l = EditedIntegrationLimits::default();
    let begun = start(&f.repository, &f.start, l).unwrap();
    let state = inspect(&f.repository, WORKSPACE, l).unwrap();
    let first = decision(begun.revision, state.plan.conflicts[0].id, Choice::Ours, 30);
    let original = resolve(&f.repository, &first, l).unwrap();
    let partial = inspect(&f.repository, WORKSPACE, l).unwrap();
    assert_eq!(partial.unresolved, 3);
    let before = durable(&f);
    assert!(finalize(&f.repository, &finish_request(original.revision), l).is_err());
    assert_eq!(durable(&f), before);
    let c = state
        .plan
        .conflicts
        .iter()
        .find(|c| c.key == MergeKey::Element(7))
        .unwrap();
    let replaced = decision(
        original.revision,
        c.id,
        Choice::Edited {
            key: RecordKey::Element(7),
            raw: element(7, 11),
        },
        31,
    );
    let mut head = resolve(&f.repository, &replaced, l).unwrap().revision;
    for (i, c) in state.plan.conflicts.iter().enumerate() {
        if c.key == MergeKey::Element(7) {
            continue;
        }
        head = resolve(
            &f.repository,
            &decision(head, c.id, Choice::Theirs, 40 + i as u128),
            l,
        )
        .unwrap()
        .revision;
    }
    let ready = inspect(&f.repository, WORKSPACE, l).unwrap();
    assert!(
        ready
            .resolutions
            .iter()
            .any(|r| r.conflict == replaced.conflict && r.choice == replaced.choice)
    );
    let request = finish_request(head);
    let result = finalize(&f.repository, &request, l).unwrap();
    let mut later = load_snapshot(
        &f.repository,
        result.target.revision,
        AdapterLimits::default(),
    )
    .unwrap();
    later
        .records
        .insert(RecordKey::Meta("later".into()), vec![255, 0]);
    let new_head = import(
        &mut f.repository,
        &later,
        "main",
        100,
        Some(result.target.revision),
    );
    let unchanged = durable(&f);
    assert_eq!(
        resolve(&f.repository, &first, l).unwrap().revision,
        original.revision
    );
    assert_eq!(
        finalize(&f.repository, &request, l)
            .unwrap()
            .target
            .revision,
        result.target.revision
    );
    assert_eq!(f.repository.head("main").unwrap(), Some(new_head));
    assert_eq!(durable(&f), unchanged);
}
#[test]
fn edited_placement_never_changes_identity_and_dirty_endpoints_are_refused() {
    let mut o = base();
    let mut t = o.clone();
    o.records.insert(RecordKey::Element(7), element(7, 1));
    t.records.insert(RecordKey::Element(7), element(7, 2));
    let f = migrated(Fixture::new(base(), o, t));
    let (head, c) = element_conflict(&f);
    let before = durable(&f);
    for (key, raw) in [
        (RecordKey::Element(8), element(8, 3)),
        (RecordKey::Type(7), element(8, 3)),
        (
            RecordKey::Meta("version".into()),
            3u32.to_le_bytes().to_vec(),
        ),
        (RecordKey::Journal(7), element(7, 3)),
    ] {
        assert!(
            resolve(
                &f.repository,
                &decision(head, c, Choice::Edited { key, raw }, 50),
                EditedIntegrationLimits::default()
            )
            .is_err()
        );
        assert_eq!(durable(&f), before);
    }
    let chosen = decision(
        head,
        c,
        Choice::Edited {
            key: RecordKey::View(7),
            raw: element(7, 3),
        },
        51,
    );
    let r = resolve(&f.repository, &chosen, EditedIntegrationLimits::default()).unwrap();
    let result = finalize(
        &f.repository,
        &finish_request(r.revision),
        EditedIntegrationLimits::default(),
    )
    .unwrap();
    let actual = load_snapshot(
        &f.repository,
        result.target.revision,
        AdapterLimits::default(),
    )
    .unwrap();
    assert!(!actual.records.contains_key(&RecordKey::Element(7)));
    assert_eq!(actual.records[&RecordKey::View(7)], element(7, 3));
    let mut dirty = base();
    dirty.records.insert(RecordKey::Journal(7), Vec::new());
    let mut dirty_ours = dirty.clone();
    dirty_ours
        .records
        .insert(RecordKey::Element(7), element(7, 1));
    let mut dirty_theirs = dirty.clone();
    dirty_theirs
        .records
        .insert(RecordKey::Element(7), element(7, 2));
    let f = migrated(Fixture::new(dirty, dirty_ours, dirty_theirs));
    let before = durable(&f);
    assert!(start(&f.repository, &f.start, EditedIntegrationLimits::default()).is_err());
    assert_eq!(durable(&f), before);
}
#[test]
fn quota_and_stale_target_refusals_publish_neither_half() {
    let mut o = base();
    let mut t = o.clone();
    o.records.insert(RecordKey::Element(7), element(7, 1));
    t.records.insert(RecordKey::Element(7), element(7, 2));
    let mut f = migrated(Fixture::new(base(), o, t));
    let (head, c) = element_conflict(&f);
    let request = decision(
        head,
        c,
        Choice::Edited {
            key: RecordKey::Element(7),
            raw: element(7, 3),
        },
        60,
    );
    let before = durable(&f);
    let tiny = EditedIntegrationLimits {
        max_workspace_bytes: 1,
        ..EditedIntegrationLimits::default()
    };
    assert!(resolve(&f.repository, &request, tiny).is_err());
    assert_eq!(durable(&f), before);
    let resolved = resolve(&f.repository, &request, EditedIntegrationLimits::default()).unwrap();
    let final_request = finish_request(resolved.revision);
    let limits = EditedIntegrationLimits {
        preview: bimv_bimopen::repository::session::integration::IntegrationPreviewLimits {
            max_candidate_bytes: 0,
            ..Default::default()
        },
        ..Default::default()
    };
    let before = durable(&f);
    assert!(finalize(&f.repository, &final_request, limits).is_err());
    assert_eq!(durable(&f), before);
    let mut later = f.ours.clone();
    later
        .records
        .insert(RecordKey::Meta("outside".into()), vec![1]);
    let latest = import(&mut f.repository, &later, "main", 101, Some(f.start.ours));
    let before = durable(&f);
    assert!(
        finalize(
            &f.repository,
            &final_request,
            EditedIntegrationLimits::default()
        )
        .is_err()
    );
    assert_eq!(f.repository.head("main").unwrap(), Some(latest));
    assert_eq!(
        f.repository.head(WORKSPACE).unwrap(),
        Some(resolved.revision)
    );
    assert_eq!(durable(&f), before);
}
#[test]
fn edited_payload_history_survives_source_deleted_backup_restore() {
    let mut o = base();
    let mut t = o.clone();
    o.records.insert(RecordKey::Element(7), element(7, 1));
    t.records.insert(RecordKey::Element(7), element(7, 2));
    let f = migrated(Fixture::new(base(), o, t));
    let (head, c) = element_conflict(&f);
    let choice = Choice::Edited {
        key: RecordKey::Element(7),
        raw: element(7, 12),
    };
    let r = resolve(
        &f.repository,
        &decision(head, c, choice.clone(), 70),
        EditedIntegrationLimits::default(),
    )
    .unwrap();
    let result = finalize(
        &f.repository,
        &finish_request(r.revision),
        EditedIntegrationLimits::default(),
    )
    .unwrap();
    let expected = load_snapshot(
        &f.repository,
        result.target.revision,
        AdapterLimits::default(),
    )
    .unwrap();
    let archive = f.directory.path().join("edited.backup");
    f.repository
        .export_backup(&archive, MaintenanceLimits::default())
        .unwrap();
    let restore = f.directory.path().join("restored");
    let Fixture {
        repository,
        path,
        directory,
        ..
    } = f;
    drop(repository);
    fs::remove_dir_all(&path).unwrap();
    let (repo, _) =
        Repository::restore_backup(&archive, &restore, None, MaintenanceLimits::default()).unwrap();
    let state = inspect(&repo, WORKSPACE, EditedIntegrationLimits::default()).unwrap();
    assert!(state.resolutions.iter().any(|r| r.choice == choice));
    assert_eq!(
        load_snapshot(&repo, result.target.revision, AdapterLimits::default()).unwrap(),
        expected
    );
    repo.verify(MaintenanceLimits::default()).unwrap();
    drop(repo);
    drop(directory);
}
