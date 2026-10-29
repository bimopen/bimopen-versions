// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use crate::{
    ElementId, MaintenanceLimits, MergeParentLimits, ProjectId, Repository, TransactionId,
};
fn key(n: u8) -> ElementId {
    ElementId::from_bytes([n; 16])
}
fn tx(n: u8) -> TransactionId {
    TransactionId::from_bytes([n; 16])
}
fn linear(
    branch: &str,
    head: Option<ContentId>,
    n: u8,
    k: u8,
    expected: Option<ContentId>,
    value: Vec<u8>,
) -> CommitRequest {
    CommitRequest {
        branch: branch.into(),
        transaction: tx(n),
        expected_head: head,
        changes: vec![Change {
            element: key(k),
            expected,
            value: Some(value),
        }],
        message: "Literal local change".into(),
    }
}
struct Fixture {
    repo: Repository,
    ours: ContentId,
    theirs: ContentId,
    _dir: tempfile::TempDir,
}
impl Fixture {
    fn new(dag: bool) -> Self {
        let builder = tempfile::Builder::new();
        #[cfg(unix)]
        let mut builder = builder;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(std::fs::Permissions::from_mode(0o700));
        }
        let dir = builder.tempdir().unwrap();
        let repo =
            Repository::create(dir.path().join("model"), ProjectId::from_bytes([217; 16])).unwrap();
        let base = repo
            .commit(&linear("main", None, 1, 1, None, b"base".to_vec()))
            .unwrap()
            .revision;
        repo.create_branch("theirs", Some(base)).unwrap();
        repo.create_branch("completion", None).unwrap();
        let ours = repo
            .commit(&linear(
                "main",
                Some(base),
                2,
                1,
                Some(Repository::blob_id(b"base")),
                b"ours".to_vec(),
            ))
            .unwrap()
            .revision;
        let theirs = repo
            .commit(&linear(
                "theirs",
                Some(base),
                3,
                2,
                None,
                b"theirs".to_vec(),
            ))
            .unwrap()
            .revision;
        if dag {
            repo.upgrade_merge_dag(MaintenanceLimits::default())
                .unwrap();
        }
        Self {
            repo,
            ours,
            theirs,
            _dir: dir,
        }
    }
    fn owner(&self) -> SessionOwner<'_> {
        SessionOwner::capture(
            &self.repo,
            "main".into(),
            super::super::super::SessionPendingLimits::default(),
        )
        .unwrap()
    }
    fn request(&self, empty: bool) -> MergeCommitRequest {
        MergeCommitRequest {
            branch: "main".into(),
            transaction: tx(10),
            expected_head: self.ours,
            additional_parents: vec![self.theirs],
            changes: if empty {
                vec![]
            } else {
                vec![Change {
                    element: key(2),
                    expected: None,
                    value: Some(b"theirs".to_vec()),
                }]
            },
            message: "Keep both actual parents".into(),
        }
    }
    fn image(&self) -> (Vec<u8>, Vec<u8>, Option<ContentId>, Option<ContentId>) {
        let root = self._dir.path().join("model");
        (
            std::fs::read(root.join("repository.redb")).unwrap(),
            std::fs::read(root.join(".gitb-storage/witness.json")).unwrap(),
            self.repo.head("main").unwrap(),
            self.repo.head("completion").unwrap(),
        )
    }
}
fn completion(revision: ContentId, hex: bool) -> CommitRequest {
    let mut bytes = b"unchanged ".to_vec();
    bytes.extend_from_slice(&[b'0'; 64]);
    bytes.extend_from_slice(b" slot ");
    if hex {
        bytes.extend_from_slice(revision.to_string().as_bytes());
    } else {
        bytes.extend_from_slice(revision.as_bytes());
    }
    bytes.extend_from_slice(b" tail");
    linear("completion", None, 11, 100, None, bytes)
}
fn packet(hex: bool) -> FixedRevisionFollowup {
    let zero = completion(ContentId::from_bytes([0; 32]), hex);
    if hex {
        FixedRevisionFollowup::from_hex_templates(
            zero,
            completion(ContentId::from_bytes([255; 32]), true),
            Limits::default(),
        )
        .unwrap()
    } else {
        FixedRevisionFollowup::from_staged(
            zero.clone(),
            zero,
            RevisionSlot {
                change_index: 0,
                byte_offset: 10 + 64 + 6,
            },
            Limits::default(),
        )
        .unwrap()
    }
}
#[test]
fn hex_probe_stamps_one_exact_lowercase_slot_without_touching_other_zero_text() {
    let mut frames = packet(true);
    let id = ContentId::from_bytes([0xab; 32]);
    frames.slot.stamp(&mut frames.write, id, frames.encoding);
    frames.slot.stamp(&mut frames.verify, id, frames.encoding);
    assert_eq!(
        frames.write.changes[0].value,
        completion(id, true).changes[0].value
    );
    assert!(same_request(&frames.write, &frames.verify));
    assert_eq!(
        &frames.write.changes[0].value.as_ref().unwrap()[10..74],
        &[b'0'; 64]
    );
}
#[test]
fn malformed_or_ambiguous_probe_frames_and_exact_input_limits_refuse() {
    for axis in 0..9 {
        let a = completion(ContentId::from_bytes([0; 32]), true);
        let mut b = completion(ContentId::from_bytes([255; 32]), true);
        match axis {
            0 => b.branch = "different".into(),
            1 => b.transaction = tx(12),
            2 => b.changes[0].element = key(99),
            3 => b.changes[0].expected = Some(ContentId::hash(b"wrong")),
            4 => b.changes[0].value = None,
            5 => {
                b.changes[0].value.as_mut().unwrap().push(0);
            }
            6 => b = a.clone(),
            7 => b.changes[0].value.as_mut().unwrap()[0] ^= 1,
            _ => b.changes[0].value.as_mut().unwrap()[10..74].fill(b'f'),
        }
        assert!(
            FixedRevisionFollowup::from_hex_templates(a, b, Limits::default()).is_err(),
            "axis {axis}"
        );
    }
    let a = completion(ContentId::from_bytes([0; 32]), true);
    let b = completion(ContentId::from_bytes([255; 32]), true);
    let len = a.changes[0].value.as_ref().unwrap().len();
    assert!(
        FixedRevisionFollowup::from_hex_templates(
            a.clone(),
            b.clone(),
            Limits {
                max_value_bytes: len,
                max_commit_bytes: len,
                ..Default::default()
            }
        )
        .is_ok()
    );
    assert!(
        FixedRevisionFollowup::from_hex_templates(
            a,
            b,
            Limits {
                max_value_bytes: len - 1,
                ..Default::default()
            }
        )
        .is_err()
    );
}
#[test]
fn binary_and_hex_pairs_preserve_parents_and_exact_retries_after_later_heads() {
    for hex in [false, true] {
        for empty in [false, true] {
            let f = Fixture::new(true);
            let owner = f.owner();
            let request = f.request(empty);
            let mut calls = 0;
            let miss = owner
                .retained_merge_pair::<Error>(&request, Limits::default(), |id| {
                    calls += 1;
                    Ok(completion(id, hex))
                })
                .unwrap();
            assert!(miss.is_none());
            assert_eq!(calls, 0);
            let proof = f
                .repo
                .prepare_merge_parents_capabilities(
                    f.ours,
                    &[f.theirs],
                    MergeParentLimits::default(),
                    owner.capabilities(),
                )
                .unwrap();
            let (model, follow) = owner
                .publish_merge_pair(&request, &proof, packet(hex), Limits::default())
                .unwrap();
            assert!(!model.replayed && !follow.replayed);
            assert_eq!(
                f.repo
                    .bounded_revision_envelope(model.revision)
                    .unwrap()
                    .parents(),
                &[f.ours, f.theirs]
            );
            assert_eq!(
                f.repo.value(follow.revision, key(100)).unwrap(),
                completion(model.revision, hex).changes[0].value
            );
            let parent = f.repo.bounded_revision_envelope(f.ours).unwrap().root();
            if empty {
                assert_eq!(
                    f.repo
                        .bounded_revision_envelope(model.revision)
                        .unwrap()
                        .root(),
                    parent
                );
            }
            f.repo
                .commit(&linear(
                    "main",
                    Some(model.revision),
                    70,
                    3,
                    None,
                    b"later model".to_vec(),
                ))
                .unwrap();
            f.repo
                .commit(&linear(
                    "completion",
                    Some(follow.revision),
                    71,
                    101,
                    None,
                    b"later completion".to_vec(),
                ))
                .unwrap();
            let image = f.image();
            let retained = owner
                .retained_merge_pair::<Error>(&request, Limits::default(), |id| {
                    Ok(completion(id, hex))
                })
                .unwrap()
                .unwrap();
            assert_eq!(retained.primary.revision, model.revision);
            assert_eq!(retained.followup.unwrap().revision, follow.revision);
            let pair = owner
                .publish_merge_pair(&request, &proof, packet(hex), Limits::default())
                .unwrap();
            assert!(pair.0.replayed && pair.1.replayed);
            assert_eq!(pair.0.revision, model.revision);
            assert_eq!(pair.1.revision, follow.revision);
            assert_eq!(f.image(), image);
        }
    }
}
#[test]
fn either_partial_outcome_is_never_implicitly_repaired() {
    let oracle = Fixture::new(true);
    let owner = oracle.owner();
    let request = oracle.request(false);
    let proof = oracle
        .repo
        .prepare_merge_parents(oracle.ours, &[oracle.theirs], MergeParentLimits::default())
        .unwrap();
    let (model, _) = owner
        .publish_merge_pair(&request, &proof, packet(true), Limits::default())
        .unwrap();
    for model_only in [false, true] {
        let f = Fixture::new(true);
        let owner = f.owner();
        let request = f.request(false);
        let proof = f
            .repo
            .prepare_merge_parents(f.ours, &[f.theirs], MergeParentLimits::default())
            .unwrap();
        if model_only {
            f.repo.commit_merge(&request, &proof).unwrap();
        } else {
            f.repo.commit(&completion(model.revision, true)).unwrap();
        }
        let image = f.image();
        let retained = owner
            .retained_merge_pair::<Error>(&request, Limits::default(), |id| {
                Ok(completion(id, true))
            })
            .unwrap();
        if model_only {
            assert!(retained.unwrap().followup.is_none());
        } else {
            assert!(retained.is_none());
        }
        assert!(
            owner
                .publish_merge_pair(&request, &proof, packet(true), Limits::default())
                .is_err()
        );
        assert_eq!(f.image(), image);
        assert!(!owner.is_retired());
    }
}
#[test]
fn completion_head_refusal_rolls_back_model_and_keeps_transaction_available() {
    let f = Fixture::new(true);
    let owner = f.owner();
    let request = f.request(false);
    let proof = f
        .repo
        .prepare_merge_parents(f.ours, &[f.theirs], MergeParentLimits::default())
        .unwrap();
    let other = f
        .repo
        .commit(&linear(
            "completion",
            None,
            99,
            101,
            None,
            b"other".to_vec(),
        ))
        .unwrap()
        .revision;
    let image = f.image();
    assert!(matches!(
        owner.publish_merge_pair(&request, &proof, packet(false), Limits::default()),
        Err(Error::HeadChanged)
    ));
    assert_eq!(f.image(), image);
    let mut a = completion(ContentId::from_bytes([0; 32]), true);
    a.expected_head = Some(other);
    let mut b = completion(ContentId::from_bytes([255; 32]), true);
    b.expected_head = Some(other);
    let frames = FixedRevisionFollowup::from_hex_templates(a, b, Limits::default()).unwrap();
    let pair = owner
        .publish_merge_pair(&request, &proof, frames, Limits::default())
        .unwrap();
    assert!(!pair.0.replayed && !pair.1.replayed);
}
#[test]
fn foreign_proofs_and_captured_format_drift_cannot_publish_a_pair() {
    let f = Fixture::new(true);
    let foreign = Fixture::new(true);
    let owner = f.owner();
    let request = f.request(false);
    let proof = foreign
        .repo
        .prepare_merge_parents(
            foreign.ours,
            &[foreign.theirs],
            MergeParentLimits::default(),
        )
        .unwrap();
    let image = f.image();
    assert!(
        owner
            .publish_merge_pair(&request, &proof, packet(false), Limits::default())
            .is_err()
    );
    assert_eq!(f.image(), image);
    assert!(owner.is_retired());
    let f = Fixture::new(false);
    let old = f.owner();
    f.repo
        .upgrade_merge_dag(MaintenanceLimits::default())
        .unwrap();
    let image = f.image();
    let proof = f
        .repo
        .prepare_merge_parents(f.ours, &[f.theirs], MergeParentLimits::default())
        .unwrap();
    assert!(
        old.publish_merge_pair(&f.request(false), &proof, packet(true), Limits::default())
            .is_err()
    );
    assert!(old.is_retired());
    assert_eq!(f.image(), image);
}
#[test]
fn missing_retained_completion_data_retires_owner_without_returning_success() {
    let f = Fixture::new(true);
    let owner = f.owner();
    let request = f.request(false);
    let proof = f
        .repo
        .prepare_merge_parents(f.ours, &[f.theirs], MergeParentLimits::default())
        .unwrap();
    let (_, follow) = owner
        .publish_merge_pair(&request, &proof, packet(true), Limits::default())
        .unwrap();
    let root = f
        .repo
        .bounded_revision(follow.revision)
        .unwrap()
        .root
        .unwrap();
    let write = f.repo.db.begin_write().unwrap();
    write
        .open_table(crate::repository::OBJECTS)
        .unwrap()
        .remove(root.as_bytes().as_slice())
        .unwrap();
    write.commit().unwrap();
    let image = f.image();
    assert!(
        owner
            .retained_merge_pair::<Error>(&request, Limits::default(), |id| Ok(completion(
                id, true
            )))
            .is_err()
    );
    assert!(owner.is_retired());
    assert_eq!(f.image(), image);
}
#[test]
fn source_deleted_backup_restores_exact_pair_facts_without_moving_heads() {
    let f = Fixture::new(true);
    let owner = f.owner();
    let request = f.request(false);
    let proof = f
        .repo
        .prepare_merge_parents(f.ours, &[f.theirs], MergeParentLimits::default())
        .unwrap();
    let result = owner
        .publish_merge_pair(&request, &proof, packet(true), Limits::default())
        .unwrap();
    let mut bytes = Vec::new();
    f.repo
        .write_backup(&mut bytes, MaintenanceLimits::default())
        .unwrap();
    drop(proof);
    drop(owner);
    let Fixture {
        repo,
        ours,
        theirs,
        _dir: dir,
    } = f;
    let source = dir.path().join("model");
    let backup = dir.path().join("archive");
    let destination = dir.path().join("restored");
    std::fs::write(&backup, bytes).unwrap();
    drop(repo);
    std::fs::remove_dir_all(&source).unwrap();
    assert!(!source.exists());
    let (repo, _) =
        Repository::restore_backup(&backup, &destination, None, MaintenanceLimits::default())
            .unwrap();
    let owner = SessionOwner::capture(&repo, "main".into(), Default::default()).unwrap();
    let proof = repo
        .prepare_merge_parents(ours, &[theirs], MergeParentLimits::default())
        .unwrap();
    let database = std::fs::read(destination.join("repository.redb")).unwrap();
    let witness = std::fs::read(destination.join(".gitb-storage/witness.json")).unwrap();
    let retained = owner
        .retained_merge_pair::<Error>(&request, Limits::default(), |id| Ok(completion(id, true)))
        .unwrap()
        .unwrap();
    assert_eq!(retained.primary.revision, result.0.revision);
    assert_eq!(retained.followup.unwrap().revision, result.1.revision);
    let pair = owner
        .publish_merge_pair(&request, &proof, packet(true), Limits::default())
        .unwrap();
    assert!(pair.0.replayed && pair.1.replayed);
    assert_eq!(
        std::fs::read(destination.join("repository.redb")).unwrap(),
        database
    );
    assert_eq!(
        std::fs::read(destination.join(".gitb-storage/witness.json")).unwrap(),
        witness
    );
}

#[test]
fn linear_pair_verifier_ceilings_remain_independent_before_and_after_publication() {
    let f = Fixture::new(true);
    let owner = f.owner();
    let primary = linear("main", Some(f.ours), 10, 2, None, b"theirs".to_vec());
    let model = Limits {
        max_changes: 1,
        max_value_bytes: 6,
        max_commit_bytes: 6,
        ..Default::default()
    };
    let n = completion(ContentId::from_bytes([0; 32]), true).changes[0]
        .value
        .as_ref()
        .unwrap()
        .len();
    let workspace = Limits {
        max_changes: 1,
        max_value_bytes: n,
        max_commit_bytes: n,
        ..Default::default()
    };
    let image = f.image();
    for mode in 0..3 {
        let mut a = model;
        let mut b = workspace;
        match mode {
            0 => a.max_value_bytes -= 1,
            1 => b.max_value_bytes -= 1,
            _ => a.max_message_bytes = 4097,
        }
        assert!(
            owner
                .publish_pair_bounded(&primary, packet(true), a, b)
                .is_err()
        );
        assert!(!owner.is_retired());
        assert_eq!(f.image(), image);
    }
    let saved = owner
        .publish_pair_bounded(&primary, packet(true), model, workspace)
        .unwrap();
    assert!(!saved.0.replayed && !saved.1.replayed);
    assert_eq!(
        f.repo
            .bounded_revision_envelope(saved.0.revision)
            .unwrap()
            .parents(),
        &[f.ours]
    );
    let image = f.image();
    let mut too_small = model;
    too_small.max_value_bytes = 5;
    assert!(
        owner
            .retained_pair_bounded::<Error>(&primary, too_small, workspace, |id| Ok(completion(
                id, true
            )))
            .is_err()
    );
    assert!(!owner.is_retired());
    let observed = owner
        .retained_pair_bounded::<Error>(&primary, model, workspace, |id| Ok(completion(id, true)))
        .unwrap()
        .unwrap();
    assert_eq!(observed.primary.revision, saved.0.revision);
    assert_eq!(observed.followup.unwrap().revision, saved.1.revision);
    let raced = owner
        .publish_pair_bounded(&primary, packet(true), model, workspace)
        .unwrap();
    assert!(raced.0.replayed && raced.1.replayed);
    assert_eq!(f.image(), image);
}
#[test]
fn bounded_linear_lookup_preserves_host_errors_and_does_not_build_on_a_miss() {
    #[derive(Debug, PartialEq, Eq)]
    enum HostError {
        Core,
        Refused,
    }
    impl From<Error> for HostError {
        fn from(_: Error) -> Self {
            Self::Core
        }
    }
    let f = Fixture::new(false);
    let owner = f.owner();
    let primary = linear("main", Some(f.ours), 10, 2, None, b"theirs".to_vec());
    let mut calls = 0;
    let image = f.image();
    let miss = owner
        .retained_pair_bounded::<HostError>(&primary, Limits::default(), Limits::default(), |_| {
            calls += 1;
            Err(HostError::Refused)
        })
        .unwrap();
    assert!(miss.is_none());
    assert_eq!(calls, 0);
    assert_eq!(f.image(), image);
    f.repo.commit(&primary).unwrap();
    let image = f.image();
    let refusal = owner.retained_pair_bounded::<HostError>(
        &primary,
        Limits::default(),
        Limits::default(),
        |_| Err(HostError::Refused),
    );
    assert!(matches!(refusal, Err(HostError::Refused)));
    assert!(!owner.is_retired());
    assert_eq!(f.image(), image);
    assert!(
        owner
            .retained_pair_bounded::<Error>(
                &primary,
                Limits::default(),
                Limits::default(),
                |id| Ok(completion(id, true))
            )
            .unwrap()
            .unwrap()
            .followup
            .is_none()
    );
    assert!(matches!(
        owner.publish_pair_bounded(&primary, packet(true), Limits::default(), Limits::default()),
        Err(Error::TransactionReused)
    ));
    assert_eq!(f.image(), image);
}
#[test]
fn history_scope_reads_exact_facts_without_minting_or_requiring_a_live_ref() {
    let f = Fixture::new(false);
    let primary = linear("main", Some(f.ours), 10, 2, None, b"theirs".to_vec());
    let saved = f.repo.commit(&primary).unwrap();
    let write = f.repo.db.begin_write().unwrap();
    write
        .open_table(crate::repository::REFS)
        .unwrap()
        .remove("main")
        .unwrap();
    write.commit().unwrap();
    let root = f._dir.path().join("model");
    let database = std::fs::read(root.join("repository.redb")).unwrap();
    let witness = std::fs::read(root.join(".gitb-storage/witness.json")).unwrap();
    assert!(SessionOwner::capture(&f.repo, "main".into(), Default::default()).is_err());
    let history =
        SessionOwner::capture_history(&f.repo, "main".into(), Default::default()).unwrap();
    assert_eq!(
        history
            .retained_request(&primary)
            .unwrap()
            .unwrap()
            .revision,
        saved.revision
    );
    assert!(f.repo.head("main").is_err());
    assert!(
        SessionOwner::capture_history(&f.repo, "../invalid".into(), Default::default()).is_err()
    );
    let fresh = linear("main", Some(saved.revision), 12, 3, None, b"new".to_vec());
    assert!(history.publish_request(&fresh).is_err());
    assert!(f.repo.head("main").is_err());
    assert_eq!(
        std::fs::read(root.join("repository.redb")).unwrap(),
        database
    );
    assert_eq!(
        std::fs::read(root.join(".gitb-storage/witness.json")).unwrap(),
        witness
    );
}
